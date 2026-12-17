<p>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/public/img/brand/zfb-lockup-white.svg">
    <img src="docs/public/img/brand/zfb-lockup.svg" alt="zfb" width="223" height="80">
  </picture>
</p>

# zudo-front-builder (zfb)

Almost all everyday frontend development in one CLI: create, develop, check, build and preview. Write TSX, MDX, Markdown or HTML pages; compose content APIs, zudo-react interactivity and zudo-wind CSS. The standalone binary and npm distribution provide the same CLI. Full TypeScript checking and Cloudflare tooling still require Node.js.

## Set up with your AI agent

For your first zfb project, copy the prompt from the **[Installation guide](https://zfb.zudolab.dev/docs/getting-started/installation/)** into your AI coding agent. Describe what you want to build so your agent can choose a setup and verify the site locally.

## Install without Node

No Node.js required. zfb ships as a self-contained binary: Rolldown bundles pages, islands, client scripts, plugins and `zfb.config.ts` in process, and CSS generation uses the Rust-native zudo-wind engine. For the full install guide including Homebrew, Windows, and which features still need Node as an escape hatch, see the **[Install without Node](https://zfb.zudolab.dev/docs/getting-started/installation/#install-without-node)** docs page.

**Linux / macOS (curl):**

```sh
curl -fsSL https://raw.githubusercontent.com/Takazudo/zudo-front-builder/main/install.sh | sh
```

Installs `zfb` to `$HOME/.local/bin/zfb`. Set `ZFB_INSTALL=/your/path` to change the prefix. Set `ZFB_VERSION=v1.0.0` to pin a specific release, `ZFB_VERSION=latest` for the default (latest stable release), or `ZFB_VERSION=latest-prerelease` to opt into prereleases.

**macOS (Homebrew):**

```sh
brew install Takazudo/tap/zfb
```

**Windows (PowerShell):**

```powershell
irm https://raw.githubusercontent.com/Takazudo/zudo-front-builder/main/install.ps1 | iex
```

This downloads the `x86_64-pc-windows-msvc` binary, verifies its SHA-256 checksum, and installs `zfb.exe` to `%LOCALAPPDATA%\zfb\bin\zfb.exe`. Set `$env:ZFB_INSTALL` to change the install root. Set `$env:ZFB_VERSION` to pin a specific release tag (e.g. `v0.2.0`), use `latest` for the default (latest stable release), or use `latest-prerelease` to opt into pre-releases.

## Install via npm (Node required)

For Node.js tools that need CSS directly, use the asynchronous [`compileCss` API](https://zfb.zudolab.dev/docs/api/compile-css/) from `@takazudo/zfb/css` (Node ≥24). It accepts in-memory configuration and uses the same compiler as `zfb css`.

```sh
# Scaffold a new site
pnpm create zfb@latest my-site

# Or add zfb to an existing project
pnpm add -D @takazudo/zfb
```

`@takazudo/zfb` ships a prebuilt Rust binary per platform via npm optional-deps — no cargo or Rust toolchain required. Because the package declares `engines.node >=24.0.0`, npm-channel users will see a warning if their Node version is older than 24; the binary itself still runs, but the warning is harmless.

> **pnpm 11 note:** pnpm 11's `minimumReleaseAge` may install a previous release of `create-zfb` within ~48h of any new release. If `create-zfb` warns about a stale install at startup, re-run with `pnpm create zfb@latest --config.minimumReleaseAge=0` or `npm create zfb@latest`.

## What zfb is

zfb provides the router, renderer, content collections, build pipeline, and browser islands. Use it to build a static site, run request-time SSR on Cloudflare Workers, or embed a local content server in a host app. Read the [architecture overview](https://zfb.zudolab.dev/docs/architecture/architecture-overview/) for how the same request/response application runs in these environments.

Site code reads collection metadata through `ctx.content` and prepares document bodies explicitly. See the [content view reference](https://zfb.zudolab.dev/docs/api/get-collection/) and the [direct V8 host](https://zfb.zudolab.dev/docs/architecture/js-runtime/).

## Docs site

The documentation site lives under [`docs/`](./docs) and is published at <https://zfb.zudolab.dev/>.

## Contributing

The normal workflow uses reviewed development checkpoints and separately frozen native
qualification SHAs. Slow Mac qualification does not freeze independent development. See the
[development policy](./CLAUDE.md#moving-development-and-frozen-qualification) and
[current queue/evidence](./research/development-queue.md); integration is not release approval.

See [BUILDING.md](./BUILDING.md) for the toolchain, first-build setup, and local development workflow.

This repo uses git worktrees for parallel development. **Pushing from a worktree is forbidden** — child agents commit locally and the manager session merges and pushes from the repo root. See [CLAUDE.md](./CLAUDE.md) for the full worktree-push policy.

For general contribution guidelines (formatting, CI, toolchain requirements), see [CONTRIBUTING.md](./CONTRIBUTING.md).

## License

MIT — see [LICENSE](./LICENSE). Copyright (c) 2026 Takeshi Takatsudo.
