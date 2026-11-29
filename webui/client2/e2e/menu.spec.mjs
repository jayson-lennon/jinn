//! The hamburger panel on a window shorter than its rows: the panel
//! scrolls, its rows keep their height, and its last row stays
//! reachable and clickable.
//!
//! At the desktop height the rows fit without scrolling, so each test
//! here sets a landscape-phone viewport that is shorter than the column.

import { expect, openMenu, sel, test } from "./fixture.mjs";

/** A landscape phone: wide enough for the desktop layout, shorter than
 * the menu's rows. */
const SHORT = { width: 844, height: 300 };

test("the menu rows keep their height on a window shorter than they are", async ({
  page,
}) => {
  // Given a short window.
  await page.setViewportSize(SHORT);

  // When opening the menu.
  await openMenu(page);

  // Then the panel's content runs past its box, so the column overflows
  // rather than squeezing its rows to fit — each item still stands at
  // its full-height padding, the same as on a tall window.
  const heights = await page
    .locator(`${sel.MENU_PANEL} .menu-item`)
    .evaluateAll((nodes) => nodes.map((node) => node.getBoundingClientRect().height));
  expect(heights.length).toBeGreaterThan(0);
  for (const height of heights) expect(height).toBeGreaterThanOrEqual(36);
});

test("the last menu row is out of view until the panel is scrolled", async ({ page }) => {
  // Given an open menu on a short window.
  await page.setViewportSize(SHORT);
  await openMenu(page);
  const last = page.locator(sel.MENU_ITEM_NOTIFICATIONS);

  // Then the last row is below the panel's visible box.
  await expect(last).not.toBeInViewport();

  // When scrolling the panel to its end.
  await page.locator(sel.MENU_PANEL).evaluate((node) => {
    node.scrollTop = node.scrollHeight;
  });

  // Then the last row is in view.
  await expect(last).toBeInViewport();
});

test("a menu row reached by scrolling can be picked", async ({ page }) => {
  // Given the menu scrolled to its end on a short window.
  await page.setViewportSize(SHORT);
  await openMenu(page);
  await page.locator(sel.MENU_PANEL).evaluate((node) => {
    node.scrollTop = node.scrollHeight;
  });

  // When picking the last row.
  await page.locator(sel.MENU_ITEM_NOTIFICATIONS).click();

  // Then the menu closes — the click landed on the row, not on what
  // covered it.
  await expect(page.locator(sel.MENU_PANEL)).toBeHidden();
});
