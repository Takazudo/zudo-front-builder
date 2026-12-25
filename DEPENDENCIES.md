# Dependency decisions

Write here only what the code and the manifests cannot show: why a dependency stays, and what would change that. For what is installed, use `cargo tree` and the lockfile. An accepted vulnerability is recorded in `deny.toml`, with its reason and the event that ends it.

## How to decide

- A crate the code imports stays a direct dependency. A declaration nothing uses goes, even if another crate pulls the same package in. "It is in the graph anyway" is not an argument either way.
- Stop a replacement, restore the dependency and record KEEP as soon as one of these is true: the replacement passes 40 formatted, non-test lines; it needs a second round of corrections; it needs `unsafe`, FFI, OS branches, polling, signal supervision or Unicode tables.
- KEEP is final. New upstream evidence can reopen it. A review that finds the crate again cannot.
- A dependency that several crates use is declared once in the root `[workspace.dependencies]`. Crates write `workspace = true` and add only their own features. Shared package fields and lints come from `[workspace.package]` and `[workspace.lints]` the same way.
- cargo-machete guards unused Rust crates. If JavaScript needs a guard, try Knip in report-only mode first; it understands pnpm workspaces, entry points and exports better than depcheck.

## YAML: `serde_yaml` is an alias for noyalib

- `serde_yaml` in the root `Cargo.toml` is `noyalib-serde-yaml`, pinned exactly. It replaced the unmaintained `serde_yaml` without a change to production code.
- zfb uses it for one thing: front matter into `serde_json::Value`. The contract is the 18 frozen observations in `yaml_differential_harness.rs`, plus `frontmatter_resource_budgets.rs` and `error_messages.rs`. Never edit the corpus or its baseline to make a version pass.
- Look at a new version only when it fixes something zfb needs, the pinned version is yanked, or an advisory names it. 0.0.53 is the floor for RUSTSEC-2026-0333. 0.0.60 and 0.0.62 to 0.0.65 were compared and brought nothing zfb needs.
- Moving the pin also moves `CURRENT_ADAPTER_NAME` and its fixture, and, while the island-size lane exists, its Cargo lock transition record.
- Rejected: `serde_yaml_ng` (no sign of maintenance), `serde_yml` (deprecated, RUSTSEC-2025-0068), `saphyr` (not a Serde deserializer), `serde_norway` (inactive), `serde-saphyr` (differs on 11 of the 18 observations).

## syntect: wait for 6.0

Stay on 5.3. Look again when crates.io has 6.0.0-alpha or later, when upstream tags `v6*`, or when upstream pull requests 700 and 701 are both merged. Do not pin a git revision before that. Moving means a new packed syntax dump (at least 262 KB more in the highlight build) and new snapshots, because the JavaScript grammar jumps from 2017 to 2026.

## markdown (markdown-rs): a patched copy

- `third_party/markdown` is markdown-rs 1.0.0 from crates.io with zfb's rule for when a single `$` opens inline math (#5195). The root `Cargo.toml` puts it in `[patch.crates-io]` and in `[workspace] exclude`, so fmt, clippy and the workspace tests leave it alone. What changed and why is in `third_party/markdown/ZFB-PATCH.md`.
- Upgrading: download the new `.crate` from crates.io and record its SHA-256. In one commit, replace `src/`, `license` and the published `Cargo.toml` with the new files unchanged. In the next commits, reapply each change that `git log -p -- third_party/markdown` shows after the last unchanged copy, then update `ZFB-PATCH.md`. Run `cargo test -p zfb-md-ast --test dollar_rule`: `math_off_matches_upstream_markdown_rs` needs its fixture regenerated from the new unpatched crate, and every `dollar-rule.json` case must still pass in zfb-content, zfb-md-wasm and its npm tests.
- Drop the copy when markdown-rs offers an option or hook for the same rule. Then remove the folder and the two root `Cargo.toml` entries, set the option, and keep `dollar-rule.json` and its tests unchanged.

## Kept on purpose

| Dependency | Why it stays |
| --- | --- |
| `lol_html` beside `html5ever` and `markup5ever_rcdom` | One rewrites a stream, the others build a tree for tests. They do not merge. The last two move as a pair. |
| `postcard` 1 | It defines the on-disk graph cache (format version 3; it replaced the unmaintained `bincode` 2). Changing it means a new cache format version. |
| `walkdir` | `ignore` follows `.gitignore` and would change which files are visited. |
| `local-ip-address` | It lists every interface. The usual UDP trick finds one address. |
| `wait-timeout` | It kills and reaps a child that ran too long. Polling would change the behaviour. |
| `unicode-general-category` | Directive names need the Unicode punctuation and symbol classes; our own table would be worse. |
| `imagesize` and `roxmltree` | The first reads image headers without decoding; it cannot read SVG, so the second does. |
| `getrandom` | Web Crypto needs the operating system's random source. |
| `reqwest` | It shares `hyper` with `axum`, so removing it saves little. |
| `hex` | Removing it saves no package. |
| `typescript-5.9`, `typescript-6.0` | Nothing imports them. They compile the packed declarations the way users on those versions do. |
| Root `wrangler` | Only tests that need a real Workers runtime use it, and they read its version from the root `package.json`. Deployments use the pinned `cf`. |
