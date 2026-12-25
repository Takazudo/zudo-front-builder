//! #5316: evaluating `zfb.config.ts` follows the render watchdog's rule.
//!
//! A config that runs an endless synchronous loop hung `zfb build`, `zfb dev`
//! and `zfb check` with no message, because config evaluation never armed the
//! no-progress watchdog that page renders and `paths()` have (rob-2). A
//! config that awaits a promise that can never settle fails at once, and the
//! message must be about the config, not a page.
//!
//! Its own test binary: the budget (`ZFB_RENDER_TIMEOUT_SECS`) is read once
//! per process, so this file sets it before any evaluation.
#![cfg(feature = "direct-v8")]

use std::path::Path;
use std::time::Duration;

use tempfile::TempDir;
use zfb_config_loader::{load_from_ts_file, LoadOptions, WorkerLauncher};

const BUDGET_SECS: &str = "2";
/// Far above the budget: reaching it means the evaluation hung.
const HANG: Duration = Duration::from_secs(60);

fn options() -> LoadOptions {
    LoadOptions {
        compiler_worker: Some(
            WorkerLauncher::new(env!("CARGO_BIN_EXE_config-loader-test-worker"))
                .arg(zfb_compiler_worker::PRIVATE_ARG),
        ),
        ..LoadOptions::default()
    }
}

/// The load error for a project whose `zfb.config.ts` is `source`.
///
/// The load runs on its own thread and runtime, so a hung evaluation fails
/// this test after [`HANG`] instead of blocking the runtime's shutdown; the
/// process exit then ends the stuck thread.
fn load_error(source: &str) -> String {
    std::env::set_var("ZFB_RENDER_TIMEOUT_SECS", BUDGET_SECS);
    let tmp = TempDir::new().unwrap();
    let config = tmp.path().join("zfb.config.ts");
    std::fs::write(&config, source).unwrap();
    let dir = tmp.path().to_path_buf();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let result = runtime.block_on(load_from_ts_file(&config, &dir, &options()));
        let _ = tx.send(result.map(|_| ()).map_err(|error| format!("{error:#}")));
    });
    let result = rx
        .recv_timeout(HANG)
        .unwrap_or_else(|_| panic!("config evaluation still running after {HANG:?}"));
    drop(tmp);
    result.expect_err("the config must fail to load")
}

fn assert_names_config(message: &str, dir_hint: &Path) {
    assert!(
        message.contains("zfb.config.ts"),
        "the error must name the config file: {message} (project {})",
        dir_hint.display()
    );
}

#[test]
fn an_endless_loop_in_the_config_stops_after_the_budget() {
    let message = load_error("for (;;) {}\nexport default {};\n");
    assert_names_config(&message, Path::new("loop"));
    assert!(
        message.contains("ZFB_RENDER_TIMEOUT_SECS") || message.contains("2 s"),
        "the error must say the budget ran out: {message}"
    );
}

#[test]
fn a_promise_that_never_settles_fails_at_once_naming_the_config() {
    let message = load_error("await new Promise(() => {});\nexport default {};\n");
    assert_names_config(&message, Path::new("promise"));
    assert!(
        !message.contains("page"),
        "the error is about the config, not a page: {message}"
    );
}
