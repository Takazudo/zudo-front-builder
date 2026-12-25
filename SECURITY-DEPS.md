# SECURITY-DEPS.md — Runtime Dependency Audit

The workspace-wide dependency rationale is in
[DEPENDENCIES.md](./DEPENDENCIES.md). This file stays narrow: it audits the
runtime `dependencies` of published npm packages as downstream supply-chain
surface.

## Policy

Every runtime dep on a publishable package is a supply-chain liability for downstream users.
Add deps only when a Node built-in cannot do the job, document the reason here, and prefer
`pnpm dlx` / `npx` for build-time-only tools.

## Third-party runtime dependencies of published packages

The package manifests are the list; this section gives one reason per third-party runtime
dependency. Platform carriers, `@takazudo/zfb-slugify`, `@takazudo/zfb` (whose only runtime
dependency is the first-party `@takazudo/zfb-slugify`) and `create-zfb` (which depends only on
`@takazudo/zfb`) add none.

| Package | Dependency | Reason |
| --- | --- | --- |
| `@takazudo/zfb-runtime` | `hono` | The page router is built on Hono; a Node built-in cannot replace an HTTP routing framework. |
| `@takazudo/zfb-adapter-cloudflare` | `@cloudflare/config`, `@cloudflare/build-output-utils`, `ignore` | `package` loads the Cloudflare config, writes and reads Build Output, and applies the asset exclusion policy (`ignore` is an exact pin). |
| `@takazudo/zfb-adapter-cloudflare` | `vite`, `@cloudflare/vite-plugin` | `preview` runs Build Output in Workerd. None of these reach the generated Worker or the zfb binary. |
| `@takazudo/zfb-md-wasm` | `@types/mdast`, `mdast-util-directive`, `mdast-util-math`, `mdast-util-mdx` | The published declarations import and re-export these node types, so consumers must resolve them. `mdast-util-math` gives `toMdastRoot` remark-math's `inlineMath` and `math` types (#5306); a local copy of them would clash with a consumer that also loads it. |

The Cloudflare toolchain (`@cloudflare/build-output-utils`, `@cloudflare/config`,
`@cloudflare/vite-plugin`, `vite`) uses caret ranges, not exact pins, so a consumer that also
depends on wrangler or `cf` shares one `workerd` (about 150 MB per copy) and one Vite with the
adapter; pnpm cannot deduplicate exact pins (#5200). They stay regular dependencies so
`zfb preview` works without extra installs. Tests replace the exact pin's protection: a unit test
keeps the four ranges carets, `docs-checks.yml` previews a page with the lockfile's versions, and
a weekly `drift-net.yml` leg previews the Cloudflare template without a lockfile and counts the
`workerd` copies.

## Audit policy

There are three supply-chain audit lanes:

- **npm production deps:** PR CI and the weekly [`.github/workflows/security-audit.yml`](./.github/workflows/security-audit.yml)
  workflow run `pnpm audit --prod --audit-level=high`. `high`+ findings fail. `moderate`
  and `low` findings are intentionally informational — track them here and file issues for
  real fixes. "npm audit green" means no high/critical CVEs in production dependency graphs,
  not zero findings.
- **npm full tree:** the weekly security audit also runs plain `pnpm audit`, development
  dependencies included and every severity counted. Any finding fails it, so the whole
  workspace graph stays at zero findings (#5188).
- **Rust deps:** the weekly security audit also runs `cargo deny check` using
  [`deny.toml`](./deny.toml). The `[advisories]` section is deny-on-finding for known
  vulnerabilities, yanked crates and unmaintained crates anywhere in the graph
  (`unmaintained = "all"`; cargo-deny 0.22 otherwise checks only direct dependencies); licenses, bans, and sources currently report warnings
  rather than failing the job. The weekly workflow files or closes a tracking issue when
  any audit lane changes state.

pnpm also refuses any npm version published less than a day ago (`minimumReleaseAge` in
`pnpm-workspace.yaml`), including versions already in the lockfile on a frozen install.
For an urgent fix, exclude only that version there and remove the entry later.

Run the same checks locally with:

```sh
pnpm audit --prod --audit-level=high
pnpm audit
cargo deny check
```

## Known moderate / low findings

Update this section whenever a non-gated npm finding or warning-only Rust finding is observed.
`pnpm audit` reported no findings on 2026-12-24 after `happy-dom` 21.0.4, `jsdom` 31.3.0,
`wrangler` 4.177.0 and `miniflare` 5 ([#5188](https://github.com/Takazudo/zudo-front-builder/issues/5188)).

## Accepted cargo-deny exceptions

The accepted advisory exceptions and the upstream release that lifts each one are the `reason`
fields in [`deny.toml`](./deny.toml). Do not change `Cargo.lock` only to chase one; remove an entry
in the change that moves its dependency.

## Before adding a runtime dep

- [ ] Can a Node built-in (Node 24, the published floor) do this?
- [ ] Can this be a `devDependency` instead?
- [ ] Can this be `pnpm dlx`'d at build time?
- [ ] Is the dep on the OpenSSF best-practices list / has a recent release / has an active maintainer?
- [ ] Update this doc with the new dep + rationale.
