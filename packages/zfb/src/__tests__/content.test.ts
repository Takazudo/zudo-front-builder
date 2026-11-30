// @vitest-environment node
// `@takazudo/zfb/content` — content views, providers and component overrides
// (#4900). Every source here is an explicit provider; nothing reads the
// filesystem.

import { afterEach, beforeEach, describe, expect, it } from "vite-plus/test";

import {
  ContentBlockquote,
  ContentCode,
  ContentError,
  ContentH2,
  ContentH3,
  ContentH4,
  ContentLink,
  ContentOl,
  ContentParagraph,
  ContentStrong,
  ContentTable,
  ContentUl,
  contentRegionId,
  createContentRuntime,
  createHostRuntimeProvider,
  createMemoryProvider,
  createSnapshotProvider,
  defaultComponents,
  mergeMdxComponents,
  renderStaticDocument,
} from "../content.js";
import type {
  ContentObservation,
  ContentProps,
  ContentProvider,
  ContentRecord,
  EntryRef,
  MdxComponents,
  MemoryEntry,
  PreparedDocument,
  SnapshotModule,
  StaticDocument,
} from "../content.js";
import { jsx } from "../zudo-react/jsx-runtime.js";
import { renderToString } from "../zudo-react/server.js";

type ZfbSlots = {
  mdxComponents?: MdxComponents;
  renderArtifacts?: boolean;
  contentObserver?: (observation: ContentObservation) => void;
};
type TestGlobal = typeof globalThis & {
  __zfb?: ZfbSlots;
  __zfbHost?: { content?: (operation: string, payload: string) => Promise<string> };
};
const g = globalThis as TestGlobal;

let savedZfb: ZfbSlots | undefined;
let savedHost: TestGlobal["__zfbHost"];
beforeEach(() => {
  savedZfb = g.__zfb;
  savedHost = g.__zfbHost;
  delete g.__zfb;
  delete g.__zfbHost;
});
afterEach(() => {
  if (savedZfb === undefined) delete g.__zfb;
  else g.__zfb = savedZfb;
  if (savedHost === undefined) delete g.__zfbHost;
  else g.__zfbHost = savedHost;
});

function setSlots(slots: ZfbSlots): void {
  g.__zfb = { ...g.__zfb, ...slots };
}

/** Executable preparation that records the props it was rendered with. */
function recordingDocument(seen: ContentProps[], html = "body"): PreparedDocument {
  return {
    kind: "executable",
    component: (props) => {
      seen.push(props);
      return jsx("p", { children: html });
    },
    headings: [],
  };
}

const paragraphDoc = (text: string): StaticDocument => ({
  tags: ["p"],
  components: [],
  root: [[1, "p", null, text]],
});

async function expectContentError(promise: Promise<unknown>, code: string): Promise<ContentError> {
  const error = await promise.then(
    () => {
      throw new Error(`expected ContentError ${code}, but the call resolved`);
    },
    (err: unknown) => err,
  );
  expect(error).toBeInstanceOf(ContentError);
  expect((error as ContentError).code).toBe(code);
  expect((error as ContentError).message).toContain(`[zfb content:${code}]`);
  return error as ContentError;
}

function expectSyncContentError(fn: () => unknown, code: string): ContentError {
  let caught: unknown;
  try {
    fn();
  } catch (err) {
    caught = err;
  }
  expect(caught).toBeInstanceOf(ContentError);
  expect((caught as ContentError).code).toBe(code);
  return caught as ContentError;
}

// ---------------------------------------------------------------------------
// createContentRuntime
// ---------------------------------------------------------------------------

describe("createContentRuntime", () => {
  it("rejects two providers with the same name", () => {
    const error = expectSyncContentError(
      () =>
        createContentRuntime({
          providers: [
            createMemoryProvider({ name: "dup", collections: { a: [] } }),
            createMemoryProvider({ name: "dup", collections: { b: [] } }),
          ],
        }),
      "source-failed",
    );
    expect(error.message).toContain('"dup"');
  });

  it("rejects a collection owned by two providers", () => {
    const error = expectSyncContentError(
      () =>
        createContentRuntime({
          providers: [
            createMemoryProvider({ name: "one", collections: { posts: [] } }),
            createMemoryProvider({ name: "two", collections: { posts: [] } }),
          ],
        }),
      "source-failed",
    );
    expect(error.collection).toBe("posts");
    expect(error.message).toContain('"one"');
    expect(error.message).toContain('"two"');
  });

  it("exposes a frozen copy of the provider list", () => {
    const provider = createMemoryProvider({ collections: { a: [] } });
    const input = [provider];
    const runtime = createContentRuntime({ providers: input });
    input.push(createMemoryProvider({ name: "late", collections: { b: [] } }));
    expect(runtime.providers).toEqual([provider]);
    expect(Object.isFrozen(runtime.providers)).toBe(true);
  });
});

// ---------------------------------------------------------------------------
// Views: revision binding, immutability, references
// ---------------------------------------------------------------------------

describe("ContentView", () => {
  it("captures a new view on each call, bound to the sources' current revisions", async () => {
    const posts = createMemoryProvider({
      name: "posts-src",
      collections: { posts: [{ id: "a", data: { title: "A" } }] },
    });
    const pages = createMemoryProvider({ name: "pages-src", collections: { pages: [] } });
    const runtime = createContentRuntime({ providers: [posts, pages] });

    const first = await runtime.view();
    const second = await runtime.view();
    expect(first).not.toBe(second);
    expect(first.revision).toBe("posts-src@m1;pages-src@m1");
    expect(second.revision).toBe(first.revision);

    expect(first.sources()).toEqual([
      { name: "posts-src", lifetime: "snapshot", revision: "m1", collections: ["posts"] },
      { name: "pages-src", lifetime: "snapshot", revision: "m1", collections: ["pages"] },
    ]);
    expect(Object.isFrozen(first.sources())).toBe(true);
    expect(Object.isFrozen(first.sources()[0])).toBe(true);
    expect(Object.isFrozen(first)).toBe(true);

    posts.commit({ posts: [{ id: "b", data: { title: "B" } }] });
    const third = await runtime.view();
    expect(third.revision).toBe("posts-src@m2;pages-src@m1");

    // The earlier view keeps the generation it captured.
    expect((await first.list("posts")).map((m) => m.id)).toEqual(["a"]);
    expect((await third.list("posts")).map((m) => m.id)).toEqual(["b"]);
  });

  it("returns frozen metadata with frozen data and branded, frozen references", async () => {
    const runtime = createContentRuntime({
      providers: [
        createMemoryProvider({
          collections: {
            posts: [
              {
                id: "hello",
                data: { title: "Hello", tags: ["a"], nested: { n: 1 } },
                format: "mdx",
                path: "2026/hello.mdx",
              },
            ],
          },
        }),
      ],
    });
    const view = await runtime.view();
    const list = await view.list<"posts", { title: string; tags: string[]; nested: { n: number } }>(
      "posts",
    );
    expect(Object.isFrozen(list)).toBe(true);
    const [meta] = list;
    if (meta === undefined) throw new Error("missing entry");
    expect(meta).toMatchObject({
      collection: "posts",
      id: "hello",
      format: "mdx",
      path: "2026/hello.mdx",
      digest: "memory:m1:hello",
      data: { title: "Hello", tags: ["a"], nested: { n: 1 } },
    });
    expect(Object.isFrozen(meta)).toBe(true);
    expect(Object.isFrozen(meta.data)).toBe(true);
    expect(Object.isFrozen(meta.data.tags)).toBe(true);
    expect(Object.isFrozen(meta.data.nested)).toBe(true);

    expect(Object.isFrozen(meta.ref)).toBe(true);
    expect({ ...meta.ref }).toEqual({ collection: "posts", id: "hello", revision: "m1" });
    // The brand is non-enumerable, so a JSON round trip drops it.
    expect(JSON.parse(JSON.stringify(meta.ref))).toEqual({
      collection: "posts",
      id: "hello",
      revision: "m1",
    });
  });

  it("keeps list arrays identity-stable per revision and collection", async () => {
    const provider = createMemoryProvider({ collections: { posts: [{ id: "a" }] } });
    const runtime = createContentRuntime({ providers: [provider] });
    const one = await runtime.view();
    const two = await runtime.view();
    expect(await one.list("posts")).toBe(await one.list("posts"));
    expect(await one.list("posts")).toBe(await two.list("posts"));
    expect(await one.get("posts", "a")).toBe((await one.list("posts"))[0]);

    provider.commit({ posts: [{ id: "a" }] });
    const three = await runtime.view();
    expect(await three.list("posts")).not.toBe(await one.list("posts"));
  });

  it("rejects references that list()/get() did not mint", async () => {
    const runtime = createContentRuntime({
      providers: [
        createMemoryProvider({
          collections: { posts: [{ id: "a", raw: "x", prepared: recordingDocument([]) }] },
        }),
      ],
    });
    const view = await runtime.view();
    const forged = { collection: "posts", id: "a", revision: "m1" } as unknown as EntryRef;
    await expectContentError(view.prepare(forged), "ref-mismatch");
    await expectContentError(view.readSource(forged), "ref-mismatch");
    const roundTripped = JSON.parse(JSON.stringify((await view.list("posts"))[0]?.ref)) as EntryRef;
    await expectContentError(view.prepare(roundTripped), "ref-mismatch");
  });

  it("rejects a reference from an earlier revision after a memory commit", async () => {
    const provider = createMemoryProvider({
      collections: { posts: [{ id: "a", raw: "old", prepared: recordingDocument([]) }] },
    });
    const runtime = createContentRuntime({ providers: [provider] });
    const before = await runtime.view();
    const [oldMeta] = await before.list("posts");
    if (oldMeta === undefined) throw new Error("missing entry");

    provider.commit({ posts: [{ id: "a", raw: "new", prepared: recordingDocument([]) }] });
    const after = await runtime.view();
    const prepareError = await expectContentError(after.prepare(oldMeta.ref), "ref-mismatch");
    expect(prepareError.collection).toBe("posts");
    expect(prepareError.id).toBe("a");
    expect(prepareError.message).toContain("m1");
    expect(prepareError.message).toContain("m2");
    await expectContentError(after.readSource(oldMeta.ref), "ref-mismatch");

    // The view that minted the reference still serves it.
    expect((await before.readSource(oldMeta.ref)).raw).toBe("old");
    const [newMeta] = await after.list("posts");
    if (newMeta === undefined) throw new Error("missing entry");
    expect((await after.readSource(newMeta.ref)).raw).toBe("new");
  });

  // #4932: a reference is bound to the source that minted it, not just to the
  // revision label, which two independent sources can share.
  describe("reference source binding (#4932)", () => {
    const sameEntry = (raw: string): MemoryEntry => ({
      id: "same",
      raw,
      prepared: { kind: "static", document: paragraphDoc(raw), headings: [] },
    });

    it("rejects a reference minted by a different source with identical labels", async () => {
      const providerA = createMemoryProvider({ collections: { docs: [sameEntry("A")] } });
      const providerB = createMemoryProvider({ collections: { docs: [sameEntry("B")] } });
      const viewA = await createContentRuntime({ providers: [providerA] }).view();
      const viewB = await createContentRuntime({ providers: [providerB] }).view();
      expect(viewA.revision).toBe("memory@m1");
      expect(viewB.revision).toBe("memory@m1");

      const fromGet = (await viewA.get("docs", "same"))?.ref;
      const fromList = (await viewA.list("docs"))[0]?.ref;
      if (fromGet === undefined || fromList === undefined) throw new Error("missing entry");
      for (const ref of [fromGet, fromList]) {
        const prepareError = await expectContentError(viewB.prepare(ref), "ref-mismatch");
        expect(prepareError.message).toContain("different content source");
        expect(prepareError.collection).toBe("docs");
        expect(prepareError.id).toBe("same");
        const sourceError = await expectContentError(viewB.readSource(ref), "ref-mismatch");
        expect(sourceError.message).toContain("different content source");
      }
      expect(providerB.prepareCount).toBe(0);

      // Each source still serves its own references.
      expect((await viewA.readSource(fromGet)).raw).toBe("A");
      const ownB = (await viewB.get("docs", "same"))?.ref;
      if (ownB === undefined) throw new Error("missing entry");
      expect((await viewB.readSource(ownB)).raw).toBe("B");
    });

    it("accepts a reference across views of the same provider and revision", async () => {
      const provider = createMemoryProvider({ collections: { docs: [sameEntry("A")] } });
      const runtime = createContentRuntime({ providers: [provider] });
      const first = await runtime.view();
      const second = await runtime.view();
      const otherRuntime = await createContentRuntime({ providers: [provider] }).view();
      const ref = (await first.get("docs", "same"))?.ref;
      if (ref === undefined) throw new Error("missing entry");
      for (const view of [second, otherRuntime]) {
        expect(renderToString((await view.prepare(ref)).Content())).toBe("<p>A</p>");
        expect((await view.readSource(ref)).raw).toBe("A");
      }
    });

    it("rejects an old reference after commit while the old view keeps reading", async () => {
      const provider = createMemoryProvider({ collections: { docs: [sameEntry("A")] } });
      const runtime = createContentRuntime({ providers: [provider] });
      const before = await runtime.view();
      const ref = (await before.get("docs", "same"))?.ref;
      if (ref === undefined) throw new Error("missing entry");
      provider.commit({ docs: [sameEntry("A2")] });
      const after = await runtime.view();
      await expectContentError(after.prepare(ref), "ref-mismatch");
      await expectContentError(after.readSource(ref), "ref-mismatch");
      expect((await before.readSource(ref)).raw).toBe("A");
    });
  });
});

// ---------------------------------------------------------------------------
// list/get are metadata-only
// ---------------------------------------------------------------------------

describe("list/get never prepare", () => {
  it("memory provider: list and get leave prepareCount at zero", async () => {
    const provider = createMemoryProvider({
      collections: {
        posts: [
          { id: "b", data: { title: "B" }, prepared: recordingDocument([]) },
          { id: "a", data: { title: "A" }, prepared: recordingDocument([]) },
        ],
      },
    });
    const view = await createContentRuntime({ providers: [provider] }).view();
    const metas = await view.list("posts");
    // The memory provider lists in id order.
    expect(metas.map((m) => m.id)).toEqual(["a", "b"]);
    expect((await view.get("posts", "b"))?.data).toEqual({ title: "B" });
    expect(await view.get("posts", "missing")).toBeUndefined();
    expect(provider.prepareCount).toBe(0);

    await view.prepare((metas[0] as (typeof metas)[number]).ref);
    expect(provider.prepareCount).toBe(1);
  });

  it("snapshot provider: list and get load no module and resolve no document", async () => {
    let loads = 0;
    const provider = createSnapshotProvider({
      revision: "build-1",
      collections: {
        posts: [
          { id: "z", data: { title: "Z" }, format: "mdx", path: "z.mdx", digest: "sha256:z" },
          { id: "a", data: { title: "A" }, format: "md", path: "a.md", digest: "sha256:a" },
        ],
      },
      sources: { posts: { z: "z", a: "a" } },
      documents: { posts: { a: { document: paragraphDoc("A"), headings: [] } } },
      modules: {
        posts: {
          z: () => {
            loads += 1;
            return { default: () => jsx("p", { children: "Z" }) };
          },
        },
      },
    });
    const view = await createContentRuntime({ providers: [provider] }).view();
    // Snapshot order is the embedded index order, not re-sorted.
    expect((await view.list("posts")).map((m) => m.id)).toEqual(["z", "a"]);
    expect((await view.get("posts", "a"))?.digest).toBe("sha256:a");
    expect(view.sources()).toEqual([
      { name: "files", lifetime: "snapshot", revision: "build-1", collections: ["posts"] },
    ]);
    expect(provider.counters).toEqual({ staticPrepares: 0, executablePrepares: 0 });
    expect(loads).toBe(0);
  });

  it("throws unknown-collection for a collection no source owns", async () => {
    const view = await createContentRuntime({
      providers: [createMemoryProvider({ collections: { posts: [] } })],
    }).view();
    const error = await expectContentError(view.list("nope"), "unknown-collection");
    expect(error.collection).toBe("nope");
    expect(error.message).toContain("known: posts");
    await expectContentError(view.get("nope", "x"), "unknown-collection");
  });
});

// ---------------------------------------------------------------------------
// prepare: representations, caching, failures
// ---------------------------------------------------------------------------

describe("prepare", () => {
  function snapshotFixture(loader: () => SnapshotModule | Promise<SnapshotModule>) {
    const records: ContentRecord[] = [
      { id: "plain", data: { title: "Plain" }, format: "md", path: "plain.md", digest: "sha256:1" },
      { id: "rich", data: { title: "Rich" }, format: "mdx", path: "rich.mdx", digest: "sha256:2" },
      { id: "broken", data: {}, format: "mdx", path: "broken.mdx", digest: "sha256:3" },
    ];
    return createSnapshotProvider({
      revision: "r1",
      collections: { posts: records },
      sources: { posts: { plain: "plain", rich: "rich", broken: "broken" } },
      documents: {
        posts: {
          plain: {
            document: {
              tags: ["h2", "p"],
              components: [],
              root: [
                [1, "h2", { id: "intro" }, "Intro"],
                [1, "p", null, "Hello ", [3, "em", null, "world"]],
              ],
            },
            headings: [{ depth: 2, text: "Intro", slug: "intro" }],
          },
        },
      },
      modules: { posts: { rich: loader } },
    });
  }

  it("prepares the static representation without loading a module", async () => {
    const provider = snapshotFixture(() => {
      throw new Error("must not load");
    });
    const view = await createContentRuntime({ providers: [provider] }).view();
    const meta = await view.get("posts", "plain");
    if (meta === undefined) throw new Error("missing");
    const prepared = await view.prepare(meta.ref);
    expect(prepared.representation).toBe("static");
    expect(prepared.meta).toBe(meta);
    expect(prepared.headings).toEqual([{ depth: 2, text: "Intro", slug: "intro" }]);
    expect(Object.isFrozen(prepared)).toBe(true);
    expect(Object.isFrozen(prepared.headings)).toBe(true);
    expect(provider.counters).toEqual({ staticPrepares: 1, executablePrepares: 0 });

    // `Content` is synchronous and returns a renderable description.
    const element = prepared.Content();
    expect(element).not.toBeInstanceOf(Promise);
    expect(renderToString(element)).toBe('<h2 id="intro">Intro</h2><p>Hello <em>world</em></p>');
  });

  it("prepares the executable representation by loading the entry's module once", async () => {
    let loads = 0;
    const provider = snapshotFixture(() => {
      loads += 1;
      return {
        default: (props) => jsx("div", { "data-has-components": String(!!props.components) }),
        headings: [{ depth: 2, text: "Rich", slug: "rich" }],
      };
    });
    const view = await createContentRuntime({ providers: [provider] }).view();
    const meta = await view.get("posts", "rich");
    if (meta === undefined) throw new Error("missing");
    expect(loads).toBe(0);
    const first = await view.prepare(meta.ref);
    const second = await view.prepare(meta.ref);
    expect(second).toBe(first);
    expect(loads).toBe(1);
    expect(first.representation).toBe("executable");
    expect(first.headings).toEqual([{ depth: 2, text: "Rich", slug: "rich" }]);
    expect(provider.counters).toEqual({ staticPrepares: 0, executablePrepares: 1 });
    expect(renderToString(first.Content())).toBe('<div data-has-components="true"></div>');

    // Another view over the same generation reuses the prepared entry.
    const other = await createContentRuntime({ providers: [provider] }).view();
    expect(await other.prepare(meta.ref)).toBe(first);
    expect(loads).toBe(1);
  });

  it("fails with prepare-failed when an entry has no prepared representation", async () => {
    const provider = snapshotFixture(() => ({ default: () => null }));
    const view = await createContentRuntime({ providers: [provider] }).view();
    const meta = await view.get("posts", "broken");
    if (meta === undefined) throw new Error("missing");
    const error = await expectContentError(view.prepare(meta.ref), "prepare-failed");
    expect(error.collection).toBe("posts");
    expect(error.id).toBe("broken");
    expect(error.message).toContain("build diagnostics");
  });

  it("wraps a loader failure in prepare-failed with its cause, and retries later", async () => {
    let attempts = 0;
    const boom = new Error("module evaluation exploded");
    const provider = snapshotFixture(() => {
      attempts += 1;
      if (attempts === 1) throw boom;
      return { default: () => jsx("p", { children: "recovered" }) };
    });
    const view = await createContentRuntime({ providers: [provider] }).view();
    const meta = await view.get("posts", "rich");
    if (meta === undefined) throw new Error("missing");
    const error = await expectContentError(view.prepare(meta.ref), "prepare-failed");
    expect(error.cause).toBe(boom);
    expect(error.message).toContain("posts/rich");
    expect(error.message).toContain("module evaluation exploded");

    // A failed preparation is not cached.
    const prepared = await view.prepare(meta.ref);
    expect(attempts).toBe(2);
    expect(renderToString(prepared.Content())).toBe("<p>recovered</p>");
  });

  it("memory provider: an entry without a prepared document fails with prepare-failed", async () => {
    const provider = createMemoryProvider({ collections: { posts: [{ id: "a" }] } });
    const view = await createContentRuntime({ providers: [provider] }).view();
    const [meta] = await view.list("posts");
    if (meta === undefined) throw new Error("missing");
    await expectContentError(view.prepare(meta.ref), "prepare-failed");
    await expectContentError(view.prepare(meta.ref), "prepare-failed");
    expect(provider.prepareCount).toBe(2);
  });

  it("bounds the prepared-entry cache of one generation", async () => {
    const count = 257;
    const entries: MemoryEntry[] = Array.from({ length: count }, (_, i) => ({
      id: `e${String(i).padStart(3, "0")}`,
      prepared: recordingDocument([]),
    }));
    const provider = createMemoryProvider({ collections: { posts: entries } });
    const view = await createContentRuntime({ providers: [provider] }).view();
    const metas = await view.list("posts");
    for (const meta of metas) await view.prepare(meta.ref);
    expect(provider.prepareCount).toBe(count);

    // The newest entry is still cached; the oldest was evicted.
    await view.prepare((metas[count - 1] as (typeof metas)[number]).ref);
    expect(provider.prepareCount).toBe(count);
    await view.prepare((metas[0] as (typeof metas)[number]).ref);
    expect(provider.prepareCount).toBe(count + 1);
  });
});

// ---------------------------------------------------------------------------
// Component-map precedence through Content
// ---------------------------------------------------------------------------

describe("Content component precedence", () => {
  async function preparedWith(document: PreparedDocument) {
    const view = await createContentRuntime({
      providers: [
        createMemoryProvider({ collections: { posts: [{ id: "a", prepared: document }] } }),
      ],
    }).view();
    const [meta] = await view.list("posts");
    if (meta === undefined) throw new Error("missing");
    return view.prepare(meta.ref);
  }

  it("passes exactly defaultComponents when no global slot or per-call map is set", async () => {
    const seen: ContentProps[] = [];
    const prepared = await preparedWith(recordingDocument(seen));
    prepared.Content();
    expect(seen).toHaveLength(1);
    const merged = seen[0]?.components ?? {};
    expect(Object.keys(merged).sort()).toEqual(Object.keys(defaultComponents).sort());
    for (const [key, value] of Object.entries(defaultComponents)) expect(merged[key]).toBe(value);
  });

  it("layers defaultComponents → globalThis.__zfb.mdxComponents → per-call components", async () => {
    function GlobalH2() {}
    function GlobalP() {}
    function PerCallH2() {}
    const seen: ContentProps[] = [];
    const prepared = await preparedWith(recordingDocument(seen));
    setSlots({ mdxComponents: { h2: GlobalH2, p: GlobalP } });
    prepared.Content({ components: { h2: PerCallH2 } });
    const merged = seen[0]?.components ?? {};
    expect(merged["h2"]).toBe(PerCallH2);
    expect(merged["p"]).toBe(GlobalP);
    expect(merged["h3"]).toBe(defaultComponents.h3);
  });

  it("reads the global slot at render time, not at preparation time", async () => {
    function LateH2() {}
    const seen: ContentProps[] = [];
    const prepared = await preparedWith(recordingDocument(seen));
    prepared.Content();
    setSlots({ mdxComponents: { h2: LateH2 } });
    prepared.Content();
    expect(seen[0]?.components?.["h2"]).toBe(defaultComponents.h2);
    expect(seen[1]?.components?.["h2"]).toBe(LateH2);
  });

  it("applies the same precedence to the static representation", async () => {
    const prepared = await preparedWith({
      kind: "static",
      document: {
        tags: ["h2", "p"],
        components: [],
        root: [
          [1, "h2", null, "Title"],
          [1, "p", null, "Text"],
        ],
      },
      headings: [],
    });
    const plain = renderToString(prepared.Content());
    expect(plain).toBe("<h2>Title</h2><p>Text</p>");

    setSlots({
      mdxComponents: {
        h2: (props: { children?: unknown }) =>
          jsx("h2", { class: "global", children: props.children }),
        p: (props: { children?: unknown }) =>
          jsx("p", { class: "global", children: props.children }),
      },
    });
    const html = renderToString(
      prepared.Content({
        components: {
          p: (props: { children?: unknown }) =>
            jsx("p", { class: "per-call", children: props.children }),
        },
      }),
    );
    expect(html).toBe('<h2 class="global">Title</h2><p class="per-call">Text</p>');
  });

  it("requires PascalCase components in a static document and resolves them from any layer", async () => {
    const prepared = await preparedWith({
      kind: "static",
      document: {
        tags: [],
        components: ["Note"],
        root: [[2, "Note", { kind: "info" }, "Careful"]],
      },
      headings: [],
    });
    expect(() => prepared.Content()).toThrow(
      "MDX requires `Note` to be passed via the `components` prop",
    );

    const Note = (props: { kind?: string; children?: unknown }) =>
      jsx("aside", { "data-kind": props.kind, children: props.children });
    setSlots({ mdxComponents: { Note } });
    expect(renderToString(prepared.Content())).toBe('<aside data-kind="info">Careful</aside>');
  });

  it("wraps the region in content://<collection>/<id> sentinels when renderArtifacts is on", async () => {
    const prepared = await preparedWith(recordingDocument([], "region"));
    expect(contentRegionId("posts", "a")).toBe("content://posts/a");
    expect(renderToString(prepared.Content())).toBe("<p>region</p>");
    setSlots({ renderArtifacts: true });
    expect(renderToString(prepared.Content())).toBe(
      '<template data-zfb-render-region="start" data-zfb-region-id="content://posts/a"></template>' +
        "<p>region</p>" +
        '<template data-zfb-render-region="end" data-zfb-region-id="content://posts/a"></template>',
    );
  });
});

describe("renderStaticDocument", () => {
  it("renders fragments, literal tags and nested children", () => {
    const document: StaticDocument = {
      tags: ["ul", "li"],
      components: [],
      root: [
        [0, "", null, [1, "ul", null, [1, "li", null, "one"], [1, "li", null, "two"]]],
        [3, "hr", null],
      ],
    };
    expect(renderToString(renderStaticDocument(document, {}) as never)).toBe(
      "<ul><li>one</li><li>two</li></ul><hr>",
    );
  });

  it("routes only kind-1 tags through the component map", () => {
    const document: StaticDocument = {
      tags: ["p"],
      components: [],
      root: [
        [1, "p", null, "mapped"],
        [3, "p", null, "literal"],
      ],
    };
    const components = {
      p: (props: { children?: unknown }) => jsx("p", { class: "x", children: props.children }),
    };
    expect(renderToString(renderStaticDocument(document, { components }) as never)).toBe(
      '<p class="x">mapped</p><p>literal</p>',
    );
  });
});

// ---------------------------------------------------------------------------
// readSource
// ---------------------------------------------------------------------------

describe("readSource", () => {
  it("snapshot provider returns raw text and the body without frontmatter, without preparing", async () => {
    const raw = "---\ntitle: Hello\n---\n# Heading\n\nBody text.\n";
    const provider = createSnapshotProvider({
      revision: "r1",
      collections: {
        posts: [
          { id: "hello", data: { title: "Hello" }, format: "md", path: "hello.md", digest: "d" },
          { id: "bom", data: {}, format: "md", path: "bom.md", digest: "d" },
          { id: "bare", data: {}, format: "md", path: "bare.md", digest: "d" },
          { id: "orphan", data: {}, format: "md", path: "orphan.md", digest: "d" },
        ],
      },
      sources: {
        posts: {
          hello: raw,
          bom: "﻿---\r\ntitle: B\r\n---\r\nbody\r\n",
          bare: "no frontmatter\n",
        },
      },
    });
    const view = await createContentRuntime({ providers: [provider] }).view();
    const meta = await view.get("posts", "hello");
    if (meta === undefined) throw new Error("missing");
    const source = await view.readSource(meta.ref);
    expect(source).toEqual({ ref: meta.ref, format: "md", raw, body: "# Heading\n\nBody text.\n" });
    expect(source.ref).toBe(meta.ref);
    expect(Object.isFrozen(source)).toBe(true);

    const bom = await view.get("posts", "bom");
    expect((await view.readSource((bom as NonNullable<typeof bom>).ref)).body).toBe("body\r\n");
    const bare = await view.get("posts", "bare");
    expect((await view.readSource((bare as NonNullable<typeof bare>).ref)).body).toBe(
      "no frontmatter\n",
    );

    // An indexed entry without stored source text is entry-not-found.
    const orphan = await view.get("posts", "orphan");
    const error = await expectContentError(
      view.readSource((orphan as NonNullable<typeof orphan>).ref),
      "entry-not-found",
    );
    expect(error.id).toBe("orphan");
    expect(provider.counters).toEqual({ staticPrepares: 0, executablePrepares: 0 });
  });

  it("memory provider returns raw and body as given, defaulting body to raw", async () => {
    const provider = createMemoryProvider({
      collections: {
        notes: [
          { id: "a", raw: "---\nx: 1\n---\nA", body: "A", format: "mdx" },
          { id: "b", raw: "plain B" },
          { id: "c" },
        ],
      },
    });
    const view = await createContentRuntime({ providers: [provider] }).view();
    const read = async (id: string) => {
      const meta = await view.get("notes", id);
      if (meta === undefined) throw new Error(`missing ${id}`);
      return view.readSource(meta.ref);
    };
    expect(await read("a")).toMatchObject({ raw: "---\nx: 1\n---\nA", body: "A", format: "mdx" });
    expect(await read("b")).toMatchObject({ raw: "plain B", body: "plain B", format: "md" });
    expect(await read("c")).toMatchObject({ raw: "", body: "" });
    expect(provider.prepareCount).toBe(0);
  });
});

// ---------------------------------------------------------------------------
// Source failures and lifetimes
// ---------------------------------------------------------------------------

describe("source failures and lifetimes", () => {
  it("reports a source whose open() throws as source-failed on read, keeping other sources", async () => {
    const failing: ContentProvider = {
      name: "flaky",
      lifetime: "snapshot",
      collections: ["broken"],
      open() {
        throw new Error("disk on fire");
      },
    };
    const healthy = createMemoryProvider({ name: "ok", collections: { posts: [{ id: "a" }] } });
    const view = await createContentRuntime({ providers: [failing, healthy] }).view();
    expect(view.revision).toBe("flaky@!source-failed;ok@m1");
    const error = await expectContentError(view.list("broken"), "source-failed");
    expect(error.message).toContain("disk on fire");
    expect(error.cause).toBeInstanceOf(Error);
    expect((await view.list("posts")).map((m) => m.id)).toEqual(["a"]);
  });

  it("propagates a ContentError thrown by open() unchanged", async () => {
    const original = new ContentError("revision-retired", "generation evicted");
    const provider: ContentProvider = {
      name: "host",
      lifetime: "snapshot",
      collections: ["docs"],
      open: () => Promise.reject(original),
    };
    const view = await createContentRuntime({ providers: [provider] }).view();
    const caught = await view.list("docs").catch((err: unknown) => err);
    expect(caught).toBe(original);
  });

  it("rejects runtime sources in a view captured with allowRuntime: false", async () => {
    let opens = 0;
    const live = createMemoryProvider({
      name: "live",
      lifetime: "runtime",
      collections: { drafts: [{ id: "d" }] },
    });
    const counted: ContentProvider = {
      name: live.name,
      lifetime: live.lifetime,
      collections: live.collections,
      open: () => {
        opens += 1;
        return live.open();
      },
    };
    const files = createMemoryProvider({ name: "files", collections: { posts: [{ id: "p" }] } });
    const runtime = createContentRuntime({ providers: [counted, files] });

    const prerendered = await runtime.view({ allowRuntime: false });
    expect(opens).toBe(0);
    expect(prerendered.revision).toBe("live@!unsupported-source;files@m1");
    expect(prerendered.sources()[0]).toMatchObject({
      name: "live",
      lifetime: "runtime",
      revision: "!unsupported-source",
    });
    const error = await expectContentError(prerendered.list("drafts"), "unsupported-source");
    expect(error.message).toContain("prerender = false");
    await expectContentError(prerendered.get("drafts", "d"), "unsupported-source");
    // Snapshot collections stay readable in the same view.
    expect((await prerendered.list("posts")).map((m) => m.id)).toEqual(["p"]);

    const requestTime = await runtime.view();
    expect(opens).toBe(1);
    expect((await requestTime.list("drafts")).map((m) => m.id)).toEqual(["d"]);
    expect(requestTime.sources()[0]?.lifetime).toBe("runtime");
  });

  it("memory provider validates its input", () => {
    expectSyncContentError(
      () => createMemoryProvider({ collections: { posts: [{ id: "a" }, { id: "a" }] } }),
      "source-failed",
    );
    const provider = createMemoryProvider({ collections: { posts: [] } });
    expectSyncContentError(() => provider.commit({ other: [] }), "source-failed");
    // A rejected commit leaves the current generation in place.
    expect(provider.commit({ posts: [{ id: "x" }] })).toMatch(/^m\d+$/);
  });
});

// ---------------------------------------------------------------------------
// Dev provenance observer
// ---------------------------------------------------------------------------

describe("content observer", () => {
  it("reports list, get, prepare and source reads", async () => {
    const observations: ContentObservation[] = [];
    setSlots({ contentObserver: (o) => observations.push(o) });
    const view = await createContentRuntime({
      providers: [
        createMemoryProvider({
          name: "mem",
          collections: { posts: [{ id: "a", raw: "A", prepared: recordingDocument([]) }] },
        }),
      ],
    }).view();
    const metas = await view.list("posts");
    await view.get("posts", "a");
    await view.get("posts", "missing");
    const ref = (metas[0] as (typeof metas)[number]).ref;
    await view.prepare(ref);
    await view.prepare(ref);
    await view.readSource(ref);
    const base = { source: "mem", lifetime: "snapshot", collection: "posts" } as const;
    expect(observations).toEqual([
      { kind: "list", ...base },
      { kind: "get", ...base, id: "a" },
      { kind: "get", ...base, id: "missing" },
      { kind: "prepare", ...base, id: "a" },
      { kind: "prepare", ...base, id: "a" },
      { kind: "source", ...base, id: "a" },
    ]);
  });

  it("does not report reads that fail before resolving a source", async () => {
    const observations: ContentObservation[] = [];
    setSlots({ contentObserver: (o) => observations.push(o) });
    const view = await createContentRuntime({
      providers: [createMemoryProvider({ collections: { posts: [] } })],
    }).view();
    await view.list("unknown").catch(() => undefined);
    expect(observations).toEqual([]);
  });
});

// ---------------------------------------------------------------------------
// Native runtime provider protocol
// ---------------------------------------------------------------------------

describe("createHostRuntimeProvider", () => {
  type Call = { operation: string; payload: Record<string, unknown> };

  function installHost(
    respond: (operation: string, payload: Record<string, unknown>) => unknown,
  ): Call[] {
    const calls: Call[] = [];
    g.__zfbHost = {
      content: async (operation, payload) => {
        const parsed = JSON.parse(payload) as Record<string, unknown>;
        calls.push({ operation, payload: parsed });
        return JSON.stringify(respond(operation, parsed));
      },
    };
    return calls;
  }

  const record: ContentRecord = {
    id: "intro",
    data: { title: "Intro" },
    format: "md",
    path: "intro.md",
    digest: "sha256:abc",
  };

  it("opens, prepares and reads through globalThis.__zfbHost.content(op, json)", async () => {
    let revision = "g1";
    const calls = installHost((operation, payload) => {
      if (operation === "open") {
        return { ok: true, value: { revision, collections: { notes: [record] } } };
      }
      if (operation === "prepare") {
        return {
          ok: true,
          value: {
            kind: "static",
            document: paragraphDoc(`prepared at ${String(payload["revision"])}`),
            headings: [{ depth: 1, text: "Intro", slug: "intro" }],
          },
        };
      }
      if (operation === "source") return { ok: true, value: { raw: "---\n---\nraw", body: "raw" } };
      return { ok: false, code: "source-failed", message: `unexpected ${operation}` };
    });
    const provider = createHostRuntimeProvider({ name: "notes-src", collections: ["notes"] });
    expect(provider.lifetime).toBe("runtime");
    const runtime = createContentRuntime({ providers: [provider] });

    const view = await runtime.view();
    expect(view.sources()[0]).toMatchObject({
      name: "notes-src",
      lifetime: "runtime",
      revision: "g1",
    });
    const [meta] = await view.list("notes");
    if (meta === undefined) throw new Error("missing");
    expect(meta).toMatchObject({ id: "intro", data: { title: "Intro" }, digest: "sha256:abc" });
    expect(meta.ref.revision).toBe("g1");

    const prepared = await view.prepare(meta.ref);
    expect(prepared.representation).toBe("static");
    expect(renderToString(prepared.Content())).toBe("<p>prepared at g1</p>");
    expect(await view.readSource(meta.ref)).toMatchObject({ raw: "---\n---\nraw", body: "raw" });

    expect(calls).toEqual([
      { operation: "open", payload: { source: "notes-src" } },
      {
        operation: "prepare",
        payload: { source: "notes-src", revision: "g1", collection: "notes", id: "intro" },
      },
      {
        operation: "source",
        payload: { source: "notes-src", revision: "g1", collection: "notes", id: "intro" },
      },
    ]);

    // Each view opens the host source again and sees its latest generation.
    revision = "g2";
    const next = await runtime.view();
    expect(next.revision).toBe("notes-src@g2");
    await expectContentError(next.prepare(meta.ref), "ref-mismatch");
  });

  it("maps a host error reply to a ContentError with the host's code", async () => {
    installHost((operation) =>
      operation === "open"
        ? { ok: true, value: { revision: "g1", collections: { notes: [record] } } }
        : { ok: false, code: "prepare-failed", message: "needs executable preparation" },
    );
    const view = await createContentRuntime({
      providers: [createHostRuntimeProvider({ name: "src", collections: ["notes"] })],
    }).view();
    const [meta] = await view.list("notes");
    if (meta === undefined) throw new Error("missing");
    const error = await expectContentError(view.prepare(meta.ref), "prepare-failed");
    expect(error.message).toContain("needs executable preparation");
  });

  it("surfaces an open() refusal from the host on read", async () => {
    installHost(() => ({ ok: false, code: "source-failed", message: "invalid frontmatter" }));
    const view = await createContentRuntime({
      providers: [createHostRuntimeProvider({ name: "src", collections: ["notes"] })],
    }).view();
    const error = await expectContentError(view.list("notes"), "source-failed");
    expect(error.message).toContain("invalid frontmatter");
  });

  it('loads a bundled module when the host answers prepare with { kind: "module" }', async () => {
    const calls = installHost((operation) =>
      operation === "open"
        ? {
            ok: true,
            value: {
              revision: "d1",
              collections: { notes: [record, { ...record, id: "late", path: "late.mdx" }] },
            },
          }
        : { ok: true, value: { kind: "module" } },
    );
    let loads = 0;
    const provider = createHostRuntimeProvider({
      name: "dev",
      lifetime: "snapshot",
      collections: ["notes"],
      modules: {
        notes: {
          intro: () => {
            loads += 1;
            return {
              default: () => jsx("p", { children: "from module" }),
              headings: [{ depth: 2, text: "M", slug: "m" }],
            };
          },
        },
      },
    });
    expect(provider.lifetime).toBe("snapshot");
    // A snapshot-lifetime host source stays readable by prerendered routes.
    const view = await createContentRuntime({ providers: [provider] }).view({
      allowRuntime: false,
    });
    const metas = await view.list("notes");
    const intro = metas.find((m) => m.id === "intro");
    const late = metas.find((m) => m.id === "late");
    if (intro === undefined || late === undefined) throw new Error("missing");

    const prepared = await view.prepare(intro.ref);
    expect(prepared.representation).toBe("executable");
    expect(prepared.headings).toEqual([{ depth: 2, text: "M", slug: "m" }]);
    expect(renderToString(prepared.Content())).toBe("<p>from module</p>");
    expect(loads).toBe(1);

    // An entry that became executable after the last bundle has no module yet.
    const error = await expectContentError(view.prepare(late.ref), "prepare-failed");
    expect(error.message).toContain("rebundle is pending");
    expect(calls.map((c) => c.operation)).toEqual(["open", "prepare", "prepare"]);
  });

  it("is unsupported-source outside the native host", async () => {
    const view = await createContentRuntime({
      providers: [createHostRuntimeProvider({ name: "src", collections: ["notes"] })],
    }).view();
    const error = await expectContentError(view.list("notes"), "unsupported-source");
    expect(error.message).toContain("native zfb host");
  });

  it("binds references to the host provider object, not its generation object (#4932)", async () => {
    installHost((operation) => {
      if (operation === "open") {
        return { ok: true, value: { revision: "g1", collections: { notes: [record] } } };
      }
      if (operation === "prepare") {
        return { ok: true, value: { kind: "static", document: paragraphDoc("p"), headings: [] } };
      }
      if (operation === "source") return { ok: true, value: { raw: "raw", body: "raw" } };
      return { ok: false, code: "source-failed", message: `unexpected ${operation}` };
    });
    const provider = createHostRuntimeProvider({ name: "src", collections: ["notes"] });
    const runtime = createContentRuntime({ providers: [provider] });
    // Each open returns a fresh generation object carrying the same revision.
    const one = await runtime.view();
    const two = await runtime.view();
    const refOne = (await one.get("notes", "intro"))?.ref;
    const refTwo = (await two.get("notes", "intro"))?.ref;
    if (refOne === undefined || refTwo === undefined) throw new Error("missing");
    expect((await two.prepare(refOne)).representation).toBe("static");
    expect((await two.readSource(refOne)).raw).toBe("raw");
    expect((await one.prepare(refTwo)).representation).toBe("static");
    expect((await one.readSource(refTwo)).raw).toBe("raw");

    // A second provider object with the same name, collections and revision is
    // a different source.
    const foreign = await createContentRuntime({
      providers: [createHostRuntimeProvider({ name: "src", collections: ["notes"] })],
    }).view();
    expect(foreign.revision).toBe(one.revision);
    const prepareError = await expectContentError(foreign.prepare(refOne), "ref-mismatch");
    expect(prepareError.message).toContain("different content source");
    await expectContentError(foreign.readSource(refOne), "ref-mismatch");
  });
});

// ---------------------------------------------------------------------------
// `mergeMdxComponents` — precedence-merge helper (A1 seam).
//
// Precedence (lowest → highest):
//   defaultComponents → globalThis.__zfb.mdxComponents → per-call components
// ---------------------------------------------------------------------------

describe("mergeMdxComponents", () => {
  it("with no global slot and no per-call map, returns exactly defaultComponents keys", () => {
    const merged = mergeMdxComponents(undefined, undefined);
    expect(Object.keys(merged).sort()).toEqual(Object.keys(defaultComponents).sort());
    // Each value must be the same reference as in defaultComponents.
    for (const [key, val] of Object.entries(defaultComponents)) {
      expect(merged[key]).toBe(val);
    }
  });

  it("per-call components override defaultComponents entries", () => {
    function CustomH2() {}
    const merged = mergeMdxComponents(undefined, { h2: CustomH2 });
    expect(merged["h2"]).toBe(CustomH2);
    // Other defaults are still present.
    expect(merged["p"]).toBe(defaultComponents.p);
  });

  it("global slot overrides defaultComponents but loses to per-call", () => {
    function GlobalH2() {}
    function PerCallH2() {}
    const merged = mergeMdxComponents({ h2: GlobalH2 }, { h2: PerCallH2 });
    // per-call wins over global slot.
    expect(merged["h2"]).toBe(PerCallH2);
  });

  it("global slot wins over defaultComponents when per-call does not override", () => {
    function GlobalH2() {}
    const merged = mergeMdxComponents({ h2: GlobalH2 }, undefined);
    expect(merged["h2"]).toBe(GlobalH2);
    // Other defaults are unaffected.
    expect(merged["p"]).toBe(defaultComponents.p);
  });

  it("global slot can add new keys not in defaultComponents", () => {
    function GlobalCustom() {}
    const merged = mergeMdxComponents({ MyCustom: GlobalCustom }, undefined);
    expect(merged["MyCustom"]).toBe(GlobalCustom);
  });

  it("per-call can add new keys not in defaultComponents or global slot", () => {
    function PerCallCustom() {}
    const merged = mergeMdxComponents(undefined, { MyWidget: PerCallCustom });
    expect(merged["MyWidget"]).toBe(PerCallCustom);
  });

  it("is idempotent: spreading defaultComponents in per-call yields same values", () => {
    // Existing call sites that spread ...defaultComponents keep working.
    const merged = mergeMdxComponents(undefined, { ...defaultComponents });
    for (const [key, val] of Object.entries(defaultComponents)) {
      expect(merged[key]).toBe(val);
    }
  });

  it("key order is stable: spread in defaultComponents → globalSlot → perCall order", () => {
    function GlobalP() {}
    function PerCallA() {}
    const merged = mergeMdxComponents({ p: GlobalP }, { a: PerCallA });
    // All default keys present, overridden ones replaced.
    const keys = Object.keys(merged);
    const defaultKeys = Object.keys(defaultComponents);
    // Every default key appears.
    for (const k of defaultKeys) {
      expect(keys).toContain(k);
    }
    // p was overridden by global slot.
    expect(merged["p"]).toBe(GlobalP);
    // a was overridden by per-call.
    expect(merged["a"]).toBe(PerCallA);
  });
});

// ---------------------------------------------------------------------------
// `defaultComponents` — htmlOverrides convention (Sub 6).
//
// Each override is a thin passthrough of the markdown element it replaces.
// Tests pin (a) the eleven-entry coverage, (b) the deliberate absence of
// `h1`, (c) the per-component tag + children + extra-prop pass-through
// semantics, and (d) that each component is reachable both via the map
// and via its named-const re-export.
// ---------------------------------------------------------------------------

describe("defaultComponents (htmlOverrides convention)", () => {
  it("exports exactly the eleven zudo-doc entries (h1 deliberately absent)", () => {
    expect(Object.keys(defaultComponents).sort()).toEqual(
      ["a", "blockquote", "code", "h2", "h3", "h4", "ol", "p", "strong", "table", "ul"].sort(),
    );
    // h1 is intentionally not in the map — page titles render from frontmatter.
    expect((defaultComponents as Record<string, unknown>)["h1"]).toBeUndefined();
  });

  it("each map entry is the same reference as its named-const export", () => {
    // Pin tree-shake-import equivalence: a consumer who imports a single
    // override gets exactly the value the map points at.
    expect(defaultComponents.h2).toBe(ContentH2);
    expect(defaultComponents.h3).toBe(ContentH3);
    expect(defaultComponents.h4).toBe(ContentH4);
    expect(defaultComponents.p).toBe(ContentParagraph);
    expect(defaultComponents.a).toBe(ContentLink);
    expect(defaultComponents.strong).toBe(ContentStrong);
    expect(defaultComponents.blockquote).toBe(ContentBlockquote);
    expect(defaultComponents.ul).toBe(ContentUl);
    expect(defaultComponents.ol).toBe(ContentOl);
    expect(defaultComponents.table).toBe(ContentTable);
    expect(defaultComponents.code).toBe(ContentCode);
  });

  it.each([
    ["h2", ContentH2],
    ["h3", ContentH3],
    ["h4", ContentH4],
    ["p", ContentParagraph],
    ["a", ContentLink],
    ["strong", ContentStrong],
    ["blockquote", ContentBlockquote],
    ["ul", ContentUl],
    ["ol", ContentOl],
    ["table", ContentTable],
    ["code", ContentCode],
  ] as const)("renders <%s> with children and extra props passed through", (tag, Component) => {
    const node = Component({
      children: "hello",
      className: "foo",
      "data-test": "x",
    });
    expect(node.type).toBe(tag);
    expect(node.props.children).toBe("hello");
    expect(node.props["className"]).toBe("foo");
    expect(node.props["data-test"]).toBe("x");
    // The passthrough must not invent props the caller did not supply.
    expect(Object.keys(node.props).sort()).toEqual(["children", "className", "data-test"].sort());
    // Stable JSX-element shape (matches Island's contract).
    expect(node.key).toBeNull();
  });

  it("every entry is callable with no props and yields the matching tag", () => {
    // Smoke-test the no-props path so consumers calling `<Tag />` (e.g. an
    // empty `<hr/>`-style override eventually) still get a well-formed node.
    for (const [tag, Component] of Object.entries(defaultComponents)) {
      const node = (
        Component as (props: Record<string, unknown>) => {
          type: string;
          props: Record<string, unknown>;
          key: unknown;
        }
      )({});
      expect(node.type).toBe(tag);
      // children is forwarded as-is (undefined when not supplied).
      expect(node.props["children"]).toBeUndefined();
    }
  });

  it("forwards array children verbatim (no reshape)", () => {
    const children = ["a", { type: "em", props: { children: "b" }, key: null }, "c"];
    const node = ContentParagraph({ children });
    expect(node.props.children).toBe(children);
  });

  it("set-level output-neutrality: every entry is a pure passthrough (no injected props)", () => {
    // Regression guard — if any defaultComponents entry starts injecting a
    // class, data-*, or wrapper element this loop goes red immediately.
    const sentinel = { type: "span", props: {}, key: null };
    for (const [key, Component] of Object.entries(defaultComponents)) {
      const node = (
        Component as (props: Record<string, unknown>) => {
          type: string;
          props: Record<string, unknown>;
          key: unknown;
        }
      )({ children: sentinel, id: "x" });
      // 1. The intrinsic tag is unchanged.
      expect(node.type, `${key}: type`).toBe(key);
      // 2. Exactly the props we passed — nothing injected.
      expect(Object.keys(node.props).sort(), `${key}: prop keys`).toEqual(
        ["children", "id"].sort(),
      );
      // 3. Both values pass through verbatim.
      expect(node.props["children"], `${key}: children`).toBe(sentinel);
      expect(node.props["id"], `${key}: id`).toBe("x");
    }
  });
});

// ---------------------------------------------------------------------------
// Merged-map invariants the MDX emitter relies on.
// ---------------------------------------------------------------------------

describe("mergeMdxComponents invariants", () => {
  // Invariant (a): an unmapped lowercase HTML tag that appears in `.md` source
  // is handled by the MDX emitter itself — it pre-seeds the tag as the
  // intrinsic string ("span" → _components.span = "span") so the browser
  // degrades to the native element. `mergeMdxComponents` correctly omits such
  // a tag from the merged map when no layer supplies an override.
  it("invariant — unmapped lowercase tag absent from all layers: absent from merged map", () => {
    // None of the three layers (defaults, global slot, per-call) supply "span".
    const merged = mergeMdxComponents(
      undefined, // no global slot
      undefined, // no per-call
    );
    // "span" is not in defaultComponents — no override entry.
    expect(merged["span"]).toBeUndefined();
    // The MDX emitter (crates/zfb-content/src/mdx_jsx_emit.rs) pre-seeds
    // `_components.span = "span"` so the browser renders native <span>.
    // mergeMdxComponents does not interfere — the degrade is handled at
    // the MDX emit layer, not by this map.
  });

  it("invariant — unmapped lowercase overridable when a layer supplies it", () => {
    // Confirm that any layer CAN override a tag like "span" that is not in
    // defaultComponents — the spread is open-ended. This proves the
    // degrade-to-default is optional, not forced.
    function CustomSpan() {}
    const mergedViaGlobal = mergeMdxComponents({ span: CustomSpan }, undefined);
    expect(mergedViaGlobal["span"]).toBe(CustomSpan);

    function PerCallSpan() {}
    const mergedViaPerCall = mergeMdxComponents(undefined, { span: PerCallSpan });
    expect(mergedViaPerCall["span"]).toBe(PerCallSpan);
  });

  // Invariant (b): a PascalCase component absent from all three layers produces
  // no entry in the merged map. The MDX emitter emits:
  //   const Note = _components.Note ?? components.Note;
  //   if (!Note) throw new Error("MDX requires `Note` to be passed via the `components` prop");
  // for any PascalCase reference in the source. When `mergeMdxComponents`
  // produces no "Note" entry the emitted guard fires — a hard throw, not a
  // silent undefined render. Proven at the emit layer by
  // `mdx_jsx_pascal_case_components_require_prop` (crates/zfb-content/tests/mdx_jsx_emit.rs).
  it("invariant — PascalCase key absent from all layers: absent from merged map (emitter hard-throws)", () => {
    const merged = mergeMdxComponents(
      undefined, // no global slot
      undefined, // no per-call
    );
    // "Note" is not in defaultComponents and not in any override layer.
    expect(merged["Note"]).toBeUndefined();
    // An uppercase first character confirms the PascalCase identifier contract.
    // The MDX emitter's throw guard (see crates/zfb-content/src/mdx_jsx_emit.rs
    // line ~361) fires when `_components.Note` and `components.Note` are both
    // falsy — which is the case here.
  });

  it("invariant — PascalCase component resolves when any layer supplies it (no throw)", () => {
    // A layer supplying the PascalCase key prevents the emitter's throw.
    function MyNote() {}
    // Via global slot (mdx-components.tsx).
    const mergedViaGlobal = mergeMdxComponents({ Note: MyNote }, undefined);
    expect(mergedViaGlobal["Note"]).toBe(MyNote);

    // Via per-call prop.
    function PerCallNote() {}
    const mergedViaPerCall = mergeMdxComponents(undefined, { Note: PerCallNote });
    expect(mergedViaPerCall["Note"]).toBe(PerCallNote);

    // Per-call wins over global slot for PascalCase too.
    function OverrideNote() {}
    const mergedBoth = mergeMdxComponents({ Note: MyNote }, { Note: OverrideNote });
    expect(mergedBoth["Note"]).toBe(OverrideNote);
  });
});
