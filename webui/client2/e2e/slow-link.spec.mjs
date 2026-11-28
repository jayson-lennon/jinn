//! A slow link: the page fills in around a transcript that is still in
//! flight, says it is waiting, and never shows one session's words under
//! another's name.
//!
//! On a slow link the first reply's three frames land at different times:
//! the session lists and the header are a few kilobytes, the transcript
//! tail can be a megabyte. These tests route the page's WebSocket with
//! `page.routeWebSocket` and hold exactly that tail while forwarding
//! everything else, so the small frames land and the large one is still on
//! the wire — the state a phone on a poor link is actually in. The route
//! applies to sockets opened after it is installed, so each test reloads
//! once it is in place, and a route cannot be removed, so releasing the
//! hold flips a latch the route reads.

import { expect, sel, test, awaitConnected, createSession, openMenu, sendAndWaitForEcho, MODEL_LABEL } from "./fixture.mjs";

/** The wire tag of the frame each hold keeps back. */
const TAIL_TAG = '"type":"transcript_tail"';
const SESSION_META_TAG = '"type":"session_meta"';
const APPLET_ROWS_TAG = '"type":"applet_rows"';
const OPTIONS_TAG = '"type":"new_session_options"';

/**
 * Routes the page's WebSocket so every server frame reaches the page except
 * those carrying one of `tags`, which are held until released. The page's own frames
 * all pass, so the server answers normally. Reloads the page so its socket
 * goes through the route, and waits for the connection.
 *
 * @param {import('@playwright/test').Page} page the test's own page.
 * @param {string[]} tags the wire tags to hold.
 * @param {{ skipFirst?: boolean }} [options] `skipFirst` lets the first
 *  matching frame through, so a page can land its first session before the
 *  hold bites the next one — a switch, say.
 * @returns {Promise<{ release: () => void }>} the hold's latch.
 */
async function holdFrames(page, tags, { skipFirst = false } = {}) {
  let held = true;
  let skipped = !skipFirst;
  await page.routeWebSocket(/\/ws$/, (ws) => {
    const server = ws.connectToServer();
    ws.onMessage((message) => server.send(message));
    server.onMessage((message) => {
      const matches = typeof message === "string" && tags.some((tag) => message.includes(tag));
      if (matches && !skipped) {
        skipped = true;
        ws.send(message);
        return;
      }
      if (held && matches) {
        return;
      }
      ws.send(message);
    });
  });
  await page.reload();
  await awaitConnected(page);
  return { release: () => { held = false; } };
}

/** The transcript's own loading state. */
const TRANSCRIPT_LOADING = '[data-testid="transcript-loading"]';
/** The slow-link banner. */
const BANNER = '[data-testid="slow-link-banner"]';
/** A modal's loading state. */
const MODAL_LOADING = '[data-testid="modal-loading"]';

test("the sidebar and model fill in while the transcript is still in flight", async ({
  page,
}) => {
  // Given a fresh page whose transcript tail is still on the wire.
  await holdFrames(page, [TAIL_TAG]);

  // Then the session list has landed — the loading row is gone and real
  // rows are in its place.
  await expect(page.locator(sel.RAIL_LOADING)).toHaveCount(0);
  await expect(page.locator(sel.SESSION_ROW)).not.toHaveCount(0);

  // And the model label has landed in the title bar.
  await expect(page.locator(sel.MODEL_CHIP)).toHaveText(MODEL_LABEL, { timeout: 5_000 });

  // And the transcript says it is loading, rather than showing nothing.
  await expect(page.locator(TRANSCRIPT_LOADING)).toBeVisible();
  await expect(page.locator(TRANSCRIPT_LOADING)).toContainText("Loading transcript");
});

test("a session switch while the tail is held shows loading, never the previous transcript", async ({
  page,
}) => {
  // Given a page that has sent a message, so its transcript has words in it.
  await sendAndWaitForEcho(page, "first session words");
  // And a second session to switch to, made through the modal as a user would.
  const second = await createSession(page);
  // And the tail now held, so the switch's transcript cannot land.
  await holdFrames(page, [TAIL_TAG]);

  // When the page switches to the second session.
  await page.locator(`${sel.SESSION_ROW}[data-session-id="${second}"]`).click();

  // Then the transcript shows its loading state, and the first session's
  // words are nowhere on the page.
  await expect(page.locator(TRANSCRIPT_LOADING)).toBeVisible();
  await expect(page.locator(sel.TRANSCRIPT)).not.toContainText("first session words");
});

test("the slow-link banner sits under the status bar and clears when the answer lands", async ({
  page,
}) => {
  // Given a page with a loaded session — so its status bar is on screen —
  // and a second session to switch to.
  const second = await createSession(page);
  // And a hold on the session header that lets the reload land its first
  // session, then holds the next header: the switch below cannot be answered.
  const hold = await holdFrames(page, [SESSION_META_TAG], { skipFirst: true });

  // When the page asks to switch to the second session.
  await page.locator(`${sel.SESSION_ROW}[data-session-id="${second}"]`).click();

  // Then the banner comes up, and says the link is slow.
  await expect(page.locator(BANNER)).toBeVisible({ timeout: 6_000 });
  await expect(page.locator(BANNER)).toContainText("Loading. Slow link");

  // And it sits directly below the status bar, never over the transcript.
  const statusBar = await page.locator(sel.STATUS_BAR).boundingBox();
  const bannerBox = await page.locator(BANNER).boundingBox();
  expect(bannerBox.y).toBeGreaterThanOrEqual(statusBar.y + statusBar.height - 1);

  // When the answer lands — the hold is released and the page reloads, so
  // its hello goes through and is answered whole.
  hold.release();
  await page.reload();
  await awaitConnected(page);

  // Then the banner is gone.
  await expect(page.locator(BANNER)).toHaveCount(0);
});

test("a new-session modal opened mid-load says it is loading, not that no projects exist", async ({
  page,
}) => {
  // Given a fresh page whose new-session options are held on the wire.
  await holdFrames(page, [OPTIONS_TAG]);

  // When the New Session modal is opened — through the menu directly, since
  // the fixture's helper waits for the Create button, which is hidden while
  // the options are on their way.
  await openMenu(page);
  await page.locator(sel.MENU_ITEM_NEW_SESSION).click();

  // Then it says it is loading — not that no projects are configured, which
  // is only a fact once the options have arrived.
  const modal = page.locator('[data-testid="new-session-modal"]');
  await expect(modal).toBeVisible();
  await expect(modal.locator(MODAL_LOADING)).toBeVisible();
  await expect(modal.locator('[data-testid="new-session-empty"]')).toHaveCount(0);
});

test("an applets modal whose rows are held says it is loading, not that none are saved", async ({
  page,
}) => {
  // Given a fresh page whose applet rows are held — the interactive rows
  // jump ahead of a transcript in flight, so the hold is on them directly.
  await holdFrames(page, [APPLET_ROWS_TAG]);

  // When the Applets modal is opened.
  await openMenu(page);
  await page.locator(sel.MENU_ITEM_APPLETS).click();

  // Then it says it is loading — not that no applets are saved yet.
  const modal = page.locator(sel.APPLETS_MODAL);
  await expect(modal).toBeVisible();
  await expect(modal.locator(MODAL_LOADING)).toBeVisible();
  await expect(modal.locator('[data-testid="applet-empty"]')).toHaveCount(0);
});

