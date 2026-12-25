//! Command module declarations.
//!
//! Each submodule exposes an `async fn run(args: &crate::cli::FooArgs) ->
//! anyhow::Result<()>` entrypoint that `main.rs` dispatches to.

pub mod build;
#[cfg_attr(not(feature = "direct-v8"), allow(dead_code))]
pub(crate) mod build_summary;
#[cfg_attr(not(feature = "direct-v8"), allow(dead_code))]
pub(crate) mod build_timing;
pub mod bundler_input;
pub mod check;
// Only `zfb build` with V8 packages Cloudflare output.
#[cfg_attr(not(feature = "direct-v8"), allow(dead_code))]
pub(crate) mod cloudflare_lock;
pub mod css;
// The build/dev wind payload consumes this source planner in #3264.
#[allow(dead_code)]
pub(crate) mod css_source_plan;
pub(crate) mod css_support;
pub mod dev;
pub(crate) mod dev_companion_ledger;
pub(crate) mod html_attr_shield;
pub(crate) mod html_minify;
pub mod island_marker_check;
pub mod link_base_rewrite;
pub(crate) mod mermaid_preserve;
pub mod new;
#[cfg_attr(not(feature = "direct-v8"), allow(dead_code))]
pub(crate) mod outdir_guard;
pub(crate) mod package_manager;
// Package-owned routes are materialised only by `zfb build` with V8.
#[cfg_attr(not(feature = "direct-v8"), allow(dead_code))]
pub mod package_routes;
pub mod plugins;
pub mod preview;
pub(crate) mod render_artifact;
pub mod resolve;
pub(crate) mod scratch_dir;
pub(crate) mod server_bind;
pub(crate) mod watcher_liveness_probe;
pub mod wind;
