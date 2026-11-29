//! Copying a session id to the clipboard — the terminal's `y` — from the
//! hamburger menu (the active session) and from a row's `⋮` (that row's
//! session, on the Sessions list and on the Library list alike).
//!
//! The clipboard is read back through `navigator.clipboard.readText`, so
//! this file's contexts are granted the clipboard permissions. The harness
//! binds loopback, a secure context, so the modern API is the one under
//! test here; the http-LAN fallback is `copyText`'s unit tier's concern.

import {
  createSession,
  expect,
  openLibraryView,
  openMenu,
  sel,
  test,
  toggleLibraryThroughMenu,
  viewedSessionId,
} from "./fixture.mjs";

// The clipboard permission, scoped to this file's contexts alone.
test.use({ permissions: ["clipboard-read", "clipboard-write"] });

/** What the clipboard holds now. */
async function clipboardText(page) {
  return page.evaluate(() => navigator.clipboard.readText());
}

test("the hamburger's Copy session id puts the active session's id on the clipboard", async ({
  page,
}) => {
  // Given the session the page views.
  const id = await viewedSessionId(page);

  // When copying its id through the hamburger.
  await openMenu(page);
  await page.locator(sel.MENU_ITEM_COPY_ID).click();

  // Then the clipboard holds that id.
  await expect.poll(() => clipboardText(page)).toBe(id);
});

test("a copy through the hamburger shows a confirmation toast", async ({ page }) => {
  // Given the session the page views.

  // When copying its id through the hamburger.
  await openMenu(page);
  await page.locator(sel.MENU_ITEM_COPY_ID).click();

  // Then one info toast confirms the copy.
  const toast = page.locator(sel.TOAST).filter({ hasText: "Copied session id" });
  await expect(toast).toHaveCount(1);
  await expect(toast).toHaveClass(/toast-info/);
});

test("a row's ⋮ copies that row's session id on the Sessions list", async ({ page }) => {
  // Given two sessions, the first listed under Sessions and not the one viewed.
  const firstId = await viewedSessionId(page);
  await createSession(page);
  await expect(page.locator(sel.ROW_WRAP(firstId))).toHaveCount(1, { timeout: 10_000 });

  // When copying the first row's id through its ⋮.
  await page.locator(`${sel.ROW_WRAP(firstId)} ${sel.ROW_MENU}`).click();
  await page.locator(`${sel.ROW_WRAP(firstId)} ${sel.ROW_MENU_COPY_ID}`).click();

  // Then the clipboard holds the first session's id, not the viewed one.
  await expect.poll(() => clipboardText(page)).toBe(firstId);
});

test("a row's ⋮ copies that row's session id on the Library list", async ({ page }) => {
  // Given the first of two sessions, moved to the Library and listed there.
  const firstId = await viewedSessionId(page);
  await createSession(page);
  await expect(page.locator(sel.ROW_WRAP(firstId))).toHaveCount(1, { timeout: 10_000 });
  await toggleLibraryThroughMenu(page, firstId);
  await openLibraryView(page);
  await expect(page.locator(sel.ROW_WRAP(firstId))).toHaveCount(1, { timeout: 10_000 });

  // When copying its id through its ⋮.
  await page.locator(`${sel.ROW_WRAP(firstId)} ${sel.ROW_MENU}`).click();
  await page.locator(`${sel.ROW_WRAP(firstId)} ${sel.ROW_MENU_COPY_ID}`).click();

  // Then the clipboard holds the library member's id.
  await expect.poll(() => clipboardText(page)).toBe(firstId);
});
