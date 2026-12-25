// Level-4: the saved scroll position of a Back destination while its page loads (#5286).
//
// After Back, the address and history.state already belong to the destination,
// but the live DOM still shows the page the reader left until the fetch
// resolves. Nothing the reader does on that page in the meantime (scrolling it,
// or following one of its links) may write its scroll position into the
// destination's entry. Real scrollend and real traversal timing decide this, so
// it runs in Chromium. The destination's response is held by a route gate, so
// the loading window is a condition, not a delay.

// @ts-check
import { test, expect } from "@playwright/test";

const A = "/scroll-save-a.html";

test.beforeEach(async ({ page }) => {
  await page.addInitScript(() => {
    // @ts-expect-error - test-only global
    window.__scrollEnds = 0;
    addEventListener("scrollend", () => {
      // @ts-expect-error
      window.__scrollEnds++;
    });
  });
});

// A DOM click: Playwright's own click first scrolls the link into view, and
// that scroll would move the saved position this suite checks.
/** @param {import("@playwright/test").Page} page @param {string} selector */
async function domClick(page, selector) {
  await page.locator(selector).evaluate((a) => /** @type {HTMLElement} */ (a).click());
}

/** @param {import("@playwright/test").Page} page @param {number} y */
async function scrollAndSave(page, y) {
  await page.evaluate((top) => scrollTo({ left: 0, top, behavior: "instant" }), y);
  await page.waitForFunction((top) => history.state?.scrollY === top, y);
}

/**
 * Leave A at 1000 px, go to B, then Back with A's response held.
 * @param {import("@playwright/test").Page} page
 */
async function backIntoLoadingA(page) {
  await page.setViewportSize({ width: 800, height: 600 });
  await page.goto(A);
  await page.waitForFunction(() => history.state?.index === 0);
  await scrollAndSave(page, 1000);
  await domClick(page, "#to-b");
  await expect(page).toHaveTitle("Scroll save B");
  await scrollAndSave(page, 300);

  /** @type {() => void} */
  let release = () => {};
  const gate = new Promise((resolve) => (release = () => resolve(undefined)));
  /** @type {() => void} */
  let arrived = () => {};
  const requested = new Promise((resolve) => (arrived = () => resolve(undefined)));
  await page.route(`**${A}`, async (route) => {
    arrived();
    await gate;
    await route.continue().catch(() => {});
  });

  await page.evaluate(() => history.back());
  await requested;
  await expect(page).toHaveURL(new RegExp(`${A}$`));
  // Still B on screen: A is loading.
  await expect(page.locator("#page-b")).toBeVisible();

  return async () => {
    release();
    await page.unroute(`**${A}`);
  };
}

/** @param {import("@playwright/test").Page} page */
async function backToAAndReadScroll(page) {
  await page.evaluate(() => history.back());
  await expect(page.locator("#page-a")).toBeVisible();
  await expect.poll(() => page.evaluate(() => scrollY)).toBe(1000);
}

test("scrolling the shown page while Back loads keeps the destination's saved position", async ({
  page,
}) => {
  const releaseA = await backIntoLoadingA(page);

  const ends = await page.evaluate(() => /** @type {any} */ (window).__scrollEnds);
  await page.evaluate(() => scrollTo({ left: 0, top: 500, behavior: "instant" }));
  await page.waitForFunction((n) => /** @type {any} */ (window).__scrollEnds > n, ends);
  expect(await page.evaluate(() => history.state?.scrollY)).toBe(1000);

  await page.evaluate(() => history.forward());
  await expect(page).toHaveURL(/\/scroll-save-b\.html$/);
  await releaseA();

  await backToAAndReadScroll(page);
});

test("following a link on the shown page while Back loads keeps the destination's saved position", async ({
  page,
}) => {
  const releaseA = await backIntoLoadingA(page);

  await domClick(page, "#to-c");
  await expect(page).toHaveTitle("Scroll save C");
  await releaseA();

  await backToAAndReadScroll(page);
});
