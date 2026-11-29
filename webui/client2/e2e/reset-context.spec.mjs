//! Reset context on the web: the `☰` menu's session-band item and the row
//! `⋮` item, both publishing the terminal's own `ResetSessionContext` and
//! neither adding a frame of its own — the page learns the reset the way
//! it learns a context toggle, through the outbound actor's reconcile, so
//! each test waits on the entry's dimmed class rather than on a reply.
//!
//! Reset applies to any session, not only a bot, so every test here runs on
//! a plain session.

import {
  entryMenu,
  expect,
  openMenu,
  resetContextThroughRowMenu,
  sel,
  sendAndWaitForEcho,
  startBusyTurn,
  test,
  viewedSessionId,
} from "./fixture.mjs";

/** Waits for the last entry of `kind` to carry the `excluded` class. */
async function expectExcluded(page, kind) {
  await expect(page.locator(`${sel.TRANSCRIPT} ${sel.ENTRY(kind)}`).last()).toHaveClass(
    /excluded/,
    { timeout: 5_000 },
  );
}

/** Waits for the last entry of `kind` to carry no `excluded` class. */
async function expectIncluded(page, kind) {
  await expect(page.locator(`${sel.TRANSCRIPT} ${sel.ENTRY(kind)}`).last()).not.toHaveClass(
    /excluded/,
    { timeout: 5_000 },
  );
}

test("the menu's Reset context dims every entry of the session in view", async ({
  page,
}) => {
  // Given a transcript with a user entry and an assistant reply.
  await sendAndWaitForEcho(page, "hello");
  await expectIncluded(page, "user");

  // When the menu's Reset context is picked.
  await openMenu(page);
  await page.locator(sel.MENU_ITEM_RESET_CONTEXT).click();

  // Then both entries dim, and the menu closes.
  await expectExcluded(page, "user");
  await expectExcluded(page, "assistant");
  await expect(page.locator(sel.MENU_PANEL)).toBeHidden();
});

test("a row's ⋮ carries Reset context on a plain session", async ({ page }) => {
  // Given a plain session with a transcript.
  await sendAndWaitForEcho(page, "hello");
  const id = await viewedSessionId(page);

  // When its row's ⋮ opens.
  await page
    .locator(`${sel.ROW_WRAP(id)} ${sel.ROW_MENU}`)
    .click();

  // Then the item is there, after the disposal items and before the copy.
  // (The whole list's order is `teardown.spec.mjs`'s to pin.)
  const items = page.locator('[data-testid="row-menu-popup"] .row-menu-item');
  await expect(items.filter({ hasText: "Reset context" })).toHaveCount(1);
  await expect(items.last()).not.toHaveText("Reset context");
});

test("a pinned entry stays in context through a row's Reset context", async ({
  page,
}) => {
  // Given a transcript whose assistant reply is pinned.
  await sendAndWaitForEcho(page, "hello");
  await entryMenu(page, "assistant").click();
  await page.locator(sel.ENTRY_MENU_PIN).click();
  await expect(page.locator(`${sel.TRANSCRIPT} ${sel.ENTRY("assistant")}`).last()).toHaveClass(
    /pinned/,
    { timeout: 5_000 },
  );
  const id = await viewedSessionId(page);

  // When the row's Reset context is picked.
  await resetContextThroughRowMenu(page, id);

  // Then the user entry dims and the pinned reply does not.
  await expectExcluded(page, "user");
  await expectIncluded(page, "assistant");
});

test("Reset context on a busy session raises the busy toast and dims nothing", async ({
  page,
}) => {
  // Given a transcript whose turn is still running.
  await sendAndWaitForEcho(page, "hello");
  const id = await viewedSessionId(page);
  await startBusyTurn(page);

  // When the row's Reset context is picked.
  await resetContextThroughRowMenu(page, id);

  // Then the page is told the session is busy, and nothing dims.
  await expect(
    page.locator(sel.TOAST).filter({ hasText: "session is busy — cancel the turn first" }),
  ).toHaveCount(1);
  await expectIncluded(page, "user");
});
