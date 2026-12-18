//! glibc malloc arena cap for `zfb dev` (#5115).
//!
//! Each renderer generation boots on a new owner thread, and glibc gives a
//! new thread its own malloc arena; freed memory stays resident in that
//! arena. Over 100 dev rebuilds on the docs site this took RSS from 1.1 GB
//! to 4.8 GB with no retained generation. Capping the arena count keeps
//! that memory reusable. Only `zfb dev` on Linux glibc is affected, and a
//! user-set `MALLOC_ARENA_MAX` always wins.

use std::ffi::OsStr;

use crate::cli::Command;

/// The arena cap `zfb dev` applies.
pub const DEV_MALLOC_ARENA_MAX: i32 = 2;

/// The environment variable glibc reads for the same setting.
pub const MALLOC_ARENA_MAX_ENV: &str = "MALLOC_ARENA_MAX";

/// Whether the running binary uses the glibc allocator.
pub const IS_GLIBC: bool = cfg!(all(target_os = "linux", target_env = "gnu"));

/// The arena cap to apply, if any: only for `zfb dev`, only on glibc, and
/// only when the user has not set `MALLOC_ARENA_MAX` themselves.
pub fn arena_cap(is_dev: bool, is_glibc: bool, user_override: Option<&OsStr>) -> Option<i32> {
    (is_dev && is_glibc && user_override.is_none()).then_some(DEV_MALLOC_ARENA_MAX)
}

/// Apply the cap for `command`. Call before the async runtime and V8 start
/// any threads, so no extra arenas exist yet.
pub fn apply_for(command: &Command) {
    let override_value = std::env::var_os(MALLOC_ARENA_MAX_ENV);
    let Some(cap) = arena_cap(
        matches!(command, Command::Dev(_)),
        IS_GLIBC,
        override_value.as_deref(),
    ) else {
        return;
    };
    set_arena_max(cap);
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn set_arena_max(cap: i32) {
    // SAFETY: mallopt only adjusts allocator tunables; it is called before
    // any other thread exists.
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, cap);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn set_arena_max(_cap: i32) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dev_on_glibc_without_override_applies_cap() {
        assert_eq!(arena_cap(true, true, None), Some(DEV_MALLOC_ARENA_MAX));
    }

    #[test]
    fn user_override_wins() {
        assert_eq!(arena_cap(true, true, Some(OsStr::new("8"))), None);
        assert_eq!(arena_cap(true, true, Some(OsStr::new(""))), None);
    }

    #[test]
    fn other_commands_are_unchanged() {
        assert_eq!(arena_cap(false, true, None), None);
    }

    #[test]
    fn non_glibc_targets_are_unchanged() {
        assert_eq!(arena_cap(true, false, None), None);
    }

    #[test]
    fn only_the_dev_command_counts_as_dev() {
        use clap::Parser;
        let dev = crate::cli::Cli::try_parse_from(["zfb", "dev"]).unwrap();
        let build = crate::cli::Cli::try_parse_from(["zfb", "build"]).unwrap();
        assert!(matches!(dev.command, Command::Dev(_)));
        assert!(!matches!(build.command, Command::Dev(_)));
    }
}
