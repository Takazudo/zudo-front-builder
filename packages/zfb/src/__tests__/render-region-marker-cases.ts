/**
 * Shared SSR spec for the render-region sentinel markers (epic #2421).
 *
 * A prepared entry's `Content` must emit the pinned `<template
 * data-zfb-render-region>` pair around its rendered region when the
 * build-only `globalThis.__zfb.renderArtifacts` switch is on, and must be
 * byte-neutral when it is off. The region id is `content://<collection>/<id>`
 * (`contentRegionId`) for both the static and executable representations.
 * The wrapper builds its Fragment from the SDK factory subpath selected by
 * the bundler.
 *
 * The cases therefore live here once and are driven by
 * `content-render-markers-zudo-react.test.ts` (the owned runtime selected by
 * the bundler). Assertions are on ACTUAL rendered bytes, never on
 * JSX structure: a stray whitespace or text node between the sentinels and
 * the region would be invisible to a structural check and fatal to the
 * build's exact-byte extraction pass.
 *
 * Not a `*.test.ts` file, so vitest's `include` glob never collects it on
 * its own.
 */

import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { afterEach, describe, expect, it } from "vite-plus/test";
import { jsx, jsxs } from "../zudo-react/jsx-runtime.js";

import { contentRegionId, createContentRuntime, createMemoryProvider } from "../content.js";
import type { ContentProps, MemoryEntry, PreparedDocument, PreparedEntry } from "../content.js";

// Cross-package path: from packages/zfb/src/__tests__/ up to the repo root,
// then into the Rust crate that owns the shared fixture — the same
// relative-path pattern as `slugify.test.ts`.
const here = dirname(fileURLToPath(import.meta.url));
const FIXTURE_PATH = resolve(
  here,
  "../../../../crates/zfb-types/tests/fixtures/render-region-marker-parity.json",
);

interface MarkerFixtureCase {
  id: string;
  start: string;
  end: string;
}

interface MarkerFixture {
  cases: MarkerFixtureCase[];
}

const markerFixture: MarkerFixture = JSON.parse(readFileSync(FIXTURE_PATH, "utf-8"));

// The fixture's plain-id case (no special characters — picked by content,
// not position, so the fixture's case order is free to change) supplies
// the exact byte scaffolding around a region id: everything but the id
// itself is read from the fixture, not hardcoded here.
const FIXTURE_TEMPLATE_CASE: MarkerFixtureCase = (() => {
  const found = markerFixture.cases.find((c) => !c.id.includes("&"));
  if (!found) throw new Error(`fixture at ${FIXTURE_PATH} has no plain-id case`);
  return found;
})();

const OUTER_ID = contentRegionId("blog", "outer");
const INNER_ID = contentRegionId("blog", "inner");

/** The slot these cases drive on the shared `globalThis.__zfb` namespace. */
type ArtifactGlobal = typeof globalThis & {
  __zfb?: { renderArtifacts?: boolean | undefined };
};

/**
 * Start/end sentinel bytes for one region id. The static scaffolding
 * (attribute names, quoting, element shape) comes verbatim from the
 * shared fixture's plain-id case — only the id substring is substituted
 * for the caller's `regionId`, so this oracle can never drift from the
 * bytes `zfb_types::render_region_marker` and `parse_marker` are pinned
 * against, even for ids (like `OUTER_ID`/`INNER_ID`) the fixture itself
 * does not enumerate.
 */
function marker(edge: "start" | "end", regionId: string): string {
  const template = edge === "start" ? FIXTURE_TEMPLATE_CASE.start : FIXTURE_TEMPLATE_CASE.end;
  // Replacer function so `$`-sequences in a region id ($&, $', $`, $n) are
  // inserted literally instead of being interpreted as substitution patterns.
  return template.replace(FIXTURE_TEMPLATE_CASE.id, () => regionId);
}

function executable(render: (props: ContentProps) => unknown): PreparedDocument {
  return { kind: "executable", component: render, headings: [] };
}

export function describeRenderRegionMarkers(renderToString: (element: unknown) => string): void {
  const g = globalThis as ArtifactGlobal;

  /**
   * Prepare `outer` (and `inner` when present) through a content view over an
   * in-memory provider. `renderArtifacts` is the build-only switch the
   * bundler emits into `entry.mjs`; `undefined` models every non-build
   * evaluation context.
   */
  async function arrange(
    entries: readonly MemoryEntry[],
    renderArtifacts: boolean | undefined,
  ): Promise<Map<string, PreparedEntry>> {
    const ns = g.__zfb ?? {};
    ns.renderArtifacts = renderArtifacts;
    g.__zfb = ns;
    const runtime = createContentRuntime({
      providers: [createMemoryProvider({ collections: { blog: entries } })],
    });
    const view = await runtime.view();
    const prepared = new Map<string, PreparedEntry>();
    for (const meta of await view.list("blog")) {
      prepared.set(meta.id, await view.prepare(meta.ref));
    }
    return prepared;
  }

  function region(prepared: Map<string, PreparedEntry>, id: string): PreparedEntry {
    const entry = prepared.get(id);
    if (entry === undefined) throw new Error(`entry ${id} was not prepared`);
    return entry;
  }

  afterEach(() => {
    delete g.__zfb?.renderArtifacts;
  });

  describe("render-region markers", () => {
    it("wraps a rendered region in exactly one sentinel pair carrying the region id", async () => {
      const prepared = await arrange(
        [{ id: "outer", prepared: executable(() => jsx("p", { children: "region" })) }],
        true,
      );

      const html = renderToString(jsx(region(prepared, "outer").Content, {}));

      // Exact bytes: one pair, ids matching `content://blog/outer`, and
      // NOTHING between a sentinel and the region — no space, no newline,
      // no empty text node.
      expect(OUTER_ID).toBe("content://blog/outer");
      expect(html).toBe(`${marker("start", OUTER_ID)}<p>region</p>${marker("end", OUTER_ID)}`);
    });

    it("wraps a static-representation region with the same id", async () => {
      const prepared = await arrange(
        [
          {
            id: "outer",
            prepared: {
              kind: "static",
              document: { tags: ["p"], components: [], root: [[1, "p", null, "static region"]] },
              headings: [],
            },
          },
        ],
        true,
      );

      const html = renderToString(jsx(region(prepared, "outer").Content, {}));

      expect(html).toBe(
        `${marker("start", OUTER_ID)}<p>static region</p>${marker("end", OUTER_ID)}`,
      );
    });

    it("renders byte-identically to the bare renderer output when the switch is off", async () => {
      const entries = [
        { id: "outer", prepared: executable(() => jsx("p", { children: "region" })) },
      ];

      const off = renderToString(
        jsx(region(await arrange(entries, undefined), "outer").Content, {}),
      );
      const explicitlyFalse = renderToString(
        jsx(region(await arrange(entries, false), "outer").Content, {}),
      );

      // What the prepared component produces on its own, without `Content`.
      const bare = renderToString(jsx("p", { children: "region" }));
      expect(off).toBe(bare);
      expect(explicitlyFalse).toBe(bare);
      expect(off).not.toContain("data-zfb-render-region");
    });

    it("emits sibling pairs for repeated Content calls on one page", async () => {
      const prepared = await arrange(
        [{ id: "outer", prepared: executable(() => jsx("p", { children: "region" })) }],
        true,
      );
      const { Content } = region(prepared, "outer");

      const html = renderToString(jsxs("div", { children: [jsx(Content, {}), jsx(Content, {})] }));

      const one = `${marker("start", OUTER_ID)}<p>region</p>${marker("end", OUTER_ID)}`;
      expect(html).toBe(`<div>${one}${one}</div>`);
    });

    it("nests pairs when a Content renders another Content inside itself", async () => {
      // The inner entry is prepared before rendering (preparation is the
      // async page-data step); the outer region's markup genuinely contains
      // a second `Content` call at render time.
      let inner: PreparedEntry | undefined;
      const prepared = await arrange(
        [
          {
            id: "outer",
            prepared: executable(() => {
              if (inner === undefined) throw new Error("inner entry was not prepared");
              return jsx("section", { children: jsx(inner.Content, {}) });
            }),
          },
          { id: "inner", prepared: executable(() => jsx("p", { children: "inner region" })) },
        ],
        true,
      );
      inner = region(prepared, "inner");

      const html = renderToString(jsx(region(prepared, "outer").Content, {}));

      expect(html).toBe(
        `${marker("start", OUTER_ID)}` +
          "<section>" +
          `${marker("start", INNER_ID)}<p>inner region</p>${marker("end", INNER_ID)}` +
          "</section>" +
          `${marker("end", OUTER_ID)}`,
      );
    });

    it("emits no region for an entry whose preparation failed", async () => {
      // A failed preparation never yields a `Content`, so there is no
      // rendered region for the artifact writer to capture.
      g.__zfb = { ...g.__zfb, renderArtifacts: true };
      const runtime = createContentRuntime({
        providers: [createMemoryProvider({ collections: { blog: [{ id: "outer" }] } })],
      });
      const view = await runtime.view();
      const [meta] = await view.list("blog");
      if (meta === undefined) throw new Error("fixture entry missing");
      await expect(view.prepare(meta.ref)).rejects.toMatchObject({ code: "prepare-failed" });
    });
  });
}
