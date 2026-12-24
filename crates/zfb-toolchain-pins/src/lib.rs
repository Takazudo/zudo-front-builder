//! Pinned external tool versions for the zfb toolchain.
//!
//! This crate is the **single source of truth** for the version strings of the
//! external CLI tools that `zfb` drives at runtime. All other crates that
//! need to compare or display these versions import from here rather than
//! duplicating the strings.
//!
//! ## Bump procedure
//!
//! 1. Update the constants below.
//! 2. Bring the root `package.json` `devDependencies` in sync (wrangler pin).
//! 3. Run `cargo build --workspace` to catch any compile-time consumers that
//!    were relying on the old string value.
//!
//! See `CONTRIBUTING.md "External tool version pins"` for the full runbook.

/// Exact Wrangler version used by the internal workerd parity fixtures.
pub const EXPECTED_WRANGLER_VERSION: &str = "4.177.0";

/// Pinned `workerd` package version. Not controlled directly (workerd
/// is a transitive dep of wrangler); the lockfile snapshots the exact
/// resolved version. Kept here so a single `grep EXPECTED_WORKERD_VERSION`
/// surfaces the workerd pin alongside the rest of the external-tool
/// version pins. To bump, see `CONTRIBUTING.md "External tool version pins"`.
pub const EXPECTED_WORKERD_VERSION: &str = "1.20261217.1";
