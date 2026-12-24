# Contributing

## Toolchain

- `mise.toml` pins Node (`>=26.15.1`) and pnpm (12.26.0); `mise install` provides both, and `package.json` `packageManager` pins pnpm exactly. `engineStrict` makes `pnpm install` fail on another Node or pnpm. `rust-toolchain.toml` selects the Rust channel. Keep any other toolchain choice on the command, never in `rustup default`. Details, including the Python 3.11 requirement of `tests/unit/*.sh`, are in [BUILDING.md](./BUILDING.md).
- Each compiler-using package pins TypeScript 7 (the native compiler) and runs it from its own `node_modules`. Run a compiler from another directory through `scripts/package-tsc.mjs`, never `require.resolve("typescript/bin/tsc")`, which TypeScript 7's `exports` map blocks. `packages/zfb`, the adapter and md-wasm also keep TS 6.0 and 5.9 aliases so the published declarations are checked for those consumers.
- TypeScript 7 ships no `lib/tsserver.js`, so VS Code's "Use Workspace Version" cannot select the pinned compiler. Run the package's `typecheck` script to see what CI sees, or point an editor at `<package>/node_modules/.bin/tsc --lsp --stdio`.

## First build

See [BUILDING.md](./BUILDING.md#initial-setup), and [constrained hosts](./BUILDING.md#constrained-hosts-cloud-sessions-small-disks) on a small disk. Crates that do not depend on `zfb-render` build without V8, so use `-p <crate>` for them (`cargo test -p zfb-content` compiles in seconds). V8 code is gated on `cfg(feature = "direct-v8")`, which is on by default; `cargo check --no-default-features -p zfb --tests` checks the other side of the gate.

### Speeding up local builds with sccache

[sccache](https://github.com/mozilla/sccache) caches `rustc` output. Its biggest win here is V8: once V8 is cached, switching branches or cleaning `target/` no longer recompiles it.

```sh
cargo install sccache
export RUSTC_WRAPPER=sccache
# Optional: a larger cache on another drive
export SCCACHE_DIR=/path/to/large/drive/.sccache
export SCCACHE_CACHE_SIZE=20G
```

### Faster test runs with cargo-nextest

CI runs Rust tests with [cargo-nextest](https://nexte.st/), configured in [`.config/nextest.toml`](./.config/nextest.toml). nextest does not run doctests, so run them separately.

```sh
cargo install cargo-nextest
cargo nextest run --workspace
cargo test --workspace --doc
```

## Workflow basics

- Crates live under `crates/`; the CLI is `crates/zfb/`. Branch off `main`, or the relevant `base/**` branch, and open the PR against it.
- Keep commits focused; conventional commit messages are welcome.
- `lefthook` formats staged JS/TS/JSON/YAML and MD/MDX on commit. Rust is not formatted automatically: run `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings` before opening a PR. `pnpm b4push` runs a fast local subset of CI.

## Formatting

```sh
pnpm format         # TS/JS/JSON/YAML (Oxfmt through `vp fmt`) and MD/MDX (@takazudo/mdx-formatter)
pnpm format:check   # the same, failing on a diff
```

`pnpm format:ts` and `pnpm format:mdx` (and their `format:check:*` pairs) run one formatter. Oxfmt's settings and `ignorePatterns` are in the `fmt` block of the root `vite.config.mjs`; the ignore list protects byte-exact goldens such as `pnpm-lock.yaml` and the md-roundtrip fixtures. Use `pnpm format:ts` rather than `vp check`, which also lints and type-checks. `git config blame.ignoreRevsFile .git-blame-ignore-revs` hides the one-time reformat commits from `git blame`.

## CI secrets

The Cloudflare deploy workflows expect these GitHub Actions secrets:

- **`CLOUDFLARE_API_TOKEN`** (required): a Workers-scoped API token, used by `cf deploy`.
- **`CLOUDFLARE_ACCOUNT_ID`** (required): the account that owns the `zfb-docs` Worker.
- **`IFTTT_PROD_NOTIFY`** (optional): IFTTT webhook key for a notification when a production deploy lands.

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

Runtime deps on publishable packages are supply-chain liabilities for downstream users. See [SECURITY-DEPS.md](./SECURITY-DEPS.md) for the policy and the checklist before adding one, and [DEPENDENCIES.md](./DEPENDENCIES.md) for how dependency decisions are made.

## Documentation

Japanese docs terminology is [`docs/TRANSLATION.md`](./docs/TRANSLATION.md). Read it before editing `docs/src/content/docs-ja/` or translating docs. Renamed headings and paths do not get compatibility anchors or redirects; update internal links to the current id or path. Site commands and content rules are in [`docs/CLAUDE.md`](./docs/CLAUDE.md).

## License

By contributing, you agree that your contributions will be licensed under the [MIT License](./LICENSE).
