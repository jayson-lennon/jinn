//! The page's layout invariants: what stays in view no matter how long the
//! transcript or a title gets.
//!
//! Each test measures real geometry. A rule that exists in the stylesheet
//! but does not actually clamp the layout fails here, where a screenshot
//! review would miss it.

import { createSession, expect, sel, sendAndWaitForEcho, test, openProviderPicker } from "./fixture.mjs";

const DESKTOP = { width: 1280, height: 800 };
const PHONE = { width: 390, height: 800 };

/** A title far longer than the rail's 260px column — and than the title
 * bar at any viewport, so every surface that shows it has to cut it. */
const LONG_TITLE =
  "a session title so long that it could never fit inside the rail's column without being cut off somewhere";
/** A title past what even a wide title bar can hold on one line. */
const BAR_LONG_TITLE = `${LONG_TITLE} ${LONG_TITLE} ${LONG_TITLE}`;

/** Renames the session the page is viewing to `title`, from the title bar. */
async function renameFromTitleBar(page, title) {
  await page.locator(sel.TITLE).click();
  await page.locator('[data-testid="title-edit"]').fill(title);
  await page.keyboard.press("Enter");
  await expect(page.locator(sel.TITLE)).toHaveText(title);
}

/** The size of the bar a locator's element sits in: its client and scroll
 * widths, so a sideways overflow shows as scroll past client. */
function barWidths(locator) {
  return locator.evaluate((node) => {
    const bar = node.parentElement;
    return { client: bar.clientWidth, scroll: bar.scrollWidth };
  });
}

test("the composer stays in the viewport below a long transcript", async ({ page }) => {
  // Given a transcript long enough to scroll many times over.
  await page.setViewportSize(DESKTOP);
  for (let at = 0; at < 40; at += 1) {
    await sendAndWaitForEcho(page, `message ${at}`);
  }

  // Then the composer is entirely inside the viewport.
  const box = await page.locator('[data-testid="composer"]').boundingBox();
  const viewport = page.viewportSize();
  expect(box.y).toBeGreaterThanOrEqual(0);
  expect(box.y + box.height).toBeLessThanOrEqual(viewport.height);
});

test("a long transcript scrolls inside the transcript, not the page", async ({ page }) => {
  // Given a transcript long enough to overflow.
  await page.setViewportSize(DESKTOP);
  for (let at = 0; at < 40; at += 1) {
    await sendAndWaitForEcho(page, `message ${at}`);
  }

  // Then the document does not scroll: its height is the viewport's.
  const height = await page.evaluate(
    () => document.documentElement.scrollHeight,
  );
  expect(height).toBe(page.viewportSize().height);
});

test("a long session title is cut with an ellipsis inside the rail", async ({
  page,
}) => {
  // Given a session whose title overflows the rail's column.
  await page.setViewportSize(DESKTOP);
  const id = await createSession(page);

  // When renaming the session just created to a long title. Its own row is
  // the one that changes — the list's first row is a different session.
  await page.locator(sel.TITLE).click();
  await page.locator('[data-testid="title-edit"]').fill(LONG_TITLE);
  await page.keyboard.press("Enter");

  // Then the row does not overflow the rail: the rail does not scroll sideways.
  const row = page.locator(`[data-testid="session-row"][data-session-id="${id}"]`);
  await expect(row).toContainText("a session title so long");
  const rail = await page.locator(sel.RAIL).evaluate((node) => ({
    client: node.clientWidth,
    scroll: node.scrollWidth,
  }));
  expect(rail.scroll).toBeLessThanOrEqual(rail.client);
});

/* ---- the title bar ----
 * The bar's title is cut to one line with an ellipsis and never widens the
 * bar. The text is untouched — the clamp is the stylesheet's alone. */

test("a long session title is cut with an ellipsis inside the title bar", async ({
  page,
}) => {
  // Given the desktop viewport.
  await page.setViewportSize(DESKTOP);

  // When renaming the session the page is viewing to a long title.
  await renameFromTitleBar(page, BAR_LONG_TITLE);

  // Then the bar does not scroll sideways, and the title button is clipped:
  // its text is wider than the box the bar gives it.
  const bar = await barWidths(page.locator(sel.TITLE));
  expect(bar.scroll).toBeLessThanOrEqual(bar.client);
  const title = await page.locator(sel.TITLE).evaluate((node) => ({
    client: node.clientWidth,
    scroll: node.scrollWidth,
  }));
  expect(title.scroll).toBeGreaterThan(title.client);
});

test("the model chip stays inside the viewport under a long title", async ({
  page,
}) => {
  // Given a session the page is viewing, renamed to a long title.
  await page.setViewportSize(DESKTOP);
  await renameFromTitleBar(page, BAR_LONG_TITLE);

  // Then the chip's box lies entirely inside the viewport.
  const chip = await page.locator(sel.MODEL_CHIP).boundingBox();
  const viewport = page.viewportSize();
  expect(chip.x).toBeGreaterThanOrEqual(0);
  expect(chip.x + chip.width).toBeLessThanOrEqual(viewport.width);
});

test("the model chip stays inside the viewport under a long title on a phone", async ({
  page,
}) => {
  // Given a phone-width page, renamed to a long title.
  await page.setViewportSize(PHONE);
  await renameFromTitleBar(page, BAR_LONG_TITLE);

  // Then the chip's box lies entirely inside the viewport, and the bar does
  // not scroll sideways.
  const chip = await page.locator(sel.MODEL_CHIP).boundingBox();
  const viewport = page.viewportSize();
  expect(chip.x + chip.width).toBeLessThanOrEqual(viewport.width);
  const bar = await barWidths(page.locator(sel.MODEL_CHIP));
  expect(bar.scroll).toBeLessThanOrEqual(bar.client);
});

test("a short title keeps its own width in the title bar", async ({ page }) => {
  // Given the desktop viewport and the session's short title.
  await page.setViewportSize(DESKTOP);

  // Then the title button is no wider than its own text: a wide gap remains
  // between it and the chip, so the button is not stretched across the bar.
  const title = await page.locator(sel.TITLE).boundingBox();
  const chip = await page.locator(sel.MODEL_CHIP).boundingBox();
  expect(chip.x - (title.x + title.width)).toBeGreaterThan(100);
});

test("the row's kebab sits entirely inside the rail", async ({ page }) => {
  // Given a session with a long title.
  await page.setViewportSize(DESKTOP);
  const id = await createSession(page);
  await page.locator(sel.TITLE).click();
  await page.locator('[data-testid="title-edit"]').fill(LONG_TITLE);
  await page.keyboard.press("Enter");

  // Then the kebab's box is inside the rail's box. The row is the renamed
  // session's own, so the long title is the one being measured.
  const wrap = page.locator(
    `[data-testid="session-row-wrap"][data-session-id="${id}"]`,
  );
  await expect(wrap).toContainText("a session title so long");
  const kebab = await wrap.locator('[data-testid="row-menu"]').boundingBox();
  const rail = await page.locator(sel.RAIL).boundingBox();
  expect(kebab.x).toBeGreaterThanOrEqual(rail.x);
  expect(kebab.x + kebab.width).toBeLessThanOrEqual(rail.x + rail.width);
});

test("the Archive label is centred in its button", async ({ page }) => {
  // Given the sidebar's Archive button.
  await page.setViewportSize(DESKTOP);
  const button = page.locator('[data-testid="open-picker"]');

  // Then the label's centre is the button's centre, left to right.
  const centres = await button.evaluate((node) => {
    const range = document.createRange();
    range.selectNodeContents(node);
    const text = range.getBoundingClientRect();
    const box = node.getBoundingClientRect();
    return { text: text.x + text.width / 2, box: box.x + box.width / 2 };
  });
  expect(Math.abs(centres.text - centres.box)).toBeLessThan(2);
});

/* ---- the pickers' rows ----
 * A picker row stacks its title above its meta line (a column). The title
 * class is shared with the sidebar's row (a single line), where a zero
 * flex-basis is the truncation the ellipsis needs. In a column that same
 * zero is a zero HEIGHT: the title collapsed and a row showed only its
 * project or provider. These pin the height in both places, so scoping the
 * truncation to the sidebar can never regress either. */

/** The height of a row's `.session-title`, in page pixels. */
async function titleHeight(page, rowSelector) {
  const row = page.locator(rowSelector).first();
  await expect(row).toBeVisible({ timeout: 10_000 });
  return row
    .locator(".session-title")
    .evaluate((node) => node.getBoundingClientRect().height);
}

test("the Archive picker shows each session's title at full height", async ({
  page,
}) => {
  // Given a session that has been persisted, so the picker has a row for it.
  await page.setViewportSize(DESKTOP);
  await sendAndWaitForEcho(page, "a title the picker must show");
  await page.locator(sel.OPEN_PICKER).click();

  // Then the row's title has real height — it is not collapsed onto the
  // project line beneath it.
  const height = await titleHeight(page, sel.PICKER_ROW);
  expect(height).toBeGreaterThan(14);
});

test("the model picker shows each model's name at full height", async ({
  page,
}) => {
  // Given the model picker, open.
  await page.setViewportSize(DESKTOP);
  await openProviderPicker(page);

  // Then the row's title has real height.
  const height = await titleHeight(page, sel.MODEL_ROW);
  expect(height).toBeGreaterThan(14);
});

test("the sidebar's row still gives its title a zero width basis", async ({
  page,
}) => {
  // Given a session in the sidebar.
  await page.setViewportSize(DESKTOP);

  // Then its title's flex-basis is the absolute zero a single-line row
  // needs to truncate — not the shared class's percentage.
  const basis = await page
    .locator(sel.SESSION_ROW)
    .first()
    .locator(".session-title")
    .evaluate((node) => getComputedStyle(node).flex);
  expect(basis).toBe("1 1 0px");
});

test("the entry's kebab is a touch-sized square", async ({ page }) => {
  // Given a session with one entry, so its kebab is in the transcript.
  await page.setViewportSize(DESKTOP);
  await sendAndWaitForEcho(page, "hello");

  // Then the kebab's box is at least 36px on both sides — grown by size,
  // handed back by a negative margin, so the glyph sits where it did.
  const box = await page.locator(sel.ENTRY_MENU).first().boundingBox();
  expect(box.width).toBeGreaterThanOrEqual(36);
  expect(box.height).toBeGreaterThanOrEqual(36);
});

test("the session row's kebab fills its row and is 36px wide", async ({ page }) => {
  // Given a session row in the rail.
  await page.setViewportSize(DESKTOP);
  const id = await createSession(page);
  const wrap = page.locator(sel.ROW_WRAP(id));

  // Then the kebab is 36px wide and as tall as the row it sits in. The
  // wrap is the row: `session-row-wrap` is the `.session-row` itself.
  const kebab = await wrap.locator(sel.ROW_MENU).boundingBox();
  const row = await wrap.boundingBox();
  expect(kebab.width).toBe(36);
  expect(kebab.height).toBe(row.height);
});
