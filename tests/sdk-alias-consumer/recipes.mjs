import assert from "node:assert/strict";
import { mkdir, readFile, rename, writeFile } from "node:fs/promises";
import { dirname, join } from "node:path";

const kinds = ["note", "tip", "info", "warning", "danger", "caution"];

export async function writeRecipes(root, alias, consumer, parseFencedBlocks) {
  const files = new Map();
  for (const recipe of ["admonitions", "enlargeable-images", "page-transitions"]) {
    const blocks = async (locale) =>
      parseFencedBlocks(
        await readFile(join(root, "docs/src/content", locale, "recipes", recipe + ".mdx"), "utf8"),
      );
    const english = await blocks("docs");
    assert.deepEqual(await blocks("docs-ja"), english, recipe + " fences differ");
    for (const { language, source } of english) {
      const name = language.match(/ title="([^"]+)"$/)?.[1];
      if (!name) continue;
      assert(!files.has(name), "duplicate example " + name);
      files.set(name, source);
    }
  }
  async function put(path, text) {
    const file = join(consumer, path);
    await mkdir(dirname(file), { recursive: true });
    await writeFile(file, text);
  }
  function example(name) {
    assert(files.has(name), "missing example " + name);
    return files.get(name);
  }
  for (const path of [
    "zfb.config.ts",
    "mdx-components.tsx",
    "components/admonitions.tsx",
    "components/details.tsx",
    "components/enlargeable-img.tsx",
    "components/image-lightbox.tsx",
    "public/admonitions.css",
    "public/zoom.css",
    "public/zoom.js",
  ])
    await put(path, example(path));
  const page = example("pages/blog/[slug].tsx").replace(
    "</head>",
    '<link rel="stylesheet" href="/admonitions.css" /></head>',
  );
  await put("pages/blog/[slug].tsx", page);
  // Mount both documented alternatives in one build, changing only the local module path.
  await put("components/zoom-controls.tsx", example("components/zoom-controls.tsx (A)"));
  await put("components/island-controls.tsx", example("components/zoom-controls.tsx (B)"));
  await put("pages/island/[slug].tsx", page.replace("/zoom-controls", "/island-controls"));
  await put(
    "public/test.svg",
    '<svg xmlns="http://www.w3.org/2000/svg" width="640" height="320"><rect width="640" height="320" fill="teal"/></svg>',
  );
  // Exercise the actual bilingual transition fences in an otherwise static shell.
  await put("components/Navigation.tsx", example("apps/content/components/Navigation.tsx"));
  await put("styles/global.css", example("apps/content/styles/global.css"));
  for (const slug of ["first", "second"]) {
    await put(
      "pages/" + slug + ".tsx",
      `import { Island } from "@takazudo/zfb";
import { ClientRouter } from "@takazudo/zfb-runtime";
import Navigation from "../components/Navigation";
export default function Page() {
  return <html lang="en">
    <head><title>${slug}</title><meta name="zfb-traversal-recovery" content="guaranteed" /><ClientRouter fallback="swap" /></head>
    <body>
      <a class="brand" href="/first/"><img alt="Home" src="/test.svg" /></a>
      <main tabindex={-1}><h1>${slug}</h1><a href="/second/">Next</a></main>
      <Island persist="navigation"><Navigation /></Island>
    </body>
  </html>;
}`,
    );
  }
  const directives = [...kinds, "details"].flatMap((kind) =>
    ["[Title]", ""].map((label) => ":::" + kind + label + "\n\n" + kind + " body\n\n:::"),
  );
  for (const ext of ["md", "mdx"]) {
    await put(
      "content/blog/probe-" + ext + "." + ext,
      [
        "---\ntitle: Probe\n---",
        '![Sunset](/test.svg "Evening")',
        'Before ![Plain](/test.svg "no-enlarge") after',
        "Inline ![Photo](/test.svg) here",
        ...directives,
      ].join("\n\n") + "\n",
    );
  }
  // Reuse the packed install after the alias server stops, without its ambient shim.
  const tsconfig = JSON.parse(await readFile(join(alias, "tsconfig.json"), "utf8"));
  tsconfig.compilerOptions.jsxImportSource = "@takazudo/zfb/zudo-react";
  tsconfig.include = ["**/*.ts", "**/*.tsx"];
  await put("tsconfig.json", JSON.stringify(tsconfig));
  await put("package.json", await readFile(join(alias, "package.json")));
  await rename(join(alias, "node_modules"), join(consumer, "node_modules"));
}

export async function verifyRecipes(browser, origin, consumer) {
  const page = await browser.newPage();
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message));
  page.on("console", (message) => {
    if (message.type() === "error") errors.push(message.text());
  });
  for (const route of ["blog/probe-md", "island/probe-mdx"]) {
    const html = await readFile(join(consumer, "dist", route, "index.html"), "utf8");
    assert.match(html, /<p><span class="zd-enlargeable"/);
    assert.equal((await page.goto(origin + "/" + route + "/"))?.status(), 200);
    assert(
      await page.locator('link[href="/admonitions.css"]').evaluate((link) => Boolean(link.sheet)),
    );
    for (const kind of kinds) {
      const pair = page.locator('[data-kind="' + kind + '"]');
      assert.deepEqual(await pair.locator(".admonition-title").allTextContents(), ["Title"]);
      assert.deepEqual(await pair.locator(".admonition-body").allTextContents(), [
        kind + " body",
        kind + " body",
      ]);
    }
    const summaries = page.locator("details summary");
    assert.deepEqual(await summaries.allTextContents(), ["Title", "Details"]);
    await summaries.last().press("Enter");
    assert.equal(await page.locator("details[open]").count(), 1);
    assert.equal(await page.locator("p > img[alt=Plain]:not([title])").count(), 1);
    assert.equal(await page.locator("p > .zd-enlargeable").count(), 2);
    const button = page.getByRole("button", { name: "Enlarge image: Sunset" });
    const box = page.locator(".zd-enlargeable").first();
    assert.equal(await box.locator('img[src="/test.svg"][alt=Sunset][title=Evening]').count(), 1);
    if (route.startsWith("blog/")) {
      assert.equal(await page.locator("[data-zfb-island]").count(), 0);
      for (const value of ["true", "false"]) {
        await button.press("Enter");
        assert.equal(await box.getAttribute("data-enlarged"), value);
        assert.equal(await button.getAttribute("aria-pressed"), value);
      }
    } else {
      await page
        .locator('[data-zfb-island="ImageLightbox"][data-zfb-island-mounted]')
        .waitFor({ state: "attached" });
      const dialog = page.getByRole("dialog");
      await button.press("Enter");
      await dialog.locator("img[alt=Sunset][title=Evening]").waitFor();
      await page.keyboard.press("Escape");
      await dialog.waitFor({ state: "hidden" });
      await button.click();
      await dialog.getByRole("button", { name: "Close" }).click();
      await dialog.waitFor({ state: "hidden" });
    }
  }
  assert.equal((await page.goto(origin + "/first/"))?.status(), 200);
  await page.locator('[data-zfb-island="Navigation"][data-zfb-island-mounted]').waitFor({
    state: "attached",
  });
  const logo = await page.locator(".brand img").elementHandle();
  const outgoing = await page.locator("main").elementHandle();
  await page.getByRole("link", { name: "Next" }).press("Enter");
  await page.locator("main.arrive:focus").waitFor();
  assert.equal(await page.title(), "second");
  assert.equal(await page.locator("main h1").textContent(), "second");
  assert(await outgoing.evaluate((el) => !el.isConnected));
  assert.equal(new URL(page.url()).pathname, "/second/");
  assert(await logo.evaluate((el) => el === document.querySelector(".brand img")));
  assert.equal(
    await page.locator("main").evaluate((el) => getComputedStyle(el).animationName),
    "enter",
  );
  assert.deepEqual(errors, []);
}
