# markdown-rs 1.0.0, patched for zfb

This folder is the `markdown` crate 1.0.0 from crates.io with one change. The root `Cargo.toml` points `[patch.crates-io]` at it, so every zfb crate, the `zfb` binary and the `zfb-md-wasm` wasm build use it.

## Source

- Crate: https://static.crates.io/crates/markdown/markdown-1.0.0.crate
- SHA-256 of the `.crate` file: `a5cab8f2cadc416a82d2e783a1946388b31654d391d1c7d92cc1f03e295b1deb`, the checksum the registry entry in `Cargo.lock` had before the patch.
- Kept: `src/`, `license` and the published `Cargo.toml`. Left out because the build does not need them: `README.md`, `Cargo.lock`, `Cargo.toml.orig` and `.cargo_vcs_info.json`. The published crate has no benches, tests or fuzz targets.
- The first commit that adds this folder holds the files exactly as they are in the `.crate`. Every later change is a separate commit, so `git log -p -- third_party/markdown` shows the whole patch.

## The changes

`Cargo.toml` has no `[dev-dependencies]`. They served the upstream tests and benches, which the published crate does not ship, and cargo-machete reported them as unused.

`src/construct/raw_text.rs` changes only for a single `$` while `math_text` and `math_text_single_dollar` are on:

- an opening `$` followed by a space, tab or line ending does not open math;
- a closing `$` preceded by a space, tab or line ending, or followed by a digit, does not close math. The attempt fails, its opening `$` stays text, and the closing `$` may open the next pair.

So `It costs $5 or $10.` is text, and `Pay $5 and $x$ now.` keeps `x` as math. Code text, `$$` runs and every parse without `math_text` take the original code paths.

## Why

zfb#5195 and R9 of the 2026-12 plan: markdown-rs pairs any two `$`, so prices became math. markdown-rs 1.0.0 has no option or hook for this rule. Rewriting the input before parsing put placeholder bytes into alt text, titles, URLs and JSX attributes, and broke reference labels that contain `$`, so the rule lives in the tokenizer instead. The rule's cases are in `crates/zfb-md-ast/tests/fixtures/dollar-rule.json`.

## Upgrading and dropping the patch

See "markdown (markdown-rs)" in `DEPENDENCIES.md`.
