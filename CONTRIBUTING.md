# Contributing

## Development checkpoints and qualification

Follow the [canonical development policy](./CLAUDE.md#development-strategy-integrate-first-use-ci-to-find-regressions):
focused topic checks and review, manager-batched Linux verification on a non-publishing
integration checkpoint, and native qualification on a separately selected immutable SHA.
Keep aggregation PRs draft so the existing preview-upload guards apply. Main pushes are a
production boundary. Consult the [current evidence/queue](./research/development-queue.md)
before starting shared-file work; an older green result does not certify a newer head.

## Toolchain

- **Rust**: stable channel, pinned via `rust-toolchain.toml` at the repo root. With `rustup` installed, the correct toolchain is selected automatically. Keep any other toolchain choice on the command (`cargo +<version> ...` or `RUSTUP_TOOLCHAIN=<version>`), not in `rustup default`; see [BUILDING.md](./BUILDING.md#selecting-a-toolchain-per-command).
- **Python**: `python3` on `PATH` must be 3.11 or later for the offline `tests/unit/*.sh` suite that `pnpm b4push` and `health.yml` execute, because it exercises `scripts/capture-nextest-evidence.py` (`tomllib`). The direct-V8 prototype scripts need 3.11+ as well. Building and running the CLI does not use Python.
- **Node / pnpm**: **Node `>=26.15.1` and pnpm 12 or later are required.** `mise.toml` is the toolchain source of truth (currently Node **26.15.1**): most CI jobs install Node and pnpm from it through `.github/actions/setup-node-pnpm` ([`jdx/mise-action`](https://github.com/jdx/mise-action)). Release, deploy and arbitrary-ref jobs still name the version literally, and `scripts/__tests__/mise-toolchain-pins.test.mjs` keeps those literals on the `mise.toml` pin. With [mise](https://mise.jdx.dev/) installed, `mise install` in the checkout provides both tools, and `.node-version` / `.nvmrc` select the same pin for nodenv, nvm, fnm and mise, so the workspace does not depend on your global Node. pnpm is pinned exactly by the `packageManager` field in `package.json` (currently `pnpm@12.26.0`). An installed pnpm 11 or 12 switches to the pinned version automatically; [Corepack](https://nodejs.org/api/corepack.html) (`corepack enable`) also resolves it. The repo sets `engineStrict: true` in `pnpm-workspace.yaml`, so `pnpm install` will hard-error if your Node or pnpm version is outside that range — install the correct version before running install. The lower bound comes from the contributor test runner, Vite+ (`vite-plus`, `vp test`), which needs 24.11.0 on the 24 line; Node 22 is not supported because the `docs` member's `@takazudo/zudo-doc` and the published packages require Node 24 or newer. Published packages declare `engines.node >=24.0.0`. The Node 24.0.0 native-addon floor and the Node 24.14.0 island-size byte oracle stay in place.
- **TypeScript**: each compiler-using workspace package (`packages/zfb`, `packages/zfb-runtime`, `packages/zfb-adapter-cloudflare`, `crates/zfb-md-wasm/npm`, `docs`) pins `typescript` exactly (currently `7.1.2`, the native compiler, which installs one `@typescript/typescript-<platform>` binary) and runs it from its own `node_modules`; there is no root or global compiler. Every package script, `pnpm --filter <pkg> exec tsc` and `zfb check` in `docs` therefore run 7.1.2. `packages/zfb`, the adapter and md-wasm also carry `typescript-6.0` (`npm:typescript@6.0.3`) and `typescript-5.9` (`npm:typescript@5.9.3`): the packed-declaration checks compile with all three, so the published types keep working for TS 6.0 and TS 5.9 consumers. Neither alias is a build or typecheck compiler. Scripts that launch a compiler from another directory use `scripts/package-tsc.mjs`, never `require.resolve("typescript/bin/tsc")`, which TypeScript 7's `exports` map blocks. Compiler-facing tsconfigs use explicit relative `paths` without `baseUrl`, which TypeScript 7 removes; some Rust test fixtures retain `baseUrl` to exercise resolver compatibility. The `create-zfb` template is a separate consumer contract: it retains `typescript ^5.6.0` and uses the `~/*` project-root path alias without `baseUrl`.
- **Editors**: the repository commits no editor settings; keep your own. TypeScript 7 ships no `lib/tsserver.js`, so VS Code's "Use Workspace Version" cannot select the pinned compiler. An editor's bundled TypeScript service still works for editing; to see exactly what CI sees, run the package's `typecheck` script, or point an editor that accepts a custom language server at `<package>/node_modules/.bin/tsc --lsp --stdio`.

## First build expectation

See [BUILDING.md](./BUILDING.md#initial-setup) for the supported cold build and [constrained hosts](./BUILDING.md#constrained-hosts-cloud-sessions-small-disks) for admission and capacity checks.

### Cargo feature gate — `direct-v8`

The V8 engine is gated behind cargo features on the `zfb-render` crate: the **default-on** `direct-v8` (since #4390). Crates that do not need JavaScript rendering (e.g. `zfb-content`, utility crates) do not depend on `zfb-render` and therefore never compile V8 unless they explicitly ask for it. This means:

- `cargo test -p zfb-content` compiles in seconds — no V8.
- `cargo build --workspace` compiles everything including V8 exactly once and caches the result.
- If you want to build or test workspace members that don't touch rendering, use `-p <crate>` to avoid pulling in the V8 dependency graph unnecessarily.

`direct-v8` selects the direct V8 host in `zfb-js-host` (ICU data is vendored, no setup needed); see [BUILDING.md](./BUILDING.md#direct-v8-developer-tooling). Code gated on V8 availability uses `cfg(feature = "direct-v8")`; the `--no-default-features` build checks the V8-off side of such a gate.

### Speeding up local builds with sccache

[sccache](https://github.com/mozilla/sccache) is a compiler cache that wraps `rustc` and stores compilation artefacts in a local (or remote S3/GCS) cache. For zfb development its biggest win is the V8 layer: once V8 is in the sccache store, switching branches or cleaning `target/` no longer triggers a V8 recompile.

```sh
# Install
cargo install sccache

# Enable for the current shell session
export RUSTC_WRAPPER=sccache

# Optional: point at a larger on-disk cache (default is ~/.cache/sccache)
export SCCACHE_DIR=/path/to/large/drive/.sccache
export SCCACHE_CACHE_SIZE=20G
```

Add the exports to your shell profile to persist them.

### Faster test runs with cargo-nextest

[cargo-nextest](https://nexte.st/) is the adopted CI runner for Rust tests. It runs tests in parallel, applies the repo's retry/timeout policy from [`.config/nextest.toml`](./.config/nextest.toml), and emits JUnit telemetry.

```sh
cargo install cargo-nextest
cargo nextest run --workspace
```

nextest does not run doctests, so run the doctest lane separately when you need local parity with CI:

```sh
cargo test --workspace --doc
```

## Workspace layout

This is a Cargo workspace. Crates live under `crates/`. The main bin crate is `crates/zfb/`.

Common commands:

```sh
cargo build --workspace
cargo run -p zfb
```

## Workflow basics

- Branch off `main` (or the relevant base branch for an in-flight epic).
- Keep commits focused; conventional commit-style messages are appreciated but not strictly enforced.
- `lefthook` runs the pre-commit pipeline: Oxfmt (`vp fmt`) over JS/TS/JSON/YAML (no Rust) and `@takazudo/mdx-formatter` over MD/MDX. Rust formatting is not enforced automatically — run `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings` manually before opening a PR.
- Open a PR against `main` (or the relevant epic base branch). CI is a strict superset of the pre-commit pipeline. The main PR gate includes `cargo fmt --all --check`, `pnpm typecheck:workspace`, `pnpm test:workspace`, `pnpm format:check`, `cargo build --workspace --all-targets`, `cargo clippy --workspace --all-targets -- -D warnings`, the env-gated binary integration tests, `cargo nextest run --workspace --profile ci`, `cargo test --workspace --doc`, and actionlint.

## Formatting

JavaScript, TypeScript, JSON, and YAML (`js`, `mjs`, `cjs`, `ts`, `tsx`, `json`, `yml`, `yaml`) are formatted with **Oxfmt**, through Vite+'s `vp fmt`. Markdown and MDX are formatted only by `@takazudo/mdx-formatter` (an exact devDependency, configured by `.mdx-formatter.json`). Rust stays with `cargo fmt`.

Run formatters across the repo:

```sh
pnpm format         # autoformat all (TS/JS/JSON/YAML + MD/MDX)
pnpm format:check   # check formatting (CI-friendly, exits non-zero on diffs)
```

Targeted variants:

- `pnpm format:ts` / `pnpm format:check:ts` — Oxfmt over JS/TS/JSON/YAML
- `pnpm format:mdx` / `pnpm format:check:mdx` — Markdown/MDX

The pre-commit hook (lefthook) runs each formatter on its own staged files and re-stages the fixes.

### Oxfmt configuration and file ownership

Oxfmt's settings live in the `fmt` block of the root `vite.config.mjs` (Vite+ discovers it; there is no separate `.oxfmtrc.json`). They carry over the former Prettier settings: semicolons, double quotes, trailing commas everywhere, and a print width of 100. Package.json key sorting, import sorting, and Tailwind class sorting stay off.

`ignorePatterns` in that block replaces `.prettierignore`, and Oxfmt also reads the root `.gitignore`, as Prettier 3 did. It excludes `.md`/`.mdx` (owned by mdx-formatter) and the other formats Prettier never formatted (HTML, CSS, TOML, JSX, `.sublime-syntax`), so even a bare `vp fmt` touches only the files above. It also protects the byte-exact goldens: `pnpm-lock.yaml`, `crates/zfb-content/tests/fixtures/two-collections-schemas/expected.d.ts`, and the md-roundtrip fixtures. Use `pnpm format:ts` rather than `vp check`, which also lints and type-checks.

The switch from Prettier happened in #3558, after Oxfmt shipped inside Vite+ 1.0.0. The one-time reformat commit is listed in `.git-blame-ignore-revs`; run `git config blame.ignoreRevsFile .git-blame-ignore-revs` to skip it in `git blame`.

## CI secrets

The Cloudflare Workers deploy workflows expect the following GitHub Actions secrets to be present on the repository:

- **`CLOUDFLARE_API_TOKEN`** (required) — API token with Workers-scoped permissions, used by `wrangler deploy`.
- **`CLOUDFLARE_ACCOUNT_ID`** (required) — the Cloudflare account ID that owns the `zfb-docs` Worker.
- **`IFTTT_PROD_NOTIFY`** (optional) — IFTTT webhook key used to push a notification when a production deploy lands. Omit to skip notifications.

## External tool version pins

zfb uses Workerd for Cloudflare adapter preview and Wrangler for internal parity fixtures. Rolldown, the only bundler for pages, islands, client scripts, plugins and `zfb.config.ts`, is a Rust dependency pinned to a git revision in `crates/zfb-bundler/Cargo.toml`; zfb no longer ships, downloads or runs esbuild. These external tools are **exact-pinned** so the same source tree produces reproducible output regardless of when or where it is built. CSS utility generation runs in-process through zudo-wind; it does not download or stage a separate CLI binary.

The pin sources are:

| Tool        | Version source                                                                                  | Checksum / lock source                                                                                                      | Package-side pin                                      |
| ----------- | ----------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------- |
| wrangler    | `EXPECTED_WRANGLER_VERSION` in `crates/zfb-toolchain-pins/src/lib.rs`                           | `pnpm-lock.yaml`                                                                                                            | Exact `wrangler` devDependency in root `package.json` |
| workerd     | `EXPECTED_WORKERD_VERSION` in `crates/zfb-toolchain-pins/src/lib.rs`                            | `pnpm-lock.yaml` transitive dependency from wrangler                                                                         | Transitive only                                       |

Hono is a runtime package rather than a build tool: `packages/zfb-runtime/package.json` declares it, `pnpm-lock.yaml` resolves it, and `crates/zfb/build.rs` embeds its published tree for consumers without `node_modules`.

### Bumping wrangler / workerd

1. Pick the new versions you want (typically a coordinated wrangler + workerd set; see the [wrangler changelog](https://github.com/cloudflare/workers-sdk/releases?q=wrangler) for matched sets).
2. Edit the `wrangler` entry in `package.json` to the new exact version.
3. Edit `EXPECTED_WRANGLER_VERSION` and `EXPECTED_WORKERD_VERSION` in `crates/zfb-toolchain-pins/src/lib.rs` to match.
4. Run `pnpm install` to refresh `pnpm-lock.yaml`. Confirm the resolved `workerd` version in the lockfile matches the constant you just set.
5. Commit `package.json`, `pnpm-lock.yaml`, and the constants change in one commit so the pin moves atomically.

The Wrangler pin applies to internal parity fixtures such as `crates/zfb/tests/workerd_parity_e2e.rs`. For adapter preview, configure `cloudflare.config.ts`, run `zfb build` and `pnpm exec zfb-adapter-cloudflare package --mode preview`, then run `zfb preview` to serve the packaged Build Output with Workerd. Cloudflare project deployment uses the pinned `cf` CLI.

## Supply chain

Runtime deps on publishable packages are supply-chain liabilities for downstream users. See [SECURITY-DEPS.md](./SECURITY-DEPS.md) for the full policy, the current runtime-dep audit, and the checklist to follow before adding a new runtime dependency.

## Documentation

Japanese docs terminology is [`docs/TRANSLATION.md`](./docs/TRANSLATION.md). Read it before editing `docs/src/content/docs-ja/` or translating docs. Renamed headings and paths do not get compatibility anchors or redirects; update internal links to the current id or path. Site commands and content rules are in [`docs/CLAUDE.md`](./docs/CLAUDE.md).

## License

By contributing, you agree that your contributions will be licensed under the [MIT License](./LICENSE).
