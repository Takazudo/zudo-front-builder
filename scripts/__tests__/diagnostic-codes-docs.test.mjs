// Every diagnostic code in the source has an entry on the diagnostics reference
// page, in English and Japanese, and the page lists no code the source lacks.
// Released binaries print https://zfb.zudolab.dev/docs/api/diagnostics/#zb001,
// so each ZB code must keep its own heading whose generated id is the code.
import { describe, it, expect } from "vite-plus/test";
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { pathToFileURL } from "node:url";

const root = new URL("../../", import.meta.url);
const read = (path) => readFileSync(new URL(path, root), "utf8");

const PAGES = {
  en: "docs/src/content/docs/api/diagnostics.mdx",
  ja: "docs/src/content/docs-ja/api/diagnostics.mdx",
};

// props-transport.ts builds these as `ZR_PROPS_${typeof value}`.toUpperCase().
const DYNAMIC_ZR_CODES = ["ZR_PROPS_BIGINT", "ZR_PROPS_FUNCTION", "ZR_PROPS_SYMBOL"];

const docsRequire = createRequire(new URL("docs/package.json", root));
const { extractAllHeadingIds } = await import(
  pathToFileURL(docsRequire.resolve("@takazudo/zudo-doc/extract-headings")).href
);

function sourceCodes() {
  const zb = [
    ...read("crates/zfb-types/src/build_diagnostics.rs").matchAll(
      /pub const [A-Z_]+: &str = "(ZB\d{3})";/g,
    ),
  ].map((m) => m[1]);
  const zw = [...read("crates/zudo-wind/src/explain.rs").matchAll(/=> "(ZW\d{3})"/g)].map(
    (m) => m[1],
  );
  const files = execFileSync("git", ["ls-files", "packages/zfb/src"], {
    cwd: root,
    encoding: "utf8",
  })
    .split("\n")
    .filter((f) => /\.tsx?$/.test(f) && !/(__tests__|\.test\.|\.d\.ts$)/.test(f));
  const zr = files.flatMap((f) =>
    [...read(f).matchAll(/\bZR_[A-Z][A-Z0-9_]*[A-Z0-9]\b/g)].map((m) => m[0]),
  );
  return {
    ZB: [...new Set(zb)].sort(),
    ZW: [...new Set(zw)].sort(),
    ZR: [...new Set([...zr, ...DYNAMIC_ZR_CODES])].sort(),
  };
}

function pageCodes(text) {
  return {
    ZB: [...text.matchAll(/^## (ZB\d{3})$/gm)].map((m) => m[1]).sort(),
    ZW: [...text.matchAll(/^\| (ZW\d{3}) \|/gm)].map((m) => m[1]).sort(),
    ZR: [...text.matchAll(/^\| (ZR_[A-Z0-9_]+) \|/gm)].map((m) => m[1]).sort(),
  };
}

const WHERE = {
  ZB: "a `## ZBnnn` heading with its own section",
  ZW: "a `| ZWnnn |` row in the ZW table",
  ZR: "a `| ZR_NAME |` row in the ZR table",
};

const source = sourceCodes();

describe("diagnostics reference page", () => {
  it("finds codes in every source", () => {
    expect(source.ZB.length).toBeGreaterThan(30);
    expect(source.ZW.length).toBeGreaterThan(15);
    expect(source.ZR.length).toBeGreaterThan(50);
  });

  for (const [locale, page] of Object.entries(PAGES)) {
    const text = read(page);
    const listed = pageCodes(text);
    for (const kind of ["ZB", "ZW", "ZR"]) {
      it(`${locale}: lists every ${kind} code and no other`, () => {
        const missing = source[kind].filter((c) => !listed[kind].includes(c));
        const extra = listed[kind].filter((c) => !source[kind].includes(c));
        expect(
          { missing, extra },
          `${page}: add ${WHERE[kind]} for each missing code, remove each extra one`,
        ).toEqual({ missing: [], extra: [] });
      });
    }

    it(`${locale}: each ZB heading renders with the id the CLI links to`, () => {
      const ids = new Set(extractAllHeadingIds(text));
      const absent = source.ZB.map((c) => c.toLowerCase()).filter((id) => !ids.has(id));
      expect(absent, `${page}: keep each ZB heading as the bare code`).toEqual([]);
    });
  }

  it("matches the URL the CLI prints", () => {
    expect(read("crates/zfb-types/src/build_diagnostics.rs")).toContain(
      '"https://zfb.zudolab.dev/docs/api/diagnostics/"',
    );
  });
});
