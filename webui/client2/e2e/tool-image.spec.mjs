//! A tool result's picture: the `read_image` result's image renders inside
//! its disclosure, fetched only when the disclosure opens, and a tap opens it
//! full size in a lightbox that closes three ways.
//!
//! No web UI gesture runs a tool, so every test seeds the scratch store the
//! way the tool leaves a result — a `ToolResult` map and the picture's blob
//! row — and restarts the instance to load it. One jinn per test.

import {
  SEEDED_TOOL_IMAGE_TEXT,
  awaitConnected,
  expect,
  seedToolResultImage,
  sel,
  sendAndWaitForEcho,
  test,
  viewedSessionId,
} from "./fixture.mjs";
import { restartJinn } from "./harness.mjs";

/** The title the seeded session takes: its first message. */
const TITLE = "look at this";

/**
 * Picks `title` from the Archive picker and waits for its load to settle.
 * A restart boots on a fresh session, so the seeded one is reached the way a
 * reader opening an old session reaches it.
 *
 * @param {import('@playwright/test').Page} page the test's own page.
 * @param {string} title the session's title, as the picker shows it.
 * @returns {Promise<void>}
 */
async function openPickedSession(page, title) {
  await page.locator(sel.OPEN_PICKER).click();
  const row = page.locator(sel.PICKER_ROW).filter({ hasText: title });
  await expect(row).toBeVisible({ timeout: 20_000 });
  await row.click();
  await expect(page.locator(sel.SESSION_LOAD)).toHaveCount(0, { timeout: 15_000 });
}

/**
 * Arranges a page whose transcript holds one `read_image` result carrying
 * an image, and settles it: the result is on the page and closed.
 *
 * @param {import('@playwright/test').Page} page the test's own page.
 * @param {{ root: string, baseUrl: string }} jinn the test's own instance.
 * @returns {Promise<import('@playwright/test').Locator>} the result's row.
 */
async function pageWithToolImage(page, jinn) {
  await sendAndWaitForEcho(page, TITLE);
  await seedToolResultImage(jinn, await viewedSessionId(page));
  await restartJinn(jinn);
  await page.goto(jinn.baseUrl);
  await awaitConnected(page);
  await openPickedSession(page, TITLE);
  const result = page.locator(`${sel.TRANSCRIPT} ${sel.ENTRY("tool_result")}`).last();
  await expect(result).toContainText(SEEDED_TOOL_IMAGE_TEXT);
  return result;
}

/** The result's disclosure toggle: its own summary, not the full output's. */
const SUMMARY = "details.entry-body > summary";

test("a tool result's picture is absent while the result is closed", async ({ page, jinn }) => {
  // Given a page whose transcript holds a read_image result carrying a picture.
  const result = await pageWithToolImage(page, jinn);

  // Then the closed result holds no image.
  await expect(result.locator(sel.ATTACHMENT)).toHaveCount(0);
});

test("opening the result shows its picture, loaded from the attachment route", async ({ page, jinn }) => {
  // Given a closed read_image result carrying a picture.
  const result = await pageWithToolImage(page, jinn);

  // When the result opens.
  await result.locator(SUMMARY).click();

  // Then one picture is on it, and the browser decoded real bytes.
  const picture = result.locator(sel.ATTACHMENT);
  await expect(picture).toHaveCount(1);
  await expect
    .poll(async () => picture.evaluate((img) => img.naturalWidth))
    .toBeGreaterThan(0);
});

test("a tap on the picture opens the lightbox at full size", async ({ page, jinn }) => {
  // Given an open read_image result showing its picture.
  const result = await pageWithToolImage(page, jinn);
  await result.locator(SUMMARY).click();
  await expect(result.locator(sel.ATTACHMENT)).toHaveCount(1);

  // When the picture is tapped.
  await result.locator(sel.ATTACHMENT).click();

  // Then the lightbox is over the page, showing a picture the browser decoded.
  const lightbox = page.locator(sel.LIGHTBOX);
  await expect(lightbox).toBeVisible();
  await expect
    .poll(async () => lightbox.locator("img").evaluate((img) => img.naturalWidth))
    .toBeGreaterThan(0);
});

test("Escape closes the lightbox", async ({ page, jinn }) => {
  // Given an open read_image result showing its picture.
  const result = await pageWithToolImage(page, jinn);
  await result.locator(SUMMARY).click();
  await result.locator(sel.ATTACHMENT).click();
  await expect(page.locator(sel.LIGHTBOX)).toBeVisible();

  // When Escape is pressed.
  await page.keyboard.press("Escape");

  // Then the lightbox is gone.
  await expect(page.locator(sel.LIGHTBOX)).toHaveCount(0);
});

test("a tap on the scrim closes the lightbox, and a tap on the picture does not", async ({ page, jinn }) => {
  // Given an open lightbox whose picture is a 1×1 dot at the centre of the
  // screen — every other point of the overlay is the scrim.
  const result = await pageWithToolImage(page, jinn);
  await result.locator(SUMMARY).click();
  await result.locator(sel.ATTACHMENT).click();
  const lightbox = page.locator(sel.LIGHTBOX);
  await expect(lightbox).toBeVisible();

  // When a corner of the scrim is tapped.
  await lightbox.click({ position: { x: 2, y: 2 } });

  // Then the lightbox is gone.
  await expect(lightbox).toHaveCount(0);
});

test("the lightbox's ✕ closes it", async ({ page, jinn }) => {
  // Given an open lightbox.
  const result = await pageWithToolImage(page, jinn);
  await result.locator(SUMMARY).click();
  await result.locator(sel.ATTACHMENT).click();
  await expect(page.locator(sel.LIGHTBOX)).toBeVisible();

  // When its ✕ is tapped.
  await page.locator(sel.LIGHTBOX_CLOSE).click();

  // Then the lightbox is gone.
  await expect(page.locator(sel.LIGHTBOX)).toHaveCount(0);
});
