//! Full-screen transcript mode: the transcript fills the viewport and every
//! other control is out of the layout, with one floating button to leave.
//!
//! Entered through the `☰` menu's **Full screen transcript** item and left
//! by its exit button or `Esc`, for reading a long reply on a phone turned
//! to landscape — which is why one test runs at a landscape-phone viewport,
//! where the page otherwise lays out like a desktop and shows the rail.
//! Every test boots its own jinn; every assertion reads real geometry from
//! the page, never a fixed sleep.

import {
  archiveThroughMenu,
  awaitConnected,
  entryMenu,
  enterFullscreen,
  expect,
  openMenu,
  sel,
  sendAndWaitForEcho,
  startBusyTurn,
  test,
} from "./fixture.mjs";

const DESKTOP = { width: 1280, height: 800 };

const TRANSCRIPT = '[data-testid="transcript"]';
const EXIT = '[data-testid="fullscreen-exit"]';
const JUMP_START = '[data-testid="jump-start"]';
const JUMP_END = '[data-testid="jump-end"]';
const MENU_ITEM = '[data-testid="menu-item-fullscreen"]';

/** The chrome the mode removes, by the test id each carries. The jump
 *  buttons are asserted separately: they come and go with the scroll. */
const CHROME = [
  sel.RAIL,
  sel.STATUS_BAR,
  sel.TITLE,
  '[data-testid="composer"]',
  '[data-testid="session-status"]',
];

/** The transcript's on-screen box, and the viewport's. */
function geometry(page) {
  return page.locator(TRANSCRIPT).evaluate((node) => {
    const box = node.getBoundingClientRect();
    return {
      top: box.top,
      left: box.left,
      right: box.right,
      bottom: box.bottom,
      width: window.innerWidth,
      height: window.innerHeight,
    };
  });
}

/** Grows the transcript until it overflows its box, and waits until it
 *  has — the geometry, not a timer. */
async function growTranscript(page) {
  for (let at = 0; at < 12; at += 1) {
    await sendAndWaitForEcho(page, `message ${at}`);
  }
  await expect
    .poll(
      () => page.locator(TRANSCRIPT).evaluate((node) => node.scrollHeight - node.clientHeight),
      { timeout: 5_000 },
    )
    .toBeGreaterThan(400);
}

test("the menu lists Full screen transcript while a session is active", async ({ page }) => {
  // Given the boot session in view.
  await expect(page.locator(sel.TITLE)).toBeVisible();

  // When the menu opens.
  await openMenu(page);

  // Then the item is there.
  await expect(page.locator(MENU_ITEM)).toBeVisible();
  await expect(page.locator(MENU_ITEM)).toHaveText("Full screen transcript");
});

test("entering hides every chrome row and the transcript fills the viewport", async ({ page }) => {
  // Given the desktop layout, with every row of chrome in place.
  await page.setViewportSize(DESKTOP);
  for (const row of CHROME) await expect(page.locator(row).first()).toBeVisible();

  // When entering full screen.
  await enterFullscreen(page);

  // Then every chrome row is gone, and the transcript's box is the viewport's.
  for (const row of CHROME) await expect(page.locator(row).first()).toBeHidden();
  const box = await geometry(page);
  expect(box.top).toBe(0);
  expect(box.left).toBe(0);
  expect(box.right).toBe(box.width);
  expect(box.bottom).toBe(box.height);
});

test.onPhone({})("entering on a phone hides the chrome and fills the viewport", async ({ page }) => {
  // Given the phone layout, with the title bar and composer in place.
  await expect(page.locator(sel.TITLE)).toBeVisible();
  await expect(page.locator('[data-testid="composer"]')).toBeVisible();

  // When entering full screen.
  await enterFullscreen(page);

  // Then they are gone, and the transcript's box is the viewport's.
  await expect(page.locator(sel.TITLE)).toBeHidden();
  await expect(page.locator('[data-testid="composer"]')).toBeHidden();
  const box = await geometry(page);
  expect(box.top).toBe(0);
  expect(box.right).toBe(box.width);
  expect(box.bottom).toBe(box.height);
});

test.onLandscapePhone({})("entering on a landscape phone hides the rail and fills the width", async ({
  page,
}) => {
  // Given the landscape-phone layout — wide enough that the rail's column
  // shows, as it would on a desktop.
  await expect(page.locator(sel.RAIL)).toBeVisible();
  await expect(page.locator(sel.RAIL).first()).not.toBeHidden();

  // When entering full screen.
  await enterFullscreen(page);

  // Then the rail is gone and the transcript spans the whole width.
  await expect(page.locator(sel.RAIL)).toBeHidden();
  const box = await geometry(page);
  expect(box.left).toBe(0);
  expect(box.right).toBe(844);
  expect(box.bottom).toBe(390);
});

test("in full screen the exit button is the only control, with no jump buttons", async ({ page }) => {
  // Given a transcript long enough to overflow, scrolled into its middle so
  // both jump buttons would show.
  await page.setViewportSize(DESKTOP);
  await growTranscript(page);
  await page.locator(TRANSCRIPT).evaluate((node) => {
    node.scrollTop = node.scrollHeight / 2;
  });
  await expect(page.locator(JUMP_START)).toBeVisible();
  await expect(page.locator(JUMP_END)).toBeVisible();

  // When entering full screen.
  await enterFullscreen(page);

  // Then only the exit button is drawn; neither jump button is.
  await expect(page.locator(EXIT)).toBeVisible();
  await expect(page.locator(JUMP_START)).toHaveCount(0);
  await expect(page.locator(JUMP_END)).toHaveCount(0);
});

test("tapping the exit button restores the page", async ({ page }) => {
  // Given full screen.
  await page.setViewportSize(DESKTOP);
  await enterFullscreen(page);

  // When tapping the exit button.
  await page.locator(EXIT).click();

  // Then the chrome is back and the exit button is gone.
  for (const row of CHROME) await expect(page.locator(row).first()).toBeVisible();
  await expect(page.locator(EXIT)).toHaveCount(0);
});

test("Escape leaves full screen", async ({ page }) => {
  // Given full screen.
  await enterFullscreen(page);

  // When pressing Escape.
  await page.keyboard.press("Escape");

  // Then the mode is off.
  await expect(page.locator(EXIT)).toHaveCount(0);
  await expect(page.locator(sel.TITLE)).toBeVisible();
});

test("Escape closes an open entry menu first and leaves full screen on the second press", async ({
  page,
}) => {
  // Given full screen, with an entry's menu open.
  await sendAndWaitForEcho(page, "a message to open the menu of");
  await enterFullscreen(page);
  await entryMenu(page, "user").click();
  await expect(page.locator(sel.ENTRY_MENU_POPUP)).toBeVisible();

  // When pressing Escape once.
  await page.keyboard.press("Escape");

  // Then the entry menu closed and the mode is still on.
  await expect(page.locator(sel.ENTRY_MENU_POPUP)).toHaveCount(0);
  await expect(page.locator(EXIT)).toBeVisible();

  // When pressing Escape again.
  await page.keyboard.press("Escape");

  // Then the mode is off.
  await expect(page.locator(EXIT)).toHaveCount(0);
});

test("a reload starts out of full screen", async ({ page }) => {
  // Given full screen.
  await enterFullscreen(page);

  // When the page reloads.
  await page.reload();
  await awaitConnected(page);

  // Then the page starts with its chrome in place.
  await expect(page.locator(EXIT)).toHaveCount(0);
  await expect(page.locator(sel.TITLE)).toBeVisible();
});

test("no frame is sent to the server on entering or leaving full screen", async ({ page }) => {
  // Given a listener on every frame the page sends once connected.
  await awaitConnected(page);
  const sent = [];
  page.on("websocket", (ws) => ws.on("framesent", (f) => sent.push(String(f.payload))));

  // When entering full screen and leaving it again.
  await enterFullscreen(page);
  await page.locator(EXIT).click();
  await expect(page.locator(EXIT)).toHaveCount(0);

  // Then nothing left the page for either edge.
  expect(sent).toEqual([]);
});

test("a toast raised before entering stays over the transcript in full screen", async ({ page }) => {
  // Given a session running a turn, and a refusal's toast on screen —
  // archiving a busy session is refused. The toast is raised while the
  // chrome is up, since the gesture that raises one lives in the chrome.
  await startBusyTurn(page);
  await archiveThroughMenu(page);
  const toast = page.locator(sel.TOAST).filter({ hasText: "session is busy" });
  await expect(toast).toHaveCount(1);

  // When entering full screen while the toast is still up.
  await enterFullscreen(page);

  // Then the toast is still on screen, over the transcript.
  await expect(toast).toHaveCount(1);
  await expect(toast).toBeVisible();
});
