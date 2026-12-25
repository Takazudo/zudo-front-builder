// Level-4: the scroll position of a history entry made by editing the fragment
// in the address bar (#5290).
//
// The browser creates that entry without a state, and it inherits
// history.scrollRestoration = "manual" from the router's entry before it, so
// neither the browser nor the router restored its position after a reload or a
// full-page Back. Browser scroll restoration is what decides this, so it runs
// in Chromium. page.goto() to the same page with another fragment performs the
// same same-document fragment navigation as an edit in the address bar.

// @ts-check
import { test, expect } from "@playwright/test";

/** @param {import("@playwright/test").Page} page */
async function arriveAtFragmentFromAddressBar(page) {
  await page.setViewportSize({ width: 800, height: 600 });
  await page.goto("/frag-a.html");
  await page.waitForFunction(() => history.state?.index === 0);
  await page.goto("/frag-a.html#frag-target");
  await page.waitForFunction(() => scrollY > 0);
  // The entry is the browser's: the router must not have adopted it.
  expect(await page.evaluate(() => history.state)).toBeNull();
  return page.evaluate(() => scrollY);
}

test("a fragment entry made in the address bar keeps its position after a reload", async ({
  page,
}) => {
  const before = await arriveAtFragmentFromAddressBar(page);

  await page.reload();
  await expect.poll(() => page.evaluate(() => scrollY)).toBe(before);
});

test("a fragment entry made in the address bar keeps its position after another page and Back", async ({
  page,
}) => {
  const before = await arriveAtFragmentFromAddressBar(page);

  // A full page load, as in the issue: Back then loads the document again.
  await page.goto("/frag-b.html");
  await expect(page.locator("#b-only")).toBeVisible();
  await page.goBack();
  await expect(page.locator("#a-only")).toBeVisible();
  await expect.poll(() => page.evaluate(() => scrollY)).toBe(before);
});
