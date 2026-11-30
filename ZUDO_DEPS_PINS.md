# ZUDO_DEPS_PINS

Provenance for artifacts vendored or generated from first-party (takazudo/zudolab) upstreams.
Updated by /dev-bump-zudo-deps on every sync — keep `pinned:` accurate.

## zudo-doc tsconfig

- repo: zudolab/zudo-doc
- what: `compilerOptions` and `files` copied from the published `tsconfig.base.json` instead of `extends` (#3556)
- files: docs/tsconfig.json
- source: packages/zudo-doc/tsconfig.base.json
- track: releases
- pinned: 0dc02bad4c448444e52fc83734627150ff2b2edf (`v15.0.1`; the 15.0.1 package tags peel to this commit)
- updated: 2026-11-30
- sync: diff `docs/node_modules/@takazudo/zudo-doc/tsconfig.base.json` against `docs/tsconfig.json` after a bump
- notes: published 15.0.1 `tsconfig.base.json` is byte-identical to 15.0.0 (`git diff v15.0.0 v15.0.1` is empty for it), host adaptations unchanged. Previously reconciled against the published 15.0.0 installed bytes on 2026-11-29; SHA-256 `2f71d96614fd68f9b16caf307b4b1267ebf1988880e4fd0a08f1cd8a93ddeea6`, byte-identical to 10.0.3; host adaptations remain unchanged. Previously reconciled against the integrity-verified 10.0.3 tarball and installed bytes on 2026-11-16; SHA-256 `2f71d96614fd68f9b16caf307b4b1267ebf1988880e4fd0a08f1cd8a93ddeea6`, byte-identical to 10.0.2; host adaptations remain unchanged. Previously reconciled against the integrity-verified 10.0.2 tarball and installed bytes on 2026-11-11; SHA-256 `2f71d96614fd68f9b16caf307b4b1267ebf1988880e4fd0a08f1cd8a93ddeea6`, byte-identical to 9.1.2, 9.1.1, 9.1.0, 9.0.0, 8.1.1, 7.1.0 and 6.2.0; host adaptations remain unchanged. The registry package publishes no `gitHead`. Package tags resolve to `76e44dbc058f4876ca9ffd09b5151deb95d3bfbe`; GitHub tag `v10.0.2` is `4062ac5c581df130656e2a6bfabe6d680077a594` (create-zudo-doc release, two commits later, generator changelog and ZDTP pin text). Upstream main is not the pin. Previously reconciled against the integrity-verified 9.1.2 tarball on 2026-11-03 (`zudo-doc-v9.1.2` = `4b5b54e3e0f383cfbf1e7b6038c6b65ee7c5f9d2`). Local customizations: add `types: ["node"]`, add host `include` (`src`, `pages`, `zfb.config.ts`) and relocate `files` under `./node_modules/@takazudo/zudo-doc/`, keep `jsxImportSource: "@takazudo/zfb/zudo-react"`, and add no React→Preact `paths`

## zudo-doc route stubs

- repo: zudolab/zudo-doc
- what: host doc-route stubs adapted from the create-zudo-doc generator's locked route manifest (#2653)
- files: docs/pages/docs/[[...slug]].tsx, docs/pages/[locale]/docs/[[...slug]].tsx
- source: packages/create-zudo-doc/templates/base/pages/docs/[[...slug]].tsx
- track: releases
- pinned: unknown
- observed-head: 0dc02bad4c448444e52fc83734627150ff2b2edf (`v15.0.1` published create-zudo-doc tag, observed 2026-11-30; non-authoritative for the original adaptation).
- updated: 2026-11-30
- notes: published create-zudo-doc 15.0.1 base and i18n route templates are byte-identical to 15.0.0; host stubs unchanged. Previously regenerated from the published create-zudo-doc 15.0.0 templates for zfb 8's content view (base SHA-256 `cefbdcaaced77ade4fd74f7fd39b8be0c9ad20c80118eca3b82ea9ff1bef2fcf`, i18n `7cb5507777fe0016658ecc8d001235bf8b077113f02fa8eff98917fd454235e6`): `createChromeLoader` per content revision, async `paths({ content })`, `getStaticProps` via `getDocPageStaticProps`, and async page components reading `{ content }`. The host adaptations were re-applied (island-scanner seed import, `DocHistoryBoundary` merged over `chromeBindings` in the loader's host bindings; the locale template already carries the per-locale content dir and `isFallback`). The host-authored `pages/[locale].tsx` moved to `createChromeLoader` the same way. Previously, published create-zudo-doc 10.0.3 base and i18n route templates are byte-identical to 10.0.2; the host adaptations and original unknown adaptation provenance remain unchanged. Previously, published create-zudo-doc 10.0.2 i18n route template is byte-identical to 9.1.2 (SHA-256 `432e5ddc82af477a189a2facee9fc94bebc6c2efbd18444fd447ba0ad226e2bd`). The base route template differs from 9.1.2 only in the doc-history import comment (`@takazudo/zudo-doc/doc-history` → `doc-history-area`; SHA-256 `1312f6d4d3169356656b5f2d6ba8bdf2c36d5687b86d35e770b91f122ed032fc`, previously `34ddfd89f8e6b915b432f586509c47bb321bd9987ac6b2fe675e1339c2b141e1`). The host stubs already use `DocHistoryBoundary` from `doc-history-area` and were not regenerated. Original unknown adaptation provenance and host customizations remain unchanged. Previously, the base template was byte-identical between v6.1.1, v6.2.0, v7.1.0, v8.1.1, v9.0.0, v9.1.0, v9.1.1 and v9.1.2. The i18n template stayed byte-identical from v8.1.1 through v10.0.2; whether the host locale stub was adapted from it is unrecorded. Local customizations: the static `../src/chrome-bindings` island-scanner seed import, the `DocHistoryBoundary` merge over `chromeBindings`, and in the locale stub the per-locale content dir, EN fallback `isFallback` and EN `docsDir` for doc history. Automatic `docHistoryMeta` does not replace that binding. `docs/pages/index.tsx` and `docs/pages/[locale].tsx` are host-authored, not copies

## zudo-sg generated styleguide outputs

- repo: Takazudo/zudo-sg
- what: `zudo-sg` registry and token manifest generated by the installed package for the published-preset identity fixture (#3331)
- files: tests/published-preset-identity/site/src/styleguide/sg-registry.ts, tests/published-preset-identity/site/src/styleguide/token-manifest.ts
- source: packages/styleguide (the `gen-registry` / `gen-token-manifest` CLI)
- track: releases
- pinned: 0e4eb8bac8525eee89df9fb04cb204bc74adcb2b (v0.13.1)
- updated: 2026-11-30
- sync: in an isolated copy of `tests/published-preset-identity/site/` (see its README), `npx zudo-sg gen-registry && npx zudo-sg gen-token-manifest`, then copy changed `src/styleguide/*.ts` back
- notes: checked with the published 0.13.1 package on 2026-11-30 in an isolated `npm ci --ignore-scripts` copy (zudo-doc 15.0.1, zdtp 0.10.1, zfb 8.1.0); `gen-registry --check` and `gen-token-manifest --check` report no change (1 story, 102 token entries). Previously regenerated with the published 0.13.0 package on 2026-11-29 in an isolated registry-installed copy (Node 24.22.3, npm 11.19.1, `npm install --ignore-scripts` then frozen `npm ci --ignore-scripts`, zudo-doc 15.0.0, zdtp 0.10.0, zfb 8.0.0); no output change (1 story, 102 token entries). `v0.13.0` resolves to `dadfb91c3e22b812c0d3e5b7ea4a849d78c3594b` (`git ls-remote`). Previously regenerated and checked with the integrity-verified published 0.11.0 tarball on 2026-11-22 in an isolated registry-installed copy (Node 24.22.3, npm 11.19.1, `npm install --ignore-scripts` then frozen `npm ci --ignore-scripts`, zudo-doc 13.0.1, zdtp 0.9.9, zfb 7.1.0); no output change (1 story, 102 token entries). `v0.11.0` resolves to `059c4fd3d53ca9b2cf898be5c70b075c3cc594e6` (`git ls-remote`). Previously regenerated and checked with the integrity-verified published 0.9.5 tarball on 2026-11-16 in an isolated registry-installed copy (Node 24.19.0, npm ci --ignore-scripts, zudo-doc 10.0.3, zdtp 0.9.7, zfb 6.0.1); no output change (1 story, 102 token entries). `v0.9.5` resolves to `f9b15a80d9f5a8065c38c079ac21369c3a8bf035`. Previously regenerated and checked with the published 0.9.1 tarball on 2026-11-11 in an isolated registry-installed copy (Node 24.14.0, npm 11.9.0, `npm install --ignore-scripts`, zudo-doc 10.0.2, zdtp 0.9.4, zfb 6.0.1); no output change (1 story, 102 token entries). `v0.9.1` resolves directly to its tag commit. Published 0.9.1 is the pin; unpublished zudo-sg main peer metadata is not. Previously regenerated with 0.8.1 on 2026-11-03 (Node 24.19.0, zudo-doc 9.1.2, zdtp 0.9.0, zfb 5.2.0; pin `6e14088dbdc6138bcfe38fcc2a17c9cd7a580f71`) with no output change. `run.mjs` reruns both generators with `--check`. The version must equal the exact `@takazudo/zudo-sg` pin in the fixture's `package.json`
