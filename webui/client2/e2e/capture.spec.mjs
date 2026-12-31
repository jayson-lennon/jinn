//! Capture: the 📷 button's overlay, the three tabs, and a captured clip
//! landing as a chip and on the sent entry as a player.
//!
//! Chromium runs with a fake camera and microphone (the config's launch
//! flags), so `getUserMedia` answers at once and `MediaRecorder` records
//! from the fake device's rolling pattern — the same path a phone takes,
//! minus the hardware.

import { expect, openCapture, sel, sendAndWaitForEcho, test } from "./fixture.mjs";

/**
 * The attach menu's box beside the `+`'s and the viewport's: whether the
 * menu opens upward from the button, how far its left edge is from the
 * button's, and how much of it is inside the viewport horizontally.
 */
async function menuGeometry(page) {
  return page.evaluate(() => {
    const button = document.querySelector('[data-testid="attach"]').getBoundingClientRect();
    const menu = document.querySelector('[data-testid="attach-menu"]').getBoundingClientRect();
    const margin = 12;
    return {
      leftGap: Math.round(menu.left - button.left),
      above: menu.bottom <= button.top + 1,
      overlapsButton: menu.right > button.left && menu.left < button.right,
      insideViewport: menu.left >= 0 && menu.right <= window.innerWidth - margin + 1,
      fitsBesideButton: button.left + menu.width <= window.innerWidth - margin,
    };
  });
}

/**
 * The assertion every width shares: the menu opens above the `+`, stays
 * wholly inside the viewport, and still covers the button — aligned to
 * its left edge when there is room, shifted left only as far as the
 * viewport forces.
 */
async function expectMenuAboveThePlus(page) {
  const geometry = await menuGeometry(page);
  expect(geometry.above).toBe(true);
  expect(geometry.insideViewport).toBe(true);
  expect(geometry.overlapsButton).toBe(true);
  // Where the viewport leaves room, it is aligned to the button; where it
  // does not, it is shifted just enough to fit.
  if (geometry.fitsBesideButton) expect(Math.abs(geometry.leftGap)).toBeLessThanOrEqual(1);
  else expect(geometry.leftGap).toBeLessThan(0);
}

/** The KiB figure out of a byte-count label like `(1,234 KiB)`. */
function parseKib(text) {
  const match = /\(([\d,]+) KiB\)/.exec(text);
  expect(match, `a KiB count in "${text}"`).not.toBeNull();
  return Number(match[1].replace(/,/g, ""));
}

test("the menu opens above the + and inside the viewport, on a desktop width", async ({ page }) => {
  // Given a desktop-width page, where the + sits near the right edge.
  // When opening the menu.
  await page.locator(sel.ATTACH).click();
  await expect(page.locator(sel.ATTACH_MENU)).toBeVisible();

  // Then it is above the button and wholly on screen.
  await expectMenuAboveThePlus(page);
});

test.onPhone({})("the menu opens above the + and inside the viewport, on a phone", async ({ page }) => {
  // Given a phone-width page, where the composer's margins differ.
  // When opening the menu.
  await page.locator(sel.ATTACH).tap();
  await expect(page.locator(sel.ATTACH_MENU)).toBeVisible();

  // Then it is above the button and wholly on screen.
  await expectMenuAboveThePlus(page);
});

test.onPhone({})("a menu wider than the space beside the + is shifted inside the viewport", async ({ page }) => {
  // Given a phone where the menu is far wider than the screen — the
  // worst case for running off the right edge.
  await page.addStyleTag({ content: '.attach-menu { min-width: 360px !important; }' });

  // When opening the menu.
  await page.locator(sel.ATTACH).tap();
  await expect(page.locator(sel.ATTACH_MENU)).toBeVisible();

  // Then it is wholly on screen, shifted left of the button to be so.
  await expectMenuAboveThePlus(page);
});

/** The 1×1 PNG the attachment specs use. */
const TINY_PNG_BYTES = Buffer.from(
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC",
  "base64",
);

test("Escape closes the capture overlay without attaching anything", async ({ page }) => {
  // Given the capture overlay open.
  await openCapture(page, "photo");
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
  await openCapture(page, "photo");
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
  await openCapture(page, "video");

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
  await openCapture(page, "video");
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
  await openCapture(page, "video");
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
  await openCapture(page, "photo");
  await expect(page.locator(sel.CAPTURE_OVERLAY)).toBeVisible();

  // When pressing Cancel.
  await page.locator(sel.CAPTURE_CLOSE).click();

  // Then the overlay is gone and nothing was attached.
  await expect(page.locator(sel.CAPTURE_OVERLAY)).toHaveCount(0);
  await expect(page.locator(sel.CLIP_CHIP)).toHaveCount(0);
});

/**
 * Reads the chip's image into a canvas and counts its distinct colours —
 * the one fact that tells a photo from a transparent-black grab. A canvas
 * grab of a `<video>` with no frame yet is one colour; a photo of the
 * fake device's rolling pattern is many.
 */
async function distinctColoursInChip(page) {
  return page.evaluate(() => {
    const img = document.querySelector('[data-testid="chip"] img');
    const canvas = document.createElement("canvas");
    canvas.width = img.naturalWidth;
    canvas.height = img.naturalHeight;
    const ctx = canvas.getContext("2d");
    ctx.drawImage(img, 0, 0);
    const { data } = ctx.getImageData(0, 0, canvas.width, canvas.height);
    const colours = new Set();
    for (let at = 0; at < data.length; at += 4 * 97) {
      colours.add(`${data[at]},${data[at + 1]},${data[at + 2]},${data[at + 3]}`);
    }
    return { width: canvas.width, height: canvas.height, colours: colours.size };
  });
}

test("a photo taken on the Photo tab is a real picture, not a black frame", async ({ page }) => {
  // Given the capture overlay open with the camera showing.
  await openCapture(page, "photo");
  await expect(page.locator(sel.CAPTURE_TAKE)).toBeEnabled();

  // When taking a photo.
  await page.locator(sel.CAPTURE_TAKE).click();

  // Then one image chip waits, and it decodes to a picture of many colours.
  await expect(page.locator(sel.CAPTURE_OVERLAY)).toHaveCount(0, { timeout: 10_000 });
  await expect(page.locator(sel.CHIP)).toHaveCount(1);
  await expect
    .poll(async () => (await distinctColoursInChip(page)).colours, { timeout: 10_000 })
    .toBeGreaterThan(1);
  const taken = await distinctColoursInChip(page);
  expect(taken.width).toBeGreaterThan(0);
  expect(taken.height).toBeGreaterThan(0);
});

test("a sent photo renders on its user entry as a picture with pixels", async ({ page }) => {
  // Given a photo taken and waiting in the composer.
  await openCapture(page, "photo");
  await expect(page.locator(sel.CAPTURE_TAKE)).toBeEnabled();
  await page.locator(sel.CAPTURE_TAKE).click();
  await expect(page.locator(sel.CHIP)).toHaveCount(1, { timeout: 10_000 });

  // When sending it with a line of text.
  await sendAndWaitForEcho(page, "here");

  // Then the entry's image decodes to real dimensions.
  const entry = page.locator(`${sel.ENTRY("user")}`).last();
  const rendered = entry.locator(sel.ATTACHMENT);
  await expect(rendered).toHaveCount(1);
  await expect
    .poll(() => rendered.evaluate((img) => img.naturalWidth), { timeout: 10_000 })
    .toBeGreaterThan(0);
});

test("with one camera, no switch is offered", async ({ page }) => {
  // Given the capture overlay open on a device with a single camera — the
  // fake device the e2e browser registers.
  await openCapture(page, "photo");

  // Then there is nothing to switch to, and no switch button.
  await expect(page.locator(sel.CAPTURE_SWITCH)).toHaveCount(0);
  // And switching to the Video tab changes nothing about that.
  await page.locator(sel.CAPTURE_TAB("video")).click();
  await expect(page.locator(sel.CAPTURE_RECORD)).toBeVisible();
  await expect(page.locator(sel.CAPTURE_SWITCH)).toHaveCount(0);
});

/**
 * Records every `getUserMedia` call's constraints, in order, by wrapping
 * the page's `mediaDevices.getUserMedia` — the one place a camera choice
 * becomes observable with a single fake device.
 */
async function recordCameraRequests(page) {
  // Installed before the overlay first opens — the page is already up, and
  // nothing has asked for a camera yet.
  await page.evaluate(() => {
    const asked = [];
    window.__cameraRequests = asked;
    const real = navigator.mediaDevices.getUserMedia.bind(navigator.mediaDevices);
    navigator.mediaDevices.getUserMedia = (constraints) => {
      asked.push(JSON.stringify(constraints?.video));
      return real(constraints);
    };
  });
}

test("the first open prefers the back camera, and a tab switch keeps the same camera", async ({
  page,
}) => {
  // Given a page that records every camera request.
  await recordCameraRequests(page);

  // When opening the overlay on Photo, then switching to Video.
  await openCapture(page, "video");

  // Then the first request preferred the back camera with no device named…
  const asked = await page.evaluate(() => window.__cameraRequests);
  expect(asked.length).toBeGreaterThanOrEqual(2);
  expect(JSON.parse(asked[0])).toEqual({ facingMode: { ideal: "environment" } });
  // And the second asked for a specific camera by id — the one that opened.
  const second = JSON.parse(asked[1]);
  expect(second.deviceId?.exact).toEqual(expect.any(String));
  expect(second.deviceId.exact.length).toBeGreaterThan(0);
});

test("while recording, the status line counts bytes and the bar fills", async ({ page }) => {
  // Given recording on the Video tab.
  await openCapture(page, "video");
  await page.locator(sel.CAPTURE_RECORD).click();
  await expect(page.locator(sel.CAPTURE_STOP)).toBeVisible();

  // Then the byte count rises above zero and reads in KiB.
  await expect
    .poll(async () => parseKib(await page.locator(sel.CAPTURE_BYTES).innerText()), {
      timeout: 10_000,
    })
    .toBeGreaterThan(0);
  await expect(page.locator(sel.CAPTURE_BYTES)).toContainText("KiB");

  // And the bar has begun to fill.
  await expect
    .poll(() => page.locator(sel.CAPTURE_BAR).getAttribute("aria-valuenow"), { timeout: 10_000 })
    .not.toBe("0");

  // And the timer has left zero.
  await expect(page.locator(sel.CAPTURE_ELAPSED)).not.toHaveText("0:00");
  await page.locator(sel.CAPTURE_STOP).click();
});

test("the bar is shown on Video and Audio and not on Photo", async ({ page }) => {
  // Given the overlay on Photo.
  await openCapture(page, "photo");

  // Then Photo shows a timer but no bar and no byte count.
  await expect(page.locator(sel.CAPTURE_ELAPSED)).toBeVisible();
  await expect(page.locator(sel.CAPTURE_BAR)).toHaveCount(0);
  await expect(page.locator(sel.CAPTURE_BYTES)).toHaveCount(0);

  // When switching to Audio.
  await page.locator(sel.CAPTURE_TAB("audio")).click();

  // Then the bar and the byte count appear, empty until recording starts.
  await expect(page.locator(sel.CAPTURE_BAR)).toBeVisible();
  await expect(page.locator(sel.CAPTURE_BYTES)).toHaveText("(0 KiB)");
  await expect(page.locator(sel.CAPTURE_BAR)).toHaveAttribute("aria-valuenow", "0");
});
