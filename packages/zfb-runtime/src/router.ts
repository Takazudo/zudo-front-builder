// `@takazudo/zfb-runtime` — Hono-based page router.
//
// `createPageRouter` is the JS-side entry point for ADR-007's SSG-first
// architecture. The pipeline goes:
//
//   user pages/ + content/ + layouts/ + components/
//     → esbuild bundle (T3)            // single ESM file
//     → embedded V8 host (T6)          // same WinterCG surface as CF Workers
//     → createPageRouter({ pages, content })
//     → (request) => Promise<Response>
//
// The bundle's Worker entry point shape is documented in the package
// README. The contract is intentionally minimal: one factory call returns
// one fetch handler. Hono is an implementation detail — callers should
// not depend on the Hono types leaking through. The exposed surface is
// the four types here plus the `createPageRouter` function.
//
// Content (#4900): the router captures one revision-bound `ContentView` per
// request from the supplied `ContentRuntime` and passes it explicitly as
// `ctx.content` to `paths(ctx)`, `getStaticProps(ctx)` and
// `default(props, ctx)`. There is no ambient content global.
//
// ## Synthetic `__paths__` endpoint
//
// The Rust build pipeline needs to evaluate non-literal `paths()` exports
// (e.g. those that list a collection through `ctx.content`)
// at runtime against the running embedded host. The router exposes a
// synthetic internal endpoint:
//
//   GET /__paths__/<percent-encoded-route-key>
//
// When a page registered at `route` has a `paths` export, the handler calls
// it and returns the JSON-serialized array as `application/json`. If the
// `paths` export is missing or throws, the response is a descriptive 500.
// This endpoint is only meant for the build pipeline — it is safe to leave
// registered in production. During build/check/dev route scans, `zfb-router`
// rejects `pages/__paths__/<...>` with `RouterError::ReservedRoutePrefix`.
// The warning below remains as belt-and-braces for `createPageRouter` callers
// that hand-build `pages` and therefore bypass the scanner.

import { Hono } from "hono";
import type {
  ContentRuntime,
  ContentView,
  PageContext,
  PathsContext,
  StaticPropsContext,
} from "@takazudo/zfb/content";

export type { PageContext, PathsContext, StaticPropsContext };

import { renderToString } from "@takazudo/zfb/zudo-react/server";
import { isStablePaths } from "./stable-paths.js";
import { isPathsEntry, type PathsEntry } from "./paths-entry.js";
import { createHtmlAssetFinalizer, type PageAssetManifest } from "./page-assets.js";
import { htmlPageResponse, isHtmlPage, mediaType } from "./html-page.js";

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/**
 * Heading metadata emitted by the MDX `headings` export (T4). Cross-ref:
 * `crates/zfb-content/src/mdx_jsx_emit.rs`. Optional on the page-module
 * shape — non-MDX pages won't carry it.
 */
export interface PageHeading {
  readonly depth: number;
  readonly slug: string;
  readonly text: string;
}

/**
 * The shape every page module must export.
 *
 * - `default`: the JSX page component, called as `default(props, ctx)`.
 *   `props` are the matching `paths()` entry's props (for dynamic routes)
 *   with `getStaticProps`' returned props (if exported) spread over them;
 *   `ctx` is the request's `PageContext`. The return value is fed straight
 *   to the owned server renderer's `renderToString`. A dynamic route with no
 *   `paths()` export is called with `{ params: urlParams }` instead of
 *   `{}` — see `createPageRouter`'s JSDoc for the full componentInput
 *   derivation table. It may also return a raw `Response` (passed through
 *   untouched), a string (sent verbatim), or an `htmlPage(...)` result from
 *   `@takazudo/zfb-runtime/server` (HTML with its own status and headers).
 * - `prerender`: literal `false` opts a route OUT of build-time SSG (T5
 *   contract). The page router still serves it under the embedded V8 host
 *   so dev mode behaves identically; SSG callers filter the route list before
 *   driving the renderer.
 * - `injectHeadAssets`: literal `false` stops the production request-time
 *   router from adding the build's CSS `<link>` and islands `<script>` tags
 *   to this page's managed HTML (#4914). Known stable asset URLs the page
 *   writes itself are still rewritten to their final URLs, and authored tags
 *   are kept. Omitted or `true` keeps the automatic tags. It does not change
 *   SSG output or `zfb dev`.
 * - `contentType`: optional override for non-HTML routes (e.g.
 *   `application/xml` for `rss.xml.tsx`). Default is
 *   `text/html; charset=utf-8`. Cross-ref shipped #49.
 * - `headings`: optional list emitted by MDX (T4).
 * - `paths`: optional dynamic-route enumerator. Called at build time by
 *   the `__paths__` synthetic endpoint to produce the concrete URL list
 *   for this route template. May be async. Returns an array of
 *   `{ params, props? }` objects identical in shape to the Astro/zfb
 *   `paths()` contract.
 *   **Evaluated once per content revision** — the result is memoised per
 *   `(route, ctx.content.revision)` and shared across the `/__paths__`
 *   handler and all per-page render requests that captured that revision.
 *   Snapshot-only routes therefore evaluate once per router, so every entry
 *   rendered within a single build sees the same returned array; a runtime
 *   source revision re-enumerates on the next request. Ordinary arrays
 *   remain mutable and are validated on each request; `stablePaths()`
 *   explicitly captures an owned snapshot eligible for validation reuse.
 * - `getStaticProps`: optional async page-data step for any route. Called
 *   once per request before `default`, with the matched `paths()` props.
 *   This is where a page prepares documents (`ctx.content.prepare(ref)`).
 *   Must return `{ props: Record<string, unknown> }`; the returned `props`
 *   are spread over the matched props into the `default` component's props.
 *
 * `Paths` defaults to the legacy mutable array type. Annotated stable modules
 * can opt in with `PageModule<readonly StablePathsEntry[]>`; modules passed
 * directly to `createPageRouter` may instead infer their readonly return type.
 */
export interface PageModule<Paths extends readonly unknown[] = unknown[]> {
  readonly default: (props: Record<string, unknown>, ctx: PageContext) => unknown;
  readonly prerender?: boolean;
  readonly injectHeadAssets?: boolean;
  readonly contentType?: string;
  readonly headings?: readonly PageHeading[];
  readonly paths?: (ctx: PathsContext) => Paths | Promise<Paths>;
  readonly getStaticProps?: (
    ctx: StaticPropsContext,
  ) => Promise<{ props: Record<string, unknown> }>;
}

/**
 * One page registered with the router.
 *
 * `route` is a Hono path pattern (e.g. `/`, `/blog/:slug`,
 * `/blog/page/:page`). `module` is a thunk so the bundle can use code
 * splitting if it wants to — today the bundler emits everything as one
 * ESM file and the thunk simply returns the already-loaded module.
 */
export interface PageDefinition<Paths extends readonly unknown[] = unknown[]> {
  readonly route: string;
  readonly module: () => Promise<PageModule<Paths>>;
}

/** Options accepted by [`createPageRouter`]. */
export interface CreatePageRouterOptions<Paths extends readonly unknown[] = unknown[]> {
  /** Pages to register. Order does not affect routing — Hono dispatches by path. */
  readonly pages: readonly PageDefinition<Paths>[];
  /** @internal The CLI's classified SSR route keys for the shared native bundle. */
  readonly nativeSsrRoutes?: readonly string[];
  /**
   * Content sources. The generated entry installs the build/dev snapshot
   * provider and, in native dev, any runtime providers. One view is captured
   * per request and passed as `ctx.content`.
   */
  readonly content: ContentRuntime;
  /**
   * When `true`, the 500 body for an error thrown by a page, `paths()`,
   * `getStaticProps()` or the content view names the route and carries the
   * message (and, for a page or `getStaticProps()`, the stack). When
   * `false`, the body is a generic `Internal Server Error` and that report
   * goes to `console.error` instead. When omitted, the runtime checks
   * `globalThis.__zfb.ssrDebug` at request time: that flag is set by the
   * embedded V8 build/dev host (`globals_shim.js`) and is absent on the
   * production Cloudflare Workers runtime.
   *
   * Default is effectively OFF for production (no flag ⇒ generic body).
   * Useful for explicit injection in unit tests without global mutation.
   */
  readonly includeErrorStack?: boolean;
  /**
   * Native `zfb dev` only (#4750). When `true`, an eligible URL ending in one
   * literal trailing slash selects the same route, with the same params, as its
   * slashless form (see [`devTrailingSlashLookupPath`]). Only route selection
   * changes: the handler still receives the original `Request`, so
   * `request.url`, query, method, headers and body are untouched, and no
   * redirect is issued.
   *
   * The dev server sets it through the generated entry when the project
   * configures `trailingSlash: true`; `zfb build` and production Workers never
   * set it, so their routing stays strict. Omitted or `false` keeps Hono's
   * default strict path matching.
   */
  readonly devTrailingSlashDispatch?: boolean;
  /**
   * Finalized production asset record (#4887). `zfb build` passes it to the
   * SSR-only runtime bundle; dev and SSG bundles never do. It is copied and
   * frozen once here. When it is non-empty, managed HTML (a JSX result whose
   * content type is `text/html`, or an `htmlPage(...)` result) gets its stable
   * asset URLs replaced with final URLs and the CSS and islands tags added
   * before `</head>` when missing. A page exporting `injectHeadAssets = false`
   * keeps the URL rewrite but gets no automatic tags. Strings, non-HTML pages
   * and raw `Response` results are never touched. Omitted or empty leaves
   * responses unchanged.
   */
  readonly assets?: PageAssetManifest;
}

/**
 * Fetch-handler shape returned by [`createPageRouter`]. Shaped as a plain
 * function (not a Hono `app`) so the consumer's contract is exactly
 * "Worker-style fetch handler" with no leaked renderer types.
 */
export type PageRouter = (request: Request) => Promise<Response>;

// ---------------------------------------------------------------------------
// Implementation
// ---------------------------------------------------------------------------

/**
 * Default content-type when a page module does not override.
 *
 * Aligned with #49's per-page `contentType` convention: the default
 * served for HTML pages is `text/html; charset=utf-8`. Tests pin this
 * verbatim because the embedded V8 host does NOT auto-set a charset.
 */
const DEFAULT_CONTENT_TYPE = "text/html; charset=utf-8";

/**
 * Issue #530: prepend `<!doctype html>\n` to SSR-rendered HTML bodies that
 * lack a doctype declaration, mirroring the guard in
 * `crates/zfb-build/src/renderer.rs::render_one_inner` (issue #524).
 *
 * Gate conditions (all must hold to prepend):
 *   1. `contentType` media-type (before `;`) is `text/html` (case-insensitive).
 *   2. The body, after stripping an optional UTF-8 BOM (U+FEFF) and leading
 *      ASCII whitespace, starts with `<html` (case-insensitive) — i.e. it is
 *      an `<html>`-rooted document, not XML / JSON / a fragment.
 *   3. The body (same stripped prefix) does NOT already begin with `<!doctype`
 *      (case-insensitive).
 *
 * Deliberately NOT shared with the Rust side — duplication of a 5-line guard
 * is the right call rather than introducing a new cross-language boundary.
 */
function ensureHtml5Doctype(body: string, contentType: string): string {
  if (mediaType(contentType) !== "text/html") return body;
  // Strip optional BOM and leading whitespace to inspect the root element.
  // Only the first nine characters decide, so only they are lower-cased.
  const head = body.replace(/^﻿/, "").trimStart().slice(0, 9).toLowerCase();
  if (!head.startsWith("<!doctype") && head.startsWith("<html")) {
    return `<!doctype html>\n${body}`;
  }
  return body;
}

/**
 * Evaluate `pathsFn` once per `(routeKey, view.revision)`, sharing the result
 * across all concurrent and subsequent callers that captured the same
 * revision. Each route keeps only its latest revision, so a runtime source
 * revision re-enumerates on the next request while snapshot-only routes
 * evaluate once per router.
 *
 * Rejections are evicted from the memo so that a transient paths() failure
 * does not permanently poison the cache — the next request retries.
 */
type PathsMemo = Map<string, PathsMemoEntry>;

interface PathsMemoEntry {
  revision: string;
  promise: Promise<readonly unknown[]>;
  settled: boolean;
  /** `__zfbHost.stoppedCalls()` when the entry was made. */
  stops: number | undefined;
}

/**
 * How many JS calls the zfb host's watchdog has stopped (#5317), or
 * `undefined` outside the native host (production workers, tests).
 */
function hostStoppedCalls(): number | undefined {
  const host = (globalThis as { __zfbHost?: { stoppedCalls?: () => number } }).__zfbHost;
  return typeof host?.stoppedCalls === "function" ? host.stoppedCalls() : undefined;
}

async function getOrEvalPaths(
  memo: PathsMemo,
  routeKey: string,
  view: ContentView,
  pathsFn: (ctx: PathsContext) => readonly unknown[] | Promise<readonly unknown[]>,
): Promise<readonly unknown[]> {
  const stops = hostStoppedCalls();
  const existing = memo.get(routeKey);
  // A promise left unsettled by a call the host stopped never settles (#5317):
  // keeping it would fail every later request at once. Without the native host
  // `stops` is undefined and the entry is always kept.
  const abandoned =
    existing !== undefined &&
    !existing.settled &&
    stops !== undefined &&
    existing.stops !== undefined &&
    stops > existing.stops;
  if (existing !== undefined && existing.revision === view.revision && !abandoned) {
    return existing.promise;
  }
  // Assigned below, before either callback can run.
  let entry: PathsMemoEntry;
  const promise = Promise.resolve()
    .then(() => pathsFn({ content: view }))
    .then(
      (v) => {
        entry.settled = true;
        return v as readonly unknown[];
      },
      (err) => {
        entry.settled = true;
        // Evict on rejection so the next request retries.
        if (memo.get(routeKey) === entry) memo.delete(routeKey);
        return Promise.reject(err) as Promise<readonly unknown[]>;
      },
    );
  entry = { revision: view.revision, promise, settled: false, stops };
  memo.set(routeKey, entry);
  return promise;
}

/**
 * Build a page router for the SSG-first architecture (ADR-005).
 *
 * Behavior:
 *   1. Captures one `ContentView` from `opts.content` per request (and per
 *      `/__paths__` evaluation). Prerendered pages (`prerender !== false`)
 *      get a view that rejects runtime sources.
 *   2. Constructs an internal Hono app and registers an **all-methods**
 *      handler (`app.all`, not `app.get`) per `pages[i].route`, so an SSR
 *      route that dispatches on `request.method` — e.g. a POST endpoint
 *      under `pages/api/` — actually reaches its handler instead of being
 *      404'd by the inner router. See the comment at the `app.all` call
 *      site below. The handler imports the page module, calls
 *      `renderToString(module.default(componentInput))`, and
 *      returns the string in a `Response` with the appropriate
 *      `Content-Type`. (`componentInput` is the page's props object — see
 *      the derivation table below; it is never the incoming `Request`.)
 *
 * Per-route `componentInput` (the object passed to `module.default(...)`) is
 * derived from the route pattern and the page module's exports:
 *   - Dynamic route + `paths()` export: match the URL params against the
 *     `paths()` entries and pass `{ params, ...props }` (404 on no match).
 *   - Dynamic route with NO `paths()` export (e.g. a per-request SSR page
 *     whose slugs can't be enumerated ahead of time): pass `{ params:
 *     urlParams }` so the component still knows which URL params it is
 *     serving, rather than being invoked with `{}`.
 *   - Static route: `{}`.
 *   - Then, when the module exports `getStaticProps()`, it is called with
 *     the props above as `ctx.props` and its returned `props` are spread
 *     over them.
 *
 * The returned function is a plain `(request) => Promise<Response>` so a
 * Worker entry point can `export default { fetch: createPageRouter(...) }`
 * directly.
 */
export function createPageRouter(opts: CreatePageRouterOptions<readonly unknown[]>): PageRouter {
  const content = opts.content;
  // Snapshotted once per router: no per-request or global asset state.
  const finalizeAssets = createHtmlAssetFinalizer(opts.assets);
  // The page's policy is passed per call, so routes and concurrent requests
  // share no mutable state.
  const finalizeManagedHtml = (html: string, mod: PageModule<readonly unknown[]>): string =>
    finalizeAssets === undefined
      ? html
      : finalizeAssets(html, { injectHeadTags: mod.injectHeadAssets !== false });

  const app = new Hono({
    getPath: opts.devTrailingSlashDispatch
      ? (request) => devTrailingSlashLookupPath(canonicalLookupPath(request))
      : canonicalLookupPath,
  });
  const nativeSsrRoutes = opts.nativeSsrRoutes && new Set(opts.nativeSsrRoutes);

  // Build a lookup map: Hono route pattern → PageDefinition, for the
  // `__paths__` synthetic endpoint below. The map is keyed on the `route`
  // string exactly as the caller supplied it (e.g. "/blog/:slug").
  const pagesByRoute = new Map<string, PageDefinition<readonly unknown[]>>();
  for (const page of opts.pages) {
    pagesByRoute.set(page.route, page);
  }

  // Per-router-instance memo for paths() results.
  //
  // Keyed on page.route (e.g. "/blog/:slug") and tagged with the content
  // view revision it was evaluated against. Stores the in-flight or
  // settled Promise so that concurrent requests with the same revision
  // share one evaluation; a request that captured a different revision
  // re-evaluates. Rejections are NOT cached: if paths() throws the Promise
  // is removed from the map so the next request retries rather than
  // re-propagating the same error indefinitely.
  const pathsMemo: PathsMemo = new Map();
  // Weak, generation-local success memo. Only explicit owned snapshots qualify;
  // ordinary arrays retain per-request validation even in production. Neither
  // this set nor the private brand retains snapshots after their router dies.
  const validatedPaths = new WeakSet<object>();

  // Sanity check: a user-authored route under `/__paths__/...` has its
  // GET/HEAD responses hidden by the synthetic endpoint registered below.
  // We register `/__paths__/:routeKey{.+}` first (see directly below), and
  // Hono dispatches by registration order, so it wins those requests.
  for (const page of opts.pages) {
    if (routeShadowsPathsEndpoint(page.route)) {
      // Use console.warn so the message reaches the host's tail logs
      // without bringing down the worker. The build pipeline's
      // /__paths__ requests resolve through the synthetic handler, which
      // is registered first and wins GET/HEAD requests.
      console.warn(
        `[zfb-runtime] route "${page.route}" is hidden by the synthetic /__paths__ endpoint for GET/HEAD requests (it is registered first and wins); rename the page or use a more specific pattern`,
      );
    }
  }

  // -------------------------------------------------------------------------
  // Synthetic `/__paths__/<encoded-route-key>` endpoint.
  //
  // Called by the Rust build pipeline (crates/zfb/src/render_pipeline.rs)
  // to evaluate non-literal `paths()` exports at runtime. The route key is
  // the Hono pattern for the page (e.g. `/blog/:slug`) percent-encoded so
  // it survives in the URL path segment. The response is a JSON array of
  // `{ params, props? }` objects identical to the `paths()` contract.
  //
  // Pattern: `/__paths__/:routeKey{.+}` — the `{.+}` quantifier (Hono's
  // regex-segment syntax) allows slashes inside the route key so
  // `/blog/:slug` decodes correctly from `/__paths__/%2Fblog%2F%3Aslug`.
  //
  // IMPORTANT: this handler is registered BEFORE user routes so a
  // user-authored top-level catchall (e.g. `/:wildcard{.+}`) cannot
  // shadow it — Hono dispatches in registration order.
  // -------------------------------------------------------------------------
  app.get("/__paths__/:routeKey{.+}", async (c) => {
    // Hono's `c.req.param("routeKey")` already URL-decodes the captured
    // segment when it contains a `%`, so a single decode is correct
    // here — no explicit `decodeURIComponent` (that would be a
    // double-decode and break literal `%` characters in route keys).
    const routeKey = c.req.param("routeKey");

    const page = pagesByRoute.get(routeKey);
    if (!page) {
      return c.body(
        `[zfb-runtime] /__paths__: no page registered for route key "${routeKey}"`,
        404,
        { "Content-Type": "text/plain; charset=utf-8" },
      );
    }

    const mod = await page.module();
    if (typeof mod.paths !== "function") {
      const what =
        mod.paths === undefined
          ? "has no paths() export"
          : `exports \`paths\` as ${describeValue(mod.paths)}; it must be a function that returns the entries`;
      return c.body(`[zfb-runtime] /__paths__: page module for "${routeKey}" ${what}`, 404, {
        "Content-Type": "text/plain; charset=utf-8",
      });
    }

    let result: readonly unknown[];
    try {
      const view = await content.view({ allowRuntime: mod.prerender === false });
      result = await getOrEvalPaths(pathsMemo, routeKey, view, mod.paths);
    } catch (err) {
      const msg = err instanceof Error ? err.message : safeString(err);
      const report = `[zfb-runtime] /__paths__: paths() threw for "${routeKey}": ${msg}`;
      if (!includeErrorDetail(opts)) return hiddenServerError(c, report, err);
      return c.body(report, 500, { "Content-Type": "text/plain; charset=utf-8" });
    }

    // R6: `undefined` and unserialisable values (BigInt, cycles) used to
    // reach the build as an empty body or a bare "Internal Server Error".
    let body: string | undefined;
    try {
      body = JSON.stringify(result);
    } catch (err) {
      const msg = err instanceof Error ? err.message : safeString(err);
      return c.body(
        `[zfb-runtime] /__paths__: paths() result for "${routeKey}" cannot be serialized: ${msg}`,
        500,
        { "Content-Type": "text/plain; charset=utf-8" },
      );
    }
    if (body === undefined) {
      return c.body(
        `[zfb-runtime] /__paths__: paths() for "${routeKey}" returned ${describeValue(result)}; it must return an array of { params } entries`,
        500,
        { "Content-Type": "text/plain; charset=utf-8" },
      );
    }
    return c.body(body, 200, {
      "Content-Type": "application/json; charset=utf-8",
    });
  });

  for (const page of opts.pages) {
    // `app.all` (vs `app.get`) so SSR routes whose page handler dispatches
    // by `request.method` (e.g. POST API endpoints like
    // `pages/api/*.tsx`) actually reach the handler. The handler is then
    // responsible for returning a method-appropriate status (e.g. 405 for
    // an unsupported verb). With `app.get` the inner router would 404
    // before the handler ever ran, leaving e.g. `POST /api/foo` looking
    // identical to a missing route.
    const hono = honoRoute(page.route);
    app.all(hono.pattern, async (c, next) => {
      // #5163: a single-segment `{...}` constraint is tested against the
      // once-decoded param value; a mismatch falls through to the next route.
      for (const { name, test } of hono.constraints) {
        const value = c.req.param(name);
        if (value !== undefined && !test.test(value)) return next();
      }
      // The native host shares this router between prerendering and dev SSR.
      // Only CLI-generated native bundles opt in to mode-specific dispatch.
      const mode = nativeSsrRoutes
        ? (globalThis as { __zfb?: { mode?: string } }).__zfb?.mode
        : undefined;
      const isSsr = nativeSsrRoutes?.has(page.route);
      if ((mode === "request-time" && !isSsr) || (mode === "build-time" && isSsr)) return next();
      const mod = await page.module();
      if (typeof mod.default !== "function") {
        // Surface as a 500 with a well-known message rather than letting
        // Hono swallow the error into a generic body. T6's embedded V8
        // host log-tail / source-map plumbing is what eventually projects
        // page-side errors back to the user's TSX line; until then the
        // pinned message is the contract this layer ships.
        return c.body(
          `[zfb-runtime] page module for "${page.route}" did not export a default component`,
          500,
          { "Content-Type": "text/plain; charset=utf-8" },
        );
      }

      // For dynamic routes that export `paths()`, look up the concrete
      // entry for this URL by matching the URL params against the
      // paths() results. This implements the ADR-002 contract:
      //   paths() → [{ params, props? }]
      //   render(url) → find matching entry → pass { params, props } to default()
      //
      // For static routes (no `paths()` export, no URL params), we pass
      // an empty object — the component signature has no required props.
      // For dynamic routes whose URL params do not match any paths()
      // entry, we return a 404 rather than rendering with empty props.
      //
      // Whether the route is dynamic is derived from the ROUTE PATTERN,
      // not from the captured params: for an optional catchall
      // (`/docs/:slug{.+}?`), Hono matches the bare `/docs` with NO
      // params captured at all, so `Object.keys(c.req.param())` would
      // be empty and the old gate skipped paths() entirely — rendering
      // with `{}` instead of the entry whose `slug` is `[]`.
      const declaredParams = routeParamSpecs(page.route);
      const rawUrlParams = c.req.param() ?? {};
      const urlParams: Record<string, string> = {};
      for (const [k, v] of Object.entries(rawUrlParams)) {
        // Unmatched optional params may surface as undefined — drop them
        // so "param absent" is represented uniformly.
        if (typeof v === "string") urlParams[k] = v;
      }
      const isDynamicRoute = declaredParams.length > 0;

      // One coherent view for everything this request reads.
      let view: ContentView;
      try {
        view = await content.view({ allowRuntime: mod.prerender === false });
      } catch (err) {
        const msg = err instanceof Error ? err.message : safeString(err);
        const report = `[zfb-runtime] content view failed for "${page.route}": ${msg}`;
        if (!includeErrorDetail(opts)) return hiddenServerError(c, report, err);
        return c.body(report, 500, { "Content-Type": "text/plain; charset=utf-8" });
      }
      const pageContext: PageContext = Object.freeze({
        content: view,
        params: Object.freeze({ ...urlParams }),
        request: c.req.raw,
      });

      let componentInput: Record<string, unknown> = {};

      if (isDynamicRoute && typeof mod.paths === "function") {
        let pathsResult: unknown;
        try {
          pathsResult = await getOrEvalPaths(pathsMemo, page.route, view, mod.paths);
        } catch (err) {
          const msg = err instanceof Error ? err.message : safeString(err);
          const report = `[zfb-runtime] paths() threw for "${page.route}": ${msg}`;
          if (!includeErrorDetail(opts)) return hiddenServerError(c, report, err);
          return c.body(report, 500, { "Content-Type": "text/plain; charset=utf-8" });
        }

        if (!Array.isArray(pathsResult)) {
          return c.body(`[zfb-runtime] paths() for "${page.route}" did not return an array`, 500, {
            "Content-Type": "text/plain; charset=utf-8",
          });
        }

        // Validate each entry's shape per-entry rather than using a bare
        // cast — matches the strictness the Rust pipeline applies on the
        // same wire format. Any malformed entry surfaces as a 500.
        if (!validatedPaths.has(pathsResult)) {
          for (const entry of pathsResult) {
            if (!isPathsEntry(entry)) {
              return c.body(
                `[zfb-runtime] paths() for "${page.route}" returned an entry without a valid params object`,
                500,
                { "Content-Type": "text/plain; charset=utf-8" },
              );
            }
          }
          if (isStablePaths(pathsResult)) validatedPaths.add(pathsResult);
        }

        // Find the entry whose params match the URL params for this
        // request. For catchall params (e.g. slug for
        // /docs/[...slug]), Hono returns a slash-joined string (e.g.
        // "guides/install"), so we compare against the paths() entry's
        // params.slug joined with "/".
        //
        // Matching iterates the params DECLARED by the route pattern so
        // the zero-segment optional-catchall case is covered: when Hono
        // matched `/docs` for `/docs/:slug{.+}?` no `slug` param exists
        // in the URL, and the matching entry is the one whose param is
        // the explicit empty array (`{ slug: [] }`).
        const match = (pathsResult as PathsEntry[]).find((entry) => {
          return declaredParams.every(({ name, optionalCatchall }) => {
            const urlVal = urlParams[name];
            const paramVal = entry.params[name];
            if (urlVal === undefined) {
              // Param absent from the URL: only valid for an optional
              // catchall, and only against the explicit `[]` entry.
              return optionalCatchall && Array.isArray(paramVal) && paramVal.length === 0;
            }
            if (Array.isArray(paramVal)) {
              // catchall: paths() emits slug as string[] but Hono
              // provides it as a "/"-joined string
              return paramVal.join("/") === urlVal;
            }
            return String(paramVal) === urlVal;
          });
        });

        if (!match) {
          // This SSG template did not generate the URL. A less specific
          // SSG route can still own it in the native prerender pass.
          if (mode === "build-time") return next();
          return c.notFound();
        }

        // Pass the paths() entry's props directly as component props
        // (spread to top level, matching the Astro/zfb convention).
        // Also include `params` so components can access URL params if
        // needed, but individual prop keys from `props` win on collision.
        componentInput = {
          params: match.params,
          ...match.props,
        };
      } else if (isDynamicRoute) {
        // Dynamic route with no `paths()` export: the natural shape for a
        // per-request SSR page whose slugs can't be enumerated ahead of
        // time. There is no paths() entry to match against, so pass the URL
        // params through directly; without this the component (and
        // getStaticProps' ctx.props) would see `{}` and no way to know which
        // slug it is serving.
        componentInput = { params: urlParams };
      }

      if (typeof mod.getStaticProps === "function") {
        // The async page-data step, for static and dynamic routes alike.
        // It receives the request's view plus the props `paths()` matched
        // (if any), so a dynamic page enumerates cheap metadata in `paths()`
        // and prepares only its own document here (#4900). Its returned
        // props are spread over the matched ones.
        let staticPropsResult: unknown;
        try {
          staticPropsResult = await mod.getStaticProps(
            Object.freeze({ ...pageContext, props: Object.freeze({ ...componentInput }) }),
          );
        } catch (err) {
          const msg = err instanceof Error ? err.message : safeString(err);
          const report = `[zfb-runtime] getStaticProps() threw for "${page.route}": ${msg}`;
          if (!includeErrorDetail(opts)) return hiddenServerError(c, report, err);
          return c.body(`${report}${describeThrown(err)}`, 500, {
            "Content-Type": "text/plain; charset=utf-8",
          });
        }
        if (
          typeof staticPropsResult !== "object" ||
          staticPropsResult === null ||
          !("props" in staticPropsResult)
        ) {
          return c.body(
            `[zfb-runtime] getStaticProps() for "${page.route}" must return { props: {...} }`,
            500,
            { "Content-Type": "text/plain; charset=utf-8" },
          );
        }
        componentInput = {
          ...componentInput,
          ...(staticPropsResult as { props: Record<string, unknown> }).props,
        };
      }

      // `await` so async page modules (e.g. API routes typed as
      // `(): Promise<Response>`) resolve before we inspect the value.
      // For sync pages that return a VNode/string the await is a no-op.
      //
      // Wrapped in a try/catch so that any error thrown by the component
      // or by renderToString surfaces as a descriptive 500 rather than
      // escaping to Hono's generic error handler (which discards the real
      // message). Mirrors the getStaticProps catch above.
      // Debug replay for `locateRenderFailure`: it must reach the same render
      // call as the request did, including an `htmlPage(...)` body.
      const renderPage = async (): Promise<Response | string> => {
        const result = await mod.default(componentInput, pageContext);
        if (result instanceof Response || typeof result === "string") return result;
        if (isHtmlPage(result)) return renderHtmlBody(result.body);
        return renderToString(result as never);
      };
      try {
        const result = await mod.default(componentInput, pageContext);
        // #5280: a prerendered page whose default export returns nothing
        // would publish an empty file; zfb 10.1.0 did, with exit 0. A
        // request-time page (`prerender = false`) keeps its old behaviour.
        if ((result === null || result === undefined) && mod.prerender !== false) {
          return c.body(
            `[zfb-runtime] render threw for "${page.route}": the page's default export returned ${String(result)}, so there is nothing to write; return JSX, a string ("" for an intentionally empty file) or a Response`,
            500,
            { "Content-Type": "text/plain; charset=utf-8" },
          );
        }
        // API route short-circuit: a page module that returns a Response
        // directly (e.g. `pages/api/*.tsx` handlers that use Web Fetch
        // primitives instead of returning JSX) is responsible for its own
        // status, headers, and body — return it as-is rather than running
        // it through the owned SSR renderer. A `return` from inside a
        // `try` does not trigger the `catch`, so this passes through
        // correctly without special-casing.
        if (result instanceof Response) {
          return result;
        }
        // `htmlPage(...)`: managed HTML with the page's own status and
        // headers. Hono's HEAD handling strips the body afterwards.
        if (isHtmlPage(result)) {
          const html = ensureHtml5Doctype(renderHtmlBody(result.body), DEFAULT_CONTENT_TYPE);
          return htmlPageResponse(result, finalizeManagedHtml(html, mod));
        }
        // Non-HTML routes (e.g. `sitemap.xml.tsx`, `feed.xml.tsx`) commonly
        // return their body as a pre-serialised `string` instead of a
        // VNode. Routing those through `renderToString` would
        // HTML-escape the angle brackets and ampersands, producing
        // garbage XML. Pass strings through verbatim; only wrap actual
        // VNodes.
        const contentType = mod.contentType ?? DEFAULT_CONTENT_TYPE;
        if (typeof result === "string") {
          return c.body(ensureHtml5Doctype(result, contentType), 200, {
            "Content-Type": contentType,
          });
        }
        let html = ensureHtml5Doctype(renderToString(result as never), contentType);
        // Only JSX rendered as HTML is managed; plain strings and non-HTML
        // pages keep their exact bytes.
        if (mediaType(contentType) === "text/html") html = finalizeManagedHtml(html, mod);
        return c.body(html, 200, { "Content-Type": contentType });
      } catch (err) {
        const msg = err instanceof Error ? err.message : safeString(err);
        const report = `[zfb-runtime] render threw for "${page.route}": ${msg}`;
        if (!includeErrorDetail(opts)) return hiddenServerError(c, report, err);
        const diagnostic = await locateRenderFailure(err, renderPage);
        const structured = diagnostic
          ? `\n${RENDER_DIAGNOSTIC_PREFIX}${JSON.stringify(diagnostic)}`
          : "";
        return c.body(`${report}${describeThrown(err)}${structured}`, 500, {
          "Content-Type": "text/plain; charset=utf-8",
        });
      }
    });
  }

  // Hono's `app.fetch` returns `Response | Promise<Response>`. The
  // public router contract is unconditionally async; using an `async`
  // wrapper (rather than `Promise.resolve(...)`) ensures any
  // synchronous throw inside `app.fetch` is converted to a rejected
  // promise instead of escaping the caller's `await`.
  return async (request) => await app.fetch(request);
}

/** Render an `htmlPage(...)` body: a string as-is, anything else as JSX. */
function renderHtmlBody(body: unknown): string {
  return typeof body === "string" ? body : renderToString(body as never);
}

// zfb-build's renderer reads this line back out of the 500 body (renderer.rs).
const RENDER_DIAGNOSTIC_PREFIX = "[zfb-render-diagnostic] ";
// Shared with zudo-react's description.ts, which records jsx() call sites while it is set.
const SITE_CAPTURE = Symbol.for("@takazudo/zfb/zudo-react/site-capture-v1");

interface RenderDiagnostic {
  readonly code: string;
  readonly path: string;
  readonly component: string;
  readonly spelling?: { readonly name: string; readonly suggestion?: string };
  readonly site?: Readonly<Record<string, string | number>>;
}

function renderDiagnostic(err: unknown): RenderDiagnostic | undefined {
  if (!(err instanceof Error) || !("diagnostic" in err)) return undefined;
  const value = err.diagnostic as Partial<RenderDiagnostic> | null;
  if (
    typeof value !== "object" ||
    value === null ||
    typeof value.code !== "string" ||
    typeof value.path !== "string" ||
    typeof value.component !== "string"
  )
    return undefined;
  const { code, path, component, spelling, site } = value;
  return {
    code,
    path,
    component,
    ...(spelling &&
      typeof spelling.name === "string" && {
        spelling: {
          name: spelling.name,
          ...(typeof spelling.suggestion === "string" && { suggestion: spelling.suggestion }),
        },
      }),
    ...(site && { site: pickSite(site) }),
  };
}

function pickSite(site: Readonly<Record<string, unknown>>): Record<string, string | number> {
  const picked: Record<string, string | number> = {};
  for (const key of ["kind", "file", "specifier", "line", "column"])
    if (typeof site[key] === "string" || typeof site[key] === "number")
      picked[key] = site[key] as string | number;
  return picked;
}

/**
 * Production descriptions carry no call sites. When a render diagnostic has
 * none, render the page once more with call-site capture enabled so the
 * failing element's generated position can be source-mapped by the build host.
 * The replay is accepted only when it fails with the identical message.
 */
async function locateRenderFailure(
  err: unknown,
  render: () => Promise<unknown>,
): Promise<RenderDiagnostic | undefined> {
  const first = renderDiagnostic(err);
  if (!first || first.site) return first;
  const flags = globalThis as Record<symbol, unknown>;
  // A count, not a flag: overlapping dev replays must not switch capture off for each other.
  flags[SITE_CAPTURE] = ((flags[SITE_CAPTURE] as number | undefined) ?? 0) + 1;
  try {
    await render();
  } catch (again) {
    const located = renderDiagnostic(again);
    if (located?.site && again instanceof Error && (err as Error).message === again.message)
      return located;
  } finally {
    const remaining = (flags[SITE_CAPTURE] as number) - 1;
    if (remaining > 0) flags[SITE_CAPTURE] = remaining;
    else delete flags[SITE_CAPTURE];
  }
  return first;
}

/**
 * One param declared by a Hono route pattern. `optionalCatchall` is
 * `true` for the `:name{.+}?` form (file-system `[[...name]]`), whose
 * zero-segment match captures no param at all.
 */
interface RouteParamSpec {
  readonly name: string;
  readonly optionalCatchall: boolean;
}

/**
 * Parse the params declared by a Hono route pattern (the `route` string
 * the build pipeline registers, e.g. `/blog/:slug`, `/docs/:slug{.+}`,
 * `/docs/:slug{.+}?`). Static routes return an empty list.
 *
 * Only the pattern shapes emitted by `bracket_to_hono` (zfb-build) are
 * recognised — `:name`, `:name{.+}`, `:name{.+}?` — which is the entire
 * grammar the file router produces.
 */
function routeParamSpecs(route: string): RouteParamSpec[] {
  const specs: RouteParamSpec[] = [];
  for (const seg of route.split("/")) {
    if (!seg.startsWith(":")) continue;
    const optionalCatchall = seg.endsWith("?");
    const body = optionalCatchall ? seg.slice(1, -1) : seg.slice(1);
    const braceIdx = body.indexOf("{");
    const name = braceIdx === -1 ? body : body.slice(0, braceIdx);
    if (name.length > 0) {
      specs.push({ name, optionalCatchall });
    }
  }
  return specs;
}

/**
 * Check whether a user-authored route is hidden by the synthetic
 * `/__paths__/<encoded-route-key>` endpoint.
 *
 * Returns true only when the first route segment is the literal
 * `__paths__` and at least one later segment is non-empty. Those are
 * the routes matched by the synthetic endpoint's `:routeKey{.+}` pattern.
 */
function routeShadowsPathsEndpoint(route: string): boolean {
  const segments = route.replace(/^\/+/, "").split("/");
  return segments[0] === "__paths__" && segments.slice(1).some((segment) => segment.length > 0);
}

/**
 * Spell one path segment the way the router matches it: every byte outside
 * RFC 3986 unreserved (`A-Z a-z 0-9 - . _ ~`) percent-encoded as UTF-8 with
 * uppercase hex, which is the spelling the Rust build, dev server and
 * `zfb preview` request. The one exception is `*`, kept raw: it is Hono
 * wildcard syntax, so a wildcard keeps working in an encoded pattern and a
 * request's `*` stays the literal character the wildcard pattern expects.
 */
function canonicalEncodeSegment(segment: string): string {
  return encodeURIComponent(segment).replace(
    /[!'()]/g,
    (c) => `%${c.charCodeAt(0).toString(16).toUpperCase()}`,
  );
}

const UNRESERVED_SEGMENT = /^[A-Za-z0-9\-._~*]*$/;

/**
 * Normalize one request path segment to its canonical spelling, so `/a+b`,
 * `/a%2Bb` and `/a%2bb` all become `/a%2Bb`. The result stays encoded, so
 * Hono decodes a captured param exactly once (`%2541` → `%41`) and an encoded
 * `%2F` never splits the segment. A segment that is not valid percent-encoded
 * UTF-8 (a bare `%`) is kept as sent.
 */
function canonicalLookupSegment(segment: string): string {
  if (UNRESERVED_SEGMENT.test(segment)) return segment;
  let decoded: string;
  try {
    decoded = decodeURIComponent(segment);
  } catch {
    return segment;
  }
  return canonicalEncodeSegment(decoded);
}

/**
 * The router's Hono `getPath`: the request pathname (query and fragment
 * dropped) with each segment in canonical spelling. Replaces Hono's default,
 * whose `decodeURI` never decodes `; / ? : @ & = + $ , #`, so a static route
 * containing one of them could never match its canonically encoded URL.
 */
function canonicalLookupPath(request: Request): string {
  const url = request.url;
  const start = url.indexOf("/", url.indexOf(":") + 4);
  let end = start;
  while (end < url.length && url[end] !== "?" && url[end] !== "#") end++;
  return url.slice(start, end).split("/").map(canonicalLookupSegment).join("/");
}

/**
 * A single-segment param constraint lifted out of a route pattern (#5163).
 * `test` is the author's regex anchored to the whole once-decoded value.
 */
interface DecodedConstraint {
  readonly name: string;
  readonly test: RegExp;
}

/**
 * How a page is registered in Hono: `pattern` is `route` with each static
 * segment in the spelling [`canonicalLookupPath`] produces, and `constraints`
 * are the single-segment `{...}` regexes checked against decoded param values.
 *
 * Lookup stays encoded, so a regex Hono ran on the path would see `foo%20bar`
 * instead of `foo bar`. A `:name{re}` (or `:name{re}?`) whose regex stays
 * inside one segment is therefore registered as a plain `:name` and `re` is
 * tested in the handler. A regex that can match `/` (a `/` or `\/`, an
 * unescaped `.`, `\S`/`\W`/`\D`, or a character class that admits `/`,
 * which covers `{.+}` and `{.+}?`) is kept verbatim with Hono's existing
 * semantics; a Hono `*` wildcard
 * survives encoding as-is. `route` itself stays the key everywhere else
 * (`pagesByRoute`, `/__paths__`, memo, errors).
 */
function honoRoute(route: string): {
  readonly pattern: string;
  readonly constraints: readonly DecodedConstraint[];
} {
  const pieces = route.split("/");
  const out: string[] = [];
  const constraints: DecodedConstraint[] = [];
  for (let i = 0; i < pieces.length; i++) {
    let segment = pieces[i]!;
    if (segment.startsWith(":")) {
      while (braceDepth(segment) > 0 && i + 1 < pieces.length) segment += `/${pieces[++i]}`;
      const lifted = liftSingleSegmentConstraint(segment);
      if (lifted) {
        out.push(lifted.segment);
        constraints.push(lifted.constraint);
      } else {
        out.push(segment);
      }
    } else {
      out.push(canonicalEncodeSegment(segment));
    }
  }
  return { pattern: out.join("/"), constraints };
}

const CONSTRAINED_PARAM = /^:([^{}?]+)\{([\s\S]*)\}(\?)?$/;

function liftSingleSegmentConstraint(
  segment: string,
): { segment: string; constraint: DecodedConstraint } | undefined {
  const m = CONSTRAINED_PARAM.exec(segment);
  if (!m) return undefined;
  const [, name, source, optional] = m as unknown as [string, string, string, string | undefined];
  if (regexCanSpanSegments(source)) return undefined;
  return {
    segment: `:${name}${optional ?? ""}`,
    constraint: { name, test: new RegExp(`^(?:${source})$`) },
  };
}

function regexCanSpanSegments(source: string): boolean {
  for (let i = 0; i < source.length; i++) {
    const c = source[i];
    if (c === "\\") {
      // `\/`, and the shorthand classes that match `/`.
      if ("/SWD".includes(source[i + 1] ?? "")) return true;
      i++;
    } else if (c === "/" || c === ".") {
      return true;
    } else if (c === "[") {
      const negated = source[i + 1] === "^";
      // Whether a member of the class matches `/`.
      let listsSlash = false;
      for (i += negated ? 2 : 1; i < source.length && source[i] !== "]"; i++) {
        if (source[i] === "\\") {
          if ("/SWD".includes(source[i + 1] ?? "")) listsSlash = true;
          i++;
        } else if (source[i] === "/") {
          listsSlash = true;
        }
      }
      // A positive class that lists `/` (or `\S`, `\W`, `\D`), or a negated
      // class that does not exclude `/`, can match a slash.
      if (negated ? !listsSlash : listsSlash) return true;
    }
  }
  return false;
}

function braceDepth(segment: string): number {
  let depth = 0;
  for (const c of segment) {
    if (c === "{") depth++;
    else if (c === "}") depth--;
  }
  return depth;
}

/**
 * Route-selection path for [`CreatePageRouterOptions.devTrailingSlashDispatch`]
 * (#4750). `path` is the router's canonical, still percent-encoded lookup
 * path from [`canonicalLookupPath`]. Removes exactly one trailing `/` when the path is not the root, does not end in `//`, is not under
 * the synthetic `/__paths__/` endpoint, and its last segment has no `.`
 * extension. Every other path is returned unchanged.
 *
 * The lookup path keeps `%2F` encoded, so an encoded slash cannot become an
 * eligible trailing slash. The Rust dev server admits SSR requests with the same rule (`ssr_admission_path` in
 * `crates/zfb-server/src/routes.rs`); keep the two in step.
 */
export function devTrailingSlashLookupPath(path: string): string {
  if (path.length <= 1 || !path.endsWith("/") || path.endsWith("//")) return path;
  if (path.startsWith("/__paths__/")) return path;
  const stripped = path.slice(0, -1);
  const lastSegment = stripped.slice(stripped.lastIndexOf("/") + 1);
  if (lastSegment.includes(".")) return path;
  return stripped;
}

// __zfb.ssrDebug is set only by the embedded V8 build/dev host
// (globals_shim.js), never by the production Workers runtime.
function includeErrorDetail(opts: { readonly includeErrorStack?: boolean }): boolean {
  return (
    opts.includeErrorStack ??
    (globalThis as { __zfb?: { ssrDebug?: boolean } }).__zfb?.ssrDebug === true
  );
}

// `String(value)` for a thrown value or cause, which never throws itself: a
// value without `toString` (`Object.create(null)`) would otherwise replace
// the original error with a TypeError.
function safeString(value: unknown): string {
  try {
    return String(value);
  } catch {
    return Object.prototype.toString.call(value);
  }
}

// A short name for a value of the wrong kind, for error messages.
function describeValue(value: unknown): string {
  if (value === null) return "null";
  if (value === undefined) return "undefined";
  if (Array.isArray(value)) return "an array";
  return `a ${typeof value}`;
}

// #5371: a thrown message can carry paths, queries or binding values, so a
// deployed router sends a generic body and leaves the report to the host log.
function hiddenServerError(
  c: { body: (data: string, status: 500, headers: Record<string, string>) => Response },
  report: string,
  err: unknown,
): Response {
  console.error(`${report}${describeThrown(err)}`);
  return c.body("Internal Server Error", 500, { "Content-Type": "text/plain; charset=utf-8" });
}

// The stack plus one `Caused by:` line per `cause`, which the CLI turns into
// notes below its framed error.
function describeThrown(err: unknown): string {
  let out = err instanceof Error && err.stack ? `\n${err.stack}` : "";
  const seen = new Set<unknown>([err]);
  let cause = err instanceof Error ? err.cause : undefined;
  while (cause !== undefined && !seen.has(cause) && seen.size < 10) {
    seen.add(cause);
    const text = cause instanceof Error ? `${cause.name}: ${cause.message}` : safeString(cause);
    out += `\nCaused by: ${text}`;
    cause = cause instanceof Error ? cause.cause : undefined;
  }
  return out;
}
