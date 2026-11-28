//! Renaming the active session in place from the title bar.

import { expect, sel, test } from "./fixture.mjs";

const DESKTOP = { width: 1280, height: 800 };

/** A title past what the title bar can hold on one line at any viewport, so
 * the bar has to cut it. */
const LONG_TITLE =
  "a session title so long that it could never fit inside the title bar without being cut off somewhere, no matter how wide the window is opened, and then some more words to be sure of it";

/** Renames the session the page is viewing to `title`, from the title bar. */
async function renameFromTitleBar(page, title) {
  await page.locator(sel.TITLE).click();
  await page.locator(sel.TITLE_EDIT).fill(title);
  await page.keyboard.press("Enter");
  await expect(page.locator(sel.TITLE)).toHaveText(title);
}

test("the title can be renamed in place", async ({ page }) => {
  // When clicking the title, typing a new one, and pressing Enter.
  await page.locator(sel.TITLE).click();
  await page.locator(sel.TITLE_EDIT).fill("renamed from web2");
  await page.locator(sel.TITLE_EDIT).press("Enter");

  // Then the new title is shown.
  await expect(page.locator(sel.TITLE)).toHaveText("renamed from web2");
});

test("a rename updates the session's row in the sidebar", async ({ page }) => {
  // Given a session listed in the sidebar.
  const row = page.locator(sel.ACTIVE_SESSION_ROW);
  await expect(row).toBeVisible();

  // When it is renamed from the title bar.
  await page.locator(sel.TITLE).click();
  await page.locator(sel.TITLE_EDIT).fill("renamed from web2");
  await page.locator(sel.TITLE_EDIT).press("Enter");

  // Then the sidebar row shows the new title, not the old one.
  await expect(row).toHaveText("renamed from web2");
});

test("the editor opens on the full title of a title the bar cuts short", async ({
  page,
}) => {
  // Given a session whose title is cut with an ellipsis in the title bar.
  await page.setViewportSize(DESKTOP);
  await renameFromTitleBar(page, LONG_TITLE);

  // When clicking the title to rename it.
  await page.locator(sel.TITLE).click();

  // Then the editor holds the whole title, with no ellipsis in it.
  await expect(page.locator(sel.TITLE_EDIT)).toHaveValue(LONG_TITLE);
});

test("Escape in the title editor leaves a cut title as it was", async ({
  page,
}) => {
  // Given a session whose title is cut with an ellipsis in the title bar.
  await page.setViewportSize(DESKTOP);
  await renameFromTitleBar(page, LONG_TITLE);
  const row = page.locator(sel.ACTIVE_SESSION_ROW);

  // When opening the editor and pressing Escape.
  await page.locator(sel.TITLE).click();
  await page.locator(sel.TITLE_EDIT).press("Escape");

  // Then the title is still the whole one — no ellipsis was saved into it.
  await expect(page.locator(sel.TITLE)).toHaveText(LONG_TITLE);
  await expect(row).toContainText(LONG_TITLE);
});
