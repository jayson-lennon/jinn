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
