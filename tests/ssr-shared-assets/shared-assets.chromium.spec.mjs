import { expect, test } from "@playwright/test";

// Request-time SSR pages built from the same Layout as the prerendered page
// load the finalized CSS, explicit client script and islands entry (#4887).
const VARIANTS = [
  { name: "root", origin: "http://127.0.0.1:4331", base: "" },
  { name: "subpath", origin: "http://127.0.0.1:4332", base: "/sub" },
];

for (const variant of VARIANTS) {
  test(`${variant.name}: SSR page uses the shipped assets and hydrates once`, async ({ page }) => {
    const pageErrors = [];
    const consoleErrors = [];
    const failed = [];
    const assetResponses = [];
    const errorResponses = [];
    page.on("pageerror", (error) => pageErrors.push(error.message));
    page.on("console", (message) => {
      if (message.type() !== "error") return;
      if (message.location().url.endsWith("/favicon.ico")) return;
      consoleErrors.push(message.text());
    });
    page.on("requestfailed", (request) => failed.push(request.url()));
    page.on("response", (response) => {
      // Browsers request /favicon.ico on their own; the fixture has none.
      if (response.status() >= 400 && !response.url().endsWith("/favicon.ico")) {
        errorResponses.push(`${response.status()} ${response.url()}`);
      }
      if (response.url().includes("/assets/")) {
        assetResponses.push({ url: response.url(), status: response.status() });
      }
    });

    await page.goto(`${variant.origin}${variant.base}/live`);
    await expect(page.locator("[data-page=live]")).toHaveText("rendered per request");

    // CSS from the hashed stylesheet is applied.
    await expect(page.locator("h1.shared-marker")).toHaveCSS("color", "rgb(12, 34, 56)");
    // The explicit client script ran.
    await expect(page.locator("html")).toHaveAttribute("data-greeting", "ready");
    // The unreferenced client script did not.
    await expect(page.locator("html")).not.toHaveAttribute("data-unused", /.*/);

    // The island hydrates once and responds.
    const counter = page.locator("[data-counter]");
    await expect(counter).toHaveText("Live page: 0");
    await counter.click();
    await expect(counter).toHaveText("Live page: 1");
    // The lazy chunk shares module state with the eager island.
    const lazy = page.locator("[data-lazy]");
    await lazy.click();
    await expect(lazy).toHaveText("lazy owner=eager claims=1");
    expect(await page.evaluate(() => globalThis.__ssrSharedAssetsMounts)).toBe(1);

    expect(assetResponses.length).toBeGreaterThanOrEqual(3);
    for (const response of assetResponses) {
      expect(response.status, response.url).toBe(200);
      expect(response.url).toMatch(/-[0-9a-z]{8}\.(css|js)$/);
      expect(response.url).toContain(`${variant.base}/assets/`);
    }
    expect(errorResponses).toEqual([]);
    expect(failed).toEqual([]);
    expect(pageErrors).toEqual([]);
    expect(consoleErrors).toEqual([]);
  });
}

// #4914: pages exporting `injectHeadAssets = false`. Their URLs are written
// for the root build, so only that variant is checked.
const ROOT = VARIANTS[0].origin;

test("root: an opted-out page never loads the build stylesheet", async ({ page }) => {
  const requested = [];
  const errorResponses = [];
  const pageErrors = [];
  page.on("request", (request) => requested.push(request.url()));
  page.on("pageerror", (error) => pageErrors.push(error.message));
  page.on("response", (response) => {
    if (response.status() >= 400 && !response.url().endsWith("/favicon.ico")) {
      errorResponses.push(`${response.status()} ${response.url()}`);
    }
  });

  await page.goto(`${ROOT}/manual`);
  await expect(page.locator("[data-page=manual]")).toHaveText("inline styles only");
  // The page's own inline rule wins; the shared sheet would set rgb(12, 34, 56).
  await expect(page.locator("h1.shared-marker")).toHaveCSS("color", "rgb(98, 76, 54)");
  await page.waitForLoadState("load");
  expect(await page.locator("link[rel=stylesheet], script[src]").count()).toBe(0);
  expect(requested.filter((url) => url.includes("/assets/"))).toEqual([]);
  expect(errorResponses).toEqual([]);
  expect(pageErrors).toEqual([]);
});

test("root: explicit assets on an opted-out page resolve and hydrate once", async ({ page }) => {
  const pageErrors = [];
  const assetResponses = [];
  const errorResponses = [];
  page.on("pageerror", (error) => pageErrors.push(error.message));
  page.on("response", (response) => {
    if (response.status() >= 400 && !response.url().endsWith("/favicon.ico")) {
      errorResponses.push(`${response.status()} ${response.url()}`);
    }
    if (response.url().includes("/assets/")) {
      assetResponses.push({ url: response.url(), status: response.status() });
    }
  });

  await page.goto(`${ROOT}/manual-explicit`);
  await expect(page.locator("[data-page=manual-explicit]")).toHaveText("explicit assets");
  await expect(page.locator("h1.shared-marker")).toHaveCSS("color", "rgb(12, 34, 56)");
  await expect(page.locator("html")).toHaveAttribute("data-greeting", "ready");
  await expect(page.locator("html")).not.toHaveAttribute("data-unused", /.*/);

  const counter = page.locator("[data-counter]");
  await expect(counter).toHaveText("Manual explicit: 0");
  await counter.click();
  await expect(counter).toHaveText("Manual explicit: 1");
  expect(await page.evaluate(() => globalThis.__ssrSharedAssetsMounts)).toBe(1);
  expect(await page.locator("link[rel=stylesheet]").count()).toBe(1);
  expect(await page.locator("script[src*='/assets/islands-']").count()).toBe(1);

  expect(assetResponses.length).toBeGreaterThanOrEqual(3);
  for (const response of assetResponses) {
    expect(response.status, response.url).toBe(200);
    expect(response.url).toMatch(/-[0-9a-z]{8}\.(css|js)$/);
  }
  expect(errorResponses).toEqual([]);
  expect(pageErrors).toEqual([]);
});
