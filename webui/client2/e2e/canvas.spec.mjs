//! The canvas on the web UI: a Build lands as a user entry carrying the
//! `<canvas-build>` block, the page shows it as one collapsed line — never
//! the tags — and Copy message leaves it out, as it does the canvas block.
//!
//! The block is written by the canvas page's Build button, which needs the
//! `canvas` tool to have served the page — a tool call the sample model
//! cannot make. So the transcript side is seeded here in its persisted
//! shape, the way the canvas-metrics spec is, and the serving side (the
//! page, its socket, the registry) is proven by the web UI slice's own
//! route tests. What this file adds is the one thing only a browser can
//! show: the disclosure a user reads, and the clipboard a copy fills.

import {
  entryMenu,
  expect,
  openSession,
  sel,
  seedEntry,
  sendAndWaitForEcho,
  test,
  viewedSessionId,
  viewedSessionTitle,
} from "./fixture.mjs";
import { restartJinn } from "./harness.mjs";

// The clipboard permission, scoped to this file's contexts alone.
test.use({ permissions: ["clipboard-read", "clipboard-write"] });

/** The block as a canvas page's Build writes it: tag with counts, regions, elements, tag. */
const BLOCK = [
  '<canvas-build regions="2" elements="1">',
  '<hint>A region is where the user drew, in page pixels from the top-left. A region in empty space, or beside the content, is a PLACE TO PUT something there. Notes say what; the bbox says where.</hint>',
  '<region index="1" bbox="10,20,300,140">',
  "make this chart taller",
  "</region>",
  '<region index="2" bbox="0,0,80,20">',
  "",
  "</region>",
  '<element index="1" note="Add a red border">',
  '<button type="button" class="btn primary" id="btn-add">Add item</button>',
  "</element>",
  "</canvas-build>",
].join("\n");

/** What the clipboard holds now. */
async function clipboardText(page) {
  return page.evaluate(() => navigator.clipboard.readText());
}

/**
 * Gives the test's session a title, seeds one user entry with the given
 * `display` and `expanded` texts into it, restarts, and reopens it. Returns
 * the seeded entry's element.
 */
async function seedUser(page, jinn, display, expanded) {
  await sendAndWaitForEcho(page, "a session that gets a canvas build");
  const sessionId = await viewedSessionId(page);
  const title = await viewedSessionTitle(page);
  seedEntry(jinn, sessionId, JSON.stringify({ User: { display, expanded } }));
  await restartJinn(jinn);
  await page.goto(jinn.baseUrl);
  await expect(page.locator(sel.OVERLAY)).toHaveCount(0, { timeout: 20_000 });
  await openSession(page, sessionId, title);
  return page.locator(`${sel.TRANSCRIPT} ${sel.ENTRY("user")}`).last();
}

test("a Build is a collapsed line naming the region and element counts", async ({ page, jinn }) => {
  // Given a user entry that is the block a Build sends — the whole message.
  const entry = await seedUser(page, jinn, BLOCK, BLOCK);

  // Then the block is a collapsed disclosure whose summary names both
  // counts, and its body is not shown.
  const details = entry.locator('[data-testid="canvas-build"]');
  await expect(details).toHaveCount(1);
  await expect(details.locator("summary")).toHaveText("canvas build · 2 regions · 1 element");
  await expect(details).not.toHaveAttribute("open");
  await expect(entry.locator('[data-testid="canvas-build-body"]')).toBeHidden();

  // And no tag text reached the prose: the Build is the whole message, so
  // there is no prose at all.
  await expect(entry.locator(".entry-prose")).toHaveCount(0);
});

test("expanding the disclosure shows the block's lines verbatim, markup as text", async ({ page, jinn }) => {
  // Given the collapsed disclosure.
  const entry = await seedUser(page, jinn, BLOCK, BLOCK);
  const details = entry.locator('[data-testid="canvas-build"]');

  // When it is expanded.
  await details.locator("summary").click();

  // Then the body shows every line between the tags as stored — the
  // region's bbox and note, the element's markup still escaped — and the
  // block's own tags are not in it.
  const body = entry.locator('[data-testid="canvas-build-body"]');
  await expect(body).toBeVisible();
  await expect(body).toContainText('<region index="1" bbox="10,20,300,140">');
  await expect(body).toContainText("make this chart taller");
  // The element's markup is the real HTML a Build sends, shown as text.
  await expect(body).toContainText('<button type="button" class="btn primary" id="btn-add">Add item</button>');
  await expect(body).not.toContainText("</canvas-build>");
  // And the element's markup stayed text: no real button was rendered.
  await expect(body.locator("button")).toHaveCount(0);
});

test("Copy message on a Build copies nothing: the block is jinn's, not the user's words", async ({
  page,
  jinn,
}) => {
  // Given the seeded Build entry.
  const entry = await seedUser(page, jinn, BLOCK, BLOCK);

  // When copying it through its ⋮.
  await entryMenu(page, "user").click();
  await page.locator(sel.ENTRY_MENU_COPY).click();

  // Then the clipboard is empty — a Build has no words of the user's own.
  await expect.poll(() => clipboardText(page)).toBe("");
});

/** The web UI's origin without the harness's trailing slash. */
const origin = (jinn) => jinn.baseUrl.replace(/\/$/, "");

test("the canvas layer's files and the canvas libraries are reachable on the web UI's origin", async ({
  page,
  jinn,
}) => {
  // Given the web UI is up, with no canvas served.
  // When the browser fetches the layer's two files and a canvas library
  // from this origin.
  const js = await page.request.get(`${origin(jinn)}/canvas-static/canvas.js`);
  const css = await page.request.get(`${origin(jinn)}/canvas-static/canvas.css`);
  const vendor = await page.request.get(`${origin(jinn)}/vendor/chartjs/chart.umd.js`);

  // Then each answers, with the type the page needs to run it.
  expect(js.status()).toBe(200);
  expect(js.headers()["content-type"]).toContain("text/javascript");
  expect((await js.text())).toContain("canvas-build");
  expect(css.status()).toBe(200);
  expect(css.headers()["content-type"]).toContain("text/css");
  expect(vendor.status()).toBe(200);
  expect(vendor.headers()["content-encoding"]).toBe("gzip");
});

test("a canvas page for a session with no canvas is a 404 that names the fix", async ({ page, jinn }) => {
  // Given a session the agent has not served a canvas for.
  await sendAndWaitForEcho(page, "a session with no canvas yet");
  const sessionId = await viewedSessionId(page);

  // When its canvas page is opened.
  const response = await page.request.get(`${origin(jinn)}/canvas/${sessionId}`);

  // Then 404, naming the canvas tool as the way to get one.
  expect(response.status()).toBe(404);
  expect(await response.text()).toContain("canvas tool");
});
