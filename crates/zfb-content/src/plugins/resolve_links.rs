//! Rewrite `.md` / `.mdx` link targets to their final site URLs.
//!
//! Rust port of zudo-doc's `remarkResolveMarkdownLinks`. This is the
//! second pass of a two-pass design: callers first build a
//! `path → URL` map via [`crate::plugins::util::source_map::build_docs_source_map`],
//! then construct this plugin with that map. As mdast is walked, every
//! [`Link`] node whose `url` ends in `.md` or `.mdx` **or is
//! extensionless** is matched against the map (after best-effort path
//! resolution) and rewritten to the mapped URL.
//!
//! For extensionless links the following candidates are tried in order
//! (first match wins):
//!
//! 1. `{name}.mdx`
//! 2. `{name}.md`
//! 3. `{name}/index.mdx`
//! 4. `{name}/index.md`
//!
//! Directory-style hrefs (`{name}/`, zfb#1004) probe the same four
//! candidates after the trailing slash is stripped. Because the slash
//! explicitly says "directory", a dotted last segment is NOT treated as
//! a file extension (`v1.0/` probes `v1.0.mdx` … `v1.0/index.md`), and
//! dot segments probe their index candidates only (`../` →
//! `../index.mdx`, `../index.md`). A bare `/` is left alone.
//!
//! When every file-space candidate misses for a **relative** dir-style
//! href and the source file is a **non-index** page, the probe retries
//! in URL space (zfb#1030): with pretty URLs, `section/article.mdx`
//! renders at `/docs/section/article/` — one directory deeper than its
//! source file — so an author writing `../other-article/` against the
//! rendered URL is off by one level in file space. The fallback
//! resolves the href against the page's route directory expressed in
//! file-space coordinates (`{dir}/{stem}`) and probes the same four
//! candidates from the normalized result. File space always wins: a
//! href that resolves there never reaches the fallback, so only
//! otherwise-broken links change behavior.
//!
//! Resolved URLs always end with `/` (they come directly from the
//! source map), which is shape-compatible with the trailing-slash mode
//! of [`crate::plugins::StripMdExtensionPlugin`] (Sub 6 convergence).
//!
//! [`Link`]: markdown::mdast::Link

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use markdown::mdast::Node as MdastNode;

use crate::pipeline::MdastVisitor;
use crate::plugins::util::url::is_external;

/// Options for [`ResolveLinksPlugin`].
#[derive(Debug, Clone, Default)]
pub struct ResolveMarkdownLinksOptions {
    /// `absolute_path → site_url` map — typically built by
    /// [`crate::plugins::util::source_map::build_docs_source_map`].
    pub source_map: HashMap<PathBuf, String>,
    /// The directory of the source file currently being rendered.
    /// Used to resolve relative `./foo.md` link targets against the
    /// `source_map`. If `None`, only absolute paths are resolved.
    pub source_dir: Option<PathBuf>,
}

/// A broken `.md`/`.mdx` link that could not be resolved via the source map.
///
/// Produced by [`ResolveLinksPlugin`] when a link target that ends in
/// `.md`/`.mdx` is not found in the source map. Callers drain these via
/// [`ResolveLinksPlugin::take_broken_links`] after each file's pipeline run.
#[derive(Debug, Clone, PartialEq)]
pub struct BrokenLinkDiagnostic {
    /// The original (unresolved) link URL, as written by the author.
    pub url: String,
}

/// Trusted source-space metadata for a successfully resolved Markdown link.
///
/// The rendered href is rewritten into URL space, where link validation must
/// not infer a filesystem target.  This side channel retains the exact source
/// map key that produced the rewrite so a later build-wide fragment check can
/// validate it without reinterpreting arbitrary site-absolute URLs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedFragmentLink {
    pub target_path: PathBuf,
    pub fragment: String,
    pub raw_href: String,
}

#[derive(Debug)]
struct ResolvedLink {
    rewritten: String,
    target_path: PathBuf,
}

/// Visitor that rewrites `.md` / `.mdx` link URLs.
///
/// After each file's pipeline run, call [`ResolveLinksPlugin::take_broken_links`]
/// to drain any broken-link diagnostics accumulated during the visit. A
/// broken link is any `.md`/`.mdx` href (or extensionless href candidate) that
/// was not found in the source map. Non-md links and successfully-resolved
/// links do not produce diagnostics.
#[derive(Debug, Clone)]
pub struct ResolveLinksPlugin {
    options: ResolveMarkdownLinksOptions,
    /// The source page's route directory in file-space coordinates
    /// (`{dir}/{stem}` for a non-index file), used by the URL-space
    /// fallback for dir-style hrefs (zfb#1030). `None` for index files
    /// (their route directory IS the file directory, already covered by
    /// `source_dir`) and when only [`Self::set_source_dir`] was called.
    url_space_dir: Option<PathBuf>,
    /// Broken links accumulated since the last [`take_broken_links`] call.
    broken_links: Vec<BrokenLinkDiagnostic>,
    /// Successfully resolved relative Markdown links carrying a checkable
    /// fragment. Drained by `Pipeline` immediately after each mdast pass.
    resolved_fragment_links: Vec<ResolvedFragmentLink>,
}

impl ResolveLinksPlugin {
    /// Construct with the prebuilt `source_map`.
    #[must_use]
    pub fn new(options: ResolveMarkdownLinksOptions) -> Self {
        Self {
            options,
            url_space_dir: None,
            broken_links: Vec::new(),
            resolved_fragment_links: Vec::new(),
        }
    }

    /// Drain accumulated broken-link diagnostics. Call this after each
    /// file's pipeline run to collect any unresolved `.md`/`.mdx` links.
    /// The internal buffer is cleared; subsequent calls return an empty vec
    /// until the next pipeline run accumulates new diagnostics.
    pub fn take_broken_links(&mut self) -> Vec<BrokenLinkDiagnostic> {
        std::mem::take(&mut self.broken_links)
    }

    pub(crate) fn take_resolved_fragment_links(&mut self) -> Vec<ResolvedFragmentLink> {
        std::mem::take(&mut self.resolved_fragment_links)
    }

    /// Update the per-file source directory used to resolve relative link
    /// targets (e.g. `./other.mdx`). Call once per MDX file before the
    /// pipeline's mdast visitors run.
    ///
    /// Clears any URL-space fallback state from a previous
    /// [`Self::set_source_file`] call — the dir alone cannot say whether
    /// the file is an index page, so the fallback stays off rather than
    /// leak the previous file's route directory.
    pub fn set_source_dir(&mut self, dir: PathBuf) {
        self.options.source_dir = Some(dir);
        self.url_space_dir = None;
    }

    /// Update the per-file source context from the source **file** path.
    ///
    /// Sets `source_dir` to the file's parent (same as
    /// [`Self::set_source_dir`]) and, for non-index files, arms the
    /// URL-space fallback (zfb#1030) with the page's route directory in
    /// file-space coordinates: `{parent}/{stem}`. Index files render at
    /// their directory's URL, so their fallback base would equal
    /// `source_dir` — nothing extra to probe, fallback stays off.
    pub fn set_source_file(&mut self, file: PathBuf) {
        let parent = file.parent().map(Path::to_path_buf);
        self.url_space_dir = match (&parent, file.file_stem().and_then(|s| s.to_str())) {
            (Some(dir), Some(stem)) if stem != "index" => Some(dir.join(stem)),
            _ => None,
        };
        self.options.source_dir = parent;
    }

    /// Current per-file source directory (`None` until
    /// [`Self::set_source_dir`] is called). Read by the compile-cache
    /// keying surface (`Pipeline::cache_key_context`, zfb#939).
    pub(crate) fn source_dir(&self) -> Option<&Path> {
        self.options.source_dir.as_deref()
    }

    /// Current URL-space fallback base (`None` unless
    /// [`Self::set_source_file`] armed it for a non-index file). Read by
    /// the compile-cache keying surface (`Pipeline::cache_key_context`,
    /// zfb#939) — two files in the same dir (index vs non-index) resolve
    /// dir-style hrefs differently, so the cache key must see this.
    pub(crate) fn url_space_dir(&self) -> Option<&Path> {
        self.url_space_dir.as_deref()
    }

    /// Number of diagnostics currently buffered (i.e. accumulated and
    /// not yet drained via [`Self::take_broken_links`]).
    pub(crate) fn broken_links_len(&self) -> usize {
        self.broken_links.len()
    }

    /// Clone the diagnostics buffered at index `from` onward, without
    /// draining. The compile cache uses this to slice off exactly the
    /// diagnostics ONE compile appended (zfb#939) — the buffer may still
    /// hold earlier files' diagnostics when the caller drains lazily.
    pub(crate) fn broken_links_since(&self, from: usize) -> Vec<BrokenLinkDiagnostic> {
        self.broken_links.get(from..).unwrap_or_default().to_vec()
    }

    /// Cache-hit replay (zfb#939): re-append diagnostics recorded by an
    /// earlier compile of the same `(input, config, source_dir)` so call
    /// sites draining [`Self::take_broken_links`] after a compile-cache
    /// hit observe exactly what a fresh compile would have produced.
    pub(crate) fn replay_broken_links(&mut self, diags: Vec<BrokenLinkDiagnostic>) {
        self.broken_links.extend(diags);
    }

    /// Resolve a link URL against the source map.
    ///
    /// Returns `Ok(Some(rewritten))` when the URL resolved successfully,
    /// `Ok(None)` for URLs that are not md/mdx (nothing to resolve),
    /// and `Err(())` when the URL is an `.md`/`.mdx` href that failed
    /// to resolve (caller should record a [`BrokenLinkDiagnostic`]).
    fn resolve(&self, url: &str) -> Result<Option<ResolvedLink>, ()> {
        // External (scheme-bearing / protocol-relative) hrefs are never local
        // targets — leave them untouched and don't flag a `.md` one as broken.
        // Mirrors the front-guard in StripMdExtensionPlugin.
        if is_external(url) {
            return Ok(None);
        }
        // Split off optional ?query and #fragment so we only resolve
        // the path part and stitch them back on.
        let (path_part, suffix) = split_suffix(url);

        // Bare same-page references (`#fragment`, `?query`) have an empty
        // path component — nothing to resolve. Without this guard the empty
        // path falls through to extensionless probing, where the `/index.mdx`
        // candidate joins to `{source_dir}/index.mdx` and rewrites `#anchor`
        // to `/<parent-dir>/#anchor` (zudolab/zudo-doc#1948).
        if path_part.is_empty() {
            return Ok(None);
        }

        if ends_with_md(path_part) {
            // Explicit .md/.mdx path: try direct and source_dir-relative lookups.
            return match self.lookup_path(path_part, suffix) {
                Some(rewritten) => Ok(Some(rewritten)),
                // Link has a .md/.mdx extension but is not in the map → broken.
                None => Err(()),
            };
        }

        // Directory-style hrefs (`other-page/`, `./`, `../`, `v1.0/` —
        // zfb#1004): the trailing slash says "directory", so the
        // non-md-extension guard below must NOT apply (`v1.0/` names a
        // directory, not a file with extension `.0`). Strip the slash and
        // probe sibling-file candidates ({name}.mdx/.md — their routes ARE
        // `{name}/` in trailing-slash mode) plus the index candidates that
        // already resolved pre-#1004 via the double-slash join quirk
        // (`name//index.mdx`). Dot segments (`./`, `../`) get index
        // candidates only — `..mdx` is not a thing.
        if let Some(stripped) = path_part.strip_suffix('/') {
            let name = stripped.trim_end_matches('/');
            if name.is_empty() {
                // Bare `/` is the site root — never rewrite it to the
                // current directory's index.
                return Ok(None);
            }
            let last_segment = name.rsplit('/').next().unwrap_or(name);
            let file_candidates = (last_segment != "." && last_segment != "..")
                .then(|| [format!("{name}.mdx"), format!("{name}.md")]);
            let index_candidates = [format!("{name}/index.mdx"), format!("{name}/index.md")];
            for candidate in file_candidates
                .into_iter()
                .flatten()
                .chain(index_candidates)
            {
                if let Some(result) = self.lookup_path(&candidate, suffix) {
                    return Ok(Some(result));
                }
            }
            // Every file-space candidate missed — retry in URL space
            // (zfb#1030). Only otherwise-broken links reach this point,
            // so currently-resolving hrefs keep their #1004 behavior.
            if let Some(result) = self.lookup_url_space(name, suffix) {
                return Ok(Some(result));
            }
            return Ok(None);
        }

        // Extensionless path: skip anything that looks like an external URL
        // or an absolute path with a non-md extension (e.g. ".html", ".png").
        // We only probe when the path has no dot in its last segment (truly
        // extensionless) so we don't accidentally probe "foo.html" as if it
        // were "foo.html.mdx".
        if has_non_md_extension(path_part) {
            return Ok(None);
        }

        // Probe the 4 candidates in precedence order.
        for candidate in extensionless_candidates(path_part) {
            if let Some(result) = self.lookup_path(&candidate, suffix) {
                return Ok(Some(result));
            }
        }
        // No candidate matched — leave extensionless links unchanged (they
        // might be intentional cross-origin or non-doc references).
        Ok(None)
    }

    /// URL-space fallback probe for relative dir-style hrefs (zfb#1030).
    ///
    /// Armed only for non-index source files (see [`Self::set_source_file`]):
    /// resolves `name` against the page's route directory expressed in
    /// file-space coordinates and probes the same four candidate shapes as
    /// the file-space dir-style branch. Normalizing FIRST resolves dot
    /// segments, so all four candidates apply uniformly — `../` from
    /// `section/article.mdx` probes `section.mdx` … `section/index.md`,
    /// the two file shapes a route directory can map back to.
    fn lookup_url_space(&self, name: &str, suffix: &str) -> Option<ResolvedLink> {
        // Site-absolute hrefs don't resolve relative to the page URL, so
        // URL space adds nothing over the direct lookup already tried.
        if name.starts_with('/') {
            return None;
        }
        let url_dir = self.url_space_dir.as_deref()?;
        let base = normalize_join(url_dir, name);
        // A href that climbed past the filesystem root leaves nothing to
        // probe (and would generate degenerate `.mdx` / `/index.mdx`
        // candidates).
        base.file_name()?;
        let candidates = [
            append_extension(&base, ".mdx"),
            append_extension(&base, ".md"),
            base.join("index.mdx"),
            base.join("index.md"),
        ];
        for candidate in candidates {
            if let Some(target) = self.options.source_map.get(&candidate) {
                return Some(ResolvedLink {
                    rewritten: format!("{target}{suffix}"),
                    target_path: candidate,
                });
            }
        }
        None
    }

    /// Try the given `path_str` against the source map directly, then
    /// via `source_dir`-relative join. Returns `Some(url + suffix)` on
    /// the first match, `None` if no entry is found.
    fn lookup_path(&self, path_str: &str, suffix: &str) -> Option<ResolvedLink> {
        // Try direct lookup first (caller may have stored relative
        // paths in the map).
        let direct = PathBuf::from(path_str);
        if let Some(target) = self.options.source_map.get(&direct) {
            return Some(ResolvedLink {
                rewritten: format!("{target}{suffix}"),
                target_path: direct,
            });
        }

        // Site-absolute paths can match a direct map key above, but must
        // never pick a same-named file in the referring page's directory.
        if path_str.starts_with('/') {
            return None;
        }

        // Try resolving against source_dir.
        if let Some(dir) = &self.options.source_dir {
            let joined = normalize_join(dir, path_str);
            if let Some(target) = self.options.source_map.get(&joined) {
                return Some(ResolvedLink {
                    rewritten: format!("{target}{suffix}"),
                    target_path: joined,
                });
            }
        }
        None
    }
}

impl MdastVisitor for ResolveLinksPlugin {
    fn visit(&mut self, node: &mut MdastNode) {
        if let MdastNode::Link(l) = node {
            let raw_href = l.url.clone();
            match self.resolve(&raw_href) {
                Ok(Some(resolved)) => {
                    // Only the resolver's successful source-map match is a
                    // trusted filesystem identity. Preserve a relative,
                    // non-percent-encoded fragment before replacing the href
                    // with its site URL; validation must never reverse-map the
                    // rewritten URL itself.
                    if !raw_href.starts_with('/') {
                        if let Some(fragment) = raw_href.split_once('#').map(|(_, f)| f) {
                            let path_part = raw_href
                                .split_once(['?', '#'])
                                .map_or(raw_href.as_str(), |(path, _)| path);
                            if !fragment.is_empty()
                                && !fragment.contains('%')
                                && !path_part.contains('%')
                            {
                                self.resolved_fragment_links.push(ResolvedFragmentLink {
                                    target_path: resolved.target_path.clone(),
                                    fragment: fragment.to_string(),
                                    raw_href,
                                });
                            }
                        }
                    }
                    l.url = resolved.rewritten;
                }
                Err(()) => {
                    // .md/.mdx link that is not in the source map → broken.
                    self.broken_links
                        .push(BrokenLinkDiagnostic { url: l.url.clone() });
                }
                Ok(None) => {}
            }
        }
        if let Some(children) = node.children_mut() {
            for c in children {
                self.visit(c);
            }
        }
    }
}

fn ends_with_md(path: &str) -> bool {
    path.ends_with(".md") || path.ends_with(".mdx")
}

/// Return `true` when the last path segment contains a `.` — meaning
/// the path already carries a non-md extension and should not be
/// probed as extensionless.
fn has_non_md_extension(path: &str) -> bool {
    let last_segment = path.rsplit('/').next().unwrap_or(path);
    // If the last segment has a dot and the path does NOT end in .md/.mdx
    // (already handled above), it has some other extension.
    last_segment.contains('.')
}

/// Yield the 4 extensionless candidate paths for `name`, in probe order:
///
/// 1. `{name}.mdx`
/// 2. `{name}.md`
/// 3. `{name}/index.mdx`
/// 4. `{name}/index.md`
fn extensionless_candidates(name: &str) -> [String; 4] {
    [
        format!("{name}.mdx"),
        format!("{name}.md"),
        format!("{name}/index.mdx"),
        format!("{name}/index.md"),
    ]
}

/// Append `ext` to `path`'s final component verbatim.
/// `Path::set_extension` would replace a dotted slug's tail
/// (`v1.0` → `v1.mdx`); slugs may legitimately contain dots, so the
/// candidate must be built by appending.
fn append_extension(path: &Path, ext: &str) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(ext);
    PathBuf::from(s)
}

fn split_suffix(url: &str) -> (&str, &str) {
    if let Some(i) = url.find(['?', '#']) {
        (&url[..i], &url[i..])
    } else {
        (url, "")
    }
}

/// Normalize `dir.join(rel)` by resolving `./` and `../` segments
/// against `dir`. We use a string-level walk because `Path::canonicalize`
/// requires the file to exist.
fn normalize_join(dir: &Path, rel: &str) -> PathBuf {
    let mut buf = dir.to_path_buf();
    for component in rel.split('/') {
        match component {
            "" | "." => {}
            ".." => {
                buf.pop();
            }
            other => buf.push(other),
        }
    }
    buf
}

#[cfg(test)]
mod tests {
    use super::*;
    use markdown::mdast::{Link, Paragraph, Root, Text};

    fn link(url: &str) -> MdastNode {
        MdastNode::Link(Link {
            url: url.to_string(),
            title: None,
            children: vec![MdastNode::Text(Text {
                value: "x".into(),
                position: None,
            })],
            position: None,
        })
    }

    fn root_with_link(url: &str) -> MdastNode {
        MdastNode::Root(Root {
            children: vec![MdastNode::Paragraph(Paragraph {
                children: vec![link(url)],
                position: None,
            })],
            position: None,
        })
    }

    fn link_url(node: &MdastNode) -> String {
        let MdastNode::Root(r) = node else {
            unreachable!("expected MdastNode::Root")
        };
        let MdastNode::Paragraph(p) = &r.children[0] else {
            unreachable!("expected MdastNode::Paragraph")
        };
        let MdastNode::Link(l) = &p.children[0] else {
            unreachable!("expected MdastNode::Link")
        };
        l.url.clone()
    }

    #[test]
    fn rewrites_md_link_via_direct_map() {
        let mut map = HashMap::new();
        map.insert(PathBuf::from("foo.md"), "/docs/foo/".to_string());
        let mut plugin = ResolveLinksPlugin::new(ResolveMarkdownLinksOptions {
            source_map: map,
            source_dir: None,
        });
        let mut root = root_with_link("foo.md");
        plugin.visit(&mut root);
        assert_eq!(link_url(&root), "/docs/foo/");
    }

    #[test]
    fn rewrites_via_source_dir() {
        let dir = PathBuf::from("/site/docs");
        let mut map = HashMap::new();
        map.insert(
            PathBuf::from("/site/docs/intro.md"),
            "/docs/intro/".to_string(),
        );
        let mut plugin = ResolveLinksPlugin::new(ResolveMarkdownLinksOptions {
            source_map: map,
            source_dir: Some(dir),
        });
        let mut root = root_with_link("./intro.md");
        plugin.visit(&mut root);
        assert_eq!(link_url(&root), "/docs/intro/");
    }

    #[test]
    fn preserves_query_and_fragment() {
        let mut map = HashMap::new();
        map.insert(PathBuf::from("foo.md"), "/docs/foo/".to_string());
        let mut plugin = ResolveLinksPlugin::new(ResolveMarkdownLinksOptions {
            source_map: map,
            source_dir: None,
        });
        let mut root = root_with_link("foo.md#section?x=1");
        plugin.visit(&mut root);
        // Note: '#' comes first in our test url so suffix = "#section?x=1".
        assert_eq!(link_url(&root), "/docs/foo/#section?x=1");
    }

    #[test]
    fn leaves_non_md_alone() {
        let plugin_opts = ResolveMarkdownLinksOptions::default();
        let mut plugin = ResolveLinksPlugin::new(plugin_opts);
        let mut root = root_with_link("https://example.com");
        plugin.visit(&mut root);
        assert_eq!(link_url(&root), "https://example.com");
    }

    #[test]
    fn unmapped_md_left_alone() {
        let plugin_opts = ResolveMarkdownLinksOptions::default();
        let mut plugin = ResolveLinksPlugin::new(plugin_opts);
        let mut root = root_with_link("missing.md");
        plugin.visit(&mut root);
        assert_eq!(link_url(&root), "missing.md");
    }

    // ---------- extensionless candidate probing ----------

    #[test]
    fn extensionless_resolves_name_mdx_candidate() {
        // Candidate 1: {name}.mdx
        let dir = PathBuf::from("/site/docs");
        let mut map = HashMap::new();
        map.insert(
            PathBuf::from("/site/docs/guide.mdx"),
            "/docs/guide/".to_string(),
        );
        let mut plugin = ResolveLinksPlugin::new(ResolveMarkdownLinksOptions {
            source_map: map,
            source_dir: Some(dir),
        });
        let mut root = root_with_link("./guide");
        plugin.visit(&mut root);
        assert_eq!(link_url(&root), "/docs/guide/");
    }

    #[test]
    fn extensionless_resolves_name_md_candidate() {
        // Candidate 2: {name}.md (only .md present, not .mdx)
        let dir = PathBuf::from("/site/docs");
        let mut map = HashMap::new();
        map.insert(
            PathBuf::from("/site/docs/guide.md"),
            "/docs/guide/".to_string(),
        );
        let mut plugin = ResolveLinksPlugin::new(ResolveMarkdownLinksOptions {
            source_map: map,
            source_dir: Some(dir),
        });
        let mut root = root_with_link("./guide");
        plugin.visit(&mut root);
        assert_eq!(link_url(&root), "/docs/guide/");
    }

    #[test]
    fn extensionless_resolves_index_mdx_candidate() {
        // Candidate 3: {name}/index.mdx
        let dir = PathBuf::from("/site/docs");
        let mut map = HashMap::new();
        map.insert(
            PathBuf::from("/site/docs/guide/index.mdx"),
            "/docs/index/".to_string(),
        );
        let mut plugin = ResolveLinksPlugin::new(ResolveMarkdownLinksOptions {
            source_map: map,
            source_dir: Some(dir),
        });
        let mut root = root_with_link("./guide");
        plugin.visit(&mut root);
        assert_eq!(link_url(&root), "/docs/index/");
    }

    #[test]
    fn extensionless_resolves_index_md_candidate() {
        // Candidate 4: {name}/index.md
        let dir = PathBuf::from("/site/docs");
        let mut map = HashMap::new();
        map.insert(
            PathBuf::from("/site/docs/guide/index.md"),
            "/docs/index/".to_string(),
        );
        let mut plugin = ResolveLinksPlugin::new(ResolveMarkdownLinksOptions {
            source_map: map,
            source_dir: Some(dir),
        });
        let mut root = root_with_link("./guide");
        plugin.visit(&mut root);
        assert_eq!(link_url(&root), "/docs/index/");
    }

    #[test]
    fn extensionless_precedence_name_mdx_beats_index_md() {
        // When both candidate 1 ({name}.mdx) and candidate 4 ({name}/index.md)
        // exist, {name}.mdx wins (higher precedence).
        let dir = PathBuf::from("/site/docs");
        let mut map = HashMap::new();
        map.insert(
            PathBuf::from("/site/docs/guide.mdx"),
            "/docs/guide-mdx/".to_string(),
        );
        map.insert(
            PathBuf::from("/site/docs/guide/index.md"),
            "/docs/guide-index-md/".to_string(),
        );
        let mut plugin = ResolveLinksPlugin::new(ResolveMarkdownLinksOptions {
            source_map: map,
            source_dir: Some(dir),
        });
        let mut root = root_with_link("./guide");
        plugin.visit(&mut root);
        assert_eq!(link_url(&root), "/docs/guide-mdx/");
    }

    #[test]
    fn extensionless_all_four_miss_left_alone() {
        // No candidates match — link is left unchanged.
        let dir = PathBuf::from("/site/docs");
        let mut plugin = ResolveLinksPlugin::new(ResolveMarkdownLinksOptions {
            source_map: HashMap::new(),
            source_dir: Some(dir),
        });
        let mut root = root_with_link("./missing");
        plugin.visit(&mut root);
        assert_eq!(link_url(&root), "./missing");
    }

    #[test]
    fn extensionless_preserves_query_and_fragment() {
        // Query + fragment are preserved when resolving an extensionless link.
        let dir = PathBuf::from("/site/docs");
        let mut map = HashMap::new();
        map.insert(
            PathBuf::from("/site/docs/guide.mdx"),
            "/docs/guide/".to_string(),
        );
        let mut plugin = ResolveLinksPlugin::new(ResolveMarkdownLinksOptions {
            source_map: map,
            source_dir: Some(dir),
        });
        let mut root = root_with_link("./guide#section");
        plugin.visit(&mut root);
        assert_eq!(link_url(&root), "/docs/guide/#section");
    }

    #[test]
    fn bare_fragment_left_alone() {
        // Regression test for zudolab/zudo-doc#1948: a same-page `#anchor`
        // link must not resolve against the page directory even when the
        // parent category index is present in the source map.
        let dir = PathBuf::from("/site/docs/guides");
        let mut map = HashMap::new();
        map.insert(
            PathBuf::from("/site/docs/guides/index.mdx"),
            "/docs/guides/".to_string(),
        );
        let mut plugin = ResolveLinksPlugin::new(ResolveMarkdownLinksOptions {
            source_map: map,
            source_dir: Some(dir),
        });
        let mut root = root_with_link("#per-page-visibility");
        plugin.visit(&mut root);
        assert_eq!(link_url(&root), "#per-page-visibility");
        assert!(plugin.take_broken_links().is_empty());
    }

    #[test]
    fn bare_query_left_alone() {
        // Query-only links also have an empty path component — same guard.
        let dir = PathBuf::from("/site/docs/guides");
        let mut map = HashMap::new();
        map.insert(
            PathBuf::from("/site/docs/guides/index.mdx"),
            "/docs/guides/".to_string(),
        );
        let mut plugin = ResolveLinksPlugin::new(ResolveMarkdownLinksOptions {
            source_map: map,
            source_dir: Some(dir),
        });
        let mut root = root_with_link("?x=1");
        plugin.visit(&mut root);
        assert_eq!(link_url(&root), "?x=1");
        assert!(plugin.take_broken_links().is_empty());
    }

    // ---------- directory-style (trailing-slash) hrefs (zfb#1004) ----------

    #[test]
    fn dir_relative_resolves_sibling_mdx() {
        // The zfb#1004 repro: `other-page/` from `section/index.mdx` must
        // resolve to the sibling `section/other-page.mdx` route.
        let dir = PathBuf::from("/site/docs/section");
        let mut map = HashMap::new();
        map.insert(
            PathBuf::from("/site/docs/section/other-page.mdx"),
            "/docs/section/other-page/".to_string(),
        );
        let mut plugin = ResolveLinksPlugin::new(ResolveMarkdownLinksOptions {
            source_map: map,
            source_dir: Some(dir),
        });
        let mut root = root_with_link("other-page/");
        plugin.visit(&mut root);
        assert_eq!(link_url(&root), "/docs/section/other-page/");
        assert!(plugin.take_broken_links().is_empty());
    }

    #[test]
    fn dir_relative_resolves_index_mdx() {
        // `guide/` where the target is `guide/index.mdx`.
        let dir = PathBuf::from("/site/docs");
        let mut map = HashMap::new();
        map.insert(
            PathBuf::from("/site/docs/guide/index.mdx"),
            "/docs/guide/".to_string(),
        );
        let mut plugin = ResolveLinksPlugin::new(ResolveMarkdownLinksOptions {
            source_map: map,
            source_dir: Some(dir),
        });
        let mut root = root_with_link("guide/");
        plugin.visit(&mut root);
        assert_eq!(link_url(&root), "/docs/guide/");
    }

    #[test]
    fn dir_relative_dot_slash_form_resolves() {
        // `./guide/` — explicit current-dir prefix plus trailing slash.
        let dir = PathBuf::from("/site/docs");
        let mut map = HashMap::new();
        map.insert(
            PathBuf::from("/site/docs/guide.mdx"),
            "/docs/guide/".to_string(),
        );
        let mut plugin = ResolveLinksPlugin::new(ResolveMarkdownLinksOptions {
            source_map: map,
            source_dir: Some(dir),
        });
        let mut root = root_with_link("./guide/");
        plugin.visit(&mut root);
        assert_eq!(link_url(&root), "/docs/guide/");
    }

    #[test]
    fn dir_relative_preserves_fragment() {
        // `guide/#section` — suffix split happens before the slash strip,
        // so the fragment must survive the rewrite.
        let dir = PathBuf::from("/site/docs");
        let mut map = HashMap::new();
        map.insert(
            PathBuf::from("/site/docs/guide.mdx"),
            "/docs/guide/".to_string(),
        );
        let mut plugin = ResolveLinksPlugin::new(ResolveMarkdownLinksOptions {
            source_map: map,
            source_dir: Some(dir),
        });
        let mut root = root_with_link("guide/#section");
        plugin.visit(&mut root);
        assert_eq!(link_url(&root), "/docs/guide/#section");
    }

    #[test]
    fn dir_relative_miss_left_alone() {
        // No candidate matches — the directory-style href stays unchanged
        // (it may point at a real served directory; linkValidation decides).
        let dir = PathBuf::from("/site/docs");
        let mut plugin = ResolveLinksPlugin::new(ResolveMarkdownLinksOptions {
            source_map: HashMap::new(),
            source_dir: Some(dir),
        });
        let mut root = root_with_link("missing/");
        plugin.visit(&mut root);
        assert_eq!(link_url(&root), "missing/");
        assert!(plugin.take_broken_links().is_empty());
    }

    #[test]
    fn dotted_dir_slug_resolves_sibling_mdx() {
        // `v1.0/` — the trailing slash means "directory", so the dotted
        // last segment is NOT a file extension. The sibling `v1.0.mdx`
        // (whose route IS `v1.0/`) must resolve.
        let dir = PathBuf::from("/site/docs");
        let mut map = HashMap::new();
        map.insert(
            PathBuf::from("/site/docs/v1.0.mdx"),
            "/docs/v1.0/".to_string(),
        );
        let mut plugin = ResolveLinksPlugin::new(ResolveMarkdownLinksOptions {
            source_map: map,
            source_dir: Some(dir),
        });
        let mut root = root_with_link("v1.0/");
        plugin.visit(&mut root);
        assert_eq!(link_url(&root), "/docs/v1.0/");
    }

    #[test]
    fn dotted_dir_slug_resolves_index_mdx() {
        // `v1.0/` backed by `v1.0/index.mdx` resolved pre-#1004 via the
        // double-slash join quirk — pinned so the dir-style branch keeps it.
        let dir = PathBuf::from("/site/docs");
        let mut map = HashMap::new();
        map.insert(
            PathBuf::from("/site/docs/v1.0/index.mdx"),
            "/docs/v1.0/".to_string(),
        );
        let mut plugin = ResolveLinksPlugin::new(ResolveMarkdownLinksOptions {
            source_map: map,
            source_dir: Some(dir),
        });
        let mut root = root_with_link("v1.0/");
        plugin.visit(&mut root);
        assert_eq!(link_url(&root), "/docs/v1.0/");
    }

    #[test]
    fn dotted_name_without_slash_still_skipped() {
        // Extensionless `v1.0` (no trailing slash) keeps the pre-existing
        // non-md-extension boundary: the dotted last segment looks like a
        // file extension, so no candidates are probed.
        let dir = PathBuf::from("/site/docs");
        let mut map = HashMap::new();
        map.insert(
            PathBuf::from("/site/docs/v1.0.mdx"),
            "/docs/v1.0/".to_string(),
        );
        let mut plugin = ResolveLinksPlugin::new(ResolveMarkdownLinksOptions {
            source_map: map,
            source_dir: Some(dir),
        });
        let mut root = root_with_link("v1.0");
        plugin.visit(&mut root);
        assert_eq!(link_url(&root), "v1.0");
        assert!(plugin.take_broken_links().is_empty());
    }

    #[test]
    fn dot_slash_resolves_current_dir_index() {
        // `./` resolved to the current directory's index pre-#1004 (via
        // the `.//index.mdx` candidate) — the dir-style branch must keep
        // that working.
        let dir = PathBuf::from("/site/docs/guides");
        let mut map = HashMap::new();
        map.insert(
            PathBuf::from("/site/docs/guides/index.mdx"),
            "/docs/guides/".to_string(),
        );
        let mut plugin = ResolveLinksPlugin::new(ResolveMarkdownLinksOptions {
            source_map: map,
            source_dir: Some(dir),
        });
        let mut root = root_with_link("./");
        plugin.visit(&mut root);
        assert_eq!(link_url(&root), "/docs/guides/");
    }

    #[test]
    fn dot_dot_slash_resolves_parent_index() {
        // `../` resolved to the parent directory's index pre-#1004 — same
        // pre-existing behavior pin as `./`.
        let dir = PathBuf::from("/site/docs/guides");
        let mut map = HashMap::new();
        map.insert(PathBuf::from("/site/docs/index.mdx"), "/docs/".to_string());
        let mut plugin = ResolveLinksPlugin::new(ResolveMarkdownLinksOptions {
            source_map: map,
            source_dir: Some(dir),
        });
        let mut root = root_with_link("../");
        plugin.visit(&mut root);
        assert_eq!(link_url(&root), "/docs/");
    }

    #[test]
    fn root_slash_left_alone() {
        // A bare `/` strips to an empty path — nothing to probe. Guards
        // against the empty-name candidates (`.mdx`, `/index.mdx`)
        // accidentally matching a map entry.
        let dir = PathBuf::from("/site/docs");
        let mut map = HashMap::new();
        map.insert(PathBuf::from("/site/docs/index.mdx"), "/docs/".to_string());
        let mut plugin = ResolveLinksPlugin::new(ResolveMarkdownLinksOptions {
            source_map: map,
            source_dir: Some(dir),
        });
        let mut root = root_with_link("/");
        plugin.visit(&mut root);
        assert_eq!(link_url(&root), "/");
        assert!(plugin.take_broken_links().is_empty());
    }

    #[test]
    fn non_md_extension_left_alone() {
        // A link like "./image.png" is not extensionless — it must not be probed.
        let dir = PathBuf::from("/site/docs");
        let mut plugin = ResolveLinksPlugin::new(ResolveMarkdownLinksOptions {
            source_map: HashMap::new(),
            source_dir: Some(dir),
        });
        let mut root = root_with_link("./image.png");
        plugin.visit(&mut root);
        assert_eq!(link_url(&root), "./image.png");
    }

    // ---------- URL-space fallback for non-index pages (zfb#1030) ----------

    /// Plugin armed for the issue's repro shape: source file
    /// `/site/docs/section/article.mdx` rendering at
    /// `/docs/section/article/`.
    fn plugin_for_non_index_page(map: HashMap<PathBuf, String>) -> ResolveLinksPlugin {
        let mut plugin = ResolveLinksPlugin::new(ResolveMarkdownLinksOptions {
            source_map: map,
            source_dir: None,
        });
        plugin.set_source_file(PathBuf::from("/site/docs/section/article.mdx"));
        plugin
    }

    #[test]
    fn url_space_fallback_resolves_sibling_from_non_index_page() {
        // The zfb#1030 repro: `../other-article/` written against the
        // rendered URL `/docs/section/article/` names the sibling
        // `section/other-article.mdx`. File space resolves it one level
        // too high (`/site/docs/other-article.*` — absent), so the
        // URL-space fallback must find the sibling.
        let mut map = HashMap::new();
        map.insert(
            PathBuf::from("/site/docs/section/other-article.mdx"),
            "/docs/section/other-article/".to_string(),
        );
        let mut plugin = plugin_for_non_index_page(map);
        let mut root = root_with_link("../other-article/");
        plugin.visit(&mut root);
        assert_eq!(link_url(&root), "/docs/section/other-article/");
        assert!(plugin.take_broken_links().is_empty());
    }

    #[test]
    fn url_space_fallback_preserves_query_and_fragment() {
        let mut map = HashMap::new();
        map.insert(
            PathBuf::from("/site/docs/section/other-article.mdx"),
            "/docs/section/other-article/".to_string(),
        );
        let mut plugin = plugin_for_non_index_page(map);
        let mut root = root_with_link("../other-article/?x=1#h");
        plugin.visit(&mut root);
        assert_eq!(link_url(&root), "/docs/section/other-article/?x=1#h");
    }

    #[test]
    fn file_space_hit_wins_over_url_space_fallback() {
        // Precedence pin: when BOTH interpretations resolve, file space
        // wins (#1004 behavior is unchanged — the fallback only fires on
        // otherwise-broken links). `../target/` from
        // `section/article.mdx` is `/site/docs/target` in file space and
        // `/site/docs/section/target` in URL space.
        let mut map = HashMap::new();
        map.insert(
            PathBuf::from("/site/docs/target.mdx"),
            "/docs/target-file-space/".to_string(),
        );
        map.insert(
            PathBuf::from("/site/docs/section/target.mdx"),
            "/docs/section/target-url-space/".to_string(),
        );
        let mut plugin = plugin_for_non_index_page(map);
        let mut root = root_with_link("../target/");
        plugin.visit(&mut root);
        assert_eq!(link_url(&root), "/docs/target-file-space/");
    }

    #[test]
    fn index_page_gets_no_url_space_fallback() {
        // For `section/index.mdx` the route directory IS the file
        // directory — set_source_file must not arm the fallback, and the
        // miss stays a miss.
        let mut map = HashMap::new();
        map.insert(
            PathBuf::from("/site/docs/section/other-article.mdx"),
            "/docs/section/other-article/".to_string(),
        );
        let mut plugin = ResolveLinksPlugin::new(ResolveMarkdownLinksOptions {
            source_map: map,
            source_dir: None,
        });
        plugin.set_source_file(PathBuf::from("/site/docs/section/index.mdx"));
        // In URL space from `/docs/section/`, `../other-article/` would
        // name `/docs/other-article/` — NOT the sibling. The file-space
        // interpretation (already correct for index pages) misses, and no
        // fallback may kick in.
        let mut root = root_with_link("../other-article/");
        plugin.visit(&mut root);
        assert_eq!(link_url(&root), "../other-article/");
    }

    #[test]
    fn url_space_fallback_dot_slash_resolves_the_page_itself() {
        // `./` from URL `/docs/section/article/` names the page itself,
        // whose file-space shape is `section/article.mdx`. No
        // `section/index.*` exists in the map, so file space misses first
        // (precedence intact) and the fallback resolves.
        let mut map = HashMap::new();
        map.insert(
            PathBuf::from("/site/docs/section/article.mdx"),
            "/docs/section/article/".to_string(),
        );
        let mut plugin = plugin_for_non_index_page(map);
        let mut root = root_with_link("./");
        plugin.visit(&mut root);
        assert_eq!(link_url(&root), "/docs/section/article/");
    }

    #[test]
    fn url_space_fallback_parent_slash_resolves_section_page() {
        // `../` from URL `/docs/section/article/` names `/docs/section/`,
        // which maps back to `section.mdx` OR `section/index.mdx`. File
        // space probes `/site/docs/index.*` (absent here), then the
        // fallback probes both section shapes.
        let mut map = HashMap::new();
        map.insert(
            PathBuf::from("/site/docs/section/index.mdx"),
            "/docs/section/".to_string(),
        );
        let mut plugin = plugin_for_non_index_page(map);
        let mut root = root_with_link("../");
        plugin.visit(&mut root);
        assert_eq!(link_url(&root), "/docs/section/");
    }

    #[test]
    fn url_space_fallback_resolves_child_route() {
        // `child/` from URL `/docs/section/article/` names the child
        // route `/docs/section/article/child/`. File space reads it as a
        // sibling (`section/child.*` — absent), the fallback as
        // `section/article/child.*`.
        let mut map = HashMap::new();
        map.insert(
            PathBuf::from("/site/docs/section/article/child.mdx"),
            "/docs/section/article/child/".to_string(),
        );
        let mut plugin = plugin_for_non_index_page(map);
        let mut root = root_with_link("child/");
        plugin.visit(&mut root);
        assert_eq!(link_url(&root), "/docs/section/article/child/");
    }

    #[test]
    fn url_space_fallback_skips_site_absolute_hrefs() {
        // A leading `/` is site-absolute — it never resolves relative to
        // the page URL, so the fallback must not reinterpret it under the
        // route directory.
        let mut map = HashMap::new();
        map.insert(
            PathBuf::from("/site/docs/section/article/missing.mdx"),
            "/docs/section/article/missing/".to_string(),
        );
        let mut plugin = plugin_for_non_index_page(map);
        let mut root = root_with_link("/missing/");
        plugin.visit(&mut root);
        assert_eq!(link_url(&root), "/missing/");
    }

    #[test]
    fn url_space_fallback_resolves_dotted_slug() {
        // `../v1.0/` — append_extension must not eat the dotted slug the
        // way `Path::set_extension` would (`v1.0` → `v1.mdx`).
        let mut map = HashMap::new();
        map.insert(
            PathBuf::from("/site/docs/section/v1.0.mdx"),
            "/docs/section/v1.0/".to_string(),
        );
        let mut plugin = plugin_for_non_index_page(map);
        let mut root = root_with_link("../v1.0/");
        plugin.visit(&mut root);
        assert_eq!(link_url(&root), "/docs/section/v1.0/");
    }

    #[test]
    fn set_source_dir_disarms_url_space_fallback() {
        // State hygiene: a dir-only update (legacy path) must clear the
        // fallback armed by a previous file — otherwise the next file
        // resolves against the PREVIOUS page's route directory.
        let mut map = HashMap::new();
        map.insert(
            PathBuf::from("/site/docs/section/other-article.mdx"),
            "/docs/section/other-article/".to_string(),
        );
        let mut plugin = plugin_for_non_index_page(map);
        plugin.set_source_dir(PathBuf::from("/site/docs/section"));
        let mut root = root_with_link("../other-article/");
        plugin.visit(&mut root);
        assert_eq!(link_url(&root), "../other-article/");
    }

    #[test]
    fn url_space_fallback_climb_past_root_left_alone() {
        // A href that climbs past the filesystem root normalizes to a
        // base with no file name — nothing to probe, no panic, no rewrite.
        let mut plugin = plugin_for_non_index_page(HashMap::new());
        let mut root = root_with_link("../../../../../../../../x/");
        plugin.visit(&mut root);
        // Pops land at root then push `x` — file_name is Some("x"), probe
        // misses. The degenerate full-climb case:
        let mut root2 = root_with_link("../../../../../../../../");
        plugin.visit(&mut root2);
        assert_eq!(link_url(&root2), "../../../../../../../../");
        assert_eq!(link_url(&root), "../../../../../../../../x/");
    }
}
