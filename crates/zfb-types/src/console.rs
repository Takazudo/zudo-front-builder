//! Console printing that survives a closed output pipe (R16).
//!
//! `println!`/`eprintln!` panic when the reader of stdout/stderr has gone
//! away (`zfb build | head -1`, or a log viewer that exits while `zfb dev`
//! keeps serving). This module exports replacements for the four std print
//! macros; a crate that imports them with `#[macro_use]` on
//! `extern crate zfb_types` drops output to a closed pipe instead of
//! panicking. Any other write error still panics, with std's message.

use std::fmt;
use std::io::{self, Write};

/// Which standard stream to write to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stream {
    Stdout,
    Stderr,
}

/// Write `args` to `stream`, ignoring only a broken pipe.
///
/// # Panics
/// On any other write error, like the std print macros.
pub fn write_ignoring_broken_pipe(stream: Stream, args: fmt::Arguments<'_>) {
    let (result, name) = match stream {
        Stream::Stdout => (io::stdout().write_fmt(args), "stdout"),
        Stream::Stderr => (io::stderr().write_fmt(args), "stderr"),
    };
    if let Err(error) = result {
        ignore_broken_pipe(error, name);
    }
}

fn ignore_broken_pipe(error: io::Error, name: &str) {
    if error.kind() != io::ErrorKind::BrokenPipe {
        panic!("failed printing to {name}: {error}");
    }
}

/// `print!` that ignores a closed stdout pipe. Imported over std's macro by
/// `#[cfg_attr(not(test), macro_use(print, println, eprint, eprintln))]
/// extern crate zfb_types;` at a crate root (tests keep std's macros so
/// libtest still captures their output).
#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => {
        $crate::console::write_ignoring_broken_pipe(
            $crate::console::Stream::Stdout,
            ::std::format_args!($($arg)*),
        )
    };
}

/// `println!` that ignores a closed stdout pipe; see [`print!`].
#[macro_export]
macro_rules! println {
    () => {
        $crate::print!("\n")
    };
    ($($arg:tt)*) => {
        $crate::console::write_ignoring_broken_pipe(
            $crate::console::Stream::Stdout,
            ::std::format_args!("{}\n", ::std::format_args!($($arg)*)),
        )
    };
}

/// `eprint!` that ignores a closed stderr pipe; see [`print!`].
#[macro_export]
macro_rules! eprint {
    ($($arg:tt)*) => {
        $crate::console::write_ignoring_broken_pipe(
            $crate::console::Stream::Stderr,
            ::std::format_args!($($arg)*),
        )
    };
}

/// `eprintln!` that ignores a closed stderr pipe; see [`print!`].
#[macro_export]
macro_rules! eprintln {
    () => {
        $crate::eprint!("\n")
    };
    ($($arg:tt)*) => {
        $crate::console::write_ignoring_broken_pipe(
            $crate::console::Stream::Stderr,
            ::std::format_args!("{}\n", ::std::format_args!($($arg)*)),
        )
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broken_pipe_is_ignored_and_other_errors_panic() {
        ignore_broken_pipe(io::Error::from(io::ErrorKind::BrokenPipe), "stdout");
        let other = std::panic::catch_unwind(|| {
            ignore_broken_pipe(io::Error::from(io::ErrorKind::PermissionDenied), "stdout")
        });
        assert!(other.is_err());
    }
}
