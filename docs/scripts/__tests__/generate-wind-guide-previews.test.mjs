import assert from "node:assert/strict";
import { test } from "node:test";
import {
  WIND_PLAYGROUND_PAGES,
  generateGuidePreviews,
  renderGuidePreviews,
} from "../generate-wind-guide-previews.mjs";

const example = { id: "sample", kind: "positive", scaffoldCss: ".wind-demo { color: red; }" };
const asset = {
  html: '<div class="block">Example</div>\n',
  css: ".block { display: block; }\n",
  head: '<base href="about:srcdoc">',
  config: { wind: { reset: "none", strict: true } },
};
const context = {
  examples: new Map([["guide-test", { examples: [example] }]]),
  assets: new Map([["guide-test/sample", asset]]),
};
const source =
  '## Existing heading\n\n{/* wind-preview: guide-test/sample "Visible result" */}\n{/* wind-preview:end */}\n';

test("guide blocks use exact verified source and native localized controls", () => {
  const rendered = renderGuidePreviews(source, "ja", context);
  assert.ok(rendered.startsWith("## Existing heading\n"));
  assert.ok(rendered.includes(`html={${JSON.stringify(asset.html)}}`));
  assert.ok(rendered.includes(`css={${JSON.stringify(asset.css)}}`));
  assert.ok(rendered.includes(`head={${JSON.stringify(asset.head)}}`));
  assert.match(rendered, /lang="ja" preflight=\{false\}/);
  assert.match(rendered, /この例の設定/);
  assert.equal(renderGuidePreviews(rendered, "ja", context), rendered);
});

test("diagnostic examples are textual and never runnable", () => {
  const negative = {
    ...example,
    kind: "expected-diagnostic",
    expectedDiagnostics: [{ code: "ZW005", severity: "error" }],
  };
  const ctx = { ...context, examples: new Map([["guide-test", { examples: [negative] }]]) };
  const rendered = renderGuidePreviews(source, "en", ctx);
  assert.match(rendered, /ZW005 \(error\)/);
  assert.ok(!rendered.includes("<HtmlPreview"));
  assert.ok(!rendered.includes("<WindPreviewEnhancer"));
});

test("the wind playground reuses preview generation without joining the guide inventory", () => {
  assert.deepEqual(
    [...WIND_PLAYGROUND_PAGES],
    ["docs/src/content/docs/playground/wind.mdx", "docs/src/content/docs-ja/playground/wind.mdx"],
  );
  assert.throws(
    () => generateGuidePreviews(["docs/src/content/docs/playground/design-system.mdx"], true),
    /Expected a wind preview path/,
  );
});

test("missing records and malformed markers fail closed", () => {
  assert.throws(
    () => renderGuidePreviews(source.replace("sample", "missing"), "en", context),
    /Missing guide example/,
  );
  assert.throws(
    () => renderGuidePreviews(source.replace("wind-preview:end", "bad-end"), "en", context),
    /Malformed/,
  );
  assert.throws(
    () => renderGuidePreviews(source.replace('"Visible result"', "invalid"), "en", context),
    /Malformed/,
  );
});
test("operational diagnostic blocks show the actual CSS and bounded source plan", () => {
  const negative = {
    ...example,
    kind: "expected-diagnostic",
    scaffoldCss: "",
    diagnosticStylesheet: "@apply p-4;",
    expectedDiagnostics: [{ code: "ZW009", severity: "error" }],
  };
  const ctx = { ...context, examples: new Map([["guide-test", { examples: [negative] }]]) };
  const cssLesson = renderGuidePreviews(source, "en", ctx);
  assert.match(cssLesson, /```css\n@apply p-4;/);
  assert.ok(!cssLesson.includes("<HtmlPreview"));
  delete negative.diagnosticStylesheet;
  negative.sourceExclusion = "partial";
  negative.expectedDiagnostics = [{ code: "ZW010", severity: "warning" }];
  const sourceLesson = renderGuidePreviews(source, "ja", ctx);
  assert.ok(sourceLesson.includes("--source '*.html' --no-auto-source"));
  assert.match(sourceLesson, /sample.html と excluded.html/);
  assert.match(sourceLesson, /ZW010 \(warning\)/);
  assert.ok(!sourceLesson.includes("<HtmlPreview"));
});
test("an example without demonstration CSS gets no empty disclosure", () => {
  const plain = { ...example, scaffoldCss: "  \n" };
  const ctx = { ...context, examples: new Map([["guide-test", { examples: [plain] }]]) };
  const en = renderGuidePreviews(source, "en", ctx);
  assert.ok(!en.includes("Authored demonstration CSS"));
  assert.ok(en.includes("Configuration for this example"));
  assert.ok(!renderGuidePreviews(source, "ja", ctx).includes("表示用の補助 CSS"));
  assert.equal(renderGuidePreviews(en, "en", ctx), en);
  assert.ok(renderGuidePreviews(source, "en", context).includes("Authored demonstration CSS"));
});
