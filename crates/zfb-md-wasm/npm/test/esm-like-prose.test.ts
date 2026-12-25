// Pins the documented difference for a paragraph that starts with `export `
// but is not JavaScript (zfb#5304): `compile` carries zfb-content's compiler
// check and reports it, while the render and parse paths keep it as text.
import { describe, it, expect } from "vite-plus/test";

import { compile, parseToAst, renderHtml } from "../dist/index.js";
import * as parseEntry from "../dist/parse.js";
import * as renderEntry from "../dist/render.js";

const SOURCE = "export your data as CSV.\n\n- a\n";
const PROSE = "export your data as CSV.";

function collectText(node: unknown, out: string[] = []): string[] {
  if (node && typeof node === "object") {
    const record = node as { type?: unknown; value?: unknown; children?: unknown };
    if (record.type === "text" && typeof record.value === "string") out.push(record.value);
    if (Array.isArray(record.children)) {
      for (const child of record.children) collectText(child, out);
    }
  }
  return out;
}

describe("prose that starts with `export ` (zfb#5304)", () => {
  it("compile reports zfb:mdx-esm instead of dropping the paragraph", async () => {
    const out = await compile(SOURCE, { filename: "post.mdx" });
    expect(out.code).toBeNull();
    expect(out.diagnostics).toHaveLength(1);
    const [diagnostic] = out.diagnostics;
    expect(diagnostic.severity).toBe("error");
    expect(diagnostic.message).toContain("(zfb:mdx-esm)");
  });

  for (const [label, render] of [
    ["index", renderHtml],
    ["render entry", renderEntry.renderHtml],
  ] as const) {
    it(`renderHtml (${label}, mdx) keeps the paragraph as text`, async () => {
      const out = await render(SOURCE, { filename: "post.mdx" });
      expect(out.diagnostics).toEqual([]);
      // Same output as a paragraph that does not start with a keyword.
      const control = await render(SOURCE.replace(PROSE, "Plain prose."), {
        filename: "post.mdx",
      });
      expect(control.html).toContain("<p>Plain prose.</p>");
      expect(out.html).toBe(control.html?.replace("Plain prose.", PROSE));
    });
  }

  for (const [label, parse] of [
    ["index", parseToAst],
    ["parse entry", parseEntry.parseToAst],
  ] as const) {
    it(`parseToAst (${label}, mdx) keeps the paragraph as text`, async () => {
      const out = await parse(SOURCE, { filename: "post.mdx" });
      expect(out.diagnostics).toEqual([]);
      const root = out.ast as { children: { type: string }[] };
      expect(root.children.map((child) => child.type)).toEqual(["paragraph", "list"]);
      expect(collectText(root.children[0])).toEqual([PROSE]);
    });
  }

  // #5353: a real statement is module code, so the HTML leaves it out.
  for (const [label, render] of [
    ["index", renderHtml],
    ["render entry", renderEntry.renderHtml],
  ] as const) {
    it(`renderHtml (${label}, mdx) leaves a real export statement out`, async () => {
      const out = await render("export const x = 1;\n\n# Hi\n", { dialect: "mdx" });
      expect(out.diagnostics).toEqual([]);
      expect(out.html).toBe("<h1>Hi</h1>");
    });
  }
});
