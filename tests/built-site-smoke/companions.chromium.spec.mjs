/**
 * Real-Chromium check that a `zfb build` island can use every companion the
 * client bundler emits: a split dynamic-import chunk, a module worker with its
 * own import, a `.wasm` asset URL and a `.zfb-resource.mjs` glue URL. The
 * island only reports "ok" when all four answered in the browser.
 */

// @ts-check
import { test, expect } from "@playwright/test";

test("an island loads its split chunk, module worker, Wasm and glue", async ({ page }) => {
  /** @type {string[]} */
  const errors = [];
  page.on("pageerror", (err) => errors.push(err.message));
  page.on("console", (msg) => {
    if (msg.type() === "error") errors.push(msg.text());
  });

  await page.goto("/companions/index.html");
  await page.waitForSelector('[data-zfb-island="CompanionProbe"][data-zfb-island-mounted]');
  const probe = page.locator("#companion-probe");
  await expect(probe).toHaveText("Companions: idle");
  await probe.click();
  await expect(probe).toHaveText("Companions: ok");
  expect(errors).toEqual([]);
});
