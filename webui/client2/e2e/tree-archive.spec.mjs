//! The row `⋮` menu's two tree items — **archive tree** and **teardown +
//! archive tree**, the terminal's `A` and `X` — end to end.
//!
//! Each item arms on a first tap into a confirm line naming how many loaded
//! sessions the subtree holds, and runs on a second tap. The gesture is one
//! publish of the TUI's own tree command, and the store and lifecycle
//! actors own everything downstream — so these specs assert the observable
//! contract only: what the armed line says, that the whole subtree leaves,
//! that a due teardown runs on the root alone, and that a busy member is
//! refused with a toast.
//!
//! There is no fork gesture on the web UI, so a subtree is seeded straight
//! into the scratch store under the active session, which the test renames
//! first so the pair is findable by title.

import {
  armTreeItem,
  createSession,
  createSessionWithLifecycle,
  expect,
  seedChildSession,
  sel,
  startBackgroundTurn,
  test,
} from "./fixture.mjs";
import { restartJinn } from "./harness.mjs";
import fs from "node:fs/promises";
import path from "node:path";

/** The parent's title — the active session every test starts on. */
const PARENT_TITLE = "the tree's parent session";
/** The child's title. */
const CHILD_TITLE = "the tree's child session";

/** The staged lifecycle whose teardown writes a marker file. */
const MARKER_LIFECYCLE = "marker-teardown";

/** Where the staged teardowns write their markers, relative to the scratch root. */
const MARKER = ".teardown-marker";

/**
 * Renames the active session to the parent's title, seeds one fork under
 * it, and restarts the instance so the row is listed.
 *
 * @param {import('@playwright/test').Page} page the test's own page.
 * @param {{ root: string }} jinn the test's own instance.
 * @returns {Promise<{ parentId: string, childId: string }>} the pair's ids.
 */
async function arrangeTree(page, jinn) {
  await page.locator(sel.TITLE).click();
  await page.locator(sel.TITLE_EDIT).fill(PARENT_TITLE);
  await page.locator(sel.TITLE_EDIT).press("Enter");
  await expect(page.locator(sel.TITLE)).toHaveText(PARENT_TITLE);
  const parentId = await page
    .locator(sel.ACTIVE_SESSION_ROW)
    .getAttribute("data-session-id");
  const childId = seedChildSession(jinn, parentId, CHILD_TITLE, "fork");
  await restartJinn(jinn);
  // The rail lists the pair once the restarted instance's first frame
  // lands. Waited on directly rather than through the Archive picker: a
  // picker left open keeps its scrim over the rail, and a row's `⋮` menu
  // clicked beneath it cannot be reached.
  await expect(page.locator(sel.ROW_WRAP(parentId))).toBeVisible({ timeout: 20_000 });
  await expect(page.locator(sel.ROW_WRAP(childId))).toBeVisible();
  return { parentId, childId };
}

test("a first tap on archive tree arms a confirm line naming the count, and nothing leaves", async ({
  page,
  jinn,
}) => {
  // Given a parent with one forked child, both listed.
  const { parentId, childId } = await arrangeTree(page, jinn);

  // When the parent's **archive tree** is tapped once.
  const item = await armTreeItem(page, parentId, "archive");

  // Then the item reads as a confirm naming two sessions, and both rows
  // are still listed — nothing was sent.
  await expect(item).toHaveText("archive 2 sessions?");
  await expect(page.locator(sel.ROW_WRAP(parentId))).toBeVisible();
  await expect(page.locator(sel.ROW_WRAP(childId))).toBeVisible();

  // And the armed item is painted as a filled button — the accent under
  // the on-fill ink — so it reads as a different control awaiting the
  // second tap. Checked against the page's own tokens so the assertion
  // holds in both themes.
  const painted = await item.evaluate((el) => {
    const s = getComputedStyle(el);
    const probe = document.createElement("span");
    probe.style.background = "var(--accent)";
    probe.style.color = "var(--on-fill)";
    document.body.appendChild(probe);
    const p = getComputedStyle(probe);
    const out = { bg: s.backgroundColor, ink: s.color, accentBg: p.backgroundColor, onFillInk: p.color };
    probe.remove();
    return out;
  });
  expect(painted.bg).toBe(painted.accentBg);
  expect(painted.ink).toBe(painted.onFillInk);
});

test("a second tap on archive tree removes the parent and its child", async ({
  page,
  jinn,
}) => {
  // Given a parent with one forked child, both listed.
  const { parentId, childId } = await arrangeTree(page, jinn);

  // When **archive tree** is armed on the parent and confirmed.
  await armTreeItem(page, parentId, "archive");
  await page.locator(`${sel.ROW_WRAP(parentId)} ${sel.ROW_MENU_ARCHIVE_TREE}`).click();

  // Then both rows leave the rail — the whole subtree, at once.
  await expect(page.locator(sel.ROW_WRAP(parentId))).toHaveCount(0);
  await expect(page.locator(sel.ROW_WRAP(childId))).toHaveCount(0);
});

test("archive tree on a childless row archives that session", async ({ page }) => {
  // Given a session with no children.
  const id = await createSession(page);

  // When **archive tree** is armed and confirmed on its row.
  await armTreeItem(page, id, "archive");
  await page.locator(`${sel.ROW_WRAP(id)} ${sel.ROW_MENU_ARCHIVE_TREE}`).click();

  // Then the row leaves — its tree is itself.
  await expect(page.locator(sel.ROW_WRAP(id))).toHaveCount(0);
});

test("teardown + archive tree on a root with a due teardown runs it, then the subtree leaves", async ({
  page,
  jinn,
}) => {
  // Given a parent created with the marker lifecycle — setup ran, so a
  // teardown is due — and one forked child under it.
  const parentId = await createSessionWithLifecycle(page, MARKER_LIFECYCLE);
  const childId = seedChildSession(jinn, parentId, CHILD_TITLE, "fork");
  await restartJinn(jinn);
  await expect(page.locator(sel.ROW_WRAP(parentId))).toBeVisible({ timeout: 20_000 });

  // When **teardown + archive tree** is armed and confirmed on the parent.
  await armTreeItem(page, parentId, "teardown");
  await page.locator(`${sel.ROW_WRAP(parentId)} ${sel.ROW_MENU_TEARDOWN_TREE}`).click();

  // Then the root's teardown command ran — the marker file exists — and
  // the whole subtree has left the rail.
  await expect
    .poll(async () => fs.access(path.join(jinn.root, MARKER)).then(() => true, () => false), {
      timeout: 10_000,
    })
    .toBe(true);
  await expect(page.locator(sel.ROW_WRAP(parentId))).toHaveCount(0);
  await expect(page.locator(sel.ROW_WRAP(childId))).toHaveCount(0);
});

test("teardown + archive tree on a subtree with a busy child is refused with a toast and the rows stay", async ({
  page,
  jinn,
}) => {
  // Given a parent with one child, the child running a turn.
  const { parentId, childId } = await arrangeTree(page, jinn);
  await startBackgroundTurn(jinn, childId);

  // When **teardown + archive tree** is armed and confirmed on the parent.
  await armTreeItem(page, parentId, "teardown");
  await page.locator(`${sel.ROW_WRAP(parentId)} ${sel.ROW_MENU_TEARDOWN_TREE}`).click();

  // Then the page reports the refusal — one toast per member of the tree,
  // the terminal's own per-member hint — and neither row is archived: both
  // are still listed.
  await expect(page.locator(sel.TOAST)).toHaveCount(2, { timeout: 5_000 });
  await expect(page.locator(sel.ROW_WRAP(parentId))).toBeVisible();
  await expect(page.locator(sel.ROW_WRAP(childId))).toBeVisible();
});

test("a successful archive tree raises no toast", async ({ page }) => {
  // Given a session with no children.
  const id = await createSession(page);

  // When **archive tree** is armed and confirmed on its row.
  await armTreeItem(page, id, "archive");
  await page.locator(`${sel.ROW_WRAP(id)} ${sel.ROW_MENU_ARCHIVE_TREE}`).click();

  // Then the row is gone and the page said nothing about it: no toast.
  await expect(page.locator(sel.ROW_WRAP(id))).toHaveCount(0);
  await expect(page.locator(sel.TOAST)).toHaveCount(0);
});
