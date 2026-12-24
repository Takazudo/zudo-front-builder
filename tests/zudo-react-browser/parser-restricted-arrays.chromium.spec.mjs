// @ts-check
import { test, expect } from "@playwright/test";
import { expectNoBrowserErrors, openHeldScenario, releaseScenario } from "./browser-helpers.mjs";

test("arrays next to other children inside select and tr hydrate (#5202)", async ({ page }) => {
  const state = await openHeldScenario(page, "parser-restricted-arrays");
  try {
    const serverHtml = await page.evaluate(() =>
      [0, 1].map(
        (index) =>
          document.querySelector(`#scenario-root > [data-zudo-browser-root="root-${index}"]`)
            ?.innerHTML,
      ),
    );

    await releaseScenario(page, state);
    const roots = await page.evaluate(() =>
      window.__zudoReactBrowser.roots.map((entry) => ({
        mode: entry.mode,
        hasRoot: entry.root !== null,
        diagnostics: entry.diagnostics,
        html: entry.container.innerHTML,
      })),
    );
    expect(roots.map(({ hasRoot, diagnostics }) => ({ hasRoot, diagnostics }))).toEqual([
      { hasRoot: true, diagnostics: [] },
      { hasRoot: true, diagnostics: [] },
      { hasRoot: true, diagnostics: [] },
    ]);
    expect(roots[0].html).toBe(serverHtml[0]);
    expect(roots[1].html).toBe(serverHtml[1]);

    const select = page.locator("#choice");
    await expect(select.locator("option")).toHaveText(["All", "Item a", "Item b"]);
    await select.selectOption("b");
    await expect(page.locator("#choice-value")).toHaveText("b");
    await expect(page.locator("#row").first().locator("td")).toHaveText(["a", "b"]);
    await expect(page.locator("#row").nth(1).locator("td")).toHaveText(["a", "b"]);
    expectNoBrowserErrors(state.errors);
  } finally {
    await releaseScenario(page, state).catch(() => undefined);
    await state.heldModule.remove();
  }
});
