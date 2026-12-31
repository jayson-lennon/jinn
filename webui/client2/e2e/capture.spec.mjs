//! Capture: the 📷 button's overlay, the three tabs, and a captured clip
//! landing as a chip and on the sent entry as a player.
//!
//! Chromium runs with a fake camera and microphone (the config's launch
//! flags), so `getUserMedia` answers at once and `MediaRecorder` records
//! from the fake device's rolling pattern — the same path a phone takes,
//! minus the hardware.

import { expect, sel, sendAndWaitForEcho, test } from "./fixture.mjs";

test("the 📷 button opens the capture overlay on the Photo tab", async ({ page }) => {
  // Given an idle composer.

  // When pressing 📷.
  await page.locator(sel.CAPTURE).click();

  // Then the overlay is up, the Photo tab is selected, and a camera preview is showing.
  await expect(page.locator(sel.CAPTURE_OVERLAY)).toBeVisible();
  await expect(page.locator(sel.CAPTURE_TAB("photo"))).toHaveAttribute("aria-selected", "true");
  await expect(page.locator(sel.CAPTURE_PREVIEW)).toBeVisible();
});

test("Escape closes the capture overlay without attaching anything", async ({ page }) => {
  // Given the capture overlay open.
  await page.locator(sel.CAPTURE).click();
  await expect(page.locator(sel.CAPTURE_OVERLAY)).toBeVisible();

  // When pressing Escape.
  await page.keyboard.press("Escape");

  // Then the overlay is gone and the composer holds no chip.
  await expect(page.locator(sel.CAPTURE_OVERLAY)).toHaveCount(0);
  await expect(page.locator(sel.CHIP)).toHaveCount(0);
  await expect(page.locator(sel.CLIP_CHIP)).toHaveCount(0);
});

test("the Audio tab shows the recording indicator and no camera preview", async ({ page }) => {
  // Given the capture overlay open.
  await page.locator(sel.CAPTURE).click();
  await expect(page.locator(sel.CAPTURE_OVERLAY)).toBeVisible();

  // When switching to the Audio tab.
  await page.locator(sel.CAPTURE_TAB("audio")).click();

  // Then there is no video preview, and the record control is offered.
  await expect(page.locator(sel.CAPTURE_PREVIEW)).toHaveCount(0);
  await expect(page.locator(sel.CAPTURE_AUDIO)).toBeVisible();
  await expect(page.locator(sel.CAPTURE_RECORD)).toBeVisible();
  // And nothing is recording yet.
  await expect(page.locator(sel.CAPTURE_ELAPSED)).toHaveText("0:00");
});

test("recording a video on the Video tab lands a clip chip with a duration", async ({ page }) => {
  // Given the capture overlay open on the Video tab.
  await page.locator(sel.CAPTURE).click();
  await page.locator(sel.CAPTURE_TAB("video")).click();
  await expect(page.locator(sel.CAPTURE_RECORD)).toBeVisible();

  // When recording for a moment and stopping.
  await page.locator(sel.CAPTURE_RECORD).click();
  await expect(page.locator(sel.CAPTURE_STOP)).toBeVisible();
  await page.waitForTimeout(1200);
  await page.locator(sel.CAPTURE_STOP).click();

  // Then the overlay closes and a clip chip waits, named as a video with its duration.
  await expect(page.locator(sel.CAPTURE_OVERLAY)).toHaveCount(0, { timeout: 10_000 });
  const chip = page.locator(sel.CLIP_CHIP);
  await expect(chip).toHaveCount(1);
  await expect(chip).toHaveAttribute("data-clip-kind", "video");
  await expect(page.locator(sel.CLIP_DURATION)).not.toHaveText("0:00");
});

test("a sent video clip renders a player on the user entry", async ({ page }) => {
  // Given a video clip captured and waiting in the composer.
  await page.locator(sel.CAPTURE).click();
  await page.locator(sel.CAPTURE_TAB("video")).click();
  await page.locator(sel.CAPTURE_RECORD).click();
  await expect(page.locator(sel.CAPTURE_STOP)).toBeVisible();
  await page.waitForTimeout(1200);
  await page.locator(sel.CAPTURE_STOP).click();
  await expect(page.locator(sel.CLIP_CHIP)).toHaveCount(1, { timeout: 10_000 });

  // When sending it with a line of text.
  await sendAndWaitForEcho(page, "watch this");

  // Then the user entry shows a video player, and no image.
  const entry = page.locator(`${sel.ENTRY("user")}`).last();
  await expect(entry.locator(sel.ATTACHMENT_VIDEO)).toHaveCount(1);
  await expect(entry.locator(sel.ATTACHMENT)).toHaveCount(0);
  // And the composer is clear.
  await expect(page.locator(sel.CLIP_CHIP)).toHaveCount(0);
});

test("a clip chip can be removed with its ✕", async ({ page }) => {
  // Given a video clip waiting in the composer.
  await page.locator(sel.CAPTURE).click();
  await page.locator(sel.CAPTURE_TAB("video")).click();
  await page.locator(sel.CAPTURE_RECORD).click();
  await expect(page.locator(sel.CAPTURE_STOP)).toBeVisible();
  await page.waitForTimeout(1200);
  await page.locator(sel.CAPTURE_STOP).click();
  await expect(page.locator(sel.CLIP_CHIP)).toHaveCount(1, { timeout: 10_000 });

  // When pressing the chip's ✕.
  await page.locator(sel.CLIP_REMOVE).click();

  // Then the chip is gone and Send is disabled with nothing else to send.
  await expect(page.locator(sel.CLIP_CHIP)).toHaveCount(0);
  await expect(page.locator(sel.SEND)).toBeDisabled();
});

test("Cancel on the overlay closes it without attaching", async ({ page }) => {
  // Given the capture overlay open.
  await page.locator(sel.CAPTURE).click();
  await expect(page.locator(sel.CAPTURE_OVERLAY)).toBeVisible();

  // When pressing Cancel.
  await page.locator(sel.CAPTURE_CLOSE).click();

  // Then the overlay is gone and nothing was attached.
  await expect(page.locator(sel.CAPTURE_OVERLAY)).toHaveCount(0);
  await expect(page.locator(sel.CLIP_CHIP)).toHaveCount(0);
});
