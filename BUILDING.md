# Building zfb locally

> **Contributors only.** This document is for contributors building zfb from source. End users who just want to install and use the CLI should follow the [installation guide](https://zfb.zudolab.dev/docs/getting-started/installation/) instead.

This document covers the toolchain and one-time setup needed to build, test, and develop the `zfb` workspace locally. For the project mission and architecture, see [README.md](./README.md).

## Required toolchains

| Tool   | Version            | Notes                                             |
| ------ | ------------------ | ------------------------------------------------- |
| Rust   | stable             | Selected by [`rust-toolchain.toml`](./rust-toolchain.toml) (`channel = "stable"`, with `rustfmt` and `clippy`); `rustup` installs it on first use. Do not change the machine default to build zfb; see [Selecting a toolchain per command](#selecting-a-toolchain-per-command). |
| Node   | `^24.11.0 \|\| >=26.0.0` | The fetch script and Node-side glue use ESM + `fetch`; `engineStrict: true` is set in `pnpm-workspace.yaml`. The root `engines.node` is the range Vite+ (`vp test`, the contributor test runner) supports. CI pins **26.15.1**. The 24 line stays supported. Other versions fail `pnpm install`. |
| pnpm   | as pinned          | The repo declares `packageManager` in `package.json`; use Corepack (`corepack enable`) or install the matching pnpm version directly. |
| Python | >=3.11 as `python3` | Not used to build or run the CLI. The offline `tests/unit/*.sh` suite run by `pnpm b4push` and `health.yml` calls `python3` on [`scripts/capture-nextest-evidence.py`](./scripts/capture-nextest-evidence.py), which imports `tomllib` (3.11+). The [direct-V8 prototype](prototypes/direct-v8/README.md) scripts also need 3.11+ (`hashlib.file_digest`). |

Development and CI use **Node 26.15.1** and Rust stable on `ubuntu-latest`. The root engines range still admits Node `^24.11.0`. The island-size byte oracle stays on Node 24.14.0 (zlib `1.3.1-e00f703`). `@takazudo/zudo-doc` requires Node `>=24`. With `engineStrict: true`, a full `pnpm install` (and so `pnpm b4push`) needs a Node version inside the root engines range.

The published packages declare `engines.node >=24.0.0`; the CSS carrier checks load the native addon on the exact Node 24.0.0 floor.

### Selecting a toolchain per command

Keep toolchain choices scoped to the command or shell that needs them. Do not run
`rustup default`, `rustup override set`, global `npm`/`pnpm` installs or similar machine-wide
changes for zfb work; other checkouts and sessions on the same machine share those settings.

- Rust: `rust-toolchain.toml` already selects stable inside the checkout. To reproduce a
  recorded qualification toolchain, name it on the command: `cargo +1.99.1 test ...` or
  `RUSTUP_TOOLCHAIN=1.99.1 cargo test ...`.
- pnpm: the `packageManager` pin is applied per invocation by pnpm itself or Corepack.
- Python: pass the interpreter explicitly, for example
  `ZFB_DEV_PYTHON="$(command -v python3.11)"` and then `"$ZFB_DEV_PYTHON" scripts/...`. The
  system `python3` on macOS can be older than 3.11. The `tests/unit/*.sh` wrappers call bare
  `python3`, so for `pnpm b4push` put a 3.11+ interpreter first on that command's `PATH`
  (for example `PATH="/path/to/python3.11/bin:$PATH" pnpm b4push`).
- Build parallelism on a small machine: `CARGO_BUILD_JOBS=1 cargo ...` for that command only.

## First build is slow

A cold workspace build resolves Rust and native dependencies, including the direct V8 host. Time depends on the toolchain, platform, and cache. To provision test binaries as part of the build, add `--all-targets`. See [CONTRIBUTING.md](./CONTRIBUTING.md#speeding-up-local-builds-with-sccache) for compiler caching.

## Initial setup

```sh
# 1. Install JS deps
pnpm install --frozen-lockfile

# 2. Build the Rust workspace.
cargo build --workspace
```

## Bundling

zfb downloads, stages and runs no external bundler binary. Pages and the SSR bundle, islands, client scripts and module workers, TS-family plugins and `zfb.config.ts` are all bundled natively with Rolldown, which [`crates/zfb-bundler`](./crates/zfb-bundler) pins to a fixed upstream revision. `zfb --version` prints the embedded bundler identity on its `embedded bundler:` line. The CSS pipeline compiles utility classes with zudo-wind in-process and does not need a separate CSS CLI binary either.

The `ZFB_BUNDLER` and `ZFB_ROLLDOWN_PROTOTYPE` selectors, which once chose the esbuild backend, were removed: setting either one, to any value, fails before any command runs. `ZFB_ESBUILD_BIN` no longer exists.

## Embedded npm packages

`crates/zfb/build.rs` snapshots a small set of npm packages into `$OUT_DIR/vendor/` at compile time, then `crates/zfb/src/render_pipeline.rs` embeds the snapshot into the binary via `include_dir!`. At `zfb build` / `zfb dev` time, when the consumer has no `node_modules/`, the snapshot is extracted to a tempdir and the bundler resolves bare imports against it. Two groups of packages live in the snapshot:

| Group | Packages | Source | Pin location |
| --- | --- | --- | --- |
| `@takazudo/*` (sub #198) | `@takazudo/zfb`, `@takazudo/zfb-runtime` | `packages/<name>/src/` (TypeScript source) | the workspace itself — versions follow `packages/<name>/package.json` |
| Router runtime | `hono` | `node_modules/.pnpm/hono@<ver>/node_modules/hono/` (published tree) | `pnpm-lock.yaml`; mirrored by `HONO_VERSION` in `crates/zfb/build.rs` |

To bump Hono:

1. Update the dependency in `packages/zfb-runtime/package.json`.
2. Run `pnpm install` so `pnpm-lock.yaml` re-resolves.
3. Update `HONO_VERSION` in `crates/zfb/build.rs` to match the new lockfile entry.
4. Rebuild — the build script re-snapshots the new tree.

`pnpm install --frozen-lockfile` is a hard prerequisite for `cargo build` because the build script reads Hono from `node_modules/.pnpm/`. The smoke test `embedded_node_modules_extracts_runtime_layout` (in `crates/zfb/src/render_pipeline.rs`) and the integration test `framework_packages_no_pnpm` (in `crates/zfb/tests/`) verify the embedded owned runtime and Hono layout.

## Running tests

```sh
# Default — non-ignored workspace suite; Cargo provisions host binaries as needed
cargo test --workspace

# Heavyweight — runs the previously-`#[ignore]`-gated real zudo-wind tests.
cargo test -p zudo-wind --tests -- --ignored
```

The zudo-wind engine runs in-process and does not require a staged CLI binary.

## Format / lint

```sh
pnpm format:check         # check (Oxfmt for JS/TS/JSON/YAML, mdx-formatter for MD/MDX; runs in CI)
pnpm format               # apply
```

## Useful scripts

```sh
pnpm docs:dev             # zfb dev server for the docs site
pnpm docs:build           # static build into docs/dist/
```

## Release builds and cross-compilation

The per-platform binaries shipped on npm (`linux-x64-gnu`, `linux-arm64-gnu`, `darwin-x64`, `darwin-arm64`, `win32-x64-msvc`) are built by [`.github/workflows/release.yml`](./.github/workflows/release.yml) using cross-compilation targets. That workflow is the source of truth for the full release matrix; `cargo build --workspace` above only targets your host platform.

## Direct V8 developer tooling

Since #4390 the default build uses the [direct V8 host](crates/zfb-js-host/README.md), which drives the pinned `v8` crate directly. The former deno_core host and its `embed_v8` rollback were removed in #4395. `release.yml` builds default features, so release binaries cut from this source use it too. There is no runtime config field or CLI switch.

```sh
cargo build --locked -p zfb --bin zfb
```

- The ICU 77 data is vendored at `crates/zfb-js-host/icu/icudtl.dat` and embedded at compile time; no environment variable or download is needed. `python3 prototypes/direct-v8/prepare-icu.py --verify` checks it against the pin; [`icu/README.md`](crates/zfb-js-host/icu/README.md) has the refresh rule.
- Run these builds through the heavy guard like any other V8 build.

The CI lane [`.github/workflows/direct-v8.yml`](./.github/workflows/direct-v8.yml) runs only when a PR carries the `direct-v8` or `native-default` label, or on manual dispatch. It records native rows on Linux x64, Linux arm64 and Windows x64 and is never a required check. Darwin rows need a Mac and are not run there.

The V8 upgrade checklist is in [`crates/zfb-js-host/README.md`](crates/zfb-js-host/README.md). The qualification scripts in [`prototypes/direct-v8/`](prototypes/direct-v8/README.md) require Python >=3.11. On macOS, explicitly select an installed compatible interpreter, for example `ZFB_DEV_PYTHON="$(command -v python3.11)"`, and invoke the tools with `"$ZFB_DEV_PYTHON"`. Verify its version before running. This does not add a Python requirement to the production CLI.

## Constrained hosts (cloud sessions, small disks)

A full `cargo build --workspace` compiles V8 and needs tens of gigabytes of `target/`. A
cloud session observed with a 32 GB filesystem ran out of disk during a full Rust build, and
the cloud session of 2026-10-19 had about 30 GB writable and 15 GiB RAM. On such hosts:

- check `df -h .` and the existing `target/` size before any workspace build;
- prefer scoped commands (`cargo test -p <crate>`) for crates that do not depend on
  `zfb-render`, which do not compile V8;
- leave full builds and the full Rust suite to the hosted Linux CI (`health.yml`);
- a build that stops for lack of disk or memory ran zero tests: record it as not run.

Keep the toolchain choice on the command; never change the machine default.

## Native verification on macOS and Windows

CI runs the Rust suite on Linux on every PR and on macOS weekly in `exam.yml`. On Windows only
the `zfb-build` and `zfb-content` lib tests run (`windows-lib-tests.yml`). A Linux result, an
emulated run or a WSL run does not stand in for native macOS or Windows. Native runs check out
one immutable SHA and stay on it while development moves on, keep `CARGO_BUILD_JOBS=1` and the
heavy guard on the command, run commands serially with zero retries, and record the toolchain,
commands and first results. A compile that times out means the tests did not run, not that
they failed or passed. Use [`scripts/capture-nextest-evidence.py`](./scripts/capture-nextest-evidence.py)
(nextest 0.9.140, Python 3.11+) to keep each command's original JUnit report. The current
native status and pending Mac prompts are tracked in the issues.

### darwin-x64 on an Apple Silicon Mac

There is no Intel Mac in the loop. Build `x86_64-apple-darwin` on the owner's Apple Silicon Mac
and run the binary and its tests under `arch -x86_64`. The clean-room smoke needs
`ZFB_SMOKE_ALLOW_ROSETTA=1`, and the x64 JS platform packages come from `pnpm install --cpu=x64`.
Record `sysctl.proc_translated=1` from inside the translated process, `file` on each binary,
the host's arm64 identity and the first result, and label the result **Rosetta-translated**.
It proves function only: performance, timing budgets and CPU-specific paths need their own
qualification. Cargo and nextest can copy a test binary to a new inode, so each invocation pays
the first-run translation again; keep timeout evidence as it came.

### Rosetta worker-host qualification

For #4654, `scripts/run-rosetta-nextest.py` discovers binaries once, runs the exact
`compiler-worker-test-host` without arguments (expected usage exit 64), then runs
nextest using saved Cargo/binary metadata. Nextest 0.9.140 has no `--no-build`;
metadata reuse prevents Cargo from copying the warmed host to a new inode.
The helper resolves the thin x86_64 `cargo-nextest` from `PATH` and invokes its
absolute path directly for version, discovery and execution. `cargo nextest` can
prefer a different binary in `CARGO_HOME/bin`, even when `PATH` selects x86_64.
The helper requires Apple Silicon with Rosetta, x86_64 Rust on `PATH`, nextest
0.9.140, Python 3.11+, a clean exact source SHA, and a fresh external evidence
folder. Use an exclusive `CARGO_TARGET_DIR` and command-scoped build parallelism.

```sh
bash "$HOME/.codex/scripts/heavy-guard.sh" -- python3 scripts/run-rosetta-nextest.py \
  --source-sha "$(git rev-parse HEAD)" --output /absolute/new/evidence-directory \
  --qualification-root /absolute/owned/qualification-root \
  --expected-tests 1 --expected-test-name unconfirmed_shutdown_retains_the_private_dir \
  --filter 'package(zfb-compiler-worker) & binary(=lifecycle) & test(=unconfirmed_shutdown_retains_the_private_dir)'
```

The helper checks the host inode/hash before and after warming and execution,
retains first build/test outputs and JUnit, and refuses missing or wrong test
counts. For a full lifecycle or workspace run, supply the corresponding filter
and independently determined expected JUnit count (`--workspace` discovers the
whole workspace). These are separate qualification runs, each with fresh evidence.
A successful isolated test does not establish workspace acceptance. Native arm64
checks keep their normal procedure; this helper refuses non-Rosetta hosts.
It does not change test deadlines, retries, assertions, or the general capture
helper's rejection of build-reuse options. Records are local evidence, not owner
attestations or proof of native Intel timing/performance.
