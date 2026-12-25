//! Self-skip for tests whose external tool is missing (#5208).
//!
//! Locally a missing tool is a convenience skip. CI installs every tool the
//! suite needs, so there a missing tool is a broken lane, and a skipped test
//! must fail instead of being counted as a pass.

use std::process::{Command, Stdio};

/// Log `reason` and let the caller return early, or panic when `CI` is set.
#[track_caller]
pub fn skip_or_fail(tag: &str, reason: &str) {
    skip_or_fail_with(std::env::var_os("CI").is_some(), tag, reason);
}

#[track_caller]
fn skip_or_fail_with(ci: bool, tag: &str, reason: &str) {
    assert!(
        !ci,
        "[{tag}] {reason}; CI must provide it, so this test fails instead of skipping"
    );
    eprintln!("[{tag}] {reason}; skipping.");
}

/// True when `output` says zfb was built without the embedded V8 host; then
/// [`skip_or_fail`]s so the caller can `return`.
#[track_caller]
pub fn skip_if_v8_off(tag: &str, output: &str) -> bool {
    let off = output.contains("direct-v8 = off");
    if off {
        skip_or_fail(tag, "zfb was built without the embedded V8 host");
    }
    off
}

/// True when `node --version` runs; otherwise [`skip_or_fail`]s and returns
/// false so the caller can `return`.
#[track_caller]
pub fn require_node(tag: &str) -> bool {
    let ok = Command::new("node")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if !ok {
        skip_or_fail(tag, "node is unavailable");
    }
    ok
}

#[cfg(test)]
mod tests {
    use super::{skip_if_v8_off, skip_or_fail_with};

    #[test]
    fn v8_build_output_is_not_a_skip() {
        assert!(!skip_if_v8_off("tool_skip", "error: page failed to render"));
    }

    #[test]
    fn skips_outside_ci() {
        skip_or_fail_with(false, "tool_skip", "probe tool is unavailable");
    }

    #[test]
    #[should_panic(expected = "CI must provide it")]
    fn fails_in_ci() {
        skip_or_fail_with(true, "tool_skip", "probe tool is unavailable");
    }
}
