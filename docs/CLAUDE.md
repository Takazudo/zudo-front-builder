# Docs

The docs site uses the released zudo-doc preset and zfb toolchain pinned in `docs/package.json`. Use Node 26.13.1 (the CI pin) or another release allowed by this member's engines (`>=24 <25 || >=26`) and the workspace's pinned pnpm. Check installed versions from this member (`pnpm --dir docs exec zfb --version` and `pnpm --dir docs why <package>`).

## Commands

- `pnpm docs:dev` runs zfb on port 4321 and doc-history-server on 4322 through zudo-doc's `run-parallel`. Use `pnpm --filter docs dev:network` for LAN access. The supervisor accepts literal script names only. Any replacement must forward signals to descendants, preserve the failing exit code, and reap both children on Ctrl-C.
- `pnpm docs:check` type-checks the host and validates collections. `pnpm docs:build` writes `docs/dist/` with strict broken-link checking. `pnpm --filter docs check:html` validates the emitted HTML. `pnpm docs:preview` serves the build.
- Use `pnpm --filter docs check:islands` and `pnpm --filter docs check:wrangler-pin` where relevant. From `docs/`, run `pnpm exec zfb wind audit --project-root . --plan build --fail-on error` for changes to CSS or Wind inputs.
- `bash docs/scripts/setup-zfb-wisdom.sh` installs the fixed `zfb-wisdom` Claude Code skill. `pnpm --filter docs setup:doc-skill` installs a separate project-named skill interactively.

## Host and package boundaries

`zfb.config.ts` calls `defineConfig(zudoDoc({ ... }))` and owns the host identity, chrome content, locale settings, generated doc sources, and top-level Wind additions. zudo-doc owns the chrome rendering, translations, directive vocabulary and theme definitions. Use `npx zudo-doc eject <component>` before customizing a package-owned implementation.

- Omit `themePack` to inherit Graphite. The config alias `"default"` resolves to Graphite, while an old stored value of `"default"` falls back to the enabled Graphite slug. Keep Light/Dark/System preferences separate. Do not add a Classic setting or a host storage shim.
- Host island components use zudo-react signals, scopes, `Show` and `For`. Use `@takazudo/zfb/zudo-react/server` for host rendering tests. Keep Preact out of host code, tests, and direct dependencies.
- Keep the zudo-doc peers `diff`, `katex`, `zod`, and `@takazudo/zudo-doc-history-server`. Leave the optional `@takazudo/zdtp` peer out while `designTokenPanel` is disabled. Use the supervisor from zudo-doc and the zfb MDX syntax highlighter. Check the installed package and `docs/.zfb-build/bundle.mjs` before changing these declarations.
- zudo-doc registers its Wind manifest and variable-backed defaults. Keep the host's `md` breakpoint (768px), source exclusions for Wind previews and generated workshop starters, and authored workshop classes in `zfb.config.ts`. `src/styles/global.css` contains package imports, authored CSS, and `:root` overrides.
- Keep config evaluation independent of Node's `process` global. `base` is normally `/`; the subpath verifier temporarily sets a literal prefix and `copyPublicWithBase: false` before mounting untouched output at that prefix. Nested `metaTags` objects replace defaults as a whole.
- Reconcile the inlined `tsconfig.json` and adapted route stubs against published templates during upgrades. Preserve the host's Node types, includes, path-relative declaration entries and zudo-react JSX settings. Record the package pin and adaptation provenance in `ZUDO_DEPS_PINS.md`.

### Routes and chrome

The two doc catch-all stubs shadow package-injected routes, use the package route/chrome entry points, and build context per content revision with `createChromeLoader`. Do not build it at module scope. Retain their static imports of `chrome-bindings` for island discovery and the explicit `DocHistoryBoundary` merge for history hydration. The locale stub keeps locale content and EN fallback, including the history `docsDir`. The locale home keeps EN-only links with locale-filtered tag counts. The root home re-exports the package route.

Register the host Header/Sidebar in `src/chrome-bindings.tsx` through `routeBindings` per revision. `src/config/navigation-groups.mjs` is the editorial membership source for the sidebar and bilingual overview cards. Sync them with `node docs/scripts/sync-navigation-indexes.mjs` from the root and verify with `--check`.

Keep real page-backed parent rows in the editorial forests, with separate disclosure and a single link to each overview. Editorial membership controls ancestry and scope. Preserve the local view for Wind, Architecture and Build with zfb, including scoped cross-links. Troubleshooting has one home, under Extensions & troubleshooting. Deployment is the seventh Build chapter, not a header section. The root scope hides the toolbar. Architecture selects its two group rows with children mode and its overview with node mode. Build with zfb uses node mode. Use `canonicalNavSection` for ownership: `architecture/*` stays Architecture even when Deployment lists Three ways to run zfb, and `build-with-zfb/*` is owned by Build. Keep each chrome cache scope tied to one forest and baseline. zudo-doc owns scope expand/collapse persistence, filtering, Broaden, Restore, URL breadcrumbs and pagination. Verify the contract with `scripts/__tests__/docs-navigation-structure.test.mjs` and the built-site navigation tests under `tests/docs-wind-preview/`.

`route-migrations.mjs` keeps the frozen pre-move `concepts/*` aliases. Do not regenerate them from `ARCHITECTURE_GROUPS`. Targets whose page moved point at the final URL. Add explicit entries to `public/_redirects` for actual runtime redirects and verify localized slash/slashless forms and fragment behavior.

## Content

- Japanese terminology is [`TRANSLATION.md`](./TRANSLATION.md). Read it before writing or translating Japanese docs. Do not restate that policy in this file or in a skill.
- Write English in `src/content/docs/` (`/docs/…`) and Japanese in `src/content/docs-ja/` (`/ja/docs/…`). Missing Japanese pages use the EN fallback. Changelog and generated Claude resources are EN-only, as listed in `defaultLocaleOnlyPrefixes`. Keep paired authored pages and navigation aligned.
- `docs/.claude/skills/zudo-doc-translate/SKILL.md` is upstream zudo-doc skill output with a repo pointer at the top. On a skill refresh, keep that pointer to `TRANSLATION.md`. Do not copy the policy back into the skill. The structural notes in the skill (component names, code, paths, commands, frontmatter keys) stay; terminology does not.
- Give each article one primary home. Link from another chapter only with the context for why the reader is leaving. Give parent pages the choice, the comparison, or the procedure; child pages keep the detail. Name one canonical page for a spec or version that can change, and link to it from the other pages.
- Each file needs a `title` string. Optional fields include `description`, numeric `sidebar_position`, `sidebar_label`, `category`, and `tags`. Top-level category metadata belongs in each locale's `index.mdx`, never a `_category_.json` sidecar. `category_sort_order` defaults to `"asc"`; changelog lanes use descending order. Avoid `category_no_page: true` for a header navigation target because the page disappears while the header still links to it.
- Use relative `.mdx` links for same-locale content. For a target absent from the locale collection, use a root-relative URL that the base rewriter can prefix. Bare relative URL paths can fail after a trailing-slash redirect.
- Begin at h2 because the frontmatter title supplies h1. Retain hierarchical heading IDs. A flat-ID override breaks the renderer/TOC agreement. For a Japanese link target, check emitted HTML or the installed `@takazudo/zudo-doc/dist/extract-headings/index.js` allocator: CJK punctuation survives slugging. `docs check` does not validate fragments. Use the existing built anchor/link audits on affected Wind and adjacent pages.
- Available MDX components include `Note`, `Tip`, `Info`, `Warning`, `Danger`, `Caution`, and `Details`, each with an optional `title`.
- Edit generated Wind references through their editorial sources under `docs/scripts/wind-reference-editorial/`, examples, or generator. Regenerate and check their output instead of hand-editing generated MDX.
- The changelog has five package lanes in this stable order: `zfb`, `zfb-runtime`, `zfb-adapter-cloudflare`, `create-zfb`, and `zfb-md-wasm`. Follow the root changelog contract in `CLAUDE.md`. Lane pages use `src/content/docs/changelog/<lane>/v<version>.mdx`. Assign the next position with `scripts/next-changelog-sidebar-position.mjs`. The oldest release stops its pager with `pagination_next: null`. The parent header owns `categoryMatch: "changelog"`; lane children omit it.
