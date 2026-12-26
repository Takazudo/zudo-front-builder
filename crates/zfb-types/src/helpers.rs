//! Shared string/path helper functions.
//!
//! These utilities are duplicated across several crates and live here to ensure
//! a single canonical implementation that all call sites agree on.

use std::path::{Component, Path, PathBuf};

// ── JSON string escaping ──────────────────────────────────────────────────────

/// Encode `s` as a JSON string literal (with surrounding double quotes).
///
/// Escapes `"`, `\`, and ASCII control characters (`< 0x20`) using standard
/// JSON escape sequences. Used to splice user-supplied strings into generated
/// JS/TS source without risking syntax errors from stray quotes, backslashes,
/// or control characters.
pub fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            // U+2028 LINE SEPARATOR and U+2029 PARAGRAPH SEPARATOR are
            // valid JSON string content per the spec but terminate JS
            // string literals in older environments; escape them so the
            // output is safe to embed in inline <script> tags.
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

// ── HTML escaping ─────────────────────────────────────────────────────────────

/// Escape HTML special characters in `s`.
///
/// Replaces `&`, `<`, `>`, `"`, and `'` with their named/numeric HTML
/// entity equivalents. Safe for use in both HTML element content and attribute
/// values.
pub fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

// ── POSIX path conversion ─────────────────────────────────────────────────────

/// Convert a `&Path` to a POSIX-style string by replacing `\` with `/`.
///
/// On Unix backslash is a valid filename character, not a path separator, so
/// the replacement is gated behind `cfg!(windows)`. On Windows the resulting
/// string uses forward slashes as separators, which is what tools like esbuild
/// and globset expect regardless of the host OS.
pub fn path_to_posix_string(p: &Path) -> String {
    let s = p.to_string_lossy().into_owned();
    if cfg!(windows) && s.contains('\\') {
        s.replace('\\', "/")
    } else {
        s
    }
}

/// True when an authored path or import specifier is absolute.
///
/// Host `Path::is_absolute` is not enough: `/etc/passwd` and `/tmp/x` are
/// POSIX-absolute on every OS, but Windows treats a leading `/` as
/// root-relative to the current drive. Authored markdown includes, `?raw`
/// targets, and tsconfig `paths` values use those spellings on every host,
/// so a leading `/` (and, on Windows, a leading `\` or `C:` drive prefix)
/// counts as absolute.
pub fn authored_path_is_absolute(path: &str) -> bool {
    if path.starts_with('/') || Path::new(path).is_absolute() {
        return true;
    }
    if cfg!(windows) {
        if path.starts_with('\\') {
            return true;
        }
        let bytes = path.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return true;
        }
    }
    false
}

/// Byte offset of the first `?` or `#` that can start an import query or
/// fragment. The `?` inside a Windows verbatim prefix (`\\?\` or `//?/`)
/// belongs to the path, so the search starts after that prefix.
pub fn import_specifier_suffix_start(specifier: &str) -> usize {
    if specifier.starts_with(r"\\?\") || specifier.starts_with("//?/") {
        4
    } else {
        0
    }
}

/// Split an import specifier into its path and optional `?query`.
pub fn split_import_specifier_query(specifier: &str) -> (&str, Option<&str>) {
    let body_start = import_specifier_suffix_start(specifier);
    match specifier[body_start..].find('?') {
        Some(index) => {
            let at = body_start + index;
            (&specifier[..at], Some(&specifier[at + 1..]))
        }
        None => (specifier, None),
    }
}

/// `?query` suffix of an import specifier, if any.
pub fn import_specifier_query(specifier: &str) -> Option<&str> {
    split_import_specifier_query(specifier).1
}

/// True when `specifier` carries a `?` outside a Windows verbatim prefix.
pub fn import_specifier_has_query(specifier: &str) -> bool {
    import_specifier_query(specifier).is_some()
}

/// Ordinary drive spelling of a Windows path.
///
/// `canonicalize` returns `\\?\C:\...`. Replacing `\` with `/` yields
/// `//?/C:/...`, which Windows parses as UNC (`?` / `C:`) rather than a
/// drive path, so `starts_with` against either spelling fails. Dropping a
/// verbatim disk prefix makes `C:\proj` and `\\?\C:\proj` the same tree.
/// UNC, device, and non-Windows paths stay unchanged.
pub fn ordinary_disk_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let unified = path.to_string_lossy().replace('/', "\\");
        if let Some(rest) = unified.strip_prefix(r"\\?\") {
            let bytes = rest.as_bytes();
            if bytes.len() >= 2
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && (bytes.len() == 2 || bytes[2] == b'\\')
            {
                return PathBuf::from(rest);
            }
        }
        path.to_path_buf()
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

/// POSIX spelling of [`ordinary_disk_path`].
pub fn ordinary_posix_path_string(path: &Path) -> String {
    path_to_posix_string(&ordinary_disk_path(path))
}

/// True when `path` is `root` or a descendant, ignoring a Windows verbatim
/// disk prefix on either side.
pub fn path_is_within(path: &Path, root: &Path) -> bool {
    ordinary_disk_path(path).starts_with(ordinary_disk_path(root))
}

/// Project-relative POSIX spelling of `path` when it lies under `project_root`.
///
/// Windows `canonicalize` adds a `\\?\` prefix and native separators, so a
/// child check that uses `strip_prefix` on the raw paths fails and diagnostics
/// leak an absolute path. Ordinary-drive comparison plus `/` separators keeps
/// the authored relative form (`styles/global.css`) on every host.
///
/// A declared project root may be a symlink or junction whose spelling differs
/// from the resolved child. Canonical identities are compared when both sides
/// exist; a missing child still strips against the canonical root so optional
/// directories stay relative.
pub fn project_relative_posix_string(path: &Path, project_root: &Path) -> String {
    let ordinary_path = ordinary_disk_path(path);
    let ordinary_root = ordinary_disk_path(project_root);
    if let Ok(relative) = ordinary_path.strip_prefix(&ordinary_root) {
        return relative_posix_or_dot(relative);
    }
    if let Ok(canonical_root) = project_root.canonicalize() {
        let ordinary_canonical_root = ordinary_disk_path(&canonical_root);
        if let Ok(canonical_path) = path.canonicalize() {
            if let Ok(relative) =
                ordinary_disk_path(&canonical_path).strip_prefix(&ordinary_canonical_root)
            {
                return relative_posix_or_dot(relative);
            }
        }
        if let Ok(relative) = ordinary_path.strip_prefix(&ordinary_canonical_root) {
            return relative_posix_or_dot(relative);
        }
        if let Ok(canonical_path) = path.canonicalize() {
            if let Ok(relative) = ordinary_disk_path(&canonical_path).strip_prefix(&ordinary_root) {
                return relative_posix_or_dot(relative);
            }
        }
    } else if let Ok(canonical_path) = path.canonicalize() {
        if let Ok(relative) = ordinary_disk_path(&canonical_path).strip_prefix(&ordinary_root) {
            return relative_posix_or_dot(relative);
        }
    }
    ordinary_posix_path_string(path)
}

fn relative_posix_or_dot(relative: &Path) -> String {
    if relative.as_os_str().is_empty() {
        ".".to_owned()
    } else {
        path_to_posix_string(relative)
    }
}

// ── node_modules path detection ───────────────────────────────────────────────

/// True when any path component is literally `node_modules` — i.e. the path
/// was reached by resolving a bare package specifier through some install
/// root, rather than a relative/project-rooted import.
///
/// This is the CANONICAL home for that predicate (issue #2051). The durable
/// rule, which does not go stale: **delegate to it — with a local alias when a
/// shorter name reads better in context, as `zfb-build`'s
/// `bundler::path_is_inside_node_modules` does — and never re-inline the
/// component walk.** It is trivial enough to retype from memory, which is
/// exactly why copies keep appearing, and each one is a place a future
/// refinement (UNC prefixes, case-insensitive volumes, a nested-install
/// carve-out) would silently miss.
///
/// As of #2128's fix, this is believed to be the only hand-written boolean
/// implementation left: every delegating site in `zfb-build` (`bundler.rs`,
/// `module_worker.rs`), `zfb-islands` (`scanner.rs` — all four of its
/// component-walk sites, including two the #2128 audit missed:
/// `is_workspace_package` and `is_within_injected_route_closure`), and `zfb`
/// (`commands/build.rs`'s `usable_rel`, the fourth copy #2128's own audit had
/// also missed) now calls this function.
///
/// Treat that claim with suspicion rather than as settled fact — it has gone
/// stale twice before (issue #2128: once when the earlier doc enumerated
/// #2051's two sites as "the" implementation and a third turned up in
/// `zfb-build`'s `bundler.rs`, and again when #2128 itself assumed the three
/// copies it named were the last ones — the `usable_rel` copy above is
/// precisely what that second assumption missed). Re-run the audit and read
/// every hit yourself rather than believing this list, and note that
/// index/position-based lookups (e.g. `rposition` to find the *last*
/// `node_modules` segment for path-splitting, or a `.next()` check for whether
/// the *first* component is `node_modules`) are a different question and
/// legitimately don't delegate here:
///
/// ```sh
/// grep -rn -A2 'components()' crates/ --include='*.rs' | grep node_modules
/// ```
pub fn has_node_modules_segment(path: &Path) -> bool {
    path.components()
        .any(|c| matches!(c, Component::Normal(name) if name == "node_modules"))
}

/// Ancestor `node_modules` directories to search after the project's own install.
///
/// Node resolves a bare specifier by walking `node_modules` from the importer
/// upward. zfb stages an isolated shadow whose `node_modules` link points at a
/// single directory, so a project install that exists but does not contain a
/// package cannot see a hoisted ancestor install. npm workspaces commonly leave
/// only `node_modules/.bin` beside that project while `@takazudo/zfb-runtime`
/// lives at the workspace root (#5182).
///
/// Returns existing `node_modules` directories strictly above `project_root`,
/// nearest first. Returns an empty list when `project_root/node_modules` is not
/// a directory, preserving the no-install embedded-runtime fallback.
pub fn ancestor_node_modules_dirs(project_root: &Path) -> Vec<PathBuf> {
    if !project_root.join("node_modules").is_dir() {
        return Vec::new();
    }
    let mut dirs = Vec::new();
    let mut current = project_root.parent();
    while let Some(dir) = current {
        let candidate = dir.join("node_modules");
        if candidate.is_dir() {
            dirs.push(candidate);
        }
        current = dir.parent();
    }
    dirs
}

// ── Lexical path normalization ────────────────────────────────────────────────

/// Lexically normalise a path: collapse `.` and `..` segments without
/// touching the filesystem.
///
/// Rules:
/// - `.` components are dropped.
/// - `..` pops the last [`Component::Normal`] segment if one is present;
///   otherwise the `..` is kept (so leading `../` in relative paths is
///   preserved and `..` past a root/prefix is also preserved).
/// - All other components (prefix, root, normal names) are passed through.
pub fn normalize_path_lexical(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in p.components() {
        match comp {
            Component::Prefix(_) | Component::RootDir => {
                out.push(comp.as_os_str());
            }
            Component::CurDir => {}
            Component::ParentDir => {
                let last_is_normal = out
                    .components()
                    .next_back()
                    .map(|c| matches!(c, Component::Normal(_)))
                    .unwrap_or(false);
                if last_is_normal {
                    out.pop();
                } else {
                    out.push(comp.as_os_str());
                }
            }
            Component::Normal(name) => out.push(name),
        }
    }
    out
}

/// Like [`normalize_path_lexical`], except a `..` directly under a root is
/// dropped instead of kept (`/..` → `/`), matching the shadow-staging rebase.
pub fn normalize_path_clamped_at_root(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if out.file_name().is_some() {
                    out.pop();
                } else if !out.has_root() {
                    out.push("..");
                }
            }
            Component::Normal(segment) => out.push(segment),
        }
    }
    out
}

/// Canonicalize the longest existing ancestor of `path` and re-append the
/// missing trailing components. Returns `None` when no ancestor can be
/// canonicalized. `..` / `.` are collapsed lexically before and after via
/// [`normalize_path_clamped_at_root`].
pub fn canonicalize_existing_prefix(path: &Path) -> Option<PathBuf> {
    let normalize = normalize_path_clamped_at_root;

    let mut existing = normalize(path);
    let mut suffix = Vec::new();
    while !existing.exists() {
        suffix.push(existing.file_name()?.to_os_string());
        if !existing.pop() {
            return None;
        }
    }
    let mut canonical = existing.canonicalize().ok()?;
    for component in suffix.into_iter().rev() {
        canonical.push(component);
    }
    Some(normalize(&canonical))
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    // ── json_string ───────────────────────────────────────────────────────────

    #[test]
    fn json_string_plain() {
        assert_eq!(json_string("hello"), "\"hello\"");
    }

    #[test]
    fn json_string_escapes_specials() {
        assert_eq!(json_string("a/b"), "\"a/b\"");
        assert_eq!(json_string("a\"b"), "\"a\\\"b\"");
        assert_eq!(json_string("a\\b"), "\"a\\\\b\"");
        assert_eq!(json_string("a\nb"), "\"a\\nb\"");
        assert_eq!(json_string("a\rb"), "\"a\\rb\"");
        assert_eq!(json_string("a\tb"), "\"a\\tb\"");
    }

    #[test]
    fn json_string_control_char() {
        // BEL (0x07) must be encoded as 
        assert_eq!(json_string("\x07"), "\"\\u0007\"");
    }

    #[test]
    fn json_string_unicode_passthrough() {
        // Non-ASCII printable characters should pass through unchanged.
        assert_eq!(json_string("日本語"), "\"日本語\"");
    }

    #[test]
    fn json_string_escapes_line_and_paragraph_separators() {
        // U+2028 LINE SEPARATOR and U+2029 PARAGRAPH SEPARATOR must be
        // escaped so the output is safe to embed in inline <script> tags
        // (they terminate JS string literals in older JS engines even
        // though they are valid JSON string content).
        assert_eq!(json_string("\u{2028}"), "\"\\u2028\"");
        assert_eq!(json_string("\u{2029}"), "\"\\u2029\"");
        assert_eq!(json_string("a\u{2028}b\u{2029}c"), "\"a\\u2028b\\u2029c\"");
    }

    // ── escape_html ───────────────────────────────────────────────────────────

    #[test]
    fn escape_html_basic() {
        assert_eq!(escape_html("a & b"), "a &amp; b");
        assert_eq!(escape_html("<em>"), "&lt;em&gt;");
        assert_eq!(escape_html("\"q\""), "&quot;q&quot;");
        assert_eq!(escape_html("plain"), "plain");
    }

    #[test]
    fn escape_html_single_quote() {
        assert_eq!(escape_html("it's"), "it&#39;s");
    }

    #[test]
    fn escape_html_all_specials() {
        assert_eq!(escape_html("& < > \" '"), "&amp; &lt; &gt; &quot; &#39;");
    }

    // ── path_to_posix_string ──────────────────────────────────────────────────

    #[test]
    fn path_to_posix_unix_path() {
        assert_eq!(
            path_to_posix_string(Path::new("/abs/foo.tsx")),
            "/abs/foo.tsx"
        );
    }

    #[test]
    fn path_to_posix_backslash_behaviour_is_platform_gated() {
        // On Windows backslash is the path separator and must be converted.
        // On Unix backslash is a valid filename byte; we must NOT corrupt it.
        let input = Path::new(r"C:\abs\foo.tsx");
        let result = path_to_posix_string(input);
        if cfg!(windows) {
            assert_eq!(result, "C:/abs/foo.tsx", "Windows: backslashes converted");
        } else {
            // The literal string r"C:\abs\foo.tsx" contains backslashes that
            // on Unix are valid filename characters — they must be preserved.
            assert_eq!(result, r"C:\abs\foo.tsx", "Unix: backslashes preserved");
        }
    }

    #[test]
    fn path_to_posix_relative() {
        assert_eq!(
            path_to_posix_string(Path::new("sub/dir/file.ts")),
            "sub/dir/file.ts"
        );
    }

    #[test]
    fn authored_path_is_absolute_rejects_posix_roots_on_every_host() {
        assert!(authored_path_is_absolute("/etc/passwd"));
        assert!(authored_path_is_absolute("/tmp/x.txt"));
        assert!(!authored_path_is_absolute("./rel.md"));
        assert!(!authored_path_is_absolute("src/data.json"));
        if cfg!(windows) {
            assert!(authored_path_is_absolute(r"C:\Windows\notepad.exe"));
            assert!(authored_path_is_absolute(r"\\server\share\file"));
        }
    }

    #[test]
    fn split_import_specifier_query_skips_verbatim_prefix_question_mark() {
        assert_eq!(
            split_import_specifier_query(r"\\?\C:\proj\a.ts"),
            (r"\\?\C:\proj\a.ts", None)
        );
        assert_eq!(
            split_import_specifier_query(r"\\?\C:\proj\a.txt?raw"),
            (r"\\?\C:\proj\a.txt", Some("raw"))
        );
        assert_eq!(
            split_import_specifier_query("//?/C:/proj/a.txt?raw"),
            ("//?/C:/proj/a.txt", Some("raw"))
        );
        assert_eq!(
            split_import_specifier_query("./file.ext?raw"),
            ("./file.ext", Some("raw"))
        );
        assert!(!import_specifier_has_query(r"\\?\C:\proj\a.ts"));
        assert!(import_specifier_has_query("./file.ext?url"));
    }

    #[test]
    fn ordinary_disk_path_strips_verbatim_drive_prefix_on_windows() {
        if cfg!(windows) {
            assert_eq!(
                ordinary_disk_path(Path::new(r"\\?\C:\proj\src")),
                PathBuf::from(r"C:\proj\src")
            );
            assert_eq!(
                ordinary_posix_path_string(Path::new(r"\\?\C:\proj\src")),
                "C:/proj/src"
            );
            assert!(path_is_within(
                Path::new("C:/proj/src/data.txt"),
                Path::new(r"\\?\C:\proj")
            ));
            assert_eq!(
                ordinary_disk_path(Path::new(r"\\?\UNC\server\share\file")),
                PathBuf::from(r"\\?\UNC\server\share\file")
            );
        } else {
            assert_eq!(
                ordinary_posix_path_string(Path::new("/proj/src")),
                "/proj/src"
            );
            assert!(path_is_within(
                Path::new("/proj/src/data.txt"),
                Path::new("/proj")
            ));
        }
    }

    #[test]
    fn project_relative_posix_string_strips_root_and_verbatim_prefix() {
        if cfg!(windows) {
            assert_eq!(
                project_relative_posix_string(
                    Path::new(r"\\?\C:\proj\styles\global.css"),
                    Path::new(r"C:\proj")
                ),
                "styles/global.css"
            );
            assert_eq!(
                project_relative_posix_string(Path::new(r"C:\proj"), Path::new(r"\\?\C:\proj")),
                "."
            );
        } else {
            assert_eq!(
                project_relative_posix_string(
                    Path::new("/proj/styles/global.css"),
                    Path::new("/proj")
                ),
                "styles/global.css"
            );
        }
    }

    #[test]
    fn project_relative_posix_string_follows_declared_root_link() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let widgets = project.join("widgets");
        std::fs::create_dir(&widgets).unwrap();
        let link = temp.path().join("project-link");
        crate::directory_link::create(&project, &link).unwrap();

        assert_eq!(
            project_relative_posix_string(&widgets.canonicalize().unwrap(), &link),
            "widgets"
        );
        assert_eq!(
            project_relative_posix_string(
                &project.canonicalize().unwrap().join("components"),
                &link
            ),
            "components"
        );
    }

    // ── has_node_modules_segment ──────────────────────────────────────────────

    #[test]
    fn has_node_modules_segment_detects_middle_component() {
        assert!(has_node_modules_segment(Path::new(
            "/proj/node_modules/@acme/ui/src/index.ts"
        )));
    }

    #[test]
    fn has_node_modules_segment_absent_for_ordinary_source_path() {
        assert!(!has_node_modules_segment(Path::new(
            "/proj/pages/blog/index.tsx"
        )));
    }

    #[test]
    fn has_node_modules_segment_requires_exact_component_match() {
        // A directory merely containing "node_modules" as a substring of a
        // longer name must not match — only a literal path component does.
        assert!(!has_node_modules_segment(Path::new(
            "/proj/not_node_modules_really/file.ts"
        )));
    }

    // ── normalize_path_lexical ────────────────────────────────────────────────

    #[test]
    fn normalize_path_lexical_collapses_dot_dot() {
        assert_eq!(
            normalize_path_lexical(&PathBuf::from("/a/b/../c")),
            PathBuf::from("/a/c")
        );
    }

    #[test]
    fn normalize_path_lexical_collapses_dot() {
        assert_eq!(
            normalize_path_lexical(&PathBuf::from("/a/./b")),
            PathBuf::from("/a/b")
        );
    }

    #[test]
    fn normalize_path_lexical_double_parent() {
        assert_eq!(
            normalize_path_lexical(&PathBuf::from("/a/b/c/../../d")),
            PathBuf::from("/a/d")
        );
    }

    #[test]
    fn normalize_path_lexical_relative_leading_dotdot() {
        // Leading `../` in a relative path must be preserved.
        assert_eq!(
            normalize_path_lexical(&PathBuf::from("../../foo")),
            PathBuf::from("../../foo")
        );
    }

    #[test]
    fn normalize_path_lexical_resolves_relative() {
        assert_eq!(
            normalize_path_lexical(&PathBuf::from("/proj/pages/blog/../shared.tsx")),
            PathBuf::from("/proj/pages/shared.tsx")
        );
    }

    #[cfg(unix)]
    #[test]
    fn canonicalize_existing_prefix_resolves_symlinked_ancestor_with_missing_tail() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let got = canonicalize_existing_prefix(&link.join("missing/deeper")).unwrap();
        assert_eq!(got, real.canonicalize().unwrap().join("missing/deeper"));
    }

    #[test]
    fn canonicalize_existing_prefix_collapses_dot_dot_in_missing_tail() {
        let dir = tempfile::tempdir().unwrap();
        let got = canonicalize_existing_prefix(&dir.path().join("a/../b")).unwrap();
        assert_eq!(got, dir.path().canonicalize().unwrap().join("b"));
    }

    #[test]
    fn ancestor_node_modules_dirs_empty_without_project_install() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("apps/site");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(dir.path().join("node_modules")).unwrap();
        assert!(ancestor_node_modules_dirs(&project).is_empty());
    }

    #[test]
    fn ancestor_node_modules_dirs_walks_up_when_project_install_exists() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("apps/site");
        std::fs::create_dir_all(project.join("node_modules/.bin")).unwrap();
        std::fs::create_dir_all(dir.path().join("apps/node_modules")).unwrap();
        std::fs::create_dir_all(dir.path().join("node_modules")).unwrap();
        assert_eq!(
            ancestor_node_modules_dirs(&project),
            vec![
                dir.path().join("apps/node_modules"),
                dir.path().join("node_modules"),
            ]
        );
    }
}
