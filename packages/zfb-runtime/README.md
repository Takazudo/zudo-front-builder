# @takazudo/zfb-runtime

> A content-site engine built on the web's Request/Response model. Write pages in TSX and MDX once, then prerender them to static HTML, serve them on Cloudflare Workers, or run the engine as a local content server inside your own app. Ships as one Rust binary.

The JavaScript runtime that [zfb](https://zfb.zudolab.dev/) pages run on: the page router behind
every build and Worker, `htmlPage()` for request-time HTML, and the client router for soft
navigation, View Transitions and prefetching.

- Documentation: <https://zfb.zudolab.dev/>
- Source: <https://github.com/Takazudo/zudo-front-builder>

## Install

```sh
npm install @takazudo/zfb-runtime @takazudo/zfb
# or: pnpm add @takazudo/zfb-runtime @takazudo/zfb
```

`@takazudo/zfb` is a peer dependency. Install the same published version of both packages, so the
router and your pages share one content runtime and one JSX runtime.

## Entry points

| Import | Runs in | What it provides |
| --- | --- | --- |
| `@takazudo/zfb-runtime` | browser and server | `ClientRouter`, `navigate`, `prefetch`, `syncHistoryEntry`, the navigation event names and the page types. Importing it has no side effects. |
| `@takazudo/zfb-runtime/server` | server only | `htmlPage()`, `createPageRouter()` and `stablePaths()` |
| `@takazudo/zfb-runtime/client-router` | browser | the client router. Evaluating this module activates it on the current page. |
| `@takazudo/zfb-runtime/stable-paths` | server | `stablePaths()`, which freezes a `paths()` result so the router can reuse its validation |

## HTML with a status or headers

A request-time page can return `htmlPage()` when it needs a status code or headers but should
still get the site's stylesheet and islands script:

```tsx
import { htmlPage } from "@takazudo/zfb-runtime/server";

export const prerender = false;

export default function NotFound() {
  return htmlPage(<Layout title="Not found" />, {
    status: 404,
    headers: { "Cache-Control": "no-store" },
  });
}
```

A raw `Response` is sent unchanged, without those tags. See
[SSR and Cloudflare Bindings](https://zfb.zudolab.dev/docs/build-with-zfb/deployment/ssr-and-cloudflare-bindings/).

## Soft navigation

Mount `<ClientRouter />` in the `<head>` of every page that should navigate without a full reload.
The build notices the import and ships the client router to the browser; you do not add an island
for it.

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

The build recognizes a named `ClientRouter` import, an import of the `./client-router` subpath, or
a local barrel that re-exports the package. A namespace import (`import * as rt`) or a type-only
import is not recognized; in that case, import `@takazudo/zfb-runtime/client-router` for its side
effect from a `"use client"` island.

To keep an island and its state alive across navigations, give it the same `persist` key on both
pages:

```tsx
<Island persist="sidebar-tree">
  <SidebarTree items={items} />
</Island>
```

The guide covers the `ClientRouter` props, `navigate()`, forms, prefetch strategies, navigation
events and persistence:
[Client-side routing](https://zfb.zudolab.dev/docs/build-with-zfb/components-interactivity/client-side-routing/).

## The page router

`createPageRouter({ pages, content })` returns a `(request: Request) => Promise<Response>` handler.
zfb's generated code calls it: the build sends a request for each route to write static HTML, and
the Cloudflare adapter's Worker serves `prerender = false` routes with it. Pages receive props as
the first argument and a context with `content`, `params` and `request` as the second. Page
authors normally use the page exports (`paths`, `getStaticProps`, `prerender`, `contentType`)
instead of calling the router; see
[Routing](https://zfb.zudolab.dev/docs/build-with-zfb/pages-routes/routing/) and
[Dynamic routes](https://zfb.zudolab.dev/docs/build-with-zfb/pages-routes/dynamic-routes/).

## License

MIT
