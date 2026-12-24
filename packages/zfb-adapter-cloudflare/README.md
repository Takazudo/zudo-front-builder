# @takazudo/zfb-adapter-cloudflare

> A content-site engine built on the web's Request/Response model. Write pages in TSX and MDX once, then prerender them to static HTML, serve them on Cloudflare Workers, or run the engine as a local content server inside your own app. Ships as one Rust binary.

The Cloudflare adapter for [zfb](https://zfb.zudolab.dev/). With it, `zfb build` writes a Worker
that serves your `prerender = false` routes on **Cloudflare Workers Static Assets** and passes the
Worker's `env` and `ctx` to your page code. Static pages are still served as plain files.
Cloudflare Pages advanced mode is not verified.

- Documentation: [SSR and Cloudflare Bindings](https://zfb.zudolab.dev/docs/build-with-zfb/deployment/ssr-and-cloudflare-bindings/)
- Source: <https://github.com/Takazudo/zudo-front-builder>

## Install

```sh
npm install --save-dev @takazudo/zfb-adapter-cloudflare
# or: pnpm add -D @takazudo/zfb-adapter-cloudflare
```

Use the same version as `@takazudo/zfb`.

## Usage

Set the adapter in `zfb.config.ts` (or `"adapter"` in `zfb.config.json`):

```ts
import { defineConfig } from "@takazudo/zfb/config";

export default defineConfig({
  adapter: "@takazudo/zfb-adapter-cloudflare",
});
```

Then read bindings in a request-time page:

```ts
// pages/api/products.tsx
import { getCloudflareContext } from "@takazudo/zfb-adapter-cloudflare";

export const prerender = false;

interface Env {
  DB: D1Database; // a D1 binding named "DB" in cloudflare.config.ts
}

export default async function Products() {
  const { env } = getCloudflareContext<Env>();
  const { results } = await env.DB.prepare("SELECT * FROM products").all();
  return Response.json(results);
}
```

`getCloudflareContext()` works only inside a Worker request. It throws during build-time rendering
and under `zfb dev`, so use it for what only the Worker has: `env` bindings and `ctx.waitUntil()`.
To read the incoming request, use the page context instead: a page's default export is called as
`default(props, ctx)`, and `ctx.request` works under `zfb dev` and in the Worker alike. See
[Reading the incoming request](https://zfb.zudolab.dev/docs/build-with-zfb/deployment/ssr-and-cloudflare-bindings/#reading-the-incoming-request).

## Package, preview and deploy

Create `cloudflare.config.ts` with `./dist/_worker.js` as the entrypoint, the `nodejs_compat` flag
and the `ASSETS` binding; the guide above has a complete example.

```sh
zfb build
pnpm exec zfb-adapter-cloudflare package --mode preview
zfb preview      # serves .cloudflare/output/v1/ locally in Workerd

pnpm exec zfb-adapter-cloudflare package --mode production
pnpm exec cf deploy --prebuilt --mode production
```

If `zfb build` and `package` run in separate CI jobs, pass the whole `dist/` directory between them,
**including hidden files**: `package` reads `dist/.zfb-cloudflare-modules.json`, and
`dist/.assetsignore` keeps the Worker code out of the public assets. With
`actions/upload-artifact`, set `include-hidden-files: true` and upload only `dist/`.

## Your own .assetsignore

The adapter writes `dist/.assetsignore` so that `_worker.js`, `_zfb_inner.mjs` and the Worker's
Wasm modules are never served as public files. If your `public/` folder has an `.assetsignore`, the
adapter keeps all of its lines and appends its own entries last, so a `!` rule in your file cannot
re-include the Worker files.

## License

MIT
