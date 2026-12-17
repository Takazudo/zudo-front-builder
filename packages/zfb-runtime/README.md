# @takazudo/zfb-runtime

> A content-site engine built on the web's Request/Response model. Write pages in TSX and MDX once, then prerender them to static HTML, serve them on Cloudflare Workers, or run the engine as a local content server inside your own app. Ships as one Rust binary.

The JS-side runtime for [zfb][zfb-site]'s SSG-first build pipeline. It
exposes `createPageRouter`, a Hono-backed page router whose returned
fetch handler is shape-compatible with the Cloudflare Workers
`(request) => Promise<Response>` model. The Rust build host drives this
router at build time to emit static HTML; the same handler also serves
SSR requests at the edge.

Full documentation: <https://takazudomodular.com/pj/zudo-front-builder/>.
Source: <https://github.com/Takazudo/zudo-front-builder>.

[zfb-site]: https://takazudomodular.com/pj/zudo-front-builder/

## Install

```sh
npm install @takazudo/zfb-runtime @takazudo/zfb
# or: pnpm add @takazudo/zfb-runtime @takazudo/zfb
```

`@takazudo/zfb` is a peer dependency — `createPageRouter` takes a content
runtime built by `@takazudo/zfb/content` and passes its views to your pages,
so both packages must resolve to the same instance.

## What this package does

zfb's render pipeline goes:

```
user pages/ + content/ + layouts/ + components/
  → bundler (Rolldown by default)      // single ESM file, Worker entry
  → embedded V8 host                   // same WinterCG surface as CF Workers
  → @takazudo/zfb-runtime              // <-- this package
  → (request) => Promise<Response>     // Worker fetch handler
```

This package supplies the page-router factory the Worker entry calls. It
is built on [Hono][hono] but does not leak Hono types through the public
surface — consumers import from `src/index.ts`, which re-exports the
page-router types, the client-router and prefetch API, lifecycle event
constants, and plugin types, none of which require Hono.

[hono]: https://hono.dev/

The runtime uses the owned `@takazudo/zfb/zudo-react` renderer. The page
router imports its `renderToString` implementation directly, so consumers
do not select or install a separate framework renderer.

## Public API

`createPageRouter` is **server-only** — it builds a Hono app, so it lives at
the `@takazudo/zfb-runtime/server` subpath. Keeping it out of the client-safe
`.` barrel means an island importing the bare `@takazudo/zfb-runtime` never
drags `hono` into a `--platform=browser` bundle (issue #1298). Its *types*
remain importable from the root barrel (they carry no runtime).

```ts
import { createPageRouter } from "@takazudo/zfb-runtime/server";
import type {
  CreatePageRouterOptions,
  PageDefinition,
  PageModule,
  PageHeading,
  PageRouter,
  PageContext,
  PathsContext,
  StaticPropsContext,
} from "@takazudo/zfb-runtime";
```

### Client-router / view-transitions / prefetch

```ts
import {
  ClientRouter,               // framework-agnostic <head> helper — mount it to opt a page into SPA navigation
  navigate,                   // imperative navigation
  supportsViewTransitions,    // browser capability check
  transitionEnabledOnThisPage, // reads zfb-view-transitions-enabled meta
  prefetch,                   // prefetch a URL on demand
  prefetchInit,               // bootstrap prefetch strategy (e.g. { prefetchAll: true })
  TRANSITION_BEFORE_PREPARATION,
  TRANSITION_AFTER_PREPARATION,
  TRANSITION_BEFORE_SWAP,
  TRANSITION_AFTER_SWAP,
  TRANSITION_PAGE_LOAD,
  TRANSITION_NAVIGATION_ABORTED,
  swapFunctions,              // swap step overrides for advanced consumers
  swap,
} from "@takazudo/zfb-runtime";
```

The `./client-router` subpath export is also available for consumers that only
need the router:

```ts
import { ClientRouter } from "@takazudo/zfb-runtime/client-router";
```

The two differ in one way that matters: the root barrel is **side-effect-free**
— importing anything from it, `ClientRouter` included, registers no listeners
and touches no history — while evaluating the `./client-router` subpath calls
`init()` and activates the router on the current page. See [Enabling SPA
soft-navigation](#enabling-spa-soft-navigation-the-runtime-ships-automatically)
below for how a normal zfb build gets that activation for you.

#### Enabling SPA soft-navigation (the runtime ships automatically)

Mounting `<ClientRouter />` in your layout `<head>` is normally **all you need**.
The build detects the usage and automatically ships the client-router runtime to
the browser — you do **not** have to add a manual `"use client"` bootstrap
island.

```tsx
import { ClientRouter } from "@takazudo/zfb-runtime";

export default function Layout({ children }) {
  return (
    <html>
      <head>
        <ClientRouter fallback="animate" />
      </head>
      <body>{children}</body>
    </html>
  );
}
```

`ClientRouterProps`:

- `fallback?: "none" | "animate" | "swap"` controls the fallback strategy
  when native View Transitions are unavailable. The default is `"animate"`.
- `prefetchAll?: boolean` emits `<meta name="zfb-prefetch-all">`, which the
  activation shim reads to opt same-origin links into the default hover
  prefetch strategy. Treat this as a site-wide router policy and mount
  the same value on every page that participates in SPA navigation.
- `preserveHtmlAttrs?: string[]` emits
  `<meta name="zfb-preserve-html-attrs">` so the swap step preserves
  runtime-owned `<html>` attributes such as `data-theme`. Mount the same
  list on every soft-navigable page: the router reads the outgoing page's
  meta before each swap, so a page that omits a name can drop that
  attribute when navigating away.
- `traverseRefetch?: boolean` emits
  `<meta name="zfb-traverse-refetch" content="true">` to opt out of the
  same-URL Back/Forward fast path for per-request SSR pages whose content
  can change at the same URL. Mount the same value on every page in that
  SPA navigation set so traversal behavior is deterministic.

**How the runtime reaches the browser.** `<ClientRouter />` itself only renders
SSR `<head>` tags, and the module it lives in is pure: importing `ClientRouter`
from the `@takazudo/zfb-runtime` barrel registers nothing and runs no code on
the page. Everything the router does at startup — seeding this page's history
entry and scroll position, marking the scripts the initial load already ran, and
registering the `popstate` / `load` / `pageshow` / scroll listeners plus the
click and form-submit intercepts — happens inside a single `init()` call.

`init()` is invoked as a side effect when `@takazudo/zfb-runtime/client-router`
is evaluated in the browser, guarded so it never runs during SSR:

```ts
// inside @takazudo/zfb-runtime — client-router.ts
if (typeof document !== "undefined") {
  init();
}
```

`init()` is idempotent: calling it again (a second `<ClientRouter />` mount, an
HMR re-run, a manual call) is a no-op for the parts already done.

To get that side-effect import into the client bundle, zfb's island scanner
detects when a page transitively reaches `<ClientRouter />` and injects
`import "@takazudo/zfb-runtime/client-router"` into the islands asset
(`assets/islands.js`) — **even when the project has no `"use client"` islands of
its own**. The asset is then loaded on the page, the import runs, and `init()`
fires on the client with zero boilerplate. (Auto-include added in zfb #289 /
#307; the runtime is byte-for-byte absent from projects that never reach
`<ClientRouter />`.)

**What counts as a `ClientRouter` usage the scanner detects:**

- a named `ClientRouter` import from the `@takazudo/zfb-runtime` barrel —
  `import { ClientRouter } from "@takazudo/zfb-runtime"` (renamed forms like
  `{ ClientRouter as CR }` match on the imported name), or
- any import or re-export of the `@takazudo/zfb-runtime/client-router` subpath
  (e.g. when you only need `navigate` / `prefetch`), or
- a named `ClientRouter` imported from a *local* barrel that re-exports the
  runtime via `export * from "@takazudo/zfb-runtime"`.

The importing module has to be reachable from a page in `pages/` — that is the
import graph the scanner walks.

**When you need a manual side-effect import.** Detection keys off the *import* of
`ClientRouter`, and a couple of shapes are deliberately **not** treated as a
trigger — firing on them would ship the runtime to projects that only reference
`ClientRouter` as a type or never call it:

- a namespace import — `import * as rt from "@takazudo/zfb-runtime"` used as
  `rt.ClientRouter`, and
- a type-only import — `import type { ClientRouter }` (or `{ type ClientRouter }`).

When detection misses, nothing else picks up the slack: the barrel import is
side-effect-free, so an undetected `<ClientRouter />` renders its meta tags into
`<head>` and no runtime is ever shipped to activate against them. If
soft-navigation is not working because your reference takes one of these forms
(or the mounting module is otherwise not reachable from a page), force the
runtime in with an explicit side-effect import from a page-reachable
`"use client"` island. The island renders nothing; running its bundle in the
browser fires the same `typeof document !== "undefined"` guard (`init()` is
idempotent, so reaching it again is a no-op):

```tsx
// src/components/client-router-bootstrap.tsx
"use client";
import "@takazudo/zfb-runtime/client-router";

export default function ClientRouterBootstrap() {
  return null;
}

// Stable marker name so the SSR marker, the scanner record, and the hydration
// manifest agree under production minification.
ClientRouterBootstrap.displayName = "ClientRouterBootstrap";
```

```tsx
import { Island } from "@takazudo/zfb";
import ClientRouterBootstrap from "@/components/client-router-bootstrap";

// Mount once near the end of <body>; when="load" registers the intercepts as
// soon as the islands runtime starts.
<Island when="load">
  <ClientRouterBootstrap />
</Island>;
```

This is the escape hatch, not the default — prefer a plain
`import { ClientRouter } from "@takazudo/zfb-runtime"`, which the scanner detects
on its own. See the [Client-Side Routing concept
guide](https://zfb.zudolab.dev/docs/architecture/client-side-routing/)
for the full API.

#### `navigate()` needs `<ClientRouter />` mounted on the current page

The root barrel exports `navigate` and `syncHistoryEntry`, but **not** `init`,
and importing from that barrel installs no interception listeners. Each helper
still does exactly what its own docs say when you call it — a direct
`navigate()` call navigates, `syncHistoryEntry()` writes its history entry —
but nothing starts intercepting the user's link clicks and form submits on
your behalf.

Soft navigation needs two separate things on the current page:

1. **The opt-in meta tag.** `navigate()` reaches `<meta
   name="zfb-view-transitions-enabled">`, which `<ClientRouter />` renders into
   `<head>`, before it will do a soft swap; with that tag absent it falls back
   to a full `location.href` load.
2. **An activated router.** That comes from `init()` — in a normal zfb build,
   from the `import "@takazudo/zfb-runtime/client-router"` the island scanner
   injects once it sees a page reach `<ClientRouter />` (see above).

So the answer for both is the same: mount `<ClientRouter />` in the layout
`<head>` of every page that should be soft-navigable, and let the build ship
the runtime. `init` itself is exported from the
`@takazudo/zfb-runtime/client-router` subpath, not the root barrel, for the
rare case where you want to call it directly instead of relying on the
subpath's own import-time activation.

#### Persisting elements and island state across navigations (`data-zfb-transition-persist`)

Add `data-zfb-transition-persist="<id>"` to an element (matched by the same
`id` on both the outgoing and incoming page) to keep it alive across a soft
navigation instead of letting it be discarded and re-created — the router
lifts it out of the old body and reattaches it into the new one. This works
on plain elements (`<video>`, `<canvas>`) and on island wrapper elements
(`[data-zfb-island]`) alike; for an island, the live component instance (and
its internal state) survives too, not just the DOM node.

```tsx
<div data-zfb-island="SidebarTree" data-zfb-transition-persist="sidebar-tree" data-props={props}>
  <SidebarTree {...props} />
</div>
```

By default, a persisted island still gets its `data-props` refreshed to match
the incoming page on every swap; if the refreshed props differ from what the
live instance currently holds, the island is unmounted and remounted fresh
with the new props (so it can't get stuck showing stale data), otherwise
nothing happens and the instance's state carries over untouched. Set
`data-zfb-transition-persist-props` to any value other than `"false"`
(conventionally `"true"`) to opt OUT of that props refresh and keep the
island's current props/state exactly as they are, regardless of what the
incoming page's props would have been — the attribute's absence, or the
literal string `"false"`, is what makes props refresh (mirrors Astro's
`data-astro-transition-persist-props`). See the [Client-Side Routing concept
guide](https://zfb.zudolab.dev/docs/architecture/client-side-routing/)
for the full walkthrough, including when to reach for the opt-out.

### `createPageRouter(options) → PageRouter`

Build a fetch-handler that serves the supplied pages. The returned
function is shape-compatible with a Worker `default.fetch`.

```ts
const router = createPageRouter({
  pages,    // PageDefinition[]
  content,  // ContentRuntime from @takazudo/zfb/content
});

export default { fetch: router };
```

**Behavior.**

1. Captures one `ContentView` from `content` per request (and per
   `/__paths__` evaluation) and passes it to the page as `ctx.content`.
   A prerendered route (any route without `prerender = false`) gets a view
   that rejects runtime sources with `unsupported-source`.
2. Constructs an internal Hono app and registers `app.all(page.route, …)`
   for every entry in `pages`. The handler imports the page module, resolves
   its props (below), awaits `default(props, ctx)`, renders the result with
   the owned renderer, and returns the string in a `Response`.
3. When `options.assets` (the build's finalized asset record, passed only
   by `zfb build` to the SSR-only runtime bundle) is non-empty, a page that
   returns JSX with a `text/html` content type, or an `htmlPage(...)`
   result, has its stable asset URLs replaced with the hashed URLs and the
   stylesheet and islands entry added before `</head>` when missing. Raw
   `Response` results, plain strings and non-HTML pages are not changed.
   A page module exporting `injectHeadAssets = false` (literal `false`)
   keeps the URL rewrite but gets no added stylesheet or islands tag, for
   both JSX and `htmlPage(...)` results. Such a page must load the islands
   entry itself (`<script type="module" src="/assets/islands.js"></script>`,
   with the base) if it renders islands. The export only affects this production
   request-time step; SSG output and `zfb dev` ignore it.

**Page props.** For a dynamic route with `paths(ctx)`, the URL params are
matched against the returned entries and the props start as
`{ params, ...entry.props }` (404 when nothing matches). A dynamic route
without `paths()` starts with `{ params }`, a static route with `{}`. When
the module exports `getStaticProps(ctx)` it runs for every route, receives
those props as `ctx.props`, and the `props` it returns are spread over them.
`paths()` is memoised per `(route, ctx.content.revision)`: snapshot content
enumerates once per router, and a runtime source revision re-enumerates on the
next request.

```tsx
import type { EntryMeta, PathsContext, StaticPropsContext } from "@takazudo/zfb/content";

type PostData = { title: string };

export async function paths({ content }: PathsContext) {
  const posts = await content.list<"posts", PostData>("posts"); // metadata only
  return posts.map((post) => ({ params: { slug: post.id }, props: { post } }));
}

export async function getStaticProps({ content, props }: StaticPropsContext) {
  const { post } = props as { post: EntryMeta<PostData> };
  return { props: { prepared: await content.prepare<PostData>(post.ref) } }; // one body
}
```

### `htmlPage(body, init?)`

Server-only (`@takazudo/zfb-runtime/server`). Returns a frozen page result
for HTML that needs a status or headers but should still be rendered and
finished by the router:

```tsx
import { htmlPage } from "@takazudo/zfb-runtime/server";

export default function NotFound() {
  return htmlPage(<Layout title="Not found" />, {
    status: 404,
    headers: { "Cache-Control": "no-store" },
  });
}
```

`body` is JSX or an HTML string. `status` defaults to 200 and must have a
body (204, 205 and 304 throw). `Content-Type` defaults to
`text/html; charset=utf-8` and must stay `text/html`. `Content-Encoding`
other than `identity` throws. `Content-Length`, `ETag`, `Digest`,
`Content-Digest`, `Repr-Digest` and `Content-MD5` are dropped because the
router rewrites the body. All other headers are kept, including multiple
`Set-Cookie` values.

### `PageDefinition`

```ts
interface PageDefinition {
  readonly route: string;                            // Hono path pattern
  readonly module: () => Promise<PageModule>;        // thunk for code-split friendliness
}
```

### `PageModule`

The shape every page module must export:

```ts
interface PageModule {
  readonly default: (props: Record<string, unknown>, ctx: PageContext) => unknown;
  readonly prerender?: boolean;          // literal `false` excludes from SSG and admits runtime sources
  readonly contentType?: string;         // overrides Content-Type (e.g. "application/xml")
  readonly headings?: readonly PageHeading[]; // MDX-emitted TOC data
  readonly paths?: (ctx: PathsContext) => unknown[] | Promise<unknown[]>; // enumerates concrete URLs for dynamic routes
  readonly getStaticProps?: (ctx: StaticPropsContext) => Promise<{ props: Record<string, unknown> }>; // page-data step; result spread over the matched props
}

interface PathsContext {
  readonly content: ContentView;
}

interface PageContext {
  readonly content: ContentView;
  readonly params: Readonly<Record<string, string>>;
  readonly request: Request;
}

interface StaticPropsContext extends PageContext {
  readonly props: Readonly<Record<string, unknown>>; // matched paths() props, { params } or {}
}

interface PageHeading {
  readonly depth: number;
  readonly slug: string;
  readonly text: string;
}
```

Default `Content-Type` is `text/html; charset=utf-8`.

`ContentView`, `EntryMeta`, `PreparedEntry` and the provider factories are
documented with `@takazudo/zfb/content`.

## Bundle shape consumed by the embedded V8 host

zfb's embedded V8 host loads a single ESM Worker bundle produced by the
bundler step. The bundle's entry point must look like this:

```ts
// dist/worker.mjs (shape — generated by the bundler, not committed)
import { createPageRouter } from "@takazudo/zfb-runtime/server";
import { createContentRuntime, createSnapshotProvider } from "@takazudo/zfb/content";

import HomePage from "./pages/index.tsx";
import BlogPost from "./pages/blog/[slug].tsx";
// ... user content + layouts + components, bundled flat

// Embedded by the bundler: the metadata-only index and raw sources, static
// documents, and one lazy loader per compiled content module.
const content = createContentRuntime({
  providers: [createSnapshotProvider({ ...contentIndex, documents, modules })],
});

const router = createPageRouter({
  pages: [
    { route: "/",            module: () => Promise.resolve({ default: HomePage }) },
    { route: "/blog/:slug",  module: () => Promise.resolve({ default: BlogPost }) },
    // ... one entry per route, expanded from `paths()` static evaluation
  ],
  content,
});

export default { fetch: router };
```

The host then drives the Worker by sending `GET` requests for each
enumerated route and writing the response body to `dist/{route}/index.html`.

### Contract this package commits to

- `createPageRouter` is the single export the build host wires to.
- The returned function is **always** `(request: Request) => Promise<Response>`,
  even if the underlying Hono path returns synchronously.
- `Content-Type` defaults to `text/html; charset=utf-8`. Page modules
  with a `contentType` field override it.
- Errors in page evaluation surface as 500 responses with a diagnostic
  text body; the host's source-map plumbing projects those back to the
  user's TSX line.
- Content reaches pages only through `ctx.content`; the router installs no
  global content state. Each router keeps its own `paths()` memo.

## Local development

```sh
pnpm --filter @takazudo/zfb-runtime test
pnpm --filter @takazudo/zfb-runtime typecheck
```

Tests run in `vitest` under Node's `node` environment (no jsdom — the
server-side router targets the Workers `fetch` model, which Node
implements natively). Client-router DOM suites opt into
`@vitest-environment happy-dom` per test file. The owned renderer is
stubbed where router behavior is tested independently. Determinism is
asserted by rendering twice from independently-constructed routers and
comparing byte-equal.

The embedded V8 host is **not** booted from this package's tests — that
integration belongs to the Rust-side build host. The end-to-end
acceptance criterion ("Worker bundle returns correct HTML for each
route") is exercised by the host crate's test suite, not here.

## Why a peer dependency on `zfb`

`createPageRouter` consumes the `ContentRuntime` and `ContentView` types of
`zfb/content` and renders with `zfb/zudo-react`, so the two packages must
resolve to the same instance — pinning `zfb` as a peer dep makes that
explicit and lets pnpm hoist a single shared copy. Install matching published
versions of `@takazudo/zfb-runtime` and `@takazudo/zfb`.
