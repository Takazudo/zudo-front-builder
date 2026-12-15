import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { expect, test } from "@playwright/test";
import { contrastRatioSrgb } from "./srgb-contrast.mjs";

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const BASE_PATH = normalizeBase(process.env.WIND_DOCS_BASE ?? "/");
const PREVIEW_PORT = Number.parseInt(process.env.WIND_DOCS_PREVIEW_PORT ?? "4333", 10);
const PREVIEW_ORIGIN = `http://127.0.0.1:${PREVIEW_PORT}`;
const PREVIEW_MARKER = '[data-zfb-island="HtmlPreviewWrapperInner"]';

function normalizeBase(value) {
  if (value === "" || value === "/") return "/";
  const segments = value.replace(/^\/+|\/+$/g, "").split("/");
  if (
    segments.some((segment) => !segment || segment === "." || segment === "..") ||
    segments.some((segment) => !/^[A-Za-z0-9._~-]+$/.test(segment))
  ) {
    throw new Error(`WIND_DOCS_BASE must be a local URL path, received ${JSON.stringify(value)}`);
  }
  return `/${segments.join("/")}/`;
}

function publicPath(path) {
  return `${BASE_PATH}${path.replace(/^\/+/, "")}`;
}

const LOCALES = [
  {
    id: "en",
    segment: "",
    mobile: "Mobile",
    tablet: "Tablet",
    full: "Full",
    viewport: "Viewport size",
    dark: "Dark",
    headings: [
      "line-clamp",
      "focus-ring",
      "container-width",
      "container-width-fluid",
      "container-width-limits",
      "container-width-named-query",
    ],
    utilityHrefs: [
      "docs/zudo-wind/utilities/line-clamp/",
      "docs/zudo-wind/utilities/ring/",
      "docs/zudo-wind/utilities/container/",
    ],
  },
  {
    id: "ja",
    segment: "ja/",
    mobile: "モバイル",
    tablet: "タブレット",
    full: "フル",
    viewport: "ビューポートサイズ",
    dark: "ダーク",
    headings: [
      "line-clamp",
      "focus-ring",
      "container-の幅",
      "container-の幅-fluid",
      "container-の幅-limits",
      "container-の幅-named-query",
    ],
    utilityHrefs: [
      "ja/docs/zudo-wind/utilities/line-clamp/",
      "ja/docs/zudo-wind/utilities/ring/",
      "ja/docs/zudo-wind/utilities/container/",
    ],
  },
];

const EXAMPLES = [
  { family: "line-clamp", id: "summary" },
  { family: "ring", id: "focus-halo" },
  { family: "container", id: "fluid" },
  { family: "container", id: "limits" },
  { family: "container", id: "named-query" },
];

function assetCss(example) {
  return readFileSync(
    join(REPO_ROOT, "docs/public/wind-examples", example.family, `${example.id}.css`),
    "utf8",
  );
}

function pageUrl(locale) {
  return `${PREVIEW_ORIGIN}${publicPath(`${locale.segment}docs/playground/wind/`)}`;
}

function collectPageErrors(page) {
  const errors = [];
  page.on("console", (message) => {
    if (message.type() === "error") errors.push(`console: ${message.text()}`);
  });
  page.on("pageerror", (error) => errors.push(`pageerror: ${error.message}`));
  page.on("requestfailed", (request) => {
    errors.push(`request failed: ${request.url()} (${request.failure()?.errorText ?? "unknown"})`);
  });
  page.on("response", (response) => {
    if (response.url().startsWith("http://127.0.0.1:") && response.status() >= 400) {
      errors.push(`HTTP ${response.status()}: ${response.url()}`);
    }
  });
  return errors;
}

async function openPlayground(page, locale) {
  await page.goto(pageUrl(locale), { waitUntil: "networkidle" });
  await expect(page.locator("html")).toHaveAttribute("lang", locale.id);
  await expect(page.locator("iframe")).toHaveCount(EXAMPLES.length);
  for (let index = 0; index < EXAMPLES.length; index += 1) {
    await page.locator("iframe").nth(index).scrollIntoViewIfNeeded();
    await expect(page.locator(PREVIEW_MARKER).nth(index)).toHaveAttribute(
      "data-zfb-island-mounted",
      "",
    );
  }
}

function previewRoot(page, index) {
  return page.locator("iframe").nth(index).locator("xpath=../../..");
}

async function frameAt(page, index) {
  const locator = page.locator("iframe").nth(index);
  const element = await locator.elementHandle();
  assert.ok(element, `preview iframe ${index + 1} is missing`);
  const frame = await element.contentFrame();
  assert.ok(frame, `preview iframe ${index + 1} has no browsing context`);
  await frame.waitForLoadState("domcontentloaded");
  return { locator, frame };
}

async function choosePreset(preview, label) {
  const button = preview.getByRole("button", { name: label, exact: true });
  await button.click();
  await expect(button).toHaveAttribute("aria-pressed", "true");
  return button;
}

async function previewFrameWidth(page, index) {
  return page
    .locator(".resize-x")
    .nth(index)
    .evaluate((element) => element.clientWidth);
}

async function readStyle(frame, selector, properties) {
  return frame.evaluate(
    ({ selector: target, properties: names }) => {
      const element = document.querySelector(target);
      if (!element) throw new Error(`Missing preview element: ${target}`);
      const style = getComputedStyle(element);
      return Object.fromEntries(
        names.map((name) => [
          name,
          name.startsWith("--") ? style.getPropertyValue(name).trim() : style[name],
        ]),
      );
    },
    { selector, properties },
  );
}

async function readTheme(page) {
  return page.evaluate(() => {
    const probe = document.createElement("div");
    probe.setAttribute("aria-hidden", "true");
    probe.style.cssText =
      "position:fixed;visibility:hidden;pointer-events:none;color:var(--color-fg);background-color:var(--color-bg)";
    document.body.append(probe);
    try {
      const styles = getComputedStyle(probe);
      const canvas = document.createElement("canvas");
      canvas.width = 1;
      canvas.height = 1;
      const context = canvas.getContext("2d", { colorSpace: "srgb" });
      if (!context) throw new Error("sRGB canvas context is unavailable");
      const sample = (color) => {
        context.clearRect(0, 0, 1, 1);
        context.fillStyle = color;
        context.fillRect(0, 0, 1, 1);
        return Array.from(context.getImageData(0, 0, 1, 1).data);
      };
      return {
        backgroundSrgb: sample(styles.backgroundColor),
        foregroundSrgb: sample(styles.color),
        theme: document.documentElement.getAttribute("data-theme"),
      };
    } finally {
      probe.remove();
    }
  });
}

async function chooseScheme(page, name) {
  const toggle = page.locator("[data-zd-theme-menu]:visible > button").first();
  await expect(toggle).toBeVisible();
  await toggle.click();
  const dialog = page.getByRole("dialog");
  const option = dialog.getByRole("radio", { name, exact: true });
  await option.click();
  await expect(option).toHaveAttribute("aria-checked", "true");
  await page.keyboard.press("Escape");
  await expect(dialog).toBeHidden();
}

for (const locale of LOCALES) {
  test(`${locale.id} wind playground keeps compiled samples isolated and controllable`, async ({
    page,
  }) => {
    const errors = collectPageErrors(page);
    await page.setViewportSize({ width: 1440, height: 1000 });
    await openPlayground(page, locale);

    const main = page.locator("main");
    await expect(main).toContainText("0.0.0");
    await expect(main).toContainText(
      "5abd42de5a9602b6fe1bcf2d83159a405eb620076aa2f79747b64d29f08b6dfa",
    );
    await expect(main).toContainText("9.0.1");
    await expect(main).toContainText(
      locale.id === "ja" ? "モバイルより狭い" : "narrower than Mobile",
    );
    await expect(main).toContainText(
      locale.id === "ja" ? "768px には届きません" : "does not reach 768px",
    );
    await expect(main).toContainText(locale.id === "ja" ? "240px 未満" : "below 240px");
    await expect(main).toContainText("line-clamp/summary");
    await expect(main).toContainText("ring/focus-halo");
    await expect(main).toContainText("240px");
    for (const heading of locale.headings) {
      const anchor = page.locator(`[id="${heading}"]`);
      await expect(anchor).toBeVisible();
      await expect(anchor).toHaveAttribute("id", heading);
    }
    for (const href of locale.utilityHrefs) {
      await expect(page.locator(`main a[href="${publicPath(href)}"]`)).toHaveCount(1);
    }

    for (let index = 0; index < EXAMPLES.length; index += 1) {
      const { locator, frame } = await frameAt(page, index);
      await expect(locator).toHaveAttribute("sandbox", "allow-same-origin");
      const inspected = await frame.evaluate(() => ({
        hasLinkedStylesheet: Boolean(document.head.querySelector('link[rel="stylesheet"]')),
        htmlTheme: document.documentElement.getAttribute("data-theme"),
        scriptCount: document.querySelectorAll("script").length,
        styleCount: document.head.querySelectorAll("style").length,
        styleText: document.head.querySelector("style")?.textContent ?? "",
      }));
      assert.equal(inspected.hasLinkedStylesheet, false);
      assert.equal(inspected.htmlTheme, null);
      assert.equal(inspected.scriptCount, 0);
      assert.equal(inspected.styleCount, 1);
      assert.equal(inspected.styleText, assetCss(EXAMPLES[index]));
    }

    const lineClamp = previewRoot(page, 0);
    const lineFrame = (await frameAt(page, 0)).frame;
    await choosePreset(lineClamp, locale.mobile);
    await expect.poll(() => previewFrameWidth(page, 0)).toBe(320);
    const narrowClamp = await readStyle(lineFrame, "p", ["webkitLineClamp"]);
    const narrowThird = await readStyle(lineFrame, "p:nth-of-type(2)", ["webkitLineClamp"]);
    assert.equal(narrowClamp.webkitLineClamp, "2");
    assert.equal(narrowThird.webkitLineClamp, "3");
    const narrowBox = await lineFrame.evaluate(() => {
      const paragraph = document.querySelector("p");
      const style = getComputedStyle(paragraph);
      return {
        clientHeight: paragraph.clientHeight,
        lineHeight: Number.parseFloat(style.lineHeight),
      };
    });
    assert.ok(narrowBox.lineHeight > 0);
    assert.ok(narrowBox.clientHeight <= narrowBox.lineHeight * 2 + 1);

    await choosePreset(lineClamp, locale.tablet);
    await expect.poll(() => previewFrameWidth(page, 0)).toBe(768);
    const wideClamp = await readStyle(lineFrame, "p", ["webkitLineClamp", "display", "overflow"]);
    const wideThird = await readStyle(lineFrame, "p:nth-of-type(2)", ["webkitLineClamp"]);
    assert.equal(wideClamp.webkitLineClamp, "none");
    assert.equal(wideClamp.display, "block");
    assert.equal(wideClamp.overflow, "visible");
    assert.equal(wideThird.webkitLineClamp, "3");
    const released = await lineFrame.evaluate(() => document.querySelector("p").clientHeight);
    assert.ok(released > narrowBox.clientHeight);

    const ringFrame = (await frameAt(page, 1)).frame;
    const resting = await readStyle(ringFrame, "button", ["boxShadow"]);
    await ringFrame.evaluate(() => {
      document.querySelector("button").focus();
    });
    const focused = await readStyle(ringFrame, "button", [
      "--zw-ring-width",
      "--zw-ring-offset-width",
      "boxShadow",
    ]);
    assert.equal(focused["--zw-ring-width"], "2px");
    assert.equal(focused["--zw-ring-offset-width"], "2px");
    assert.notEqual(focused.boxShadow, resting.boxShadow);
    const cleared = await ringFrame.evaluate(() => {
      const cancel = document.querySelectorAll("button")[1];
      cancel.focus();
      const style = getComputedStyle(cancel);
      return {
        offset: style.getPropertyValue("--zw-ring-offset-width").trim(),
        width: style.getPropertyValue("--zw-ring-width").trim(),
      };
    });
    assert.equal(cleared.width, "0px");
    assert.equal(cleared.offset, "0px");

    const fluid = previewRoot(page, 2);
    const fluidFrame = (await frameAt(page, 2)).frame;
    await choosePreset(fluid, locale.mobile);
    await expect.poll(() => previewFrameWidth(page, 2)).toBe(320);
    const fluidAtMobile = await readStyle(fluidFrame, ".wind-demo-bar", ["maxWidth", "width"]);
    const fluidMargin = await fluidFrame.evaluate(() => getComputedStyle(document.body).margin);
    assert.equal(fluidMargin, "8px");
    assert.equal(fluidAtMobile.maxWidth, "none");
    assert.equal(fluidAtMobile.width, "304px");

    const limits = previewRoot(page, 3);
    const limitsFrame = (await frameAt(page, 3)).frame;
    await choosePreset(limits, locale.mobile);
    const belowMd = await readStyle(limitsFrame, ".wind-demo-bar", ["maxWidth"]);
    assert.equal(belowMd.maxWidth, "none");
    await choosePreset(limits, locale.tablet);
    await expect.poll(() => previewFrameWidth(page, 3)).toBe(768);
    const atMd = await readStyle(limitsFrame, ".wind-demo-bar", ["maxWidth", "marginLeft"]);
    assert.equal(atMd.maxWidth, "768px");
    assert.equal(atMd.marginLeft, "0px");

    await choosePreset(limits, locale.full);
    const fullWidth = await previewFrameWidth(page, 3);
    assert.ok(fullWidth >= 1024, `full preview at 1440px is ${fullWidth}px`);
    const atLg = await readStyle(limitsFrame, ".wind-demo-bar", ["maxWidth", "marginLeft"]);
    assert.equal(atLg.maxWidth, "1024px");
    assert.notEqual(atLg.marginLeft, "0px");

    const named = previewRoot(page, 4);
    const namedFrame = (await frameAt(page, 4)).frame;
    await choosePreset(named, locale.mobile);
    await expect.poll(() => previewFrameWidth(page, 4)).toBe(320);
    const painted = await readStyle(namedFrame, ".wind-demo-types div span", ["backgroundColor"]);
    const sibling = await readStyle(namedFrame, ".wind-demo-types div:nth-child(2) span", [
      "backgroundColor",
    ]);
    assert.equal(painted.backgroundColor, "rgb(30, 64, 175)");
    assert.equal(sibling.backgroundColor, "rgb(226, 232, 240)");

    const resizeBox = page.locator(".resize-x").nth(4);
    assert.equal(await resizeBox.evaluate((el) => getComputedStyle(el).resize), "horizontal");
    // A long scripted drag on Chromium's native CSS resize grip does not return
    // the following mouse event. The grip writes this same inline width; a
    // short drag measured separately left the frame at 183px. Require the
    // written width to stick, which is the width a completed drag leaves behind.
    const narrowed = await resizeBox.evaluate(async (el) => {
      el.style.width = "200px";
      await new Promise((resolve) => {
        requestAnimationFrame(() => requestAnimationFrame(resolve));
      });
      return { width: el.style.width, client: el.clientWidth };
    });
    assert.equal(narrowed.width, "200px");
    assert.ok(narrowed.client < 240, `named preview stayed ${narrowed.client}px`);
    assert.equal(page.viewportSize()?.width, 1440);
    const unpainted = await readStyle(namedFrame, ".wind-demo-types div span", ["backgroundColor"]);
    assert.equal(unpainted.backgroundColor, "rgb(226, 232, 240)");

    const mobileButton = lineClamp.getByRole("button", { name: locale.mobile, exact: true });
    await mobileButton.focus();
    await expect(mobileButton).toBeFocused();
    const bounds = await mobileButton.boundingBox();
    assert.ok(bounds && bounds.width >= 44 && bounds.height >= 44);
    await page.keyboard.press("Enter");
    await expect(mobileButton).toHaveAttribute("aria-pressed", "true");

    const light = await readTheme(page);
    assert.notEqual(light.theme, "dark");
    assert.ok(contrastRatioSrgb(light.foregroundSrgb, light.backgroundSrgb) >= 4.5);
    const previewColor = await lineFrame.evaluate(
      () => getComputedStyle(document.querySelector(".wind-demo")).color,
    );
    await chooseScheme(page, locale.dark);
    await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
    const dark = await readTheme(page);
    assert.equal(dark.theme, "dark");
    assert.notDeepEqual(dark.backgroundSrgb, light.backgroundSrgb);
    assert.ok(contrastRatioSrgb(dark.foregroundSrgb, dark.backgroundSrgb) >= 4.5);
    assert.equal(
      await lineFrame.evaluate(() => getComputedStyle(document.querySelector(".wind-demo")).color),
      previewColor,
    );
    assert.equal(
      await lineFrame.evaluate(() => document.documentElement.getAttribute("data-theme")),
      null,
    );

    const marker = await page.evaluate(() => (window.__windPlaygroundMarker = Math.random()));
    const indexHref = publicPath(`${locale.segment}docs/playground`);
    const crumb = page.locator(`main a[href="${indexHref}"], main a[href="${indexHref}/"]`).first();
    await crumb.scrollIntoViewIfNeeded();
    await crumb.click();
    await expect(page).toHaveURL(new RegExp(`${locale.segment}docs/playground/?$`));
    const windHref = publicPath(`${locale.segment}docs/playground/wind`);
    const returnLink = page
      .locator(`main a[href="${windHref}"], main a[href="${windHref}/"]`)
      .first();
    await returnLink.click();
    await expect(page).toHaveURL(new RegExp(`${locale.segment}docs/playground/wind/?$`));
    assert.equal(await page.evaluate(() => window.__windPlaygroundMarker), marker);
    await expect(page.locator("iframe")).toHaveCount(EXAMPLES.length);
    await page.locator("iframe").first().scrollIntoViewIfNeeded();
    await expect(page.locator(PREVIEW_MARKER).first()).toHaveAttribute(
      "data-zfb-island-mounted",
      "",
    );
    const remounted = await frameAt(page, 0);
    assert.equal(
      (await remounted.frame.evaluate(() => document.head.querySelector("style")?.textContent)) ??
        "",
      assetCss(EXAMPLES[0]),
    );

    await page.setViewportSize({ width: 390, height: 844 });
    await expect
      .poll(() => page.evaluate(() => document.documentElement.scrollWidth))
      .toBeLessThanOrEqual(391);
    const code = page.locator(".zd-html-preview-code pre").first();
    await code.scrollIntoViewIfNeeded();
    const codeScrolls = await code.evaluate((element) => element.scrollWidth > element.clientWidth);
    const wrapped = await code.evaluate((element) => getComputedStyle(element).whiteSpace);
    assert.ok(codeScrolls || wrapped.includes("pre-wrap") || wrapped === "normal");
    await expect
      .poll(() => page.evaluate(() => document.documentElement.scrollWidth))
      .toBeLessThanOrEqual(391);

    assert.deepEqual(errors, []);
  });

  test(`${locale.id} wind playground presets respond to a touch tap at 390px`, async ({
    browser,
  }) => {
    const context = await browser.newContext({
      hasTouch: true,
      viewport: { width: 390, height: 844 },
    });
    const page = await context.newPage();
    const errors = collectPageErrors(page);
    try {
      await openPlayground(page, locale);
      await expect
        .poll(() => page.evaluate(() => document.documentElement.scrollWidth))
        .toBeLessThanOrEqual(391);
      const button = previewRoot(page, 0).getByRole("button", { name: locale.mobile, exact: true });
      const bounds = await button.boundingBox();
      assert.ok(bounds && bounds.width >= 44 && bounds.height >= 44);
      await button.tap();
      await expect(button).toHaveAttribute("aria-pressed", "true");
      await expect(page.locator(".resize-x").nth(0)).toHaveAttribute("style", /width:\s*320px/);
      const used = await previewFrameWidth(page, 0);
      assert.ok(used <= 320 && used >= 240, `narrow preview used width ${used}`);
      assert.deepEqual(errors, []);
    } finally {
      await context.close();
    }
  });
}
