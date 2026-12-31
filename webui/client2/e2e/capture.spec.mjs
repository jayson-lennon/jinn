//! Capture: the 📷 button's overlay, the three tabs, and a captured clip
//! landing as a chip and on the sent entry as a player.
//!
//! Chromium runs with a fake camera and microphone (the config's launch
//! flags), so `getUserMedia` answers at once and `MediaRecorder` records
//! from the fake device's rolling pattern — the same path a phone takes,
//! minus the hardware.

import { expect, openCapture, sel, sendAndWaitForEcho, test } from "./fixture.mjs";

/**
 * The attach menu's box beside the `+`'s: whether the menu's left edge is
 * on the button's and its bottom is at or above the button's top — the
 * two facts that make it read as "above the button" rather than somewhere
 * across the composer.
 */
async function menuSitsAboveThePlus(page) {
  return page.evaluate(() => {
    const button = document.querySelector('[data-testid="attach"]').getBoundingClientRect();
    const menu = document.querySelector('[data-testid="attach-menu"]').getBoundingClientRect();
    return {
      leftGap: Math.round(menu.left - button.left),
      menuBottom: Math.round(menu.bottom),
      buttonTop: Math.round(button.top),
      above: menu.bottom <= button.top + 1,
    };
  });
}

/** The KiB figure out of a byte-count label like `(1,234 KiB)`. */
function parseKib(text) {
  return Number(text.replace(/[^0-9]/g, ""));
}

test("the + opens the attach menu with File, Camera, and Record on it", async ({ page }) => {
  // Given an idle composer.

  // When pressing the +.
  await page.locator(sel.ATTACH).click();

  // Then the menu is up with its three rows, and the button says so.
  await expect(page.locator(sel.ATTACH_MENU)).toBeVisible();
  await expect(page.locator(sel.ATTACH_FILE)).toBeVisible();
  await expect(page.locator(sel.ATTACH_CAMERA)).toBeVisible();
  await expect(page.locator(sel.ATTACH_RECORD)).toBeVisible();
  await expect(page.locator(sel.ATTACH)).toHaveAttribute("aria-expanded", "true");
  // And there is no separate camera button beside it any more.
  await expect(page.locator('[data-testid="capture"]')).toHaveCount(0);
});

test("pressing the + again closes the menu", async ({ page }) => {
  // Given the menu open.
  await page.locator(sel.ATTACH).click();
  await expect(page.locator(sel.ATTACH_MENU)).toBeVisible();

  // When pressing the + again.
  await page.locator(sel.ATTACH).click();

  // Then it is gone.
  await expect(page.locator(sel.ATTACH_MENU)).toHaveCount(0);
  await expect(page.locator(sel.ATTACH)).toHaveAttribute("aria-expanded", "false");
});

test("Escape closes the menu without opening anything", async ({ page }) => {
  // Given the menu open.
  await page.locator(sel.ATTACH).click();
  await expect(page.locator(sel.ATTACH_MENU)).toBeVisible();

  // When pressing Escape.
  await page.keyboard.press("Escape");

  // Then the menu is gone and no overlay opened.
  await expect(page.locator(sel.ATTACH_MENU)).toHaveCount(0);
  await expect(page.locator(sel.CAPTURE_OVERLAY)).toHaveCount(0);
});

test("a tap outside the menu closes it", async ({ page }) => {
  // Given the menu open.
  await page.locator(sel.ATTACH).click();
  await expect(page.locator(sel.ATTACH_MENU)).toBeVisible();

  // When tapping the transcript above.
  await page.locator(sel.TRANSCRIPT).click({ position: { x: 10, y: 10 } });

  // Then it is gone.
  await expect(page.locator(sel.ATTACH_MENU)).toHaveCount(0);
});

test("Camera opens the overlay on Photo; Record opens it on Audio", async ({ page }) => {
  // Given the menu open.
  await page.locator(sel.ATTACH).click();
  await expect(page.locator(sel.ATTACH_MENU)).toBeVisible();

  // When picking Camera.
  await page.locator(sel.ATTACH_CAMERA).click();

  // Then the overlay is on Photo, the menu is gone, and a preview is showing.
  await expect(page.locator(sel.CAPTURE_OVERLAY)).toBeVisible();
  await expect(page.locator(sel.ATTACH_MENU)).toHaveCount(0);
  await expect(page.locator(sel.CAPTURE_TAB("photo"))).toHaveAttribute("aria-selected", "true");
  await expect(page.locator(sel.CAPTURE_PREVIEW)).toBeVisible();

  // When closing it and picking Record instead.
  await page.keyboard.press("Escape");
  await expect(page.locator(sel.CAPTURE_OVERLAY)).toHaveCount(0);
  await page.locator(sel.ATTACH).click();
  await page.locator(sel.ATTACH_RECORD).click();

  // Then the overlay is on Audio, with no camera preview.
  await expect(page.locator(sel.CAPTURE_OVERLAY)).toBeVisible();
  await expect(page.locator(sel.CAPTURE_TAB("audio"))).toHaveAttribute("aria-selected", "true");
  await expect(page.locator(sel.CAPTURE_PREVIEW)).toHaveCount(0);
  await expect(page.locator(sel.CAPTURE_RECORD)).toBeVisible();
});

test("File opens the file picker's input, and a picked image lands as a chip", async ({ page }) => {
  // Given the menu open, and a listener on the hidden input's click.
  const picked = page.waitForEvent("filechooser");
  await page.locator(sel.ATTACH).click();
  await expect(page.locator(sel.ATTACH_MENU)).toBeVisible();

  // When picking File and choosing an image.
  await page.locator(sel.ATTACH_FILE).click();
  const chooser = await picked;
  await chooser.setFiles({ name: "dot.png", mimeType: "image/png", buffer: TINY_PNG_BYTES });

  // Then the menu is gone and one image chip waits.
  await expect(page.locator(sel.ATTACH_MENU)).toHaveCount(0);
  await expect(page.locator(sel.CHIP)).toHaveCount(1);
});

/** The assertion both widths share: the menu is anchored to the `+`. */
async function expectMenuAboveThePlus(page) {
  const geometry = await menuSitsAboveThePlus(page);
  // Its left edge is on the button's (within a pixel of rounding).
  expect(Math.abs(geometry.leftGap)).toBeLessThanOrEqual(1);
  // And it opens upward from the button's top.
  expect(geometry.above).toBe(true);
}

test("the menu opens directly above the +, on a desktop width", async ({ page }) => {
  // Given a desktop-width page.
  // When opening the menu.
  await page.locator(sel.ATTACH).click();
  await expect(page.locator(sel.ATTACH_MENU)).toBeVisible();

  // Then it sits above the button, left edge to left edge.
  await expectMenuAboveThePlus(page);
});

test.onPhone({})("the menu opens directly above the +, on a phone", async ({ page }) => {
  // Given a phone-width page, where the composer's margins differ.
  // When opening the menu.
  await page.locator(sel.ATTACH).tap();
  await expect(page.locator(sel.ATTACH_MENU)).toBeVisible();

  // Then it still sits above the button, left edge to left edge.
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
