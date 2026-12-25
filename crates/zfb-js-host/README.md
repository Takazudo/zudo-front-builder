# zfb-js-host

The in-process V8 host. Since #4395 it is zfb's only JavaScript runtime: it
evaluates TypeScript config files and runs SSR. No deno_core release brings in
V8, ICU or callback-safety fixes any more, so zfb owns the items below
directly (#4398).

The qualification scripts that a V8 upgrade runs live in
[`prototypes/direct-v8/`](../../prototypes/direct-v8/README.md); the native
rows and the owner-run Darwin steps are in
[`PLATFORMS.md`](../../prototypes/direct-v8/PLATFORMS.md).

## Process and lifetime contract

- The CLI initializes V8 on its main thread before it creates the Tokio runtime
  or any host thread (`process::initialize`).
- One live isolate per OS thread (`process` guard). A second host on the same
  thread is refused, because non-LIFO drops would break V8's entered-isolate
  stack.
- The host returns only owned Rust values and has no unsafe `Send`/`Sync`
  implementation.
- A finished test does not prove that CPU-bound or never-settling JavaScript
  can be interrupted. A bounded join can detach on timeout; that is not a clean
  shutdown.

## V8 pin and upgrade path

`Cargo.toml` pins `v8` exactly (`=147.4.0`, no default features, plus
`use_custom_libcxx`). The exact pin is deliberate: every graph and closure
check is keyed to this one `v8` row, and `record-graph.py` requires exactly one
`v8 v147.4.0` in every selection on all five targets.

An upgrade is a reviewed Cargo transition, not a routine `cargo update`. It
needs:

1. A bump of the exact pin (and the version that `record-graph.py` expects).
2. A re-check of the unsafe surface below.
3. The ICU refresh when the ICU version moves.
4. The native rows with `selection=default` (`prototypes/direct-v8/PLATFORMS.md`, CI rows).
5. The owner-run Darwin rows in `PLATFORMS.md`.
6. A re-check of the `RUSTSEC-2024-0436` (`paste`, reached only through `v8`)
   exception in `deny.toml`.

## ICU data

`icu/icudtl.dat` is vendored ICU data that matches the pinned V8. Refresh it
only together with a V8 upgrade that changes the ICU version, following
[`icu/README.md`](icu/README.md).

## Unsafe and native callback surface

`src` has six `unsafe` sites:

- Five `v8::callback_scope!(unsafe …)` entries for V8 callbacks: two in
  `native/modules.rs`, two in `native/diagnostics.rs`, one in
  `native/worker_modules.rs`. Each enters from a V8-owned callback with a live
  context or message. Re-read them when the `v8` crate changes its callback API.
- One `transmute` in `native/platform.rs`. It turns `v8::UnsafeRawIsolatePtr`
  into a `usize` registry key for the foreground task queue. The key is never
  dereferenced or used from another thread. The compile-time assertion checks
  only that the sizes match, so the layout assumption (`repr(transparent)` in
  147.4.0) needs a manual re-check on every V8 bump.

Any new `unsafe` in this crate needs the same SAFETY comment and review.
