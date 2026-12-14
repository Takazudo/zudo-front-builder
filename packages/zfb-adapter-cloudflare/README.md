# @takazudo/zfb-adapter-cloudflare

> A content-site engine built on the web's Request/Response model. Write pages in TSX and MDX once, then prerender them to static HTML, serve them on Cloudflare Workers, or run the engine as a local content server inside your own app. Ships as one Rust binary.

The Cloudflare adapter for [zfb][zfb-site], verified on **Workers Static
Assets**. It wraps the `@takazudo/zfb-runtime` page router into a Worker entry
(`_worker.js`), threading `(env, ctx)` through to user code via
`AsyncLocalStorage`. Cloudflare Pages advanced mode is unverified.

This package is the Cloudflare half of the SSR adapter contract. Other
targets (Node, Netlify, …) will land as sibling `@takazudo/zfb-adapter-*`
packages with the same shape.

Full documentation: <https://takazudomodular.com/pj/zudo-front-builder/>.
Source: <https://github.com/Takazudo/zudo-front-builder>.

[zfb-site]: https://takazudomodular.com/pj/zudo-front-builder/

## Install

```sh
npm install --save-dev @takazudo/zfb-adapter-cloudflare
# or: pnpm add -D @takazudo/zfb-adapter-cloudflare
```

## Usage

In `zfb.config.json`:

```json
{
  "adapter": "@takazudo/zfb-adapter-cloudflare"
}
```

Then in any page that needs Cloudflare bindings — secrets, KV, or a
D1 database:

```ts
// pages/api/products.tsx
import { getCloudflareContext } from "@takazudo/zfb-adapter-cloudflare";

export const prerender = false; // opt out of build-time SSG

interface Env {
  ANTHROPIC_API_KEY: string;
  DB: D1Database; // a `cloudflare.config.ts` D1 binding named "DB"
}

export default async function Products() {
  const { env, ctx } = getCloudflareContext<Env>();
  ctx.waitUntil(reportToAnalytics());
  // A D1 binding is just-another-object on `env` — query it directly.
  const { results } = await env.DB.prepare("SELECT * FROM products").all();
  return new Response(JSON.stringify(results), {
    headers: { "content-type": "application/json" },
  });
}
```

`getCloudflareContext()` works only inside a Worker request: it throws during build-time rendering and under `zfb dev`. Use it for what only the Worker has — `env` bindings, `ctx.waitUntil()` and other Worker-specific APIs. To read the incoming request, use the page context instead: a page's default export is called as `default(props, ctx)`, and `ctx.request` is the `Request` under `zfb dev` and in the packaged Worker alike. See [Reading the incoming request][ssr-guide-request].

The [SSR and Cloudflare Bindings guide][ssr-guide] covers the typed D1 binding and separate preview and production modes. Use `zfb dev` for page editing and `zfb preview` after building and packaging when you need Worker bindings.

[ssr-guide]: https://zfb.zudolab.dev/docs/build-with-zfb/deployment/ssr-and-cloudflare-bindings/
[ssr-guide-request]: https://zfb.zudolab.dev/docs/build-with-zfb/deployment/ssr-and-cloudflare-bindings/#reading-the-incoming-request
[ssr-guide-local-dev]: https://zfb.zudolab.dev/docs/build-with-zfb/deployment/ssr-and-cloudflare-bindings/#local-development

`zfb build` will:

1. Render every SSG page (`prerender !== false`) into static HTML under
   `dist/`.
2. Hand the SSR bundle to this adapter, which writes `dist/_worker.js`
   (the wrapper), `dist/_zfb_inner.mjs` (the bundle), copied
   `<name>-<hash>.wasm` modules (e.g. `index_bg-a1b2c3d4.wasm` — this is
   the bundler's `[name]-[hash]` asset-name convention, not a
   zfb-specific scheme), and `dist/.assetsignore` (see below) — ready
   for Workers Static Assets.

## Package, preview and deploy

Create `cloudflare.config.ts` with the generated `./dist/_worker.js` entrypoint, `nodejs_compat`, and the `ASSETS` binding. Follow the [setup and migration guide][ssr-guide] for a complete configuration.

```sh
zfb build
pnpm exec zfb-adapter-cloudflare package --mode preview
zfb preview
```

Packaging writes `.cloudflare/output/v1/`. The adapter places Worker JavaScript and Wasm under `bundle/` and public files under `assets/`. Workerd serves that package through local preview.

```sh
pnpm exec zfb-adapter-cloudflare package --mode production
pnpm exec cf deploy --prebuilt --mode production --dry-run
```

Deploy the validated package with `cf deploy --prebuilt --mode production`.

### Passing the build between CI jobs

If `zfb build` and `package` run in separate jobs, transfer the entire `dist/` directory, including hidden files. The package command reads the Worker module list from `dist/.zfb-cloudflare-modules.json`. Keep `dist/.assetsignore` with it to preserve asset exclusions.

With GitHub Actions, review `dist/` for secrets before enabling hidden files. Limit the upload to the build directory.

```yaml
# After zfb build
- uses: actions/upload-artifact@v4
  with:
    name: cloudflare-dist
    path: dist/
    include-hidden-files: true
```

```yaml
# In the packaging job, before running package
- uses: actions/download-artifact@v4
  with:
    name: cloudflare-dist
    path: dist/
```

## `.assetsignore`

The adapter emits `dist/.assetsignore` alongside `_worker.js` and
`_zfb_inner.mjs`. When zfb passes one or more `--asset` Wasm modules, it
also adds every copied basename:

```
/_worker.js
/_zfb_inner.mjs
/.zfb-cloudflare-modules.json
/index_bg-a1b2c3d4.wasm
```

Each entry starts with `/`, so it matches only that file at the root of
`dist/`, not a same-named file in a subdirectory.

This excludes the wrapper, inner SSR bundle, and compiled Wasm modules from
the asset upload, so they are reachable only through the Worker's own module
graph — never served as public static files. Without it, a request for
`/_worker.js` or `/_zfb_inner.mjs` would serve your server code as a
plain-text download.

**Merge behavior:** zfb copies your project's `public/` directory into
`dist/` _before_ running this adapter. A top-level `public/.assetsignore` is
always copied to the root of `dist/`, even under a sub-path `base`. The
adapter keeps every existing line in its original order and appends its own
entries as the last block, so a `!` rule in your file cannot re-include the
wrapper, inner bundle, or Wasm files.

## CLI asset contract

zfb calls the package CLI with the SSR bundle plus one repeatable `--asset`
path for every bundle-relative Wasm module:

```sh
zfb-adapter-cloudflare bundle ./bundle.mjs --outdir ./dist \
  --asset index_bg-a1b2c3d4.wasm
```

Each asset path must be relative to the input bundle directory. The CLI copies
it into `outdir` under its basename and records that basename in
`.assetsignore`; paths that escape the input directory or collide with emitted
output fail the build.

## Cloudflare Pages advanced mode

The root-level `_worker.js` follows the Cloudflare Pages advanced-mode
convention, but this adapter is only verified on Workers Static Assets.
Cloudflare Pages advanced mode remains unverified and should not be treated as
a supported deployment target until it has a dedicated smoke test.

## Why two bundle files instead of one

The wrapper imports the inner bundle by relative path
(`./_zfb_inner.mjs`) instead of inlining it, so the adapter package
itself does not need to ship a bundler. Workerd's Module
loader resolves relative ESM imports inside the `_worker.js` directory
layout.

## Why AsyncLocalStorage on a globalThis registry

Cloudflare Workers can dispatch multiple requests concurrently in the
same isolate, so reading `env` from `globalThis` would race across
requests. AsyncLocalStorage gives each request its own scope.

We register the storage instance on `globalThis` under a stable key so
the wrapper at `_worker.js` and the user pages bundled together share
the same instance even when this module ends up duplicated in the
final module graph (the wrapper and the user bundle are separate ESM
graphs by design).

## Acceptance test

`src/__tests__/cli.test.ts` imports the produced `_worker.js`
directly into vitest, builds a synthetic `Request + env + ctx`, and
asserts that user code reading `env.ANTHROPIC_API_KEY` sees the value
the wrapper passed in. This stands in for a full `wrangler dev` smoke
test, which would require port binding and is out of scope for the
worktree-side test loop.
