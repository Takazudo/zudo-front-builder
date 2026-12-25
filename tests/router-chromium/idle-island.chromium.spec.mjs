// Level-4: scheduleHydrate("idle") from the built zfb runtime in real Chromium.
// requestIdleCallback without a timeout never runs while every frame is busy, so
// an idle island on such a page never started (#5349). Only a real browser's
// frame scheduler can show whether an idle period ever comes.
import { test, expect } from "@playwright/test";

test("idle island starts within about 2 s when every frame is busy", async ({ page }) => {
  await page.goto("/idle-island-busy.html");
  await page.waitForFunction(() => window.__ready === true);

  await expect(page.locator("#island")).toHaveAttribute("data-started", "", { timeout: 4000 });
  const startedAfterMs = await page.evaluate(() => window.__startedAfterMs);
  expect(startedAfterMs).toBeLessThan(3000);
});
