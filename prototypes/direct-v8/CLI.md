# Phase 2 opt-in CLI integration

> **Current status (2026-10-22):** the direct V8 host is zfb's only JS runtime. It has
> been the default `direct-v8` feature since #4390, and #4395 removed the deno_core host
> and the `embed_v8` feature (PR #4412, merge commit `7e7aea9`). The text below is kept
> as written; where it describes the deno_core host, `embed_v8`, a baseline comparison
> or a combined-feature build, it is source-bound history.

Tracking: #4301. Base: `21d6807e442bbed61e578c165a91d64c4a7dc141`.

> Status: integrated into `main` by #4368 (`47acd2a8`). Since #4390 `direct-v8` is the
> default feature. Gate B (#4395) removed the deno_core host and the `embed_v8`
> rollback.

This work follows `CLAUDE.md#development-strategy-integrate-first-use-ci-to-find-regressions`.
The integration branch targets main; this lane owns shared files, the combined
native verification queue, CI diagnosis and final evidence reconciliation.
The reviewed error-identity lane is consumed before final acceptance. No merge,
default switch, release, Mac task or workflow dispatch is part of this work.

## Build selection

The checksum-pinned ICU input is vendored at `crates/zfb-js-host/icu/icudtl.dat`
(`prepare-icu.py --verify` checks it). Run
these commands through the host's published heavy guard:

```sh
cargo build --locked -p zfb --no-default-features --features direct-v8 --bin zfb
cargo test --locked -p zfb --no-default-features --features direct-v8 --lib v8_host_adapter
cargo test --locked -p zfb-render --no-default-features --features direct-v8,syntect-onig --test config_eval
```

There is no runtime config field or CLI switch. Since #4390 `direct-v8` is the
default; #4395 removed the `embed_v8` rollback. Slim builds
without it retain their existing Node config evaluator and no-V8
render behavior. Markdown/Wasm and CSS-addon feature choices remain unchanged.

`record-graph.py --cli` checks the actual CLI's normal/build closure, including
its render/build crates, against the Deno exclusion and pinned V8 requirement.
The standalone graph remains a separate check. Both record exact selections.

## Process and lifetime contract

The CLI initializes V8 on its main thread before creating Tokio or host threads.
Both host implementations share `zfb-js-host::process` initialization and the
one-live-isolate-per-thread guard. Config evaluation creates a fresh host per
call. Render workers retain the existing dedicated-thread adapter and owned
request/response DTOs. No unsafe Send/Sync implementation is introduced.

Dev refresh retains its existing private-candidate boot, route validation,
publication and old-host retirement sequence. A failed candidate keeps the last
good host. Fresh hosts deliberately give changed source at the same specifier a
new module cache. Build/prerender/lazy SSG/content tracing remain build-time;
only explicit SSR requests receive request-time mode.

Finite completion tests do not prove interruption of CPU-bound or unresolved
JavaScript. The existing bounded join can detach on timeout; such an outcome is
not clean shutdown. #4289 remains the separate hard-hang/drain policy owner.

## Evidence status

The Linux x86_64 verification of the integration (2026-10-18, Rust 1.99.1) and
its first failures are recorded on #4301 and PR #4307. Current native rows are
in [PLATFORMS.md](PLATFORMS.md); a native Linux result does not prove Mac or
other platform behavior.
