// `@takazudo/zfb/content` — explicit content views (#4899 / #4900).
//
// Content is read through a revision-bound `ContentView` that the page router
// hands to `paths(ctx)`, `getStaticProps(ctx)` and `default(props, ctx)`.
// Listing returns metadata and opaque references only; document preparation
// (`prepare`) and raw-source reads (`readSource`) are separate, explicit,
// asynchronous steps. Nothing here touches the filesystem: every source is a
// provider installed by the generated entry (build/dev snapshot, native
// runtime source) or by a test (`createMemoryProvider`).
//
// The accepted contract is recorded on
// https://github.com/Takazudo/zudo-front-builder/issues/4900.

import { Fragment, jsx, jsxs } from "./zudo-react/jsx-runtime.js";
import type { Description } from "./zudo-react/description.js";
import { defaultComponents } from "./content-components.js";

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/** How long a source's data lives. */
export type ContentLifetime = "snapshot" | "runtime";

/** Authored source format of an entry. */
export type ContentFormat = "md" | "mdx" | "tsx";

/** How a prepared document is rendered. */
export type ContentRepresentation = "static" | "executable";

/**
 * Element-name → override component map. Keys are lowercase HTML tag names
 * (`h2`, `p`, `a`, …) or PascalCase custom-component names.
 */
export type MdxComponents = Record<string, unknown>;

/** Props accepted by a prepared entry's `Content` component. */
export interface ContentProps {
  components?: MdxComponents;
}

/** Renderable value returned by `Content`. */
export type ContentElement = Description;

/** One heading allocated by the Markdown/MDX compiler, in document order. */
export interface ContentHeading {
  readonly depth: number;
  readonly text: string;
  readonly slug: string;
}

declare const entryRefBrand: unique symbol;

/**
 * Opaque reference to one entry in one source revision. Obtain it from
 * `list`/`get`; pass it to `prepare`/`readSource`. A reference is bound to the
 * source (provider) that minted it: a view rejects it with `ref-mismatch` when
 * its collection is served by a different source — even one with the same
 * name, revision label, collection and id — or by a different revision of the
 * same source. `revision` is a label scoped to that source, not a global
 * identity.
 */
export interface EntryRef {
  readonly collection: string;
  readonly id: string;
  readonly revision: string;
  readonly [entryRefBrand]: true;
}

/** Immutable metadata for one entry. No body, no component. */
export interface EntryMeta<T = Record<string, unknown>> {
  readonly ref: EntryRef;
  readonly collection: string;
  readonly id: string;
  readonly data: T;
  readonly format: ContentFormat;
  /** Path relative to the collection root, `/`-separated. */
  readonly path: string;
  /** `sha256:<hex>` over the entry's raw source bytes. */
  readonly digest: string;
}

/** Result of the explicit preparation step. */
export interface PreparedEntry<T = Record<string, unknown>> {
  readonly meta: EntryMeta<T>;
  /** Synchronous renderable component. */
  readonly Content: (props?: ContentProps) => ContentElement;
  readonly headings: readonly ContentHeading[];
  readonly representation: ContentRepresentation;
}

/** Raw source text, read explicitly without preparation. */
export interface RawSource {
  readonly ref: EntryRef;
  readonly format: ContentFormat;
  /** Body with frontmatter removed (empty for `.tsx`). */
  readonly body: string;
  /** Full source text as stored. */
  readonly raw: string;
}

/** Describes one source captured by a view. */
export interface ContentSourceInfo {
  readonly name: string;
  readonly lifetime: ContentLifetime;
  /**
   * Revision label of the captured generation, scoped to this source. Two
   * independent sources can report the same label; do not use it alone as a
   * cross-source cache key.
   */
  readonly revision: string;
  readonly collections: readonly string[];
}

/** Immutable, revision-bound content view for one build or request. */
/**
 * Frontmatter type per collection name. Empty by default; `zfb` emits a
 * module augmentation from collection schemas so `list("blog")` is typed:
 *
 * ```ts
 * declare module "@takazudo/zfb/content" {
 *   interface ContentCollections { blog: { title: string } }
 * }
 * ```
 */
// oxlint-disable-next-line no-empty-interface -- augmentation target
export interface ContentCollections {}

/** Frontmatter type of `C`: its registered type, or a plain record. */
export type CollectionData<C extends string> = C extends keyof ContentCollections
  ? ContentCollections[C]
  : Record<string, unknown>;

export interface ContentView {
  /**
   * Composite of the captured source names and revision labels. Stable while
   * sources are. It is not a global identity: views over different sources
   * that share names and labels report the same string, so do not use it
   * alone as a cross-source cache key.
   */
  readonly revision: string;
  sources(): readonly ContentSourceInfo[];
  list<C extends string, T = CollectionData<C>>(collection: C): Promise<readonly EntryMeta<T>[]>;
  get<C extends string, T = CollectionData<C>>(
    collection: C,
    id: string,
  ): Promise<EntryMeta<T> | undefined>;
  prepare<T = Record<string, unknown>>(ref: EntryRef): Promise<PreparedEntry<T>>;
  readSource(ref: EntryRef): Promise<RawSource>;
}

/**
 * Context a page's `paths(ctx)` receives. `content` is the view captured for
 * this evaluation; a prerendered route's view rejects runtime sources.
 */
export interface PathsContext {
  readonly content: ContentView;
}

/**
 * Context a page's `getStaticProps(ctx)` and `default(props, ctx)` receive:
 * the request's content view, the matched URL params and the request.
 */
export interface PageContext {
  readonly content: ContentView;
  readonly params: Readonly<Record<string, string>>;
  readonly request: Request;
}

/**
 * Context passed to `getStaticProps(ctx)`: the page context plus the props
 * the matched `paths()` entry carried (`{ params, ...props }`), or `{}` on a
 * static route. `getStaticProps` is the async page-data step where a page
 * prepares documents.
 */
export interface StaticPropsContext extends PageContext {
  readonly props: Readonly<Record<string, unknown>>;
}

/** Stable error codes carried by `ContentError`. */
export type ContentErrorCode =
  | "unknown-collection"
  | "entry-not-found"
  | "ref-mismatch"
  | "revision-retired"
  | "prepare-failed"
  | "source-failed"
  | "unsupported-source";

/** Every failure raised by the content API. */
export class ContentError extends Error {
  readonly code: ContentErrorCode;
  readonly collection: string | undefined;
  readonly id: string | undefined;
  constructor(
    code: ContentErrorCode,
    message: string,
    detail: { collection?: string; id?: string; cause?: unknown } = {},
  ) {
    super(`[zfb content:${code}] ${message}`, { cause: detail.cause });
    this.name = "ContentError";
    this.code = code;
    this.collection = detail.collection;
    this.id = detail.id;
  }
}

// ---------------------------------------------------------------------------
// Provider SPI
// ---------------------------------------------------------------------------

/** One entry as a provider records it. */
export interface ContentRecord {
  readonly id: string;
  readonly data: unknown;
  readonly format: ContentFormat;
  readonly path: string;
  readonly digest: string;
}

/**
 * A serialized element tree produced by the static representation (#4901).
 * A node is a string (text) or `[kind, name, props, ...children]` where
 * `kind` is 0 = fragment, 1 = intrinsic tag routed through the component map
 * (`_components.<name>`), 2 = required component (`_components.<Name> ??
 * components.<Name>`), 3 = literal intrinsic tag.
 */
export type StaticNode =
  | string
  | readonly [0 | 1 | 2 | 3, string, Readonly<Record<string, unknown>> | null, ...StaticNode[]];

/** A static document: its tree plus the tag list its component map seeds. */
export interface StaticDocument {
  readonly tags: readonly string[];
  readonly components: readonly string[];
  readonly root: readonly StaticNode[];
}

/** What a provider returns from `prepare`. */
export type PreparedDocument =
  | {
      readonly kind: "static";
      readonly document: StaticDocument;
      readonly headings: readonly ContentHeading[];
    }
  | {
      readonly kind: "executable";
      readonly component: (props: ContentProps) => unknown;
      readonly headings: readonly ContentHeading[];
    };

/** One committed, immutable generation of a provider's data. */
export interface ContentGeneration {
  readonly revision: string;
  entries(collection: string): readonly ContentRecord[];
  prepare(collection: string, id: string): Promise<PreparedDocument>;
  readSource(collection: string, id: string): Promise<{ body: string; raw: string }>;
}

/** A content source. Snapshot providers return the same generation forever. */
export interface ContentProvider {
  readonly name: string;
  readonly lifetime: ContentLifetime;
  readonly collections: readonly string[];
  /** Commit/validate and return the latest generation for one request. */
  open(): ContentGeneration | Promise<ContentGeneration>;
}

/** Options for `createContentRuntime`. */
export interface ContentRuntimeOptions {
  readonly providers: readonly ContentProvider[];
}

/** Opens views over a fixed set of providers. */
export interface ContentRuntime {
  readonly providers: readonly ContentProvider[];
  /**
   * Capture one view. `allowRuntime: false` (prerendered pages) makes every
   * runtime collection read fail with `unsupported-source`.
   */
  view(options?: { allowRuntime?: boolean }): Promise<ContentView>;
}

/** Observation emitted to the dev provenance observer. */
export interface ContentObservation {
  readonly kind: "list" | "get" | "prepare" | "source";
  readonly source: string;
  readonly lifetime: ContentLifetime;
  readonly collection: string;
  readonly id?: string;
}

// ---------------------------------------------------------------------------
// Global slots (component overrides, render artifacts, dev observer)
// ---------------------------------------------------------------------------

type ZfbGlobalNamespace = {
  mdxComponents?: MdxComponents;
  renderArtifacts?: boolean;
  contentObserver?: (observation: ContentObservation) => void;
};

function zfbGlobal(): ZfbGlobalNamespace | undefined {
  return (globalThis as typeof globalThis & { __zfb?: ZfbGlobalNamespace }).__zfb;
}

function observe(observation: ContentObservation): void {
  const observer = zfbGlobal()?.contentObserver;
  if (typeof observer === "function") observer(observation);
}

// ---------------------------------------------------------------------------
// Runtime / view implementation
// ---------------------------------------------------------------------------

const REF_BRAND = Symbol.for("zfb.content.entryRef");

/** The provider that minted each reference; module-private, so not forgeable. */
const refOwners = new WeakMap<object, ContentProvider>();

function mintRef(
  provider: ContentProvider,
  collection: string,
  id: string,
  revision: string,
): EntryRef {
  const ref = { collection, id, revision } as Record<PropertyKey, unknown>;
  Object.defineProperty(ref, REF_BRAND, { value: true, enumerable: false });
  Object.freeze(ref);
  refOwners.set(ref, provider);
  return ref as unknown as EntryRef;
}

function isRef(value: unknown): value is EntryRef {
  return (
    typeof value === "object" &&
    value !== null &&
    (value as Record<symbol, unknown>)[REF_BRAND] === true
  );
}

function deepFreeze<T>(value: T): T {
  if (typeof value === "object" && value !== null && !Object.isFrozen(value)) {
    Object.freeze(value);
    for (const key of Object.keys(value)) {
      deepFreeze((value as Record<string, unknown>)[key]);
    }
  }
  return value;
}

/** Per-generation caches, released with the generation object. */
interface GenerationCache {
  readonly metas: Map<string, readonly EntryMeta<unknown>[]>;
  readonly byId: Map<string, Map<string, EntryMeta<unknown>>>;
  readonly prepared: Map<string, Promise<PreparedEntry<unknown>>>;
}

// Keyed by provider as well, so a generation object shared by two providers
// never hands out references owned by the wrong one.
const generationCaches = new WeakMap<
  ContentProvider,
  WeakMap<ContentGeneration, GenerationCache>
>();
const PREPARED_CACHE_LIMIT = 256;

function cacheFor(provider: ContentProvider, generation: ContentGeneration): GenerationCache {
  let byGeneration = generationCaches.get(provider);
  if (byGeneration === undefined) {
    byGeneration = new WeakMap();
    generationCaches.set(provider, byGeneration);
  }
  let cache = byGeneration.get(generation);
  if (cache === undefined) {
    cache = { metas: new Map(), byId: new Map(), prepared: new Map() };
    byGeneration.set(generation, cache);
  }
  return cache;
}

function metasFor(
  provider: ContentProvider,
  generation: ContentGeneration,
  collection: string,
): readonly EntryMeta<unknown>[] {
  const cache = cacheFor(provider, generation);
  const cached = cache.metas.get(collection);
  if (cached !== undefined) return cached;
  const metas = generation.entries(collection).map((record) =>
    Object.freeze({
      ref: mintRef(provider, collection, record.id, generation.revision),
      collection,
      id: record.id,
      data: deepFreeze(record.data ?? {}),
      format: record.format,
      path: record.path,
      digest: record.digest,
    }),
  );
  const frozen = Object.freeze(metas);
  cache.metas.set(collection, frozen);
  cache.byId.set(collection, new Map(frozen.map((meta) => [meta.id, meta])));
  return frozen;
}

/** Build a runtime over a fixed provider set. Collection names must be unique. */
export function createContentRuntime(options: ContentRuntimeOptions): ContentRuntime {
  const providers = Object.freeze([...options.providers]);
  const owner = new Map<string, ContentProvider>();
  const names = new Set<string>();
  for (const provider of providers) {
    if (names.has(provider.name)) {
      throw new ContentError(
        "source-failed",
        `two content providers share the name "${provider.name}"`,
      );
    }
    names.add(provider.name);
    for (const collection of provider.collections) {
      const existing = owner.get(collection);
      if (existing !== undefined) {
        throw new ContentError(
          "source-failed",
          `collection "${collection}" is owned by both "${existing.name}" and "${provider.name}"`,
          { collection },
        );
      }
      owner.set(collection, provider);
    }
  }
  return {
    providers,
    async view(viewOptions = {}) {
      const allowRuntime = viewOptions.allowRuntime ?? true;
      const generations = new Map<ContentProvider, ContentGeneration | ContentError>();
      for (const provider of providers) {
        if (provider.lifetime === "runtime" && !allowRuntime) {
          generations.set(
            provider,
            new ContentError(
              "unsupported-source",
              `runtime source "${provider.name}" cannot be read by a prerendered route; ` +
                "export `prerender = false` from the page, or declare the collection with " +
                'lifetime "snapshot"',
            ),
          );
          continue;
        }
        try {
          generations.set(provider, await provider.open());
        } catch (cause) {
          generations.set(
            provider,
            cause instanceof ContentError
              ? cause
              : new ContentError(
                  "source-failed",
                  `source "${provider.name}" could not be opened: ${errorMessage(cause)}`,
                  { cause },
                ),
          );
        }
      }
      return createView(providers, owner, generations);
    },
  };
}

function errorMessage(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause);
}

function createView(
  providers: readonly ContentProvider[],
  owner: ReadonlyMap<string, ContentProvider>,
  generations: ReadonlyMap<ContentProvider, ContentGeneration | ContentError>,
): ContentView {
  const revisionParts: string[] = [];
  const infos: ContentSourceInfo[] = [];
  for (const provider of providers) {
    const generation = generations.get(provider);
    const revision =
      generation instanceof ContentError || generation === undefined
        ? `!${generation?.code ?? "missing"}`
        : generation.revision;
    revisionParts.push(`${provider.name}@${revision}`);
    infos.push(
      Object.freeze({
        name: provider.name,
        lifetime: provider.lifetime,
        revision,
        collections: Object.freeze([...provider.collections]),
      }),
    );
  }
  const frozenInfos = Object.freeze(infos);

  const resolve = (
    collection: string,
  ): { provider: ContentProvider; generation: ContentGeneration } => {
    const provider = owner.get(collection);
    if (provider === undefined) {
      throw new ContentError(
        "unknown-collection",
        `no source owns collection "${collection}" (known: ${[...owner.keys()].sort().join(", ") || "none"})`,
        { collection },
      );
    }
    const generation = generations.get(provider);
    if (generation instanceof ContentError) throw generation;
    if (generation === undefined) {
      throw new ContentError("source-failed", `source "${provider.name}" was not opened`, {
        collection,
      });
    }
    return { provider, generation };
  };

  const resolveRef = (
    ref: EntryRef,
  ): { provider: ContentProvider; generation: ContentGeneration; meta: EntryMeta<unknown> } => {
    if (!isRef(ref)) {
      throw new ContentError(
        "ref-mismatch",
        "expected an entry reference returned by list()/get() of a content view",
      );
    }
    const { provider, generation } = resolve(ref.collection);
    if (refOwners.get(ref) !== provider) {
      throw new ContentError(
        "ref-mismatch",
        `reference to "${ref.collection}/${ref.id}" belongs to a different content source ` +
          `than source "${provider.name}" that this view reads "${ref.collection}" from`,
        { collection: ref.collection, id: ref.id },
      );
    }
    if (ref.revision !== generation.revision) {
      throw new ContentError(
        "ref-mismatch",
        `reference to "${ref.collection}/${ref.id}" belongs to revision ${ref.revision}, ` +
          `but this view captured ${generation.revision} of source "${provider.name}"`,
        { collection: ref.collection, id: ref.id },
      );
    }
    metasFor(provider, generation, ref.collection);
    const meta = cacheFor(provider, generation).byId.get(ref.collection)?.get(ref.id);
    if (meta === undefined) {
      throw new ContentError(
        "entry-not-found",
        `entry "${ref.id}" is not in collection "${ref.collection}" at revision ${generation.revision}`,
        { collection: ref.collection, id: ref.id },
      );
    }
    return { provider, generation, meta };
  };

  return Object.freeze({
    revision: revisionParts.join(";"),
    sources: () => frozenInfos,
    async list<T>(collection: string): Promise<readonly EntryMeta<T>[]> {
      const { provider, generation } = resolve(collection);
      observe({ kind: "list", source: provider.name, lifetime: provider.lifetime, collection });
      return metasFor(provider, generation, collection) as readonly EntryMeta<T>[];
    },
    async get<T>(collection: string, id: string): Promise<EntryMeta<T> | undefined> {
      const { provider, generation } = resolve(collection);
      observe({ kind: "get", source: provider.name, lifetime: provider.lifetime, collection, id });
      metasFor(provider, generation, collection);
      return cacheFor(provider, generation).byId.get(collection)?.get(id) as
        | EntryMeta<T>
        | undefined;
    },
    async prepare<T>(ref: EntryRef): Promise<PreparedEntry<T>> {
      const { provider, generation, meta } = resolveRef(ref);
      observe({
        kind: "prepare",
        source: provider.name,
        lifetime: provider.lifetime,
        collection: meta.collection,
        id: meta.id,
      });
      const cache = cacheFor(provider, generation).prepared;
      const key = `${meta.collection}\u0000${meta.id}`;
      let pending = cache.get(key);
      if (pending === undefined) {
        pending = preparedEntry(generation, meta);
        cache.set(key, pending);
        // Drop failures so a later request can retry; bound the table.
        pending.catch(() => cache.delete(key));
        if (cache.size > PREPARED_CACHE_LIMIT) {
          const oldest = cache.keys().next().value;
          if (oldest !== undefined) cache.delete(oldest);
        }
      }
      return pending as Promise<PreparedEntry<T>>;
    },
    async readSource(ref: EntryRef): Promise<RawSource> {
      const { provider, generation, meta } = resolveRef(ref);
      observe({
        kind: "source",
        source: provider.name,
        lifetime: provider.lifetime,
        collection: meta.collection,
        id: meta.id,
      });
      const { body, raw } = await generation.readSource(meta.collection, meta.id);
      return Object.freeze({ ref: meta.ref, format: meta.format, body, raw });
    },
  });
}

async function preparedEntry(
  generation: ContentGeneration,
  meta: EntryMeta<unknown>,
): Promise<PreparedEntry<unknown>> {
  let document: PreparedDocument;
  try {
    document = await generation.prepare(meta.collection, meta.id);
  } catch (cause) {
    if (cause instanceof ContentError) throw cause;
    throw new ContentError(
      "prepare-failed",
      `could not prepare "${meta.collection}/${meta.id}": ${errorMessage(cause)}`,
      { collection: meta.collection, id: meta.id, cause },
    );
  }
  const regionId = contentRegionId(meta.collection, meta.id);
  const render =
    document.kind === "static"
      ? (props: ContentProps) => renderStaticDocument(document.document, props)
      : document.component;
  const Content = (props: ContentProps = {}): ContentElement => {
    const zfb = zfbGlobal();
    const rendered = render({
      ...props,
      components: mergeMdxComponents(zfb?.mdxComponents, props.components),
    }) as ContentElement;
    return zfb?.renderArtifacts === true ? wrapInRenderRegion(regionId, rendered) : rendered;
  };
  return Object.freeze({
    meta,
    Content,
    headings: deepFreeze([...document.headings]),
    representation: document.kind,
  });
}

/**
 * Region id the build's render-artifact extraction joins metadata on
 * (epic #2421). One per entry, independent of the representation.
 */
export function contentRegionId(collection: string, id: string): string {
  return `content://${collection}/${id}`;
}

// ---------------------------------------------------------------------------
// Shared static renderer (#4901)
// ---------------------------------------------------------------------------

/**
 * Render a static document with the same component resolution as a compiled
 * MDX module: a map seeded with `{ tag: "tag" }` for every intrinsic it uses,
 * overlaid by `components`; PascalCase components resolve through that map
 * and are required.
 */
export function renderStaticDocument(document: StaticDocument, props: ContentProps): unknown {
  const components = props.components ?? {};
  const resolved: Record<string, unknown> = {};
  for (const tag of document.tags) resolved[tag] = tag;
  Object.assign(resolved, components);
  for (const name of document.components) {
    const component = resolved[name] ?? components[name];
    if (!component) {
      throw new Error(`MDX requires \`${name}\` to be passed via the \`components\` prop`);
    }
    resolved[name] = component;
  }
  return jsx(Fragment, { children: renderChildren(document.root, resolved) });
}

function renderChildren(nodes: readonly StaticNode[], resolved: Record<string, unknown>): unknown {
  if (nodes.length === 0) return undefined;
  if (nodes.length === 1) return renderNode(nodes[0] as StaticNode, resolved);
  return nodes.map((node) => renderNode(node, resolved));
}

function renderNode(node: StaticNode, resolved: Record<string, unknown>): unknown {
  if (typeof node === "string") return node;
  const [kind, name, props, ...children] = node;
  const type =
    kind === 0 ? Fragment : kind === 1 || kind === 2 ? resolved[name] : (name as unknown);
  const nextProps: Record<string, unknown> = { ...(props ?? {}) };
  const rendered = children.length === 0 ? undefined : renderChildren(children, resolved);
  if (rendered !== undefined) nextProps["children"] = rendered;
  const factory = children.length > 1 ? jsxs : jsx;
  return factory(type as Parameters<typeof jsx>[0], nextProps);
}

// ---------------------------------------------------------------------------
// In-memory provider (tests and embedders)
// ---------------------------------------------------------------------------

/** One in-memory entry. */
export interface MemoryEntry {
  readonly id: string;
  readonly data?: unknown;
  readonly format?: ContentFormat;
  readonly path?: string;
  /** Raw source text; `body` defaults to it. */
  readonly raw?: string;
  readonly body?: string;
  /** Preparation result. Omit to make `prepare` fail with `prepare-failed`. */
  readonly prepared?: PreparedDocument;
}

/** Options for `createMemoryProvider`. */
export interface MemoryProviderOptions {
  readonly name?: string;
  readonly lifetime?: ContentLifetime;
  readonly collections: Readonly<Record<string, readonly MemoryEntry[]>>;
}

/** A mutable in-memory source whose `commit` publishes a new generation. */
export interface MemoryProvider extends ContentProvider {
  /** Replace the data atomically; returns the new revision. */
  commit(collections: Readonly<Record<string, readonly MemoryEntry[]>>): string;
  /** Number of `prepare` calls served, for structural assertions. */
  readonly prepareCount: number;
}

/**
 * Explicit in-memory provider. Each `commit` creates a new immutable
 * generation; views already holding the previous generation keep it.
 */
export function createMemoryProvider(options: MemoryProviderOptions): MemoryProvider {
  const collections = Object.keys(options.collections).sort();
  let serial = 0;
  let prepareCount = 0;
  const build = (data: Readonly<Record<string, readonly MemoryEntry[]>>): ContentGeneration => {
    for (const name of Object.keys(data)) {
      if (!collections.includes(name)) {
        throw new ContentError(
          "source-failed",
          `memory provider cannot add collection "${name}" after creation`,
          { collection: name },
        );
      }
    }
    serial += 1;
    const revision = `m${serial}`;
    const table = new Map<string, Map<string, MemoryEntry>>();
    for (const name of collections) {
      const byId = new Map<string, MemoryEntry>();
      for (const entry of data[name] ?? []) {
        if (byId.has(entry.id)) {
          throw new ContentError(
            "source-failed",
            `duplicate id "${entry.id}" in collection "${name}"`,
            { collection: name, id: entry.id },
          );
        }
        byId.set(entry.id, entry);
      }
      table.set(name, byId);
    }
    const find = (collection: string, id: string): MemoryEntry => {
      const entry = table.get(collection)?.get(id);
      if (entry === undefined) {
        throw new ContentError("entry-not-found", `entry "${collection}/${id}" is not present`, {
          collection,
          id,
        });
      }
      return entry;
    };
    return Object.freeze({
      revision,
      entries: (collection: string) =>
        [...(table.get(collection)?.values() ?? [])]
          .sort((a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0))
          .map((entry) => ({
            id: entry.id,
            data: entry.data ?? {},
            format: entry.format ?? "md",
            path: entry.path ?? `${entry.id}.${entry.format ?? "md"}`,
            digest: `memory:${revision}:${entry.id}`,
          })),
      prepare: async (collection: string, id: string) => {
        const entry = find(collection, id);
        prepareCount += 1;
        if (entry.prepared === undefined) {
          throw new ContentError(
            "prepare-failed",
            `memory entry "${collection}/${id}" has no prepared document`,
            { collection, id },
          );
        }
        return entry.prepared;
      },
      readSource: async (collection: string, id: string) => {
        const entry = find(collection, id);
        const raw = entry.raw ?? entry.body ?? "";
        return { raw, body: entry.body ?? raw };
      },
    });
  };
  let current = build(options.collections);
  return {
    name: options.name ?? "memory",
    lifetime: options.lifetime ?? "snapshot",
    collections,
    open: () => current,
    commit(data) {
      current = build(data);
      return current.revision;
    },
    get prepareCount() {
      return prepareCount;
    },
  };
}

// ---------------------------------------------------------------------------
// Build/dev snapshot provider (installed by the generated entry)
// ---------------------------------------------------------------------------

/** Executable module namespace for one compiled entry. */
export interface SnapshotModule {
  readonly default: (props: ContentProps) => unknown;
  readonly headings?: readonly ContentHeading[];
}

/** Payload the generated entry passes to `createSnapshotProvider`. */
export interface SnapshotProviderInput {
  readonly name?: string;
  readonly revision: string;
  readonly collections: Readonly<Record<string, readonly ContentRecord[]>>;
  /** Raw source text keyed by collection then id. */
  readonly sources: Readonly<Record<string, Readonly<Record<string, string>>>>;
  /** Static documents keyed by collection then id (#4901). */
  readonly documents?: Readonly<
    Record<
      string,
      Readonly<Record<string, { document: StaticDocument; headings: readonly ContentHeading[] }>>
    >
  >;
  /** Lazy executable modules keyed by collection then id. */
  readonly modules?: Readonly<
    Record<string, Readonly<Record<string, () => SnapshotModule | Promise<SnapshotModule>>>>
  >;
}

/** Counters exposed for structural tests (no timing). */
export interface SnapshotProviderCounters {
  staticPrepares: number;
  executablePrepares: number;
}

/**
 * The snapshot source the build/dev pipeline embeds. Metadata and raw source
 * are data; preparation resolves a static document or loads the entry's
 * executable module only when asked.
 */
export function createSnapshotProvider(
  input: SnapshotProviderInput,
): ContentProvider & { readonly counters: SnapshotProviderCounters } {
  const counters: SnapshotProviderCounters = { staticPrepares: 0, executablePrepares: 0 };
  const collections = Object.keys(input.collections).sort();
  const generation: ContentGeneration = Object.freeze({
    revision: input.revision,
    entries: (collection: string) => input.collections[collection] ?? [],
    prepare: async (collection: string, id: string): Promise<PreparedDocument> => {
      const staticDoc = input.documents?.[collection]?.[id];
      if (staticDoc !== undefined) {
        counters.staticPrepares += 1;
        return { kind: "static", document: staticDoc.document, headings: staticDoc.headings };
      }
      const load = input.modules?.[collection]?.[id];
      if (load === undefined) {
        throw new ContentError(
          "prepare-failed",
          `"${collection}/${id}" has no prepared representation in this build ` +
            "(its source failed to compile; see the build diagnostics)",
          { collection, id },
        );
      }
      counters.executablePrepares += 1;
      const mod = await load();
      return { kind: "executable", component: mod.default, headings: mod.headings ?? [] };
    },
    readSource: async (collection: string, id: string) => {
      const raw = input.sources[collection]?.[id];
      if (raw === undefined) {
        throw new ContentError("entry-not-found", `no source text for "${collection}/${id}"`, {
          collection,
          id,
        });
      }
      return { raw, body: stripFrontmatter(raw) };
    },
  });
  return {
    name: input.name ?? "files",
    lifetime: "snapshot",
    collections,
    open: () => generation,
    counters,
  };
}

function stripFrontmatter(raw: string): string {
  const text = raw.startsWith("﻿") ? raw.slice(1) : raw;
  const match = /^---\r?\n[\s\S]*?\r?\n---[ \t]*(?:\r?\n|$)/.exec(text);
  return match === null ? text : text.slice(match[0].length);
}

// ---------------------------------------------------------------------------
// Native runtime provider (Rust host owned)
// ---------------------------------------------------------------------------

type HostContentCall = (operation: string, payload: string) => Promise<string>;

function hostContent(): HostContentCall | undefined {
  const host = (globalThis as typeof globalThis & { __zfbHost?: { content?: HostContentCall } })
    .__zfbHost;
  return typeof host?.content === "function" ? host.content.bind(host) : undefined;
}

interface HostOpenResult {
  readonly revision: string;
  readonly collections: Readonly<Record<string, readonly ContentRecord[]>>;
}

/** Options for `createHostRuntimeProvider`. */
export interface HostProviderOptions {
  readonly name: string;
  readonly collections: readonly string[];
  /**
   * Lifetime the source reports. `"runtime"` (default) is a request-time
   * source. `zfb dev` serves its snapshot collections through the host as
   * well (#4902) and passes `"snapshot"` so prerendered routes may read them.
   */
  readonly lifetime?: ContentLifetime;
  /**
   * Bundled executable modules keyed by collection then id. The host answers
   * `prepare` with `{ kind: "module" }` for an entry it cannot represent
   * statically; the provider then loads the module from this table.
   */
  readonly modules?: SnapshotProviderInput["modules"];
}

/**
 * Content source served by the native Rust host. `open()` asks the host to
 * validate the source at read time and returns the latest committed
 * generation. Unavailable outside the native host (`unsupported-source`).
 */
export function createHostRuntimeProvider(options: HostProviderOptions): ContentProvider {
  const call = async (operation: string, payload: unknown): Promise<unknown> => {
    const host = hostContent();
    if (host === undefined) {
      throw new ContentError(
        "unsupported-source",
        `runtime source "${options.name}" needs the native zfb host; this deployment has no local content provider`,
      );
    }
    const raw = await host(operation, JSON.stringify(payload));
    const parsed = JSON.parse(raw) as
      | { ok: true; value: unknown }
      | { ok: false; code: string; message: string };
    if (!parsed.ok) {
      throw new ContentError(parsed.code as ContentErrorCode, parsed.message);
    }
    return parsed.value;
  };
  const prepareModule = async (collection: string, id: string): Promise<PreparedDocument> => {
    const load = options.modules?.[collection]?.[id];
    if (load === undefined) {
      throw new ContentError(
        "prepare-failed",
        `"${collection}/${id}" needs executable preparation, but the current bundle carries ` +
          "no module for it; a rebundle is pending — reload once it completes",
        { collection, id },
      );
    }
    const mod = await load();
    return { kind: "executable", component: mod.default, headings: mod.headings ?? [] };
  };
  return {
    name: options.name,
    lifetime: options.lifetime ?? "runtime",
    collections: Object.freeze([...options.collections]),
    async open() {
      const opened = (await call("open", { source: options.name })) as HostOpenResult;
      const revision = opened.revision;
      return Object.freeze({
        revision,
        entries: (collection: string) => opened.collections[collection] ?? [],
        prepare: async (collection: string, id: string): Promise<PreparedDocument> => {
          const prepared = (await call("prepare", {
            source: options.name,
            revision,
            collection,
            id,
          })) as PreparedDocument | { readonly kind: "module" };
          return prepared.kind === "module" ? prepareModule(collection, id) : prepared;
        },
        readSource: async (collection: string, id: string) =>
          (await call("source", { source: options.name, revision, collection, id })) as {
            body: string;
            raw: string;
          },
      });
    },
  };
}

// ---------------------------------------------------------------------------
// Render-region sentinels (epic #2421)
// ---------------------------------------------------------------------------

const RENDER_REGION_ATTR = "data-zfb-render-region";
const REGION_ID_ATTR = "data-zfb-region-id";

function wrapInRenderRegion(regionId: string, rendered: ContentElement): ContentElement {
  return jsxs(Fragment, {
    children: [
      renderRegionMarker("start", regionId),
      rendered,
      renderRegionMarker("end", regionId),
    ],
  });
}

function renderRegionMarker(edge: "start" | "end", regionId: string): ContentElement {
  return jsx("template" as Parameters<typeof jsx>[0], {
    [RENDER_REGION_ATTR]: edge,
    [REGION_ID_ATTR]: regionId,
  });
}

// ---------------------------------------------------------------------------
// Component-map precedence
// ---------------------------------------------------------------------------

/**
 * Merge component maps: `defaultComponents` → global slot
 * (`globalThis.__zfb.mdxComponents`) → per-call `components`.
 */
export function mergeMdxComponents(
  globalSlot: MdxComponents | undefined,
  perCall: MdxComponents | undefined,
): MdxComponents {
  return { ...defaultComponents, ...globalSlot, ...perCall };
}
