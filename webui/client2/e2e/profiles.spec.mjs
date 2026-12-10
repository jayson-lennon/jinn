// Session profiles in the web UI: the menu item, the picker, the save
// prompt, and the status bar's clickable name. Every profile a spec
// needs is the `profiles` stage's; none is written by a spec.

import {
  expect,
  MODEL_LABEL,
  MODEL_NAME,
  openMenu,
  openProfiles,
  openProviderPicker,
  openSkills,
  OTHER_MODEL_LABEL,
  PROFILE_BARE,
  PROFILE_REVIEW,
  sel,
  test,
} from "./fixture.mjs";

const PHONE = { width: 390, height: 800 };
const DESKTOP = { width: 1280, height: 800 };
/** A name far longer than any phone's status bar can show whole. */
const LONG_NAME = "a-profile-name-far-too-long-for-a-phone-status-bar-to-show-whole";

const rows = (page) => page.locator('[data-testid="profile-row"]');
const row = (page, name) => page.locator(`[data-testid="profile-row"][data-profile="${name}"]`);
const statusProfile = (page) => page.locator(sel.STATUS_PROFILE);

test.with({ profiles: true })("the menu's session group offers Session profile between Persona and Tools", async ({ page }) => {
  // Given a session is active.
  // When the menu opens.
  await openMenu(page);

  // Then the item is listed, after Persona and before Tools.
  const item = page.locator('[data-testid="menu-item-profile"]');
  await expect(item).toBeVisible();
  await expect(item).toHaveText("Session profile");
  const persona = await page.locator('[data-testid="menu-item-persona"]').boundingBox();
  const profile = await item.boundingBox();
  const tools = await page.locator('[data-testid="menu-item-tools"]').boundingBox();
  expect(persona.y).toBeLessThan(profile.y);
  expect(profile.y).toBeLessThan(tools.y);
});

test.with({ profiles: true })("the picker lists every saved profile", async ({ page }) => {
  // Given two saved profiles.
  // When the picker opens.
  await openProfiles(page);

  // Then both are listed, in the saved order.
  await expect(rows(page)).toHaveCount(2);
  await expect(rows(page).nth(0)).toHaveAttribute("data-profile", PROFILE_REVIEW);
  await expect(rows(page).nth(1)).toHaveAttribute("data-profile", PROFILE_BARE);
});

test.with({ profiles: true })("clicking a row loads the profile and closes the picker", async ({ page }) => {
  // Given the picker is open on a session using the boot model.
  await openProfiles(page);
  await expect(page.locator(sel.MODEL_CHIP)).toHaveText(MODEL_LABEL);

  // When the `e2e-review` row is clicked.
  await row(page, PROFILE_REVIEW).locator(".profile-load").click();

  // Then the modal is gone and the session is on the profile's model.
  await expect(page.locator('[data-testid="profile-rows"]')).toBeHidden();
  await expect(page.locator(sel.MODEL_CHIP)).toHaveText(OTHER_MODEL_LABEL);
});

test.with({ profiles: true })("a filter narrows the rows to the profiles it matches", async ({ page }) => {
  // Given the picker is open.
  await openProfiles(page);

  // When the filter reads `bare`.
  await page.locator(sel.PROFILE_FILTER).fill("bare");

  // Then only `e2e-bare` is listed.
  await expect(rows(page)).toHaveCount(1);
  await expect(rows(page).nth(0)).toHaveAttribute("data-profile", PROFILE_BARE);
});

test.with({ profiles: true })("Escape closes the picker and loads nothing", async ({ page }) => {
  // Given the picker is open on a session using the boot model.
  await openProfiles(page);

  // When Escape is pressed.
  await page.keyboard.press("Escape");

  // Then the picker is gone and the model is unchanged.
  await expect(page.locator('[data-testid="profile-rows"]')).toBeHidden();
  await expect(page.locator(sel.MODEL_CHIP)).toHaveText(MODEL_LABEL);
});

test.with({ profiles: true })("saving names the session's settings as a new profile", async ({ page }) => {
  // Given the picker is open.
  await openProfiles(page);

  // When the session is saved as `mine`.
  await page.locator('[data-testid="profile-save"]').click();
  await page.locator('[data-testid="profile-name-input"]').fill("mine");
  await page.locator('[data-testid="profile-name-save"]').click();

  // Then both modals are gone, and reopening lists the new profile.
  await expect(page.locator('[data-testid="profile-rows"]')).toBeHidden();
  await openProfiles(page);
  await expect(row(page, "mine")).toHaveCount(1);
});

test.with({ profiles: true })("a blank name saves nothing", async ({ page }) => {
  // Given the name prompt over the picker.
  await openProfiles(page);
  await page.locator('[data-testid="profile-save"]').click();

  // When the name is whitespace only.
  await page.locator('[data-testid="profile-name-input"]').fill("   ");

  // Then Save is disabled, so a blank name cannot be sent, and the prompt
  // stays open.
  await expect(page.locator('[data-testid="profile-name-save"]')).toBeDisabled();
  await expect(page.locator('[data-testid="profile-name-modal"]')).toBeVisible();

  // And cancelling back out, the picker lists only what the stage saved.
  await page.locator('[data-testid="profile-name-cancel"]').click();
  await expect(rows(page)).toHaveCount(2);
});

test.with({ profiles: true })("cancelling the name prompt writes nothing", async ({ page }) => {
  // Given the name prompt over the picker.
  await openProfiles(page);
  await page.locator('[data-testid="profile-save"]').click();

  // When the prompt is cancelled.
  await page.locator('[data-testid="profile-name-cancel"]').click();

  // Then the prompt is gone, the picker is still open, and no profile was added.
  await expect(page.locator('[data-testid="profile-name-modal"]')).toBeHidden();
  await expect(page.locator('[data-testid="profile-rows"]')).toBeVisible();
  await expect(rows(page)).toHaveCount(2);
});

test.with({ profiles: true })("saving over an existing name replaces that profile", async ({ page }) => {
  // Given the picker is open on two saved profiles.
  await openProfiles(page);

  // When the session is saved under an existing name.
  await page.locator('[data-testid="profile-save"]').click();
  await page.locator('[data-testid="profile-name-input"]').fill("e2e-bare");
  await page.locator('[data-testid="profile-name-save"]').click();

  // Then reopening lists three profiles, with one row for that name.
  await openProfiles(page);
  await expect(rows(page)).toHaveCount(2);
  await expect(row(page, PROFILE_BARE)).toHaveCount(1);
});

test.with({ profiles: true })("deleting a profile removes its row and keeps the others", async ({ page }) => {
  // Given the picker is open on two saved profiles.
  await openProfiles(page);

  // When `e2e-review` is deleted.
  await row(page, PROFILE_REVIEW).locator('[data-testid="profile-delete"]').click();

  // Then its row is gone, the other remains, and the picker stays open.
  await expect(row(page, PROFILE_REVIEW)).toHaveCount(0);
  await expect(row(page, PROFILE_BARE)).toHaveCount(1);
  await expect(page.locator('[data-testid="profile-rows"]')).toBeVisible();
});

test.with({ profiles: true })("the status bar shows the loaded profile's name beside the persona", async ({ page }) => {
  // Given a session on no profile, so the bar shows no name.
  await expect(statusProfile(page)).toHaveCount(0);

  // When the `e2e-review` profile is loaded.
  await openProfiles(page);
  await row(page, PROFILE_REVIEW).locator(".profile-load").click();

  // Then the bar shows the name, right of the persona.
  await expect(statusProfile(page)).toHaveText(PROFILE_REVIEW);
  const persona = await page.locator(sel.STATUS_PERSONA).boundingBox();
  const name = await statusProfile(page).boundingBox();
  expect(name.x).toBeGreaterThanOrEqual(persona.x + persona.width);
});

test.with({ profiles: true })("the profile name opens the picker, like the persona does", async ({ page }) => {
  // Given a session loaded from a profile, so the bar shows its name.
  await openProfiles(page);
  await row(page, PROFILE_REVIEW).locator(".profile-load").click();
  await expect(statusProfile(page)).toHaveText(PROFILE_REVIEW);

  // When the name is clicked.
  await statusProfile(page).click();

  // Then the picker opens.
  await expect(page.locator('[data-testid="profile-rows"]')).toBeVisible();
});

test.with({ profiles: true })("the profile name survives a reload", async ({ page }) => {
  // Given a session loaded from a profile.
  await openProfiles(page);
  await row(page, PROFILE_REVIEW).locator(".profile-load").click();
  await expect(statusProfile(page)).toHaveText(PROFILE_REVIEW);

  // When the page reloads.
  await page.reload();
  await expect(page.locator(sel.STATUS_PERSONA)).toBeVisible();

  // Then the name is still shown.
  await expect(statusProfile(page)).toHaveText(PROFILE_REVIEW);
});

test.with({ profiles: true })("a setting changed by hand leaves the profile name in place", async ({ page }) => {
  // Given a session loaded from a profile.
  await openProfiles(page);
  await row(page, PROFILE_REVIEW).locator(".profile-load").click();
  await expect(statusProfile(page)).toHaveText(PROFILE_REVIEW);

  // When the model is switched by hand, back to the boot model.
  await openProviderPicker(page);
  const bootRow = page.locator(sel.MODEL_ROW).filter({ hasText: MODEL_NAME });
  await expect(bootRow).toBeVisible();
  await bootRow.click();
  await expect(page.locator(sel.MODEL_CHIP)).toHaveText(MODEL_LABEL);

  // Then the name is still shown: the label is what was loaded, not what
  // the session still matches.
  await expect(statusProfile(page)).toHaveText(PROFILE_REVIEW);
});

test.with({ profiles: true })("at phone width a long profile name is cut and the bar stays one row", async ({ page }) => {
  // Given a session loaded from a profile with a very long name, viewed at
  // a phone's width.
  await openProfiles(page);
  await page.locator('[data-testid="profile-save"]').click();
  await page.locator('[data-testid="profile-name-input"]').fill(LONG_NAME);
  await page.locator('[data-testid="profile-name-save"]').click();
  await expect(page.locator('[data-testid="profile-rows"]')).toBeHidden();
  await openProfiles(page);
  await row(page, LONG_NAME).locator(".profile-load").click();
  await expect(statusProfile(page)).toHaveText(LONG_NAME);
  await page.setViewportSize(PHONE);

  // Then the name is narrower than its text, so it is cut with an
  // ellipsis rather than shown whole or wrapped.
  const cut = await statusProfile(page).evaluate((el) => el.scrollWidth > el.clientWidth);
  expect(cut).toBe(true);

  // And the bar is exactly as tall as it is on a desktop, with the context
  // figure whole and inside the viewport.
  const phoneBar = (await page.locator('[data-testid="status-bar"]').boundingBox()).height;
  await page.setViewportSize(DESKTOP);
  const desktopBar = (await page.locator('[data-testid="status-bar"]').boundingBox()).height;
  expect(phoneBar).toBe(desktopBar);
  await page.setViewportSize(PHONE);
  const figure = await page.locator(sel.STATUS_CONTEXT).boundingBox();
  expect(figure.x + figure.width).toBeLessThanOrEqual(PHONE.width);
  expect(figure.width).toBeGreaterThan(0);
});

test.with({ profiles: true })("on a desktop a long profile name is shown whole", async ({ page }) => {
  // Given a session loaded from a profile with a long name, viewed at a
  // desktop's width.
  await page.setViewportSize(DESKTOP);
  await openProfiles(page);
  await page.locator('[data-testid="profile-save"]').click();
  await page.locator('[data-testid="profile-name-input"]').fill(LONG_NAME);
  await page.locator('[data-testid="profile-name-save"]').click();
  await expect(page.locator('[data-testid="profile-rows"]')).toBeHidden();
  await openProfiles(page);
  await row(page, LONG_NAME).locator(".profile-load").click();
  await expect(statusProfile(page)).toHaveText(LONG_NAME);

  // Then the name is not cut.
  const cut = await statusProfile(page).evaluate((el) => el.scrollWidth > el.clientWidth);
  expect(cut).toBe(false);
});

test.with({ profiles: true })("Enter in the name prompt saves the profile", async ({ page }) => {
  // Given the name prompt over the picker.
  await openProfiles(page);
  await page.locator('[data-testid="profile-save"]').click();
  await page.locator('[data-testid="profile-name-input"]').fill("by-enter");

  // When Enter is pressed in the name field.
  await page.locator('[data-testid="profile-name-input"]').press("Enter");

  // Then both modals are gone, and reopening lists the new profile.
  await expect(page.locator('[data-testid="profile-rows"]')).toBeHidden();
  await openProfiles(page);
  await expect(row(page, "by-enter")).toHaveCount(1);
});

test.with({ profiles: true })("Escape in the name prompt returns to the picker without saving", async ({ page }) => {
  // Given the name prompt over the picker.
  await openProfiles(page);
  await page.locator('[data-testid="profile-save"]').click();
  await page.locator('[data-testid="profile-name-input"]').fill("discarded");

  // When Escape is pressed in the name field.
  await page.locator('[data-testid="profile-name-input"]').press("Escape");

  // Then the prompt is gone, the picker is still open, and nothing was
  // added: one Escape closes only the layer it was pressed in.
  await expect(page.locator('[data-testid="profile-name-modal"]')).toBeHidden();
  await expect(page.locator('[data-testid="profile-rows"]')).toBeVisible();
  await expect(rows(page)).toHaveCount(2);
});

// ---- Layout: the profile row is a skills row ----
// Each test measures the rendered geometry, so a regression in the row's
// layout fails here rather than reading as a mis-click in some other test.

test.with({ profiles: true })("a profile row's name and its delete square do not overlap", async ({ page }) => {
  // Given the picker is open, viewed at a phone's width.
  await page.setViewportSize(PHONE);
  await openProfiles(page);

  // Then the name ends before the delete square begins, the square is a
  // square, and it sits whole inside the row: nothing is drawn over
  // anything else, and nothing is pushed past the row's end.
  const rowBox = (await row(page, PROFILE_REVIEW).boundingBox());
  const name = (await row(page, PROFILE_REVIEW).locator(".profile-name").boundingBox());
  const del = (await row(page, PROFILE_REVIEW).locator('[data-testid="profile-delete"]').boundingBox());
  expect(name.width).toBeGreaterThan(0);
  expect(name.x + name.width).toBeLessThanOrEqual(del.x);
  expect(del.width).toBeGreaterThan(0);
  expect(Math.abs(del.width - del.height)).toBeLessThanOrEqual(1);
  expect(del.x + del.width).toBeLessThanOrEqual(rowBox.x + rowBox.width + 1);
});

test.with({ profiles: true })("the profile list does not scroll sideways", async ({ page }) => {
  // Given the picker is open, viewed at a phone's width.
  await page.setViewportSize(PHONE);
  await openProfiles(page);

  // Then the list's content is no wider than the list: it scrolls only
  // vertically, and nothing is cut off at the right edge.
  const list = page.locator('[data-testid="profile-rows"]');
  const scrollsSideways = await list.evaluate((el) => el.scrollWidth > el.clientWidth + 1);
  expect(scrollsSideways).toBe(false);

  // And each row's delete square is whole, inside the list.
  const listBox = (await list.boundingBox());
  const del = (await row(page, PROFILE_REVIEW).locator('[data-testid="profile-delete"]').boundingBox());
  expect(del.x + del.width).toBeLessThanOrEqual(listBox.x + listBox.width + 1);
});

test.with({ profiles: true })("the whole profile row but its delete square is the load target", async ({ page }) => {
  // Given the picker is open, viewed at a phone's width.
  await page.setViewportSize(PHONE);
  await openProfiles(page);

  // Then the load target and the delete square tile the row: the target
  // starts at the row's left and ends where the square begins, and the
  // square ends one gutter inside the row's right edge — the skills row's
  // own 12px, which keeps its `+` off the edge. The row is one line tall.
  const GUTTER = 12;
  const rowBox = (await row(page, PROFILE_REVIEW).boundingBox());
  const load = (await row(page, PROFILE_REVIEW).locator(".profile-load").boundingBox());
  const del = (await row(page, PROFILE_REVIEW).locator('[data-testid="profile-delete"]').boundingBox());
  expect(Math.abs(load.x - rowBox.x)).toBeLessThanOrEqual(1);
  expect(Math.abs(load.x + load.width - del.x)).toBeLessThanOrEqual(1);
  expect(Math.abs(del.x + del.width + GUTTER - (rowBox.x + rowBox.width))).toBeLessThanOrEqual(1);
  expect(Math.abs(load.height - rowBox.height)).toBeLessThanOrEqual(1);
  expect(Math.abs(del.height - rowBox.height)).toBeLessThanOrEqual(5);

  // And the target is nearly all of the row: the square takes only its
  // own width and the margin beside it.
  expect(load.width / rowBox.width).toBeGreaterThan(0.75);
});

test.with({ profiles: true })("clicking a profile row far from its marker loads the profile", async ({ page }) => {
  // Given the picker is open on a session using the boot model.
  await openProfiles(page);
  await expect(page.locator(sel.MODEL_CHIP)).toHaveText(MODEL_LABEL);

  // When a click lands at the load target's far end, beside the delete
  // square and well away from the marker.
  const load = row(page, PROFILE_REVIEW).locator(".profile-load");
  const box = (await load.boundingBox());
  await page.mouse.click(box.x + box.width - 6, box.y + box.height / 2);

  // Then the profile loaded: the picker is gone and the model is the
  // profile's.
  await expect(page.locator('[data-testid="profile-rows"]')).toBeHidden();
  await expect(page.locator(sel.MODEL_CHIP)).toHaveText(OTHER_MODEL_LABEL);
});

for (const [device, viewport] of [["phone", PHONE], ["desktop", DESKTOP]]) {
  test.with({ profiles: true })(`the save square matches the filter box's height on a ${device}`, async ({ page }) => {
    // Given the picker is open at this width.
    await page.setViewportSize(viewport);
    await openProfiles(page);

    // Then the `+` is as tall as the filter box, top and bottom aligned
    // with it, and is a square sitting to the box's right.
    const filter = (await page.locator(sel.PROFILE_FILTER).boundingBox());
    const save = (await page.locator('[data-testid="profile-save"]').boundingBox());
    expect(Math.abs(save.height - filter.height)).toBeLessThanOrEqual(1);
    expect(Math.abs(save.y - filter.y)).toBeLessThanOrEqual(1);
    expect(Math.abs(save.width - save.height)).toBeLessThanOrEqual(1);
    expect(save.x).toBeGreaterThanOrEqual(filter.x + filter.width);

    // And the filter box is still the tall one it is in every other
    // picker: the square grew to it, not the box to the square.
    expect(filter.height).toBeGreaterThan(30);
  });
}

test.with({ profiles: true })("the list holds no save row", async ({ page }) => {
  // Given the picker is open.
  await openProfiles(page);

  // Then saving is reached only from the `+` beside the filter: no save
  // control is left inside the list.
  await expect(page.locator('[data-testid="profile-rows"] [data-testid="profile-save"]')).toHaveCount(0);
});

test.with({ profiles: true })("the save square opens the name prompt", async ({ page }) => {
  // Given the picker is open.
  await openProfiles(page);

  // When the `+` beside the filter is clicked.
  await page.locator('[data-testid="profile-save"]').click();

  // Then the name prompt opens over the picker.
  await expect(page.locator('[data-testid="profile-name-modal"]')).toBeVisible();
});

// ---- The profile row is the skills row ----
// The task's own requirement is that the layout be the skills picker's, with
// `×` where that picker has `+`. Comparing the two rendered pickers is the
// only way to know the numbers were not merely copied but actually match.

test.with({ profiles: true, skill: true })("a profile row is sized as a skills row, its delete square as the skills row's plus", async ({ page }) => {
  // Given a skills row and a profile row, both rendered at a phone's width.
  await page.setViewportSize(PHONE);
  await openSkills(page);
  const skillRowBox = (await page.locator(sel.SKILL_ROW).first().boundingBox());
  const skillPlus = (await page.locator('[data-testid="skill-load"]').first().boundingBox());
  await page.keyboard.press("Escape");
  await expect(page.locator(sel.SKILLS_MODAL)).toBeHidden();
  await openProfiles(page);
  const profileRowBox = (await row(page, PROFILE_REVIEW).boundingBox());
  const del = (await row(page, PROFILE_REVIEW).locator('[data-testid="profile-delete"]').boundingBox());

  // Then the two rows are the same height, and the `×` is the same square
  // as the `+`, set the same distance in from its row's right edge.
  expect(profileRowBox.height).toBe(skillRowBox.height);
  expect(del.width).toBe(skillPlus.width);
  expect(del.height).toBe(skillPlus.height);
  const skillInset = skillRowBox.x + skillRowBox.width - (skillPlus.x + skillPlus.width);
  const profileInset = profileRowBox.x + profileRowBox.width - (del.x + del.width);
  expect(profileInset).toBe(skillInset);
});

test.with({ profiles: true })("deleting the profile a session was loaded from leaves its name in the status bar", async ({ page }) => {
  // Given a session loaded from a profile, so the bar shows its name.
  await openProfiles(page);
  await row(page, PROFILE_REVIEW).locator(".profile-load").click();
  await expect(statusProfile(page)).toHaveText(PROFILE_REVIEW);

  // When that profile is deleted.
  await statusProfile(page).click();
  await row(page, PROFILE_REVIEW).locator('[data-testid="profile-delete"]').click();
  await expect(row(page, PROFILE_REVIEW)).toHaveCount(0);

  // Then the bar still shows the name: it records what was loaded, not
  // what still exists.
  await expect(statusProfile(page)).toHaveText(PROFILE_REVIEW);
});
