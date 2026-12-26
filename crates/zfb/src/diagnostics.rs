//! Framed user-facing diagnostics — converter functions for `zfb`-specific
//! error types.
//!
//! The core types ([`Diagnostic`], [`FramedError`], [`render_framed`]) live in
//! the standalone `zfb-diagnostics` crate. This module re-exports them for
//! backwards compatibility and adds converters for the `zfb`-specific error
//! types that depend on `zfb-content` and `zfb-render`.
//!
//! Four error classes funnel through this module:
//!
//! 1. Frontmatter parse errors ([`zfb_content::FrontmatterError`] /
//!    [`zfb_content::TsxFrontmatterError`]) — YAML position is recovered
//!    from `serde_yaml::Error::location()` and adjusted past the opening
//!    `---` delimiter so it lines up with the user's file.
//! 2. MDX directive diagnostics
//!    ([`zfb_content::plugins::DirectiveDiagnostic`]) — already carry
//!    `line` / `column`. Need pairing with the source path that the
//!    pipeline runner knows.
//! 3. `paths()` shape errors ([`zfb_render::paths::PathsError`] +
//!    [`zfb_render::paths_extract::PathsExtractError`]) — `route`
//!    identifies the source file. Position is recovered by re-parsing the
//!    file and locating the `paths` export ident; if recovery fails we
//!    still frame the file with `line: 1, col: 1`, never silently lose
//!    the message.
//! 4. JS runtime errors thrown by the embedded V8 host — the host returns a
//!    stack frame inside the bundled SSR worker; we map the bundled
//!    `(line, col)` back to the original `.tsx` via
//!    [`zfb_render::sourcemap::decode_position`] and frame against the
//!    decoded file.
//!
//! All four reuse [`Diagnostic`] and [`render_framed`] so the on-screen
//! shape stays bit-identical across error classes.

use std::path::Path;

// Re-export the core types so callers can keep using `zfb::diagnostics::*`.
pub use zfb_diagnostics::{
    locate_export_ident, project_relative, render_framed, DecodedPosition, Diagnostic, FramedError,
};

// ---------------------------------------------------------------------------
// Converters from each first-class error type
// ---------------------------------------------------------------------------

/// Build a [`Diagnostic`] for a [`zfb_content::FrontmatterError`].
///
/// The YAML branch carries position info via
/// `serde_yaml::Error::location()`; we adjust by `+1` to step past the
/// opening `---\n` delimiter so the line lines up with the user's file.
/// Other variants fall back to `(1, 1)`.
pub fn from_frontmatter_error(
    path: &Path,
    source: &str,
    err: &zfb_content::FrontmatterError,
) -> Diagnostic {
    use zfb_content::FrontmatterError;
    let file = project_relative(path, None);
    match err {
        FrontmatterError::Yaml(yaml_err) => {
            // `serde_yaml::Location` is 1-based and relative to the YAML
            // content slice (i.e. starts AFTER the `---\n` opener).
            let (line, col) = match yaml_err.location() {
                Some(loc) => (loc.line() + 1, loc.column()),
                None => (1, 1),
            };
            Diagnostic::with_source(file, line, col, err.to_string(), source)
        }
        FrontmatterError::Unterminated => Diagnostic::with_source(
            file,
            1,
            1,
            "frontmatter unterminated: missing closing `---`",
            source,
        ),
        FrontmatterError::Tsx(tsx_err) => from_tsx_frontmatter_error(path, source, tsx_err),
        FrontmatterError::UnsupportedExtension(ext) => Diagnostic::with_source(
            file,
            1,
            1,
            format!(
                "unsupported file extension `.{ext}` for frontmatter (expected md, mdx, or tsx)"
            ),
            source,
        ),
        FrontmatterError::MissingExtension => Diagnostic::with_source(
            file,
            1,
            1,
            "missing file extension; cannot dispatch frontmatter extraction",
            source,
        ),
    }
}

/// Build a [`Diagnostic`] for a [`zfb_content::TsxFrontmatterError`].
///
/// All variants except `MissingFrontmatter` already carry `line` / `col`.
pub fn from_tsx_frontmatter_error(
    path: &Path,
    source: &str,
    err: &zfb_content::TsxFrontmatterError,
) -> Diagnostic {
    use zfb_content::TsxFrontmatterError;
    let file = project_relative(path, None);
    match err {
        TsxFrontmatterError::CompilerUnavailable { .. } => Diagnostic::with_source(
            file,
            1,
            1,
            "TSX frontmatter extraction requires the `zfb-content/compiler` capability",
            source,
        ),
        TsxFrontmatterError::Parse { message, .. } => {
            Diagnostic::with_source(file, 1, 1, format!("TSX parse error: {message}"), source)
        }
        TsxFrontmatterError::MissingFrontmatter { .. } => Diagnostic::with_source(
            file,
            1,
            1,
            "missing required `export const frontmatter`",
            source,
        ),
        TsxFrontmatterError::DuplicateExport {
            name, line, col, ..
        } => Diagnostic::with_source(
            file,
            *line,
            *col,
            format!("duplicate top-level `export const {name}`"),
            source,
        ),
        TsxFrontmatterError::ComputedValue {
            export,
            reason,
            line,
            col,
            ..
        } => Diagnostic::with_source(
            file,
            *line,
            *col,
            format!("non-literal value not allowed in `export const {export}` ({reason})"),
            source,
        ),
        TsxFrontmatterError::WrongShape {
            export,
            reason,
            line,
            col,
            ..
        } => Diagnostic::with_source(
            file,
            *line,
            *col,
            format!("`export const {export}` {reason}"),
            source,
        ),
    }
}

/// Build a [`Diagnostic`] for a [`zfb_content::plugins::DirectiveDiagnostic`].
///
/// `path` is the file the directive was found in — the diagnostic itself
/// only carries line/column relative to the source.
pub fn from_directive_diagnostic(
    path: &Path,
    source: &str,
    diag: &zfb_content::plugins::DirectiveDiagnostic,
) -> Diagnostic {
    let line = diag.line.unwrap_or(1);
    let col = diag.column.unwrap_or(1);
    Diagnostic::with_source(
        project_relative(path, None),
        line,
        col,
        diag.message.clone(),
        source,
    )
}

/// Build a [`Diagnostic`] for a [`zfb_render::paths::PathsError`].
///
/// `paths()` errors carry `route` (e.g. `blog/[slug].tsx`). We use that
/// as the file and try to locate the `paths` identifier in the source so
/// the caret lands on the exported function. If recovery fails we still
/// frame the file with `(1, 1)` rather than dropping the diagnostic.
pub fn from_paths_error(
    path: &Path,
    source: &str,
    err: &zfb_render::paths::PathsError,
) -> Diagnostic {
    use zfb_render::paths::PathsError;
    let (line, col) = locate_export_ident(source, "paths").unwrap_or((1, 1));
    let file = project_relative(path, None);
    let message = match err {
        PathsError::MissingParam {
            name,
            route,
            provided,
        } => {
            let pretty = provided
                .iter()
                .map(|k| format!("`{k}`"))
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "paths() entry is missing required param `{name}` for route `{route}`: \
                 params must include `{name}`, got [{pretty}]"
            )
        }
        PathsError::ExtraParam {
            name,
            route,
            expected,
        } => {
            let pretty = expected
                .iter()
                .map(|k| format!("`{k}`"))
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "paths() entry has extra param `{name}` not declared in route `{route}`: \
                 expected one of [{pretty}], got `{name}`"
            )
        }
        PathsError::InvalidParamType {
            name,
            reason,
            route,
        } => format!("paths() entry has invalid param `{name}` for route `{route}`: {reason}"),
        PathsError::InvalidPathsExport {
            field,
            reason,
            expected,
            route,
        } => {
            let field_note = match field {
                Some(f) => format!(" at `{f}`"),
                None => String::new(),
            };
            format!(
                "paths() export in `{route}` is malformed{field_note}: {reason} (expected {expected})"
            )
        }
        PathsError::AmbiguousResolution { route, reason } => {
            format!("paths() in `{route}` produced ambiguous URLs: {reason}")
        }
    };
    Diagnostic::with_source(file, line, col, message, source)
}

/// R6: the build stops when a dynamic route's `paths()` ran and failed
/// (threw, rejected, returned a non-array, or is not a function), instead
/// of warning and publishing the site without the route's pages. The frame
/// points at the first route's `paths` export; further routes are notes.
pub fn from_failed_runtime_paths(
    project_root: &Path,
    routes: &[crate::render_pipeline::DeferredDynamicRoute],
) -> Option<Diagnostic> {
    let (first, rest) = routes.split_first()?;
    let abs = project_root.join(&first.source_path);
    let source = std::fs::read_to_string(&abs).ok();
    let (line, col) = source
        .as_deref()
        .and_then(|src| locate_export_ident(src, "paths"))
        .unwrap_or((1, 1));
    let mut diag = Diagnostic::new(
        display_path(&abs),
        line,
        col,
        format!(
            "route `{}` has no pages: {}",
            first.template,
            runtime_paths_reason(&first.reason, &first.template)
        ),
    );
    diag.source = source;
    for route in rest {
        diag.notes.push(format!(
            "route `{}` ({}) also has no pages: {}",
            route.template,
            display_path(&project_root.join(&route.source_path)),
            runtime_paths_reason(&route.reason, &route.template)
        ));
    }
    diag.notes.push(
        "zfb build stops instead of publishing the site without these pages \
         (zfb 10.1.0 only warned with ZB023 and exited 0)"
            .to_string(),
    );
    diag.help = Some(
        "fix the failing data source, or return `[]` from paths() to publish no pages for \
         the route"
            .to_string(),
    );
    Some(diag)
}

/// The runtime's reply without its transport prefix and the repeated route.
fn runtime_paths_reason(reason: &str, template: &str) -> String {
    let tail = reason
        .split_once("[zfb-runtime] /__paths__: ")
        .map_or(reason, |(_, tail)| tail);
    let tail = tail.replace(&format!(" for \"{template}\""), "");
    match tail.strip_prefix("page module ") {
        Some(rest) => format!("the page {rest}"),
        None => tail,
    }
}

/// Build a [`Diagnostic`] for a `paths()` static-extraction parse failure.
pub fn from_paths_extract_error(
    path: &Path,
    source: &str,
    err: &zfb_render::paths_extract::PathsExtractError,
) -> Diagnostic {
    use zfb_render::paths_extract::PathsExtractError;
    let file = project_relative(path, None);
    match err {
        PathsExtractError::Parse { message, .. } => {
            Diagnostic::with_source(file, 1, 1, format!("TSX parse error: {message}"), source)
        }
    }
}

/// Build a [`Diagnostic`] for a JS runtime error reported by the SSR
/// worker. `bundled_line` / `bundled_col` come from the JS engine's
/// stack frame inside the bundle. If a sourcemap is supplied we decode
/// back to the original `.tsx` location; otherwise we frame against the
/// bundle itself.
pub fn from_js_runtime_error(
    bundle_path: &Path,
    bundle_source: &str,
    bundled_line: usize,
    bundled_col: usize,
    message: &str,
    sourcemap_json: Option<&str>,
    project_root: Option<&Path>,
) -> Diagnostic {
    struct RenderDecoded(zfb_render::sourcemap::DecodedFrame);
    impl DecodedPosition for RenderDecoded {
        fn file(&self) -> &str {
            &self.0.file
        }
        fn line(&self) -> usize {
            self.0.line
        }
        fn col(&self) -> usize {
            self.0.col
        }
        fn source_content(&self) -> Option<String> {
            self.0.source_content.clone()
        }
    }

    zfb_diagnostics::from_js_runtime_error_with_decoder(
        bundle_path,
        bundle_source,
        bundled_line,
        bundled_col,
        message,
        sourcemap_json,
        project_root,
        |map, line, col| zfb_render::sourcemap::decode_position(map, line, col).map(RenderDecoded),
    )
}

// ---------------------------------------------------------------------------
// Top-level lookup
// ---------------------------------------------------------------------------

/// Find the diagnostic that locates `err` in the user's source, if any.
///
/// The CLI's only error printer ([`crate::output::format_error`]) calls
/// this. It recognises an explicit [`FramedError`] anywhere in the chain,
/// and typed errors from lower crates that carry an authored location but
/// cannot depend on this crate.
pub fn diagnostic_for(err: &anyhow::Error) -> Option<Diagnostic> {
    for cause in err.chain() {
        if let Some(plugin) = cause.downcast_ref::<zfb_build::plugin_runner::PluginError>() {
            return plugin_diagnostic(plugin);
        }
        if let Some(framed) = cause.downcast_ref::<FramedError>() {
            return Some(framed.0.clone());
        }
        if let Some(zfb_islands::ScanError::Parse { path, message }) =
            cause.downcast_ref::<zfb_islands::ScanError>()
        {
            if let Some(diag) = from_swc_parse_message(path, message) {
                return Some(diag);
            }
        }
        if let Some(zfb_content::pipeline::PipelineError::Parse(text)) =
            cause.downcast_ref::<zfb_content::pipeline::PipelineError>()
        {
            if let Some(diag) = from_markdown_parse_message(text) {
                return Some(diag);
            }
        }
        if let Some(md_page) = cause.downcast_ref::<zfb_build::bundler::MdPageFrontmatterError>() {
            if let Some(mut diag) = frontmatter_diagnostic_from_disk(&md_page.path) {
                diag.help = Some(
                    "fix the YAML between the `---` lines; if the page starts with a horizontal \
                     rule, write it as `***` instead of `---`"
                        .to_string(),
                );
                return Some(diag);
            }
        }
        if let Some(zfb_content::content_index::IndexError::Frontmatter { path, .. }) =
            cause.downcast_ref::<zfb_content::content_index::IndexError>()
        {
            if let Some(diag) = frontmatter_diagnostic_from_disk(path) {
                return Some(diag);
            }
        }
        if let Some(diag) = cause
            .downcast_ref::<zfb_css::WindDiagnosticsError>()
            .and_then(from_wind_errors)
        {
            return Some(diag);
        }
        if let Some(css) = cause.downcast_ref::<zfb_css::css_imports::CssSourceError>() {
            return Some(
                Diagnostic::new(
                    display_path(&css.file),
                    css.line,
                    css.column,
                    format!("CSS: {}", relative_paths_in(&css.message)),
                )
                .try_attach_source_from_disk(&css.file),
            );
        }
        if let Some(eval) = cause.downcast_ref::<zfb_config_loader::ConfigEvalError>() {
            return Some(from_config_eval_error(eval));
        }
        if let Some(diag) = cause
            .downcast_ref::<zfb_build::renderer::RendererError>()
            .and_then(from_renderer_error)
        {
            return Some(diag);
        }
    }
    None
}

/// Frame a failed page render at the authored location the renderer
/// projected through the bundle's source map. `None` when no authored
/// frame was found, so the caller keeps the full message.
pub fn from_renderer_error(err: &zfb_build::renderer::RendererError) -> Option<Diagnostic> {
    if let zfb_build::renderer::RendererError::BundleLoadFailed {
        message,
        user_location,
    } = err
    {
        return Some(from_bundle_load_failure(message, user_location));
    }
    let zfb_build::renderer::RendererError::RenderFailed {
        url,
        body,
        user_location,
        diagnostic,
        ..
    } = err
    else {
        return None;
    };
    let (file, line, col) = split_location(user_location.as_deref()?)?;
    let parsed = parse_runtime_failure(body);
    let thrown = match &parsed.what {
        Some(what) => format!("{what} threw: {}", parsed.error),
        None => parsed.error.clone(),
    };
    let (message, structured) = match diagnostic {
        Some(d) => (d.summary_line(), true),
        None => (thrown.clone(), false),
    };
    let mut diag = Diagnostic::new(file.clone(), line, col, message)
        .try_attach_source_from_disk(std::path::Path::new(&file));
    if structured {
        // The structured summary names the element; the thrown error keeps
        // the component path and render phase.
        diag.notes.push(thrown);
    }
    diag.notes.push(format!("while rendering {url}"));
    for cause in parsed.causes {
        diag.notes.push(format!("caused by: {cause}"));
    }
    Some(diag)
}

/// Code at module scope runs once, when the page bundle loads during the
/// build, before any page renders.
fn from_bundle_load_failure(message: &str, user_location: &str) -> Diagnostic {
    let error = message
        .lines()
        .next()
        .unwrap_or(message)
        .trim_start_matches("bundle load failed: ")
        .trim_start_matches("module evaluation error: ")
        .to_string();
    let (file, line, col) =
        split_location(user_location).unwrap_or((user_location.to_string(), 1, 1));
    let mut diag = Diagnostic::new(file.clone(), line, col, error.clone())
        .try_attach_source_from_disk(std::path::Path::new(&file))
        .with_note("while loading the page bundle: module-scope code runs during the build");
    if let Some(global) = ["window", "document", "localStorage", "navigator"]
        .into_iter()
        .find(|g| error.contains(&format!("{g} is not defined")))
    {
        diag.help = Some(format!(
            "`{global}` exists only in the browser; read it inside an event handler or effect"
        ));
    }
    diag
}

/// Frame `line L, column C: <message>` (from
/// `zfb_content::swc_parse_error::describe_parse_error`) in `path`.
pub fn from_swc_parse_message(path: &Path, message: &str) -> Option<Diagnostic> {
    let rest = message.strip_prefix("line ")?;
    let (line, rest) = rest.split_once(", column ")?;
    let (col, text) = rest.split_once(": ")?;
    Some(
        Diagnostic::new(
            display_path(path),
            line.parse().ok()?,
            col.parse().ok()?,
            format!("syntax error: {text}"),
        )
        .try_attach_source_from_disk(path),
    )
}

/// Re-read `path` and frame its frontmatter error, for errors that carry
/// only the message.
pub fn frontmatter_diagnostic_from_disk(path: &Path) -> Option<Diagnostic> {
    let source = std::fs::read_to_string(path).ok()?;
    let err = zfb_content::frontmatter::extract(path, &source).err()?;
    let mut diag = from_frontmatter_error(path, &source, &err);
    diag.file = display_path(path);
    Some(diag)
}

/// Frame the first Wind error; the others follow as one note line each.
pub fn from_wind_errors(err: &zfb_css::WindDiagnosticsError) -> Option<Diagnostic> {
    let mut errors = err
        .diagnostics
        .iter()
        .filter(|d| d.severity == zfb_css::CssDiagnosticSeverity::Error);
    let first = errors.next()?;
    let origin = &first.origin;
    let file = origin
        .path
        .clone()
        .or_else(|| wind_source_file(origin.source_id.as_deref()?));
    let (summary, help) = match first.message.split_once(". ") {
        Some((summary, help)) => (summary, Some(help.trim_end_matches('.').to_string())),
        None => (first.message.as_str(), None),
    };
    let message = match &first.candidate {
        Some(candidate) => format!("{} {candidate}: {summary}", first.code),
        None => format!("{}: {summary}", first.code),
    };
    let mut diag = match &file {
        Some(file) => Diagnostic::new(
            display_path(file),
            origin.line.unwrap_or(1),
            origin.column.unwrap_or(1),
            message,
        )
        .try_attach_source_from_disk(file),
        // `location()` already ends in `:line:column`; the frame adds them.
        None => Diagnostic::new(
            origin
                .source_id
                .clone()
                .or_else(|| origin.label.clone())
                .unwrap_or_else(|| "<wind>".to_string()),
            origin.line.unwrap_or(1),
            origin.column.unwrap_or(1),
            message,
        ),
    };
    // Wind columns count UTF-8 bytes; the frame's caret counts characters.
    if let Some(text) = diag
        .source
        .as_deref()
        .and_then(|src| src.split('\n').nth(diag.line.checked_sub(1)?))
    {
        let mut end = diag.col.saturating_sub(1).min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        diag.col = text[..end].chars().count() + 1;
    }
    diag.help = help;
    for other in errors {
        // Count the note's column in characters too, like the frame above.
        let mut other = other.clone();
        if let (Some(path), Some(line), Some(column)) =
            (&other.origin.path, other.origin.line, other.origin.column)
        {
            if let Some(text) = std::fs::read_to_string(path)
                .ok()
                .and_then(|src| src.split('\n').nth(line.checked_sub(1)?).map(str::to_owned))
            {
                let mut end = column.saturating_sub(1).min(text.len());
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                other.origin.column = Some(text[..end].chars().count() + 1);
            }
        }
        diag.notes
            .push(format!("also: {}", relative_paths_in(&other.render())));
    }
    Some(diag)
}

/// Wind source ids are `<group>/<root>:<path>` (`default/pages:index.tsx`).
/// Find the project file they name, when the root is a project folder.
fn wind_source_file(source_id: &str) -> Option<std::path::PathBuf> {
    let (label, relative) = source_id.split_once(':')?;
    let root = label.split_once('/').map_or(label, |(_, root)| root);
    [
        Path::new(root).join(relative),
        Path::new(label).join(relative),
    ]
    .into_iter()
    .find(|candidate| candidate.is_file())
}

/// Frame `<path>: L:C[-L:C]: <reason> (<source>:<rule>)`, the shape of a
/// markdown-rs parse error that the MDX compiler prefixes with the file.
pub fn from_markdown_parse_message(text: &str) -> Option<Diagnostic> {
    let mut search = 0;
    while let Some(found) = text[search..].find(": ") {
        let split = search + found;
        let rest = &text[split + 2..];
        let (point, reason) = match rest.split_once(": ") {
            Some(parts) => parts,
            None => break,
        };
        let start = point.split('-').next().unwrap_or(point);
        if let Some((line, col)) = start.split_once(':') {
            if let (Ok(line), Ok(col)) = (line.parse::<usize>(), col.parse::<usize>()) {
                let path = Path::new(&text[..split]);
                let reason = match reason.rfind(" (") {
                    Some(at) if reason.ends_with(')') && reason[at..].contains(':') => {
                        &reason[..at]
                    }
                    _ => reason,
                };
                let mut diag = Diagnostic::new(display_path(path), line, col, reason.to_string())
                    .try_attach_source_from_disk(path);
                if reason.starts_with("Could not parse expression") {
                    diag.help = Some(
                        "MDX reads `{…}` as a JavaScript expression; write `\\{` for a literal brace"
                            .to_string(),
                    );
                } else if reason.starts_with("This block starts with `") {
                    diag.help = Some(
                        "MDX reads a paragraph that starts with `import ` or `export ` as JavaScript; \
                         to keep it as text, start it with a capital letter or write `&#105;mport` / `&#101;xport`"
                            .to_string(),
                    );
                }
                return Some(diag);
            }
        }
        search = split + 2;
    }
    None
}

/// `path` relative to the working directory (the project root for every
/// command) when it lies inside it.
pub fn display_path(path: &Path) -> String {
    let cwd = std::env::current_dir().ok();
    let canonical_cwd = cwd.as_deref().and_then(|c| c.canonicalize().ok());
    for root in [cwd.as_deref(), canonical_cwd.as_deref()]
        .into_iter()
        .flatten()
    {
        if zfb_types::path_is_within(path, root) {
            return zfb_types::project_relative_posix_string(path, root);
        }
    }
    zfb_types::ordinary_posix_path_string(path)
}

fn from_config_eval_error(err: &zfb_config_loader::ConfigEvalError) -> Diagnostic {
    Diagnostic::new(
        display_path(&err.file),
        err.line,
        err.col,
        err.message.clone(),
    )
    .try_attach_source_from_disk(&err.file)
    .with_note("while evaluating the project configuration")
}

/// The first line of a plugin failure. A user error is only its message;
/// a bug names the plugin and the hook (#5196).
fn plugin_headline(err: &zfb_build::plugin_runner::PluginError) -> String {
    if err.expected {
        err.message.clone()
    } else if err.hook == "init" {
        format!(
            "plugin `{}` could not be loaded: {}",
            err.plugin, err.message
        )
    } else {
        format!(
            "plugin `{}` failed in hook `{}`: {}",
            err.plugin, err.hook, err.message
        )
    }
}

/// The lines under a plugin failure's headline: the user error's cause and
/// origin, or the bug's plugin stack frames.
fn plugin_notes(err: &zfb_build::plugin_runner::PluginError) -> Vec<String> {
    let mut notes = Vec::new();
    if err.expected {
        if let Some(cause) = &err.cause {
            notes.push(format!("caused by: {}", relative_paths_in(cause)));
        }
        notes.push(format!(
            "reported by plugin `{}` in hook `{}`",
            err.plugin, err.hook
        ));
    } else if !err.stack.is_empty() {
        let mut note = String::from("plugin stack:");
        for frame in &err.stack {
            note.push('\n');
            note.push_str(&relative_paths_in(frame));
        }
        notes.push(note);
    }
    notes
}

/// A framed diagnostic for a plugin failure that has a full location: the
/// user error's `file`/`line`/`byteColumn`, or the bug's first plugin frame.
fn plugin_diagnostic(err: &zfb_build::plugin_runner::PluginError) -> Option<Diagnostic> {
    let mut diag = if err.expected {
        let (file, line, byte_column) = (err.file.as_deref()?, err.line?, err.byte_column?);
        let path = Path::new(file);
        let source = std::fs::read_to_string(path).ok();
        let col = source
            .as_deref()
            .and_then(|src| {
                src.split('\n')
                    .nth(usize::try_from(line).ok()?.checked_sub(1)?)
            })
            .map(|text| {
                let mut end = usize::try_from(byte_column)
                    .unwrap_or(usize::MAX)
                    .saturating_sub(1)
                    .min(text.len());
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                text[..end].chars().count() + 1
            })
            .unwrap_or(byte_column as usize);
        let shown = if path.is_absolute() {
            display_path(path)
        } else {
            file.to_string()
        };
        let diag = Diagnostic::new(shown, line as usize, col, plugin_headline(err));
        match source {
            Some(src) => Diagnostic {
                source: Some(src),
                ..diag
            },
            None => diag,
        }
    } else {
        let location = err.location.as_ref()?;
        let path = Path::new(&location.file);
        Diagnostic::new(
            display_path(path),
            location.line as usize,
            location.column as usize,
            plugin_headline(err),
        )
        .try_attach_source_from_disk(path)
    };
    diag.notes = plugin_notes(err);
    Some(diag)
}

/// A failure that has no source location but still says what went wrong,
/// why, and how to fix it: printed as a headline, `= note` lines and a
/// final `= help:` line, the same way as a plugin failure without a frame.
#[derive(Debug, Clone)]
pub struct PlainReport {
    pub headline: String,
    pub notes: Vec<String>,
    pub help: Option<String>,
}

impl std::fmt::Display for PlainReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.headline)
    }
}

impl std::error::Error for PlainReport {}

/// The unframed report for `err`: a [`PlainReport`] in its chain, or a
/// plugin failure without a full location.
pub fn plain_report(err: &anyhow::Error) -> Option<PlainReport> {
    if let Some(report) = err
        .chain()
        .find_map(|cause| cause.downcast_ref::<PlainReport>())
    {
        return Some(report.clone());
    }
    let (headline, notes) = plain_plugin_report(err)?;
    Some(PlainReport {
        headline,
        notes,
        help: None,
    })
}

/// The output for a plugin failure without a full location, which has no
/// frame: the headline (prefixed with the partial location of a user
/// error) and the same notes as the framed form.
pub fn plain_plugin_report(err: &anyhow::Error) -> Option<(String, Vec<String>)> {
    let plugin = err
        .chain()
        .find_map(|cause| cause.downcast_ref::<zfb_build::plugin_runner::PluginError>())?;
    let mut headline = plugin_headline(plugin);
    if plugin.expected {
        if let Some(file) = &plugin.file {
            headline = match plugin.line {
                Some(line) => format!("{file}:{line}: {headline}"),
                None => format!("{file}: {headline}"),
            };
        }
    }
    Some((headline, plugin_notes(plugin)))
}

/// `text` with the working directory's absolute prefix removed from every
/// path in it, so a message names files the way the frame does.
fn relative_paths_in(text: &str) -> String {
    let mut out = text.to_string();
    let cwd = std::env::current_dir().ok();
    let canonical = cwd.as_deref().and_then(|c| c.canonicalize().ok());
    for root in [cwd, canonical].into_iter().flatten() {
        let ordinary = zfb_types::ordinary_disk_path(&root);
        for spelling in [
            ordinary.to_string_lossy().into_owned(),
            zfb_types::ordinary_posix_path_string(&ordinary),
            root.to_string_lossy().into_owned(),
        ] {
            if spelling.len() > 1 {
                out = out.replace(&format!("{spelling}{}", std::path::MAIN_SEPARATOR), "");
                out = out.replace(&format!("{spelling}/"), "");
            }
        }
    }
    out
}

/// `pages/a.tsx:3:16` → (`pages/a.tsx`, 3, 16).
fn split_location(location: &str) -> Option<(String, usize, usize)> {
    let (rest, col) = location.rsplit_once(':')?;
    let (file, line) = rest.rsplit_once(':')?;
    Some((file.to_string(), line.parse().ok()?, col.parse().ok()?))
}

/// The parts of a `[zfb-runtime] <what> threw for "<route>": <message>`
/// body written by `packages/zfb-runtime/src/router.ts`.
struct RuntimeFailure {
    what: Option<String>,
    /// `TypeError: …` when the stack header names the class, else the message.
    error: String,
    causes: Vec<String>,
}

fn parse_runtime_failure(body: &str) -> RuntimeFailure {
    let mut lines = body.lines();
    let first = lines.next().unwrap_or_default();
    let (what, mut error) = match first
        .strip_prefix("[zfb-runtime] ")
        .and_then(|rest| rest.split_once(" threw for \""))
        .and_then(|(what, rest)| rest.split_once("\": ").map(|(_, msg)| (what, msg)))
    {
        Some((what, msg)) => (Some(what.to_string()), msg.to_string()),
        None => (None, first.to_string()),
    };
    let mut causes = Vec::new();
    let mut header_seen = false;
    for line in lines {
        let trimmed = line.trim_start();
        if trimmed.starts_with("at ") {
            continue;
        }
        if let Some(cause) = trimmed.strip_prefix("Caused by: ") {
            causes.push(cause.to_string());
        } else if !header_seen && trimmed.ends_with(&error) && trimmed.len() > error.len() {
            // `TypeError: Cannot read …` names the class the message lacks.
            error = trimmed.to_string();
        }
        header_seen = true;
    }
    RuntimeFailure {
        what,
        error,
        causes,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    /// Strip ANSI escape sequences so assertions are colour-agnostic.
    fn strip_ansi(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        let mut chars = s.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\u{1b}' && chars.peek() == Some(&'[') {
                chars.next();
                for inner in chars.by_ref() {
                    if inner == 'm' {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    #[test]
    fn render_framed_includes_path_line_col_and_caret() {
        let _color_lock = crate::output::color_override_lock::lock();
        owo_colors::set_override(false);
        let src = "line 1\nline 2 has the bug\nline 3\nline 4\n";
        let diag = Diagnostic::with_source("project/file.md", 2, 8, "kaboom", src);
        let out = strip_ansi(&render_framed(&diag));

        assert!(out.starts_with("error: kaboom\n"), "got:\n{out}");
        assert!(out.contains(" --> project/file.md:2:8\n"), "got:\n{out}");
        // The caret pad is 7 spaces (col-1) followed by `^`.
        assert!(out.contains("\n  |        ^\n"), "got:\n{out}");
        // Both surrounding lines appear.
        assert!(out.contains("1 | line 1\n"), "got:\n{out}");
        assert!(out.contains("2 | line 2 has the bug\n"), "got:\n{out}");
        assert!(out.contains("3 | line 3\n"), "got:\n{out}");
    }

    #[test]
    fn render_framed_without_source_emits_header_only() {
        let _color_lock = crate::output::color_override_lock::lock();
        owo_colors::set_override(false);
        let diag = Diagnostic::new("file.tsx", 4, 2, "kapow");
        let out = strip_ansi(&render_framed(&diag));
        assert!(out.starts_with("error: kapow\n"), "got:\n{out}");
        assert!(out.contains(" --> file.tsx:4:2\n"), "got:\n{out}");
        // No snippet block.
        assert!(!out.contains("|"), "got:\n{out}");
    }

    #[test]
    fn render_framed_clamps_window_at_file_start() {
        let _color_lock = crate::output::color_override_lock::lock();
        owo_colors::set_override(false);
        let src = "first\nsecond\nthird\n";
        let diag = Diagnostic::with_source("a.md", 1, 1, "early", src);
        let out = strip_ansi(&render_framed(&diag));
        // Should still render, with the bug on line 1, no preceding line.
        assert!(out.contains("1 | first\n"), "got:\n{out}");
        assert!(out.contains("2 | second\n"), "got:\n{out}");
    }

    #[test]
    fn frontmatter_yaml_error_locates_within_user_file() {
        let _color_lock = crate::output::color_override_lock::lock();
        owo_colors::set_override(false);
        // YAML on line 2 is broken; serde_yaml reports its own line 1
        // for the unbalanced bracket. We expect that to map to user
        // file line 2 (past the opening `---`).
        let src = "---\ntitle: [unterminated\n---\nbody\n";
        let path = PathBuf::from("posts/intro.md");
        let err = zfb_content::frontmatter::extract(&path, src).expect_err("should fail");
        let diag = from_frontmatter_error(&path, src, &err);
        let out = strip_ansi(&render_framed(&diag));
        // serde_yaml reports the position where it noticed the
        // unbalanced bracket, which lands on the line *after* the
        // opening `[`. Either way, it must point at a line within the
        // user's file (not at the opening `---` delimiter), and the
        // snippet block must include the offending input.
        assert!(out.contains(" --> posts/intro.md:"), "got:\n{out}");
        assert!(
            !out.contains(" --> posts/intro.md:1:"),
            "should not report opening `---` delimiter, got:\n{out}"
        );
        assert!(
            out.contains("title: [unterminated"),
            "snippet should contain offending line, got:\n{out}"
        );
    }

    #[test]
    fn frontmatter_array_root_renders_specific_message() {
        // serde_yaml deserializes `- a\n- b` into a sequence — the
        // public API converts that to JSON Array, which is fine for
        // `extract` (no error). To exercise an "object expected" path
        // we fabricate a Yaml error directly.
        // For now, the unterminated-frontmatter case proves the line
        // number reporting works without serde_yaml details.
        let src = "---\ntitle: x\nbody but no close\n";
        let path = PathBuf::from("posts/oops.md");
        let err = zfb_content::frontmatter::extract(&path, src).expect_err("should fail");
        let diag = from_frontmatter_error(&path, src, &err);
        let _color_lock = crate::output::color_override_lock::lock();
        owo_colors::set_override(false);
        let out = strip_ansi(&render_framed(&diag));
        assert!(out.contains("frontmatter unterminated"), "got:\n{out}");
        assert!(out.contains(" --> posts/oops.md:1:1\n"), "got:\n{out}");
    }

    /// #5280: a broken `pages/*.md` frontmatter is framed like a broken
    /// collection entry, and says how to keep a leading horizontal rule.
    #[test]
    fn a_md_page_frontmatter_error_is_framed_with_the_rule_hint() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("bad.md");
        std::fs::write(&path, "---\ntitle: [unclosed\n---\n\n# Bad\n").unwrap();
        let err = anyhow::Error::new(zfb_build::bundler::MdPageFrontmatterError {
            path: path.clone(),
            message: "boom".into(),
        })
        .context("bundler step failed");
        let diag = diagnostic_for(&err).expect("framed");
        let _color_lock = crate::output::color_override_lock::lock();
        owo_colors::set_override(false);
        let out = strip_ansi(&render_framed(&diag));
        assert!(out.contains("bad.md:"), "got:\n{out}");
        assert!(out.contains("title: [unclosed"), "got:\n{out}");
        assert!(out.contains("write it as `***`"), "got:\n{out}");
    }

    #[test]
    fn tsx_frontmatter_missing_export_locates_at_top_of_file() {
        let _color_lock = crate::output::color_override_lock::lock();
        owo_colors::set_override(false);
        let src = "export default function Page() { return null; }\n";
        let path = PathBuf::from("pages/page.tsx");
        let err = zfb_content::extract_tsx_frontmatter(src, "page.tsx").expect_err("should fail");
        let diag = from_tsx_frontmatter_error(&path, src, &err);
        let out = strip_ansi(&render_framed(&diag));
        assert!(
            out.contains("missing required `export const frontmatter`"),
            "got:\n{out}"
        );
        assert!(out.contains(" --> pages/page.tsx:1:1\n"), "got:\n{out}");
    }

    #[test]
    fn tsx_frontmatter_compiler_unavailable_has_a_stable_capability_message() {
        let _color_lock = crate::output::color_override_lock::lock();
        owo_colors::set_override(false);
        let src = "export const frontmatter = {};\n";
        let path = PathBuf::from("pages/page.tsx");
        let err = zfb_content::TsxFrontmatterError::CompilerUnavailable {
            file: "page.tsx".to_string(),
        };
        let diag = from_tsx_frontmatter_error(&path, src, &err);
        let out = strip_ansi(&render_framed(&diag));
        assert!(out
            .contains("TSX frontmatter extraction requires the `zfb-content/compiler` capability"));
        assert!(out.contains(" --> pages/page.tsx:1:1\n"), "got:\n{out}");
    }

    #[test]
    fn tsx_frontmatter_wrong_shape_carries_line_col() {
        // `frontmatter` must be an object literal — array fails with
        // WrongShape and carries a position.
        let _color_lock = crate::output::color_override_lock::lock();
        owo_colors::set_override(false);
        let src = "\nexport const frontmatter = [1, 2, 3];\nexport default function Page() { return null; }\n";
        let path = PathBuf::from("pages/page.tsx");
        let err = zfb_content::extract_tsx_frontmatter(src, "page.tsx").expect_err("should fail");
        let diag = from_tsx_frontmatter_error(&path, src, &err);
        let out = strip_ansi(&render_framed(&diag));
        // Frame should point at line 2 (1-based) of the source.
        assert!(out.contains(" --> pages/page.tsx:2:"), "got:\n{out}");
        assert!(out.contains("export const frontmatter"), "got:\n{out}");
        assert!(out.contains("must be an object literal"), "got:\n{out}");
    }

    #[test]
    fn directive_diagnostic_renders_with_position_when_known() {
        let _color_lock = crate::output::color_override_lock::lock();
        owo_colors::set_override(false);
        let src = "# Hello\n\n:::nope\nbody\n:::\n";
        let path = PathBuf::from("docs/intro.md");
        let diag = zfb_content::plugins::DirectiveDiagnostic {
            message: "unknown directive `nope`".to_string(),
            line: Some(3),
            column: Some(1),
        };
        let d = from_directive_diagnostic(&path, src, &diag);
        let out = strip_ansi(&render_framed(&d));
        assert!(out.contains("unknown directive `nope`"), "got:\n{out}");
        assert!(out.contains(" --> docs/intro.md:3:1\n"), "got:\n{out}");
        assert!(out.contains(":::nope"), "got:\n{out}");
    }

    #[test]
    fn paths_error_locates_export_paths_ident() {
        let _color_lock = crate::output::color_override_lock::lock();
        owo_colors::set_override(false);
        let src = "import x from 'y';\n\nexport function paths() {\n    return [{ params: { wrong: 'x' } }];\n}\n";
        let path = PathBuf::from("pages/blog/[slug].tsx");
        let err = zfb_render::paths::PathsError::MissingParam {
            name: "slug".to_string(),
            route: "blog/[slug].tsx".to_string(),
            provided: vec!["wrong".to_string()],
        };
        let d = from_paths_error(&path, src, &err);
        let out = strip_ansi(&render_framed(&d));
        // Should land on line 3 where `export function paths` lives.
        assert!(out.contains(" --> pages/blog/[slug].tsx:3:"), "got:\n{out}");
        assert!(out.contains("missing required param `slug`"), "got:\n{out}");
        assert!(
            out.contains("`wrong`"),
            "expected provided-keys `got [...]` clause to mention `wrong`, got:\n{out}",
        );
        assert!(out.contains("export function paths"), "got:\n{out}");
    }

    #[test]
    fn js_runtime_error_falls_back_to_bundle_when_no_sourcemap() {
        let _color_lock = crate::output::color_override_lock::lock();
        owo_colors::set_override(false);
        let bundle = "var a;\nthrow new Error('boom');\n";
        let path = PathBuf::from(".zfb/build/ssg-render.js");
        let d = from_js_runtime_error(&path, bundle, 2, 7, "boom", None, None);
        let out = strip_ansi(&render_framed(&d));
        assert!(out.contains("JS runtime error"), "got:\n{out}");
        assert!(
            out.contains(" --> .zfb/build/ssg-render.js:2:7\n"),
            "got:\n{out}"
        );
    }

    fn plugin_error(expected: bool) -> zfb_build::plugin_runner::PluginError {
        zfb_build::plugin_runner::PluginError {
            plugin: "demo".into(),
            hook: "setup".into(),
            message: "name is missing".into(),
            expected,
            ..Default::default()
        }
    }

    #[test]
    fn plugin_user_error_converts_its_byte_column_through_the_source_line() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("data.json");
        std::fs::write(&file, "{\n  \"名\": 1\n}\n").unwrap();
        let err = zfb_build::plugin_runner::PluginError {
            file: Some(file.to_string_lossy().into_owned()),
            line: Some(2),
            // Byte column 7 is the closing quote after the three-byte `名`.
            byte_column: Some(7),
            cause: Some("SyntaxError: bad".into()),
            ..plugin_error(true)
        };
        let diag =
            diagnostic_for(&anyhow::Error::new(err).context("setup lifecycle hook")).unwrap();
        assert_eq!((diag.line, diag.col), (2, 5));
        assert_eq!(diag.message, "name is missing");
        assert_eq!(
            diag.notes,
            vec![
                "caused by: SyntaxError: bad".to_string(),
                "reported by plugin `demo` in hook `setup`".to_string()
            ]
        );
    }

    #[test]
    fn failed_runtime_paths_frame_the_paths_export_and_name_every_route() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("pages")).unwrap();
        std::fs::write(
            root.join("pages/[slug].tsx"),
            "// data\nexport async function paths() {\n  throw new Error(\"CMS down\");\n}\n",
        )
        .unwrap();
        let route = |file: &str, template: &str, reason: &str| {
            crate::render_pipeline::DeferredDynamicRoute {
                source_path: root.join(file),
                template: template.into(),
                segments: Vec::new(),
                output_extension: None,
                reason: reason.into(),
            }
        };
        let diag = from_failed_runtime_paths(
            root,
            &[
                route(
                    "pages/[slug].tsx",
                    "/:slug",
                    "worker returned 500 for /__paths__//:slug: [zfb-runtime] /__paths__: \
                     paths() threw for \"/:slug\": CMS down",
                ),
                route(
                    "pages/t/[tag].tsx",
                    "/t/:tag",
                    "worker returned 404 for /__paths__//t/:tag: [zfb-runtime] /__paths__: \
                     page module for \"/t/:tag\" exports `paths` as an array; it must be a \
                     function that returns the entries",
                ),
            ],
        )
        .unwrap();
        assert_eq!(diag.line, 2);
        assert_eq!(
            diag.message,
            "route `/:slug` has no pages: paths() threw: CMS down"
        );
        assert!(diag.source.is_some());
        assert!(
            diag.notes[0].contains("route `/t/:tag`")
                && diag.notes[0].contains("the page exports `paths` as an array"),
            "{:?}",
            diag.notes
        );
        assert!(diag.help.as_deref().unwrap().contains("return `[]`"));
        assert!(from_failed_runtime_paths(root, &[]).is_none());
    }

    #[test]
    fn plugin_failures_without_a_location_have_a_plain_report() {
        let user = anyhow::Error::new(zfb_build::plugin_runner::PluginError {
            file: Some("planner.json".into()),
            line: Some(3),
            ..plugin_error(true)
        });
        assert!(diagnostic_for(&user).is_none());
        let (headline, _) = plain_plugin_report(&user).unwrap();
        assert_eq!(headline, "planner.json:3: name is missing");

        let bug = anyhow::Error::new(zfb_build::plugin_runner::PluginError {
            message: "TypeError: x is not a function".into(),
            stack: vec!["at Object.setup (/abs/plugin.mjs:1:2)".into()],
            ..plugin_error(false)
        });
        let (headline, notes) = plain_plugin_report(&bug).unwrap();
        assert_eq!(
            headline,
            "plugin `demo` failed in hook `setup`: TypeError: x is not a function"
        );
        assert_eq!(
            notes,
            vec!["plugin stack:\nat Object.setup (/abs/plugin.mjs:1:2)"]
        );

        let load = anyhow::Error::new(zfb_build::plugin_runner::PluginError {
            hook: "init".into(),
            message: "Error: Cannot find module".into(),
            ..plugin_error(false)
        });
        assert_eq!(
            plain_plugin_report(&load).unwrap().0,
            "plugin `demo` could not be loaded: Error: Cannot find module"
        );
    }

    #[test]
    fn wind_frame_and_also_notes_count_columns_in_characters() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("card.tsx");
        std::fs::write(&file, "<p title=\"日本\" class=\"a b\" />\n").unwrap();
        // `a` is at byte 26 (character 22); `b` at byte 28 (character 24).
        let diagnostic = |candidate: &str, column: usize| zfb_css::CssDiagnostic {
            collision: None,
            code: "ZW006".into(),
            severity: zfb_css::CssDiagnosticSeverity::Error,
            message: "unknown value".into(),
            candidate: Some(candidate.into()),
            origin: zfb_css::CssDiagnosticOrigin {
                path: Some(file.clone()),
                line: Some(1),
                column: Some(column),
                ..Default::default()
            },
        };
        let err = zfb_css::WindDiagnosticsError {
            diagnostics: vec![diagnostic("a", 26), diagnostic("b", 28)],
        };
        let diag = from_wind_errors(&err).unwrap();
        assert_eq!((diag.line, diag.col), (1, 22));
        assert_eq!(diag.notes.len(), 1);
        assert!(
            diag.notes[0].contains("card.tsx:1:24: ZW006 b: "),
            "{:?}",
            diag.notes
        );
    }
}
