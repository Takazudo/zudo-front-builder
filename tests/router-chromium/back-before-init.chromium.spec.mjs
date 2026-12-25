// Level-4: Back before the router has started on a reloaded document (#5366).
//
// A opens B in place, so both history entries belong to one document. After a
// reload of B, Back to A only fires `popstate`, which nobody hears until the
// router's script has run. The router's response is held by a route gate, so
// "Back before init()" is a condition, not a delay. It needs a real browser:
// the navigation timing entry and same-document traversal decide the result.

// @ts-check
import { test, expect } from "@playwright/test";

const A = "/scroll-save-a.html";
const ROUTER = "**/dist/client-router/router.js";

test("Back before init() on a reloaded in-place page shows the page of the address", async ({
  page,
}) => {
  await page.goto(A);
  await page.waitForFunction(() => history.state?.index === 0);
  await page.locator("#to-b").evaluate((a) => /** @type {HTMLElement} */ (a).click());
  await expect(page).toHaveTitle("Scroll save B");
  await expect(page).toHaveURL(/\/scroll-save-b\.html$/);

  /** @type {() => void} */
  let release = () => {};
  const gate = new Promise((resolve) => (release = () => resolve(undefined)));
  /** @type {() => void} */
  let arrived = () => {};
  const requested = new Promise((resolve) => (arrived = () => resolve(undefined)));
  await page.route(ROUTER, async (route) => {
    arrived();
    await gate;
    await route.continue().catch(() => {});
  });

  await page.reload({ waitUntil: "commit" });
  await requested;
  await expect(page.locator("#page-b")).toBeVisible();
  await page.evaluate(() => history.back());
  await expect(page).toHaveURL(new RegExp(`${A}$`));

  release();
  await page.unroute(ROUTER);
  await expect(page.locator("#page-a")).toBeVisible();
  await expect(page).toHaveTitle("Scroll save A");
  await expect(page).toHaveURL(new RegExp(`${A}$`));
});

test("a reloaded page whose address matches its document is not reloaded again", async ({
  page,
}) => {
  await page.goto(A);
  await page.waitForFunction(() => history.state?.index === 0);
  await page.locator("#to-b").evaluate((a) => /** @type {HTMLElement} */ (a).click());
  await expect(page).toHaveTitle("Scroll save B");
  await page.reload();
  await page.waitForFunction(() => history.state?.index === 1);
  await page.evaluate(() => {
    // @ts-expect-error - test-only marker that a reload would clear
    window.__sameDocument = true;
  });
  // The router is active on the reloaded document: Back swaps A in place.
  await page.evaluate(() => history.back());
  await expect(page.locator("#page-a")).toBeVisible();
  // @ts-expect-error - test-only marker
  expect(await page.evaluate(() => window.__sameDocument)).toBe(true);
});
