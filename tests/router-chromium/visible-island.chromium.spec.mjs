// Level-4: scheduleHydrate("visible") from the built zfb runtime in real Chromium.
// An empty island is a zero-height box; when it is the last element of <body>
// and the page height has a fraction below 0.5 px, it sits a fraction of a pixel
// below the fully scrolled viewport (#5267). IntersectionObserver geometry is
// what decides this, so only a real layout engine can check it.
import { test, expect } from "@playwright/test";

// Content heights from the issue's table: the fractions below 0.5 px are the
// ones that never started before the fix.
for (const height of ["2000", "2000.2", "2000.36", "2000.5", "2000.8"]) {
  test(`empty visible island after ${height}px of content starts once scrolled to the end`, async ({
    page,
  }) => {
    await page.setViewportSize({ width: 1280, height: 720 });
    await page.goto(`/visible-island-end.html?h=${height}`);
    await page.waitForFunction(() => window.__ready === true);

    const island = page.locator("#island");
    expect(await island.evaluate((el) => el.getBoundingClientRect().height)).toBe(0);
    // Not started before the reader scrolls: the island is far below the fold.
    expect(await island.getAttribute("data-started")).toBeNull();

    await page.evaluate(() => window.scrollTo(0, document.documentElement.scrollHeight));
    await page.waitForFunction(
      () => window.scrollY + window.innerHeight >= document.documentElement.scrollHeight - 1,
    );

    await expect(island).toHaveAttribute("data-started", "", { timeout: 3000 });
  });
}
