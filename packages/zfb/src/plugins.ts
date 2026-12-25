// `zfb/plugins` — TypeScript helper for the zfb plugin lifecycle.
//
// A plugin is a JS module whose default export is a [`ZfbPlugin`] object.
// `zfb.config.ts` references plugins by `name` (npm bare specifier or a
// `./`-relative path); the zfb config loader resolves each `name` to an
// absolute module specifier and the Rust-side plugin host loads the
// module via dynamic `import()` and dispatches the lifecycle hooks.
//
// Sub 3 / issue #108 — initial drop. Three optional hooks: `preBuild`,
// `postBuild`, `devMiddleware`. Astro-migration epic #253 / sub-issue
// #255 adds a fourth: `setup`, which runs once before `preBuild` and
// lets plugins register virtual modules, import aliases, and dev-only
// injected routes. None of the hooks see real Node IPC objects across
// the boundary; everything is JSON-friendly.
//
// ## Inline functions are NOT supported
//
// `PluginConfig` (in `./config.ts`) carries only data. A user cannot
// inline a function in `zfb.config.ts` — the config goes through a
// JSON round-trip and any function value would be silently dropped.
// Plugins must live in their own module (npm package or local file)
// and be referenced by `name`.

/**
 * Logger handed to every plugin hook. `info`/`warn`/`error` each render on
 * the `zfb dev`/`zfb build`/`zfb preview` terminal at exactly that level,
 * attributed to the plugin: `zfb <level>: ZB010 plugin:<name>: <message>`
 * (or the explicitly supplied diagnostic code and source).
 * `console.*` is redirected the same way, but note it maps onto only two
 * underlying streams (stdout -> info, stderr -> warn/error/trace/assert ->
 * error) — `console.warn` therefore renders as `zfb error:`, not
 * `zfb warn:`. Prefer this logger over `console.*` when the level matters.
 */
export type ZfbPluginLogger = {
  info(msg: string, diagnostic?: ZfbPluginDiagnosticMetadata): void;
  warn(msg: string, diagnostic?: ZfbPluginDiagnosticMetadata): void;
  error(msg: string, diagnostic?: ZfbPluginDiagnosticMetadata): void;
};

/** Optional structured context; legacy one-argument logger calls remain valid. */
export type ZfbPluginDiagnosticMetadata = {
  /** Stable plugin-owned code, preferably `<plugin-name>/<class>`; defaults to ZB010. */
  code?: string;
  /** Opaque source identity; defaults to `plugin:<name>`. */
  sourceId?: string;
  /** Authored source path, when known. */
  file?: string;
  /** One-based authored source line. */
  line?: number;
  /** One-based UTF-8 byte column. Do not pass a character or UTF-16 column. */
  byteColumn?: number;
};

/**
 * One emitted route in the `postBuild` route manifest (#262).
 * Present on `ctx.routes.routes` so a `postBuild` plugin can iterate
 * every URL the build produced (e.g. to write a `sitemap.xml`).
 */
export type ZfbRouteEntry = {
  /** Emitted URL path, e.g. `/`, `/blog/hello/`, `/sitemap.xml`. */
  url: string;
  /** Path under `outDir`, e.g. `index.html`, `blog/hello/index.html`, `sitemap.xml`. */
  output: string;
  /** File extension: `html`, `xml`, `rss`, `txt`, `json`, … */
  extension: string;
  /** Source page module relative to the project root, e.g. `pages/blog/[slug].tsx`. */
  source: string;
  /**
   * `true` when the page is prerendered to disk (default / SSG); `false`
   * when the page exports `prerender = false` and is served by the
   * runtime adapter (SSR — no on-disk artifact under `outDir`).
   *
   * Indexes that enumerate on-disk URLs (sitemap.xml, search-index.json,
   * etc.) should filter `r.prerender !== false` to avoid surfacing SSR
   * routes that have no static output.
   */
  prerender: boolean;
  /**
   * Bound route parameters. Absent for static routes.
   * Dynamic (`[slug]`) params are string scalars; catchall (`[...rest]`)
   * params are string arrays.
   */
  params?: Record<string, string | string[]>;
};

/**
 * The route manifest exposed on `ctx.routes` during a `postBuild` callback
 * (#262). Sorted by `url` for byte-stable output across runs.
 */
export type ZfbRouteManifest = {
  routes: ZfbRouteEntry[];
};

/**
 * Context passed to `preBuild` and `postBuild`. `outDir` is the
 * resolved absolute path of the configured `outDir` (default
 * `<projectRoot>/dist`). `projectRoot` is the directory containing
 * `zfb.config.ts`.
 *
 * `routes` is **only present on `postBuild`** calls; it is `undefined`
 * on `preBuild`. This is intentional: the route manifest is not
 * available until the build finishes writing `dist/` (#262).
 */
export type ZfbBuildHookContext = {
  /** Project root — the directory containing `zfb.config.ts`. */
  projectRoot: string;
  /**
   * Absolute directory for the plugin's opaque intermediates
   * (`<scratch root>/plugins`; `<projectRoot>/.zfb-build/plugins` by
   * default). It is not an importable route location: generated route
   * modules placed here are not staged into the bundle. zfb does not
   * create it, so `mkdir(scratchDir, { recursive: true })` and use a
   * `<scratchDir>/<plugin-name>/` subdirectory. Under `--scratch-dir`,
   * plugin isolation only holds if the plugin adopts this directory.
   */
  scratchDir: string;
  /** Resolved absolute path of the build output directory. */
  outDir: string;
  /** The full loaded `ZfbConfig` (data-only view). */
  config: import("./config.js").ZfbConfig;
  /** Plugin-specific options block, copied verbatim from the matching `PluginConfig.options`. */
  options: Record<string, unknown>;
  /** Logger that wraps the Rust-side `tracing` subscriber. */
  logger: ZfbPluginLogger;
  /**
   * All routes emitted by this build, sorted by URL (#262).
   * Present only on `postBuild` calls; `undefined` on `preBuild`.
   */
  routes?: ZfbRouteManifest;
};

/**
 * A request handed to a `devMiddleware` handler. Subset of the Node
 * `http.IncomingMessage` surface intentionally — the dev server is
 * Rust-side `axum`, not Node, so we expose only what survives a JSON
 * envelope hop.
 */
export type ZfbDevMiddlewareRequest = {
  method: string;
  url: string;
  /** Lower-cased header names → first value. */
  headers: Record<string, string>;
  /** Raw request body; absent for GET/HEAD. UTF-8 only — binary is out of scope for v1 dev plugins. */
  body?: string;
};

/**
 * Response returned by a `devMiddleware` handler. All fields optional
 * except `status`. `body` may be a string (UTF-8) or a base64-encoded
 * binary payload (set `bodyEncoding` to `"base64"` in that case).
 */
export type ZfbDevMiddlewareResponse = {
  status: number;
  headers?: Record<string, string>;
  body?: string;
  bodyEncoding?: "utf8" | "base64";
};

/**
 * Handler signature for a `devMiddleware` registration. The `next` callback
 * is reserved for future composition; v1 plugins should produce a response
 * directly. Returning `undefined` from the handler signals "I did not handle
 * this request" — the dev server then falls through to its built-in routes
 * (the page cache, /__zfb/livereload.js, etc.).
 */
export type ZfbDevMiddlewareHandler = (
  req: ZfbDevMiddlewareRequest,
) => Promise<ZfbDevMiddlewareResponse | undefined> | ZfbDevMiddlewareResponse | undefined;

/**
 * Context passed to `devMiddleware`. The `register` callback installs
 * one handler per URL path prefix. `path` is matched as an exact prefix
 * — a registration on `/doc-history` matches `/doc-history` and
 * `/doc-history/foo`, but NOT `/doc-historyx`.
 */
export type ZfbDevMiddlewareContext = {
  projectRoot: string;
  /**
   * Absolute directory for the plugin's opaque intermediates
   * (`<scratch root>/plugins`; `<projectRoot>/.zfb-build/plugins` by
   * default). It is not an importable route location: generated route
   * modules placed here are not staged into the bundle. zfb does not
   * create it, so `mkdir(scratchDir, { recursive: true })` and use a
   * `<scratchDir>/<plugin-name>/` subdirectory. Under `--scratch-dir`,
   * plugin isolation only holds if the plugin adopts this directory.
   */
  scratchDir: string;
  config: import("./config.js").ZfbConfig;
  options: Record<string, unknown>;
  logger: ZfbPluginLogger;
  /** Register an HTTP handler at `path`. Calling twice on the same path overwrites. */
  register(path: string, handler: ZfbDevMiddlewareHandler): void;
};

/**
 * Handler signature for a `previewMiddleware` registration (#1542).
 * Deliberately reuses [`ZfbDevMiddlewareRequest`] /
 * [`ZfbDevMiddlewareResponse`] verbatim — the wire shape crossing the
 * Rust↔JS boundary is genuinely the SAME for dev and preview (mirrors
 * the Rust side, which shares `DevRequest`/`DevResponse` between both
 * hooks too), so there is nothing preview-specific to say about the
 * request/response contract itself. `next` is likewise reserved for
 * future composition; returning `undefined` signals "I did not handle
 * this request" and the preview server falls through to its built-in
 * routes (static-file serving, or the wrangler-backed adapter in
 * adapter mode).
 */
export type ZfbPreviewMiddlewareHandler = (
  req: ZfbDevMiddlewareRequest,
) => Promise<ZfbDevMiddlewareResponse | undefined> | ZfbDevMiddlewareResponse | undefined;

/**
 * Context passed to `previewMiddleware` (#1542). Structurally identical
 * to [`ZfbDevMiddlewareContext`] today — one handler per URL path
 * prefix, matched the same way — but declared as its own named type
 * (unlike the request/response types above, which are reused verbatim)
 * because the *context* is where a hook-specific capability would land
 * first if one were ever added (e.g. something preview-only that
 * `devMiddleware` has no equivalent for). Keeping it a separate
 * declaration costs nothing today and avoids a breaking rename later.
 */
export type ZfbPreviewMiddlewareContext = {
  projectRoot: string;
  /**
   * Absolute directory for the plugin's opaque intermediates
   * (`<scratch root>/plugins`; `<projectRoot>/.zfb-build/plugins` by
   * default). It is not an importable route location: generated route
   * modules placed here are not staged into the bundle. zfb does not
   * create it, so `mkdir(scratchDir, { recursive: true })` and use a
   * `<scratchDir>/<plugin-name>/` subdirectory. Under `--scratch-dir`,
   * plugin isolation only holds if the plugin adopts this directory.
   */
  scratchDir: string;
  config: import("./config.js").ZfbConfig;
  options: Record<string, unknown>;
  logger: ZfbPluginLogger;
  /** Register an HTTP handler at `path`. Calling twice on the same path overwrites. */
  register(path: string, handler: ZfbPreviewMiddlewareHandler): void;
};

/**
 * Loader signature for a virtual-module registration. Must return the
 * **complete ESM module source text** as a string — the bundler /
 * embedded V8 host feeds the returned string in as the module's
 * source verbatim. The loader runs **eagerly**, not lazily on first
 * import: exactly once per `zfb build` run and once per `zfb dev`
 * host boot, during the setup phase right after every plugin's
 * `setup` hook has returned — even if the registered specifier is
 * never imported by any page or module. The resulting source is
 * memoised; every subsequent import of that specifier reuses it,
 * **unless a forced reload is requested** (#2167) — the plugin-host
 * protocol now supports bypassing the memo and re-invoking the loader,
 * intended for a loader whose registration also declares
 * [`watchFiles`](#watchFiles) and needs a fresh read after one of
 * those files changes on disk. `zfb dev` watches every declared
 * [`watchFiles`](#watchFiles) path and re-invokes the owning loader with
 * its memo bypassed when one of them changes (#2169, #2181); `zfb build`
 * invokes each loader exactly once and never re-invokes it. See the
 * Plugins concept page for the full refresh contract.
 * (Under `zfb preview`, `addVirtualModule` registrations are accepted
 * but inert — see [`ZfbSetupContext.command`](#command) — so the
 * loader never runs there.)
 *
 * Example:
 *
 * ```ts
 * addVirtualModule("virtual:my-data", () =>
 *   `export default ${JSON.stringify(myJson)}`,
 * );
 * ```
 */
export type ZfbVirtualModuleLoader = () => string | Promise<string>;

/**
 * Optional third argument to `addVirtualModule` (#2167).
 */
export type ZfbVirtualModuleOptions = {
  /**
   * Extra absolute filesystem paths a `zfb dev` watcher should track on
   * this loader's behalf — useful when the loader's output depends on
   * files it reads directly (e.g. via `node:fs`) rather than static ESM
   * imports the dev bundler would otherwise notice on its own.
   *
   * Every entry **must be an absolute path**: this mirrors
   * `extraWatchPaths`'s absolute-only rule in `zfb.config.ts`, and for
   * the same reason — `watchFiles` entries are never resolved against
   * the project root, so a relative entry has no defined base directory
   * to resolve against. A relative (or otherwise malformed) entry throws
   * at `setup` time.
   */
  watchFiles?: string[];
  /**
   * Directories whose contents the loader reads itself (issue #4894). Under
   * `zfb dev`, each `path` is watched recursively, and the loader is
   * re-invoked (memo bypassed) when a matching file is added, changed,
   * deleted or renamed, or when a directory below the root (or the root
   * itself) is created, deleted or renamed. `watchFiles` semantics are
   * unchanged; use both when a loader reads single files and directories.
   *
   * The loader must enumerate the directory itself on every run — zfb
   * passes it no file list. `zfb build` invokes each loader once and never
   * watches. Registrations are copied at `setup`; mutating the objects or
   * arrays afterwards has no effect.
   *
   * Files below zfb's own dev outputs (output directory, dev assets,
   * `.zfb-build` scratch) and below any `.git` directory never match, so a
   * root such as the project root cannot refresh itself.
   *
   * ```ts
   * addVirtualModule("virtual:posts", () => listPosts(postsDir), {
   *   watchDirectories: [
   *     { path: postsDir, include: ["**\/*.md"], exclude: ["drafts/**"] },
   *   ],
   * });
   * ```
   */
  watchDirectories?: ZfbWatchDirectory[];
};

/**
 * One `watchDirectories` declaration (issue #4894).
 */
export type ZfbWatchDirectory = {
  /**
   * Absolute path of an existing directory. A missing path, a relative
   * path or a non-directory throws at `setup` time; zfb does not resolve
   * it against the project root or wait for it to appear. After `setup`,
   * deleting, recreating or renaming the root is handled.
   */
  path: string;
  /**
   * Root-relative, `/`-separated globs a file must match. `*` matches one
   * path segment and `**` any number of segments (`*.md` matches only the
   * root's own files; `**\/*.md` matches every depth). Omit it to match
   * every file below the root; an empty array throws. A backslash escapes a
   * glob metacharacter (`\\[slug\\].md`). Absolute patterns, drive letters
   * (`C:/`), backslashes that escape nothing, `..` or `.` segments, empty
   * segments (`a//b`, a trailing `/`) and `.git` segments throw. Directory
   * create/delete/rename events are handled even when the directory name
   * does not match these globs.
   */
  include?: string[];
  /**
   * Root-relative globs to ignore, with the same syntax. An excluded path
   * is ignored by this declaration only: another declaration (of this or
   * another loader) that matches the path still triggers its refresh.
   * Exclude a directory itself (`"drafts"`) as well as its contents
   * (`"drafts/**"`) to ignore the directory's own create/delete events.
   */
  exclude?: string[];
};

/**
 * Context passed to the new `setup` hook (#255). Runs once per host
 * boot, in `Config.plugins` declaration order, **before** `preBuild`.
 *
 * `ctx.command` tells the plugin which lifecycle is active so it can
 * gate per-lifecycle registrations. A dev-only mock route stays gated
 * to `"dev"`; a package-owned page route is registered unconditionally
 * (it is prerendered during a build and dev-routed during dev):
 *
 * ```ts
 * setup({ command, injectRoute }) {
 *   // package-owned page route (rendered in build and dev)
 *   injectRoute("/preset-page", "./pages/preset-page.tsx");
 *   // dev-only mock endpoint
 *   if (command === "dev") {
 *     injectRoute("/api/dev/x", "./scripts/dev-x.ts");
 *   }
 * }
 * ```
 *
 * The hook's surface is intentionally **closed**: only `injectRoute`,
 * `addVirtualModule`, `addAlias`, and `addClientEntry`. There is no
 * `addRemarkPlugin` / `addRehypePlugin` / `addMarkdownVisitor` — by
 * design (see the concept doc for the rationale). `addVirtualModule`'s
 * optional `watchFiles` argument (#2167) is a registration OPTION on
 * that existing method, not a new closed-surface method — the closed
 * set of four stays exactly four.
 */
export type ZfbSetupContext = {
  /**
   * Active zfb command. `"build"` during `zfb build`; `"dev"` during
   * `zfb dev`; `"preview"` during `zfb preview` (#1542). It can guide
   * lifecycle-specific plugin behavior. `injectRoute` registrations are
   * accepted in both `"dev"` and `"build"`; user `pages/` routes retain
   * precedence over matching injected routes (see
   * [`injectRoute`](#injectRoute)).
   *
   * Under `"preview"`, `setup` still fires (Rust-side via the minimal
   * non-V8 `run_preview_setup` path) so plugin-side state
   * initialisation runs, but `zfb preview` serves an ALREADY-BUILT
   * `dist/` verbatim and never re-enters the scan → bundle → render
   * pipeline. Consequently `injectRoute` / `addVirtualModule` /
   * `addAlias` / `addClientEntry` calls made under `"preview"` are
   * accepted (for shape-consistency with `"build"`/`"dev"`) but are
   * **inert** — nothing downstream ever reads them. Only the hook's
   * side effects and a subsequent `previewMiddleware` registration do
   * anything meaningful under `"preview"`.
   */
  command: "build" | "dev" | "preview";
  /** Project root — the directory containing `zfb.config.ts`. */
  projectRoot: string;
  /**
   * Absolute directory for the plugin's opaque intermediates
   * (`<scratch root>/plugins`; `<projectRoot>/.zfb-build/plugins` by
   * default). It is not an importable route location: generated route
   * modules placed here are not staged into the bundle. zfb does not
   * create it, so `mkdir(scratchDir, { recursive: true })` and use a
   * `<scratchDir>/<plugin-name>/` subdirectory. Under `--scratch-dir`,
   * plugin isolation only holds if the plugin adopts this directory.
   */
  scratchDir: string;
  /** The full loaded `ZfbConfig` (data-only view). */
  config: import("./config.js").ZfbConfig;
  /** Plugin-specific options block, copied verbatim from `PluginConfig.options`. */
  options: Record<string, unknown>;
  /** Logger that wraps the Rust-side `tracing` subscriber. */
  logger: ZfbPluginLogger;

  /**
   * Register an import alias. **Exact-match-only in v1**:
   * `addAlias("@/foo", "./src/foo.tsx")` rewrites `import "@/foo"`
   * but does NOT match `import "@/foo/bar"`. Prefix-matching is
   * explicitly deferred to v2 — switch to one bare alias per file
   * until then.
   *
   * `to` is resolved relative to the project root. Two plugins
   * registering the same `from` with different `to` raises
   * `AliasConflict` and aborts the build.
   *
   * A `to` that resolves to a single existing file is also applied
   * to importers inside `node_modules`, through the native bundler's
   * resolver aliases, and wins over a copy of the same package that
   * such an importer has installed beside it. A directory-shaped or
   * missing `to` is applied through tsconfig `paths` only, which does
   * not apply to `node_modules` importers — packages that need an
   * alias to work from inside `node_modules` should register one
   * alias per file, or use `addVirtualModule`. A user tsconfig
   * mapping takes priority. A `from` that overlaps another alias, a
   * virtual module specifier, or a reserved name such as `zfb` at a
   * slash boundary stays tsconfig-only. For the page/SSR bundle, the
   * file target must also be inside the staged build tree; a target
   * outside it stays tsconfig-only.
   */
  addAlias(from: string, to: string): void;

  /**
   * Register a virtual module. `specifier` is a bare import
   * specifier (recommended `virtual:` prefix, not enforced).
   * `loader` returns the complete ESM source text as a string and
   * runs **eagerly, once per build/dev-boot during setup** — not
   * lazily at first import (see [`ZfbVirtualModuleLoader`], including
   * its forced-reload amendment).
   *
   * The optional third argument's `watchFiles` (#2167) declares extra
   * absolute filesystem paths a `zfb dev` watcher should track on this
   * loader's behalf — see [`ZfbVirtualModuleOptions`]. Every entry must
   * be an absolute path; a relative entry throws. `watchDirectories`
   * (#4894) declares directories the loader enumerates itself.
   *
   * Two plugins registering the same `specifier` raises
   * `VirtualModuleConflict` and aborts the build.
   */
  addVirtualModule(
    specifier: string,
    loader: ZfbVirtualModuleLoader,
    options?: ZfbVirtualModuleOptions,
  ): void;

  /**
   * Register a synthetic / package-owned page route. `pattern` uses the
   * same grammar as `pages/` filenames (`/blog/[slug]`, `/api/dev/x`,
   * `/docs/[...rest]`).
   * Patterns below `/__paths__/` are reserved for zfb's internal `paths()`
   * endpoint and raise `ReservedRoutePrefix` with this plugin's name.
   *
   * - In **build** (package-owned routes), the route is materialised
   *   into a per-build overlay pages root and **prerendered** through
   *   the normal scan → bundle → render pipeline, so a preset can own a
   *   route without the project shipping a `pages/` stub file. A `"/"`
   *   package route becomes the project's root page when no user
   *   `pages/index` exists, enabling a truly empty/absent user `pages/`.
   *   A package route whose URL shape collides with a user `pages/` route
   *   is dropped (user `pages/` wins). This is the supported, complete path.
   * - In **dev**, both static and dynamic injected routes are rendered
   *   by `zfb dev`. Static routes (where the URL equals the pattern,
   *   e.g. `/preset-about`) are seeded into the dev route universe at
   *   boot; dynamic routes (e.g. `/preset-docs/[slug]`) are rendered
   *   on first request via a request-time synthetic entry — params are
   *   extracted from the URL by the Hono router inside the live bundle.
   *   User `pages/` files take precedence over any injected route of
   *   the same shape, including `pages/index` over an injected `"/"`.
   *   Without a user index, an injected root is staged, seeded, and served
   *   like any other static injected route. **HMR:** content the
   *   route reads from watched collections live-refreshes normally.
   *   Editing the package's **compiled entrypoint under `node_modules`**
   *   is NOT watched and requires a `zfb dev` restart (restart-only
   *   contract — a published package is not project source). **Per-route
   *   data:** an injected route loads per-route data via a **dynamic
   *   route's `paths()` export** (which returns `{ params, props }`) or
   *   its `getStaticProps` export. The overlay forwards the package
   *   page's named exports (`getStaticProps`, `injectHeadAssets`, …;
   *   #4900, #4914); the `prerender` hint and a dynamic overlay's own
   *   `paths` wrapper take precedence over the page's exports of those
   *   names.
   *
   * `opts.prerender` controls the route's prerender shape during a
   * build: omit it (or `true`) for the SSG default; `false` marks an
   * SSR-shaped route, which `output: 'static'` rejects. It is build-only
   * metadata and ignored in dev.
   *
   * Two plugins registering the same `pattern` (or one plugin
   * re-registering it with a different entrypoint) raises
   * `InjectRouteConflict`.
   */
  injectRoute(pattern: string, entrypoint: string, opts?: { prerender?: boolean }): void;

  /**
   * Register a package-owned client-side side-effect entry (#1196).
   *
   * `entrypoint` **must** point to a `*.client.{ts,tsx,js,jsx}` file —
   * this is enforced (#1191 review [9]): a path missing the `.client.`
   * infix, or a bare `.client.ts` with an empty stem, throws an error
   * (`addClientEntry` JS-host validation + Rust `InvalidClientEntry`)
   * rather than being silently accepted under an invented name. The entry
   * name is derived from the filename stem minus `.client`
   * (e.g. `my-lib.client.ts` → `my-lib`), via the same canonical helper
   * as user-authored `*.client.*` discovery.
   *
   * The entry is bundled and shipped as
   * `/assets/client/<name>.js` (stable URL) / `/assets/client/<name>-<hash>.js`
   * (production, hashed). User-authored files win on name collision —
   * the registered entry is silently dropped when a user-authored file of
   * the same name exists in the discovery roots.
   *
   * Two plugins registering the same entry name with different entrypoints
   * raises `ClientEntryConflict` and aborts the build.
   *
   * `entrypoint` is resolved relative to the project root if given as a
   * relative path (same rule as `injectRoute`).
   */
  addClientEntry(entrypoint: string): void;
};

/**
 * The plugin-module shape. `name` is informational (the resolved module
 * specifier wins for identification on the Rust side) and helps the
 * plugin self-identify in logs.
 *
 * Five optional hooks; declaration-order matters when multiple plugins
 * touch the same surface. Each hook is independent — a plugin may
 * declare any subset:
 *
 * - `setup` (#255) — register virtual modules, aliases, injected
 *   routes. Runs once at host boot, before `preBuild`. Also runs under
 *   `zfb preview` (#1542) via the minimal non-V8 `run_preview_setup`
 *   path — see [`ZfbSetupContext.command`](#command) for what is and
 *   isn't meaningful there.
 * - `preBuild` — file-generation work that downstream stages will
 *   see. Runs once per `zfb build` and once per `zfb dev` boot. Does
 *   **NOT** fire under `zfb preview` (#1542) — preview serves an
 *   already-built `dist/` and never re-triggers file generation.
 * - `postBuild` — finalisation work that runs after `dist/` has been
 *   written. Does not fire under `zfb preview` either, for the same
 *   reason as `preBuild`.
 * - `devMiddleware` — register HTTP handlers for ad-hoc dev-only
 *   URLs. Per-request dispatch, distinct from `injectRoute` (which
 *   goes through the page renderer). Fires only during `zfb dev`.
 * - `previewMiddleware` (#1542) — register HTTP handlers for ad-hoc
 *   preview-only URLs. Same register-context shape as `devMiddleware`,
 *   fires only during `zfb preview`. A plugin wanting coverage in both
 *   modes registers the same handler under both hooks — `zfb` does
 *   NOT reuse a `devMiddleware` registration for preview automatically
 *   (explicit per-mode opt-in, by design).
 */
export type ZfbPlugin = {
  /** Plugin display name; surfaces in error / log lines. */
  name: string;
  setup?(ctx: ZfbSetupContext): Promise<void> | void;
  preBuild?(ctx: ZfbBuildHookContext): Promise<void> | void;
  postBuild?(ctx: ZfbBuildHookContext): Promise<void> | void;
  devMiddleware?(ctx: ZfbDevMiddlewareContext): Promise<void> | void;
  previewMiddleware?(ctx: ZfbPreviewMiddlewareContext): Promise<void> | void;
};

/**
 * Identity helper that types the supplied object as a [`ZfbPlugin`].
 * Use as the default export of a plugin module so editors surface
 * field-level types and typos surface at compile time.
 *
 * ```ts
 * import { definePlugin } from "@takazudo/zfb/plugins";
 *
 * export default definePlugin({
 *   name: "my-plugin",
 *   async preBuild({ outDir, logger }) {
 *     logger.info(`generating index into ${outDir}`);
 *   },
 * });
 * ```
 */
export function definePlugin(plugin: ZfbPlugin): ZfbPlugin {
  return plugin;
}

/**
 * Brand that marks an error as an expected user error. The plugin host
 * checks this registered symbol, not `instanceof`, so a bundled plugin's
 * own copy of {@link PluginUserError} works, and a plugin that supports
 * zfb versions without the class can set it on a plain `Error`:
 *
 * ```js
 * const err = new Error("name is missing");
 * err[Symbol.for("zfb.pluginUserError")] = true;
 * Object.assign(err, { file: "planner.json", line: 3, byteColumn: 5 });
 * throw err;
 * ```
 */
export const PLUGIN_USER_ERROR_BRAND: unique symbol = Symbol.for("zfb.pluginUserError");

/** Where an expected user error points; the same names `ctx.logger` accepts. */
export type PluginUserErrorOptions = {
  /** Authored source path, relative to the project root or absolute. */
  file?: string;
  /** One-based line in `file`. */
  line?: number;
  /** One-based UTF-8 byte column in `line`. Do not pass a character or UTF-16 column. */
  byteColumn?: number;
  /** The underlying error; its message is shown below the user error. */
  cause?: unknown;
};

/**
 * An expected error caused by the person using the plugin, such as a
 * mistake in a data file. When a hook throws one, `zfb` prints the
 * message and its location without a stack trace. Any other thrown value
 * is treated as a bug in the plugin and keeps the plugin's own stack.
 *
 * ```ts
 * import { PluginUserError } from "@takazudo/zfb/plugins";
 *
 * throw new PluginUserError("name is missing", { file: "planner.json", line: 3, byteColumn: 5 });
 * ```
 */
export class PluginUserError extends Error {
  readonly [PLUGIN_USER_ERROR_BRAND] = true;
  readonly file?: string;
  readonly line?: number;
  readonly byteColumn?: number;

  constructor(message: string, options: PluginUserErrorOptions = {}) {
    super(message, "cause" in options ? { cause: options.cause } : undefined);
    this.name = "PluginUserError";
    if (options.file !== undefined) this.file = options.file;
    if (options.line !== undefined) this.line = options.line;
    if (options.byteColumn !== undefined) this.byteColumn = options.byteColumn;
  }
}
