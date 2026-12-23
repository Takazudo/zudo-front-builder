import { test, expect } from "@playwright/test";
import { mkdirSync } from "node:fs";
import { join } from "node:path";

const prefix = process.env.WIND_DOCS_BASE ?? "/";
const route = (slug, ja = false) => `${prefix}${ja ? "ja/" : ""}docs/${slug}`;

for (const width of [1440, 390]) {
  for (const ja of [false, true]) {
    test(`workflow navigation ${ja ? "JA" : "EN"} ${width}`, async ({ page, request }) => {
      await page.setViewportSize({ width, height: 950 });
      const failures = [];
      page.on("pageerror", (error) => failures.push(error.message));
      await page.goto(route("build-with-zfb", ja));
      await expect(page.locator("main h1")).toHaveText(ja ? "zfb で作る" : "Build with zfb");
      await expect(
        page.getByRole("navigation", { name: ja ? "パンくずリスト" : "Breadcrumb", exact: true }),
      ).toBeVisible();
      const pages = page
        .locator(`main a[href="${route("build-with-zfb/pages-routes", ja)}"]`)
        .first();
      await pages.click();
      await expect(page.locator("main h1")).toHaveText(
        ja ? "ページとルーティング" : "Pages & routes",
      );
      await page.goBack();
      await expect(page.locator("main h1")).toHaveText(ja ? "zfb で作る" : "Build with zfb");
      await page.goForward();
      await expect(page.locator("main h1")).toHaveText(
        ja ? "ページとルーティング" : "Pages & routes",
      );
      await page
        .locator(`main a[href="${route("build-with-zfb/pages-routes/routing", ja)}"]`)
        .first()
        .click();
      if (width < 1024) {
        await page.getByRole("button", { name: /Open sidebar|サイドバーを開く/ }).click();
      }
      const sidebar = page.locator(width < 1024 ? "[data-zd-mobile-sidebar]" : "#desktop-sidebar");
      // Build owns Routing. The current chapter stays open and Architecture does not.
      await expect(
        sidebar.locator(`a[href="${route("build-with-zfb/pages-routes", ja)}"]`),
      ).toBeVisible();
      await expect(sidebar.locator(`a[href="${route("build-with-zfb", ja)}"]`)).toHaveCount(1);
      await expect(
        sidebar.locator(`a[href="${route("architecture/fundamentals", ja)}"]`),
      ).toHaveCount(0);
      if (width < 1024) {
        // zudo-doc 17 puts the drawer's languages behind the same Language dialog
        // as the header, so open it before picking the link.
        await sidebar.locator("[data-language-toggle]").click();
        await sidebar.locator(`a[lang="${ja ? "en" : "ja"}"]`).click();
      } else {
        const lang = page.locator("header [data-language-switcher]:visible").first();
        await lang.locator("[data-language-toggle]").click();
        await lang.locator(`a[lang="${ja ? "en" : "ja"}"]`).click();
      }
      await expect(page.locator("html")).toHaveAttribute("lang", ja ? "en" : "ja");
      await expect(page).toHaveURL(
        new RegExp(`${ja ? "" : "/ja"}/docs/build-with-zfb/pages-routes/routing/?$`),
      );

      await page.goto(route("api/cli", ja) + "#zfb-wind");
      await expect(page.locator('[id="zfb-wind"]')).toBeVisible();
      await page.locator("header [data-open-search]:visible").first().click();
      await page.locator("[data-search-input]:visible").fill("zfb wind");
      await expect(page.locator("[data-search-dialog] a[href*='/docs/']").first()).toBeVisible();
      await page
        .locator("[data-search-input]:visible")
        .fill(ja ? "ファイルシステムルーティング" : "file-system routing");
      const moved = page.locator('[data-search-dialog] a[href*="pages-routes/routing"]').first();
      await expect(moved).toBeVisible();
      await moved.click();
      await expect(page).toHaveURL(/pages-routes\/routing\/?$/);

      await page.goto(route("build-with-zfb/deployment", ja));
      await expect(page.locator("main h1")).toHaveText(
        ja ? "デプロイと組み込み" : "Deploy & Embed",
      );
      expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(
        true,
      );
      for (const href of await page
        .locator("main nav a[href]")
        .evaluateAll((links) => links.map((a) => a.getAttribute("href")))) {
        const response = await request.get(href);
        expect(response.status(), href).toBe(200);
      }
      const screenshotDir = process.env.WIND_DOCS_SCREENSHOT_DIR;
      if (screenshotDir) {
        mkdirSync(screenshotDir, { recursive: true });
        await page.screenshot({
          path: join(screenshotDir, `workflow-${ja ? "ja" : "en"}-${width}.png`),
          fullPage: true,
        });
      }
      expect(failures).toEqual([]);
    });
  }
}

test("localized reference, current anchors and discovery retain their contracts", async ({
  page,
  request,
}) => {
  await page.goto(route("architecture/render-artifacts"));
  await expect(page.locator("main h1")).toHaveText("Render Artifacts");
  await page.goto(route("architecture/render-artifacts", true));
  await expect(page.locator("html")).toHaveAttribute("lang", "ja");
  await expect(page.locator("main h1")).toHaveText("レンダーアーティファクト");
  await expect(
    page.getByText("このページはまだ翻訳されていません。原文のまま表示しています。", {
      exact: true,
    }),
  ).toHaveCount(0);
  for (const ja of [false, true]) {
    const anchor = ja ? "現在のエンジン-api" : "current-engine-surfaces";
    await page.goto(route("architecture/engine-vs-framework", ja) + "#" + anchor);
    await expect(page.locator(`[id="${anchor}"]`)).toHaveCount(1);
  }
  const sitemap = await (await request.get(`${prefix}sitemap.xml`)).text();
  const llms = await (await request.get(`${prefix}llms.txt`)).text();
  const jaLlms = await (await request.get(`${prefix}ja/llms.txt`)).text();
  for (const slug of [
    "build-with-zfb",
    "build-with-zfb/deployment",
    "build-with-zfb/pages-routes/routing",
    "recipes/examples",
  ]) {
    expect(sitemap, slug).toContain(`/docs/${slug}`);
    expect(llms, slug).toContain(`/docs/${slug}`);
    expect(jaLlms, slug).toContain(`/ja/docs/${slug}`);
  }
  for (const retired of ["/docs/deploy-embed", "/docs/guides", "/docs/architecture/routing"]) {
    expect(sitemap).not.toContain(retired);
    expect(llms).not.toContain(retired);
    expect(jaLlms).not.toContain(retired.replace("/docs/", "/ja/docs/"));
  }
});

for (const width of [1440, 390]) {
  for (const ja of [false, true]) {
    test(`first site reaches Workers, desktop, and Rust embed ${ja ? "JA" : "EN"} ${width}`, async ({
      page,
    }) => {
      await page.setViewportSize({ width, height: 950 });
      await page.goto(route("getting-started/your-first-site", ja));
      await page
        .locator(
          `main a[href="${route("build-with-zfb/deployment", ja)}"], main a[href="${route("build-with-zfb/deployment", ja)}/"]`,
        )
        .first()
        .click();
      await expect(page.locator("main h1")).toHaveText(
        ja ? "デプロイと組み込み" : "Deploy & Embed",
      );
      await expect(page.locator(ja ? "#配信先を選ぶ" : "#choose-a-destination")).toBeVisible();
      for (const slug of [
        "ssr-and-cloudflare-bindings",
        "desktop-deployment",
        "embed-as-library",
      ]) {
        await page.locator(`main a[href*="deployment/${slug}"]`).first().click();
        await expect(page).toHaveURL(new RegExp(`${slug}/?$`));
        await expect(page.locator("main h1")).not.toBeEmpty();
        await page.goBack();
        await expect(page.locator(ja ? "#配信先を選ぶ" : "#choose-a-destination")).toBeVisible();
      }
    });

    test(`recipes comparison opens a case study ${ja ? "JA" : "EN"} ${width}`, async ({ page }) => {
      await page.setViewportSize({ width, height: 950 });
      await page.goto(route("recipes", ja));
      await expect(
        page.locator(ja ? '[id="小さな実装を取り込む"]' : "#adopt-a-small-implementation"),
      ).toHaveCount(1);
      await expect(
        page.locator(ja ? '[id="完成プロジェクトから選ぶ"]' : "#choose-from-a-finished-project"),
      ).toHaveCount(1);
      await page
        .locator(
          `main a[href="${route("recipes/examples", ja)}"], main a[href="${route("recipes/examples", ja)}/"]`,
        )
        .first()
        .click();
      await expect(
        page.locator(ja ? "#worker-を伴うサンプル" : "#worker-backed-examples"),
      ).toBeVisible();
      await expect(page.locator(ja ? "#静的なサンプル" : "#static-examples")).toBeVisible();
      await expect(
        page.locator(ja ? "#ローカル専用のサンプル" : "#local-only-example"),
      ).toBeVisible();
      await page.locator('main a[href*="recipes/ai-summarizer"]').first().click();
      await expect(page).toHaveURL(/ai-summarizer\/?$/);
      await expect(page.locator("main h1")).not.toBeEmpty();
      await expect(
        page.locator('main a[href*="ssr-and-cloudflare-bindings"]').first(),
      ).toBeVisible();
    });
  }
}
