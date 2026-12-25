//! zfb's owned native bundler boundary (#4628): typed requests in, validated
//! bundles and a normalized module graph out. No Rolldown types escape.

// Warnings printed here must not fail a build whose stderr reader is gone (R16).
#[cfg_attr(all(feature = "native", not(test)), macro_use(eprintln))]
extern crate zfb_types;

#[cfg(feature = "native")]
mod native;
pub mod request;
#[cfg(feature = "native")]
#[doc(hidden)]
pub use native::module_specifiers::module_specifiers;
#[cfg(feature = "native")]
pub use native::page_syntax::script_syntax_error;
#[cfg(feature = "native")]
pub use native::{bundle, generate};
pub use request::*;
