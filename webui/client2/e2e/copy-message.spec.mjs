//! Copy message — the entry menu's first item, the terminal's `y` — puts an
//! entry's own text on the clipboard and confirms it with a toast.
//!
//! The clipboard is read back through `navigator.clipboard.readText`, so
//! this file's contexts are granted the clipboard permissions. The harness
//! binds loopback, a secure context, so the modern API is the one under
//! test here; the http-LAN fallback is `copyText`'s unit tier's concern.
//! What each kind copies is `copy_text`'s unit tier's concern; what this
//! file proves is the page's part — the item, the click, the clipboard, the
//! toast, and the one case that needs the real server.

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

import {
  entryMenu,
  expect,
  openSession,
  SEEDED_FULL_OUTPUT,
  seedEntry,
  seedTruncatedToolResult,
  sel,
  sendAndWaitForEcho,
  test,
  viewedSessionId,
  viewedSessionTitle,
} from "./fixture.mjs";
import { restartJinn } from "./harness.mjs";

/** The sample model's canned markdown document, as the bytes it streams —
 *  the source the page renders and the source a copy must hold. Read from
 *  the provider crate's own resource, so a change to the document cannot
 *  leave this assertion behind. */
const SHOWCASE_SOURCE = fs.readFileSync(
  path.join(path.dirname(fileURLToPath(import.meta.url)), "..", "..", "..", "crates", "jinn-provider", "src", "resources", "markdown_showcase.md"),
  "utf8",
);

// The clipboard permission, scoped to this file's contexts alone.
test.use({ permissions: ["clipboard-read", "clipboard-write"] });

/** What the clipboard holds now. */
async function clipboardText(page) {
  return page.evaluate(() => navigator.clipboard.readText());
}

/** Loads the session again after a restart seeded its store: a restart
 *  lands the page on a fresh, empty session, so the one under test is
 *  opened from the rail so its entries load from disk. */
async function reopenAfterRestart(page, jinn, sessionId, title) {
  await restartJinn(jinn);
  await page.goto(jinn.baseUrl);
  await expect(page.locator(sel.OVERLAY)).toHaveCount(0, { timeout: 20_000 });
  await openSession(page, sessionId, title);
}

test("the entry menu lists Copy message first, above Pin", async ({ page }) => {
  // Given an assistant reply.
  await sendAndWaitForEcho(page, "hello");

  // When its ⋮ opens its menu.
  await entryMenu(page, "assistant").click();

  // Then Copy message is the popup's first item, and Pin follows it.
  const items = page.locator(`${sel.ENTRY_MENU_POPUP} [role="menuitem"]`);
  await expect(items.first()).toHaveText("Copy message");
  await expect(items.nth(1)).toHaveText("Pin");
});

test("picking Copy message closes the popup", async ({ page }) => {
  // Given an assistant reply with its menu open.
  await sendAndWaitForEcho(page, "hello");
  await entryMenu(page, "assistant").click();
  await expect(page.locator(sel.ENTRY_MENU_POPUP)).toBeVisible();

  // When picking Copy message.
  await page.locator(sel.ENTRY_MENU_COPY).click();

  // Then the popup is gone.
  await expect(page.locator(sel.ENTRY_MENU_POPUP)).toHaveCount(0);
});

test("Copy message puts the reply's markdown on the clipboard as stored, marks included", async ({
  page,
}) => {
  // Given the sample model's canned markdown document, with its heading,
  // table, task list and fenced block.
  await sendAndWaitForEcho(page, "!markdown");

  // When copying the reply through its ⋮.
  await entryMenu(page, "assistant").click();
  await page.locator(sel.ENTRY_MENU_COPY).click();

  // Then the clipboard holds the document's source, not its rendered text.
  await expect.poll(() => clipboardText(page)).toBe(SHOWCASE_SOURCE);
});

test("Copy message shows one info toast confirming the copy", async ({ page }) => {
  // Given a reply.
  await sendAndWaitForEcho(page, "hello");

  // When copying it through its ⋮.
  await entryMenu(page, "assistant").click();
  await page.locator(sel.ENTRY_MENU_COPY).click();

  // Then one info toast confirms the copy.
  const toast = page.locator(sel.TOAST).filter({ hasText: "Copied message" });
  await expect(toast).toHaveCount(1);
  await expect(toast).toHaveClass(/toast-info/);
});

test("Copy message on a user entry copies the message as it was typed", async ({ page }) => {
  // Given a user message with a written list number in it.
  const text = "1. first\n2. second";
  await sendAndWaitForEcho(page, text);

  // When copying the user entry through its ⋮.
  await entryMenu(page, "user").click();
  await page.locator(sel.ENTRY_MENU_COPY).click();

  // Then the clipboard holds the typed text, with its written numbers.
  await expect.poll(() => clipboardText(page)).toBe(text);
});

test("a truncated tool result's Copy message copies its full output from the server", async ({
  page,
  jinn,
}) => {
  // Given a session whose last entry is a truncated tool result.
  await sendAndWaitForEcho(page, "run the tool");
  const id = await viewedSessionId(page);
  const title = await viewedSessionTitle(page);
  seedTruncatedToolResult(jinn, id);
  await reopenAfterRestart(page, jinn, id, title);

  // When copying the result through its ⋮, with its disclosure never opened.
  const result = page.locator(`${sel.TRANSCRIPT} ${sel.ENTRY("tool_result")}`).last();
  await expect(result).toBeVisible();
  await result.locator(sel.ENTRY_MENU).click();
  await page.locator(sel.ENTRY_MENU_COPY).click();

  // Then the clipboard holds the full output, which never reached the page
  // over the socket.
  await expect.poll(() => clipboardText(page)).toBe(SEEDED_FULL_OUTPUT);
});

test("a sources entry's Copy message copies its titles, joined by commas", async ({
  page,
  jinn,
}) => {
  // Given an annotation entry with two citations seeded in its store.
  await sendAndWaitForEcho(page, "a session with sources");
  const id = await viewedSessionId(page);
  const title = await viewedSessionTitle(page);
  seedEntry(
    jinn,
    id,
    JSON.stringify({
      Annotation: [
        { url: "https://example.com/source-a", title: "Source A" },
        { url: "https://example.com/source-b", title: "Source B" },
      ],
    }),
  );
  await reopenAfterRestart(page, jinn, id, title);

  // When copying the sources entry through its ⋮.
  await entryMenu(page, "annotation").click();
  await page.locator(sel.ENTRY_MENU_COPY).click();

  // Then the clipboard holds the joined titles.
  await expect.poll(() => clipboardText(page)).toBe("Source A, Source B");
});
