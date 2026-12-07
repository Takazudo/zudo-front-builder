import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import {
  auditBuiltIslandPage,
  auditJaSources,
  pageFragmentModel,
} from "../audit-ja-island-fragments.mjs";

const DOCS_JA = join(dirname(fileURLToPath(import.meta.url)), "../../src/content/docs-ja");

test("a renamed heading keeps the old id as a compat pair and rejects links to it", () => {
  const root = mkdtempSync(join(tmpdir(), "ja-island-fragments-"));
  try {
    const page = join(root, "islands.mdx");
    writeFileSync(
      page,
      [
        "---",
        "title: Islands",
        "---",
        "",
        '<a id="島とは何か"></a>',
        "## Island とは",
        "",
        "[current](#island-とは)",
        "",
      ].join("\n"),
    );
    writeFileSync(join(root, "routing.mdx"), "[old](./islands.mdx#島とは何か)\n");
    const model = pageFragmentModel(readFileSync(page, "utf8"));
    assert.deepEqual(
      model.pairs.map(({ oldId, newId }) => ({ oldId, newId })),
      [{ oldId: "島とは何か", newId: "island-とは" }],
    );
    const result = auditJaSources(root);
    assert.equal(result.findings.length, 1);
    assert.equal(result.findings[0]?.type, "stale-fragment");
    assert.match(result.findings[0]?.detail ?? "", /island-とは/);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("historical anchors that are not the current heading stay linkable", () => {
  const root = mkdtempSync(join(tmpdir(), "ja-island-historical-"));
  try {
    writeFileSync(
      join(root, "index.mdx"),
      ['<a id="コンポーネントと島"></a>', "", "See [components](#コンポーネントと島).", ""].join(
        "\n",
      ),
    );
    const result = auditJaSources(root);
    assert.deepEqual(result.findings, []);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("built HTML accepts the new heading id, the old fragment, and current TOC links", () => {
  const html = `
    <nav data-zd-toc><a href="#island-とは">Island とは</a></nav>
    <nav data-zd-mobile-toc><a href="#island-とは">Island とは</a></nav>
    <a id="島とは何か"></a>
    <h2 id="island-とは">Island とは</h2>
  `;
  const findings = auditBuiltIslandPage(html, {
    pairs: [{ oldId: "島とは何か", newId: "island-とは" }],
    tocSlugs: ["island-とは"],
  });
  assert.deepEqual(findings, []);
});

test("built HTML rejects a TOC link that still uses the compatibility id", () => {
  const html = `
    <nav data-zd-toc><a href="#島とは何か">Island とは</a></nav>
    <a id="島とは何か"></a>
    <h2 id="island-とは">Island とは</h2>
  `;
  const findings = auditBuiltIslandPage(html, {
    pairs: [{ oldId: "島とは何か", newId: "island-とは" }],
    tocSlugs: ["island-とは"],
  });
  assert.ok(findings.some((finding) => finding.type === "toc-uses-compat-id"));
  assert.ok(findings.some((finding) => finding.type === "toc-missing-fragment"));
});

test("built HTML rejects duplicate ids and a missing compatibility fragment", () => {
  const html = `<h2 id="island-とは">Island とは</h2><h3 id="island-とは">again</h3>`;
  const findings = auditBuiltIslandPage(html, {
    pairs: [{ oldId: "島とは何か", newId: "island-とは" }],
    tocSlugs: [],
  });
  assert.ok(findings.some((finding) => finding.type === "duplicate-built-id"));
  assert.ok(findings.some((finding) => finding.type === "missing-compat-id"));
});

test("published JA docs do not link at a renamed Island fragment", () => {
  const result = auditJaSources(DOCS_JA);
  assert.deepEqual(
    result.findings,
    [],
    result.findings
      .map((finding) => `${finding.type} ${finding.file} ${finding.detail}`)
      .join("\n"),
  );
  const islands = [...result.models.entries()].find(([file]) =>
    file.endsWith("/components-interactivity/islands.mdx"),
  );
  assert.ok(islands);
  assert.ok(
    islands[1].pairs.some((pair) => pair.oldId === "島とは何か" && pair.newId === "island-とは"),
  );
});
