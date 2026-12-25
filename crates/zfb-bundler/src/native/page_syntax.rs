//! The syntax check `zfb dev` runs on a page before it enters the bundle
//! (#5327): one page with a syntax error must not fail every page. It parses
//! the page the way the bundler's own load step would, so a file the bundle
//! accepts is never reported here.
use crate::request::Loader;
use oxc::{
    allocator::Allocator,
    parser::{ParseOptions, Parser},
    span::SourceType,
};
use std::path::Path;

/// The bundler's built-in module types for JS and TS sources, before the
/// request's loaders (Rolldown's defaults in `prepare_build_context`).
const DEFAULT_SCRIPT_LOADERS: &[(&str, Loader)] = &[
    ("js", Loader::Js),
    ("mjs", Loader::Js),
    ("cjs", Loader::Js),
    ("jsx", Loader::Jsx),
    ("ts", Loader::Ts),
    ("mts", Loader::Ts),
    ("cts", Loader::Ts),
    ("tsx", Loader::Tsx),
];

/// The first syntax error the bundler would report for `source`, loaded from
/// `path` with the request's `loaders` (later entries win per extension), as
/// `line:column: message` (1-based). `None` when it parses, or when the file
/// is not loaded as a script at all.
#[must_use]
pub fn script_syntax_error(
    path: &Path,
    source: &str,
    loaders: &[(String, Loader)],
) -> Option<String> {
    let file_name = path.file_name()?.to_str()?;
    let loader = loader_for(file_name, loaders)?;
    let source_type = source_type_for(file_name, loader)?;
    let allocator = Allocator::default();
    // The options Rolldown's `EcmaCompiler::parse` uses; any diagnostic fails
    // its parse, so any diagnostic counts here too.
    let parsed = Parser::new(&allocator, source, source_type)
        .with_options(ParseOptions {
            allow_return_outside_function: true,
            preserve_parens: false,
            ..ParseOptions::default()
        })
        .parse();
    if !parsed.fatal_error && parsed.diagnostics.is_empty() {
        return None;
    }
    let Some(first) = parsed.diagnostics.first() else {
        return Some("syntax error".to_string());
    };
    let offset = first
        .labels
        .iter()
        .map(|label| label.offset() as usize)
        .min()
        .unwrap_or(0)
        .min(source.len());
    let (line, column) = line_column(source, offset);
    Some(format!("{line}:{column}: {}", first.message))
}

/// Rolldown matches the longest dotted suffix of the module id; a page id
/// only differs in its file name.
fn loader_for(file_name: &str, loaders: &[(String, Loader)]) -> Option<Loader> {
    for (index, _) in file_name.match_indices('.') {
        let suffix = &file_name[index + 1..];
        let configured = loaders
            .iter()
            .rev()
            .find(|(ext, _)| ext.strip_prefix('.').unwrap_or(ext) == suffix)
            .map(|(_, loader)| *loader);
        let default = || {
            DEFAULT_SCRIPT_LOADERS
                .iter()
                .find(|(ext, _)| *ext == suffix)
                .map(|(_, loader)| *loader)
        };
        if let Some(loader) = configured.or_else(default) {
            return Some(loader);
        }
    }
    None
}

/// The oxc source type Rolldown's `parse_to_ecma_ast` picks for a loader.
fn source_type_for(file_name: &str, loader: Loader) -> Option<SourceType> {
    let commonjs = file_name.ends_with(".cjs") || file_name.ends_with(".cts");
    let base = if commonjs {
        SourceType::default().with_commonjs(true)
    } else {
        SourceType::default().with_module(true)
    };
    Some(match loader {
        Loader::Js => base,
        Loader::Jsx => base.with_jsx(true),
        Loader::Ts => base.with_typescript(true),
        Loader::Tsx => base.with_typescript(true).with_jsx(true),
        _ => return None,
    })
}

fn line_column(source: &str, offset: usize) -> (usize, usize) {
    let mut cut = offset;
    while !source.is_char_boundary(cut) {
        cut -= 1;
    }
    let before = &source[..cut];
    let line = before.matches('\n').count() + 1;
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    let column = before[line_start..].chars().count() + 1;
    (line, column)
}
