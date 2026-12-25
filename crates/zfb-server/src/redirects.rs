//! `_redirects` engine — the Cloudflare Workers Static Assets subset
//! (issue #1543 / epic #1541 Preview Parity).
//!
//! `zfb` follows the documented `_redirects` file format so a project's
//! redirect/rewrite rules behave the same in `zfb dev`, `zfb preview`,
//! and the deployed Cloudflare Worker. Spec reference:
//! <https://developers.cloudflare.com/workers/static-assets/redirects/>.
//!
//! ## Grammar (one rule per non-comment, non-blank line)
//!
//! ```text
//! /source /target [status]
//! ```
//!
//! - Lines starting with `#` and blank lines are skipped.
//! - `source` may contain a single splat (`*`) segment, which greedily
//!   captures the matched path portion (including any `/`) for use in
//!   `target` as `:splat`. Only one splat per rule is allowed.
//! - `source` may contain `:name` placeholder segments
//!   (`:[A-Za-z]\w*`), each capturing exactly one path segment for use
//!   in `target` as `:name`.
//! - `status` is optional and defaults to **302**. Allowed values are
//!   301/302/303/307/308 (redirect) and 200 (rewrite/proxy — serve
//!   `target` without changing the client-visible URL).
//! - A malformed line (wrong token count, unparsable/disallowed status,
//!   a source not starting with `/`, more than one splat, an invalid
//!   placeholder name, or a `200` rule whose target is an external
//!   URL — proxying only supports relative targets) is logged via
//!   a stderr warning and skipped. [`Redirects::parse`] never fails —
//!   a broken `_redirects` file must never take the server down.
//!
//! ## Matching contract
//!
//! - **First-match-wins**: rules are tried in file order; the first
//!   rule whose `source` matches the request path wins.
//! - **Single rule application per request — no chaining.** A `200`
//!   rewrite resolves its target once; [`Redirects::match_request`]
//!   does not recursively re-match the rewritten path against the rule
//!   set, and callers must not do so either (this mirrors Cloudflare's
//!   documented behaviour: "Only the first redirect in your file will
//!   apply").
//! - **Method gating**: only `GET`/`HEAD` requests are evaluated.
//!   zfb-specific decision (issue #1543) — a deployed Worker with
//!   static assets only ever probes the asset layer (and therefore the
//!   `_redirects` rules) for GET/HEAD, so other methods bypass
//!   evaluation entirely rather than matching an asset-shaped rule by
//!   accident.
//! - **Trailing slash is significant.** Matching is exact per path
//!   segment (including the empty trailing segment a trailing `/`
//!   produces), so `/old` and `/old/` are distinct sources unless the
//!   rule uses a splat.
//! - **Query string** on the incoming request is preserved on
//!   redirects (appended to `target` after substitution); rewrites
//!   ignore it since the client-visible URL never changes.

use std::sync::{Arc, RwLock};

/// One parsed `_redirects` rule.
#[derive(Debug, Clone)]
struct Rule {
    source: Vec<SourceSegment>,
    /// Raw target string with `:name` / `:splat` tokens, substituted at
    /// match time (a rule with no matching request never needs this
    /// work done).
    target: String,
    status: u16,
    is_rewrite: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SourceSegment {
    Literal(String),
    Placeholder(String),
    Splat,
}

/// Outcome of a successful [`Redirects::match_request`] call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RedirectOutcome {
    /// A 301/302/303/307/308 redirect. `location` is the fully
    /// substituted target with the request's query string appended
    /// (Cloudflare spec: query string is preserved on redirects).
    Redirect { status: u16, location: String },
    /// A `200` rewrite: serve the asset at `target` instead of the
    /// requested path, without changing the client-visible URL or
    /// status. Resolved once — see the module docs' "no chaining"
    /// contract.
    Rewrite { target: String },
}

/// A parsed, ready-to-match `_redirects` file.
///
/// Cheap to clone (the rule list is behind an [`Arc`]) so later
/// dev/preview integration can hand a shared handle to request
/// handlers without re-parsing per request.
#[derive(Debug, Clone, Default)]
pub struct Redirects {
    rules: Arc<Vec<Rule>>,
}

/// Shared live handle to the currently active `_redirects` ruleset
/// (issue #1546, dev integration).
///
/// Mirrors [`crate::ssr::SsrRoutesHandle`] / [`crate::render_hook::RenderOnRequestHandle`]:
/// a synchronous [`RwLock`] is correct here because every read is a
/// cheap `.clone()` (the rule `Vec` is behind an `Arc`) released
/// before any `await`, and the only writer is the dev file-watcher's
/// reload callback. `zfb dev` seeds this at boot by parsing
/// `public/_redirects` (an empty [`Redirects`] when the file is
/// missing or unreadable — [`Redirects::parse`] never fails) and
/// swaps it in place on every create/edit/delete the targeted watcher
/// observes, so rule changes take effect without a dev-server restart
/// or a full rebuild.
pub type RedirectsHandle = Arc<RwLock<Redirects>>;

impl Redirects {
    /// Parse `_redirects` file contents. Never fails — malformed lines
    /// are logged and skipped; see the module docs for exactly what
    /// counts as malformed.
    pub fn parse(input: &str) -> Self {
        let mut rules = Vec::new();
        // R10 (#5277): a leading BOM made the first rule never match.
        let input = zfb_types::text::strip_bom(input);
        for (idx, raw_line) in input.lines().enumerate() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            match parse_rule(line) {
                Some(rule) => rules.push(rule),
                None => {
                    // Plain stderr: the `zfb` binary installs no tracing
                    // subscriber, and the docs promise this warning.
                    zfb_types::eprintln!(
                        "zfb: warning: _redirects:{}: skipping malformed line: {}",
                        idx + 1,
                        raw_line.trim()
                    );
                }
            }
        }
        Self {
            rules: Arc::new(rules),
        }
    }

    /// `true` when no rules were parsed (missing file, empty file, or
    /// every line was malformed/comment/blank).
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// Number of successfully parsed rules.
    pub fn len(&self) -> usize {
        self.rules.len()
    }

    /// Raw `target` strings of every `200` rewrite rule, in file order
    /// (issue #2003).
    ///
    /// "Raw" means exactly as authored: `:name` / `:splat` tokens are
    /// NOT substituted (there is no request to capture from) and the
    /// query string, if any, is still attached. Callers that want the
    /// concrete, normalized pre-warmable subset should use
    /// [`crate::rewrite_prewarm::prewarm_rewrite_targets`] rather than
    /// filtering this list themselves.
    ///
    /// Non-200 rules (301/302/303/307/308) are excluded — a redirect
    /// hands the browser a new URL, which then goes through the normal
    /// request path, so it has nothing to pre-warm.
    pub(crate) fn rewrite_targets(&self) -> Vec<RawRewriteTarget<'_>> {
        self.rules
            .iter()
            .filter(|r| r.is_rewrite)
            .map(|r| RawRewriteTarget {
                target: r.target.as_str(),
                is_concrete: !r.target_has_resolvable_token(),
            })
            .collect()
    }

    /// Match `path` (the raw request path as sent, leading `/`, no query
    /// string; R14: segments are compared in normal form, and captured
    /// values stay encoded in the target) plus an optional raw
    /// `query` (no leading `?`) against the rule set for an incoming
    /// `method`. Returns `None` when no rule matches, or immediately
    /// when `method` is not `GET`/`HEAD` (see the module docs' method
    /// gating rule).
    pub fn match_request(
        &self,
        path: &str,
        query: Option<&str>,
        method: &str,
    ) -> Option<RedirectOutcome> {
        if !method.eq_ignore_ascii_case("GET") && !method.eq_ignore_ascii_case("HEAD") {
            return None;
        }
        let normalized: Vec<String> = split_path(path)
            .into_iter()
            .map(normalize_segment)
            .collect();
        let url_segments: Vec<&str> = normalized.iter().map(String::as_str).collect();
        self.rules
            .iter()
            .find_map(|rule| rule.try_match(&url_segments, query))
    }
}

/// One `200` rewrite rule's target as authored, plus whether it names a
/// single concrete route (issue #2003).
///
/// See [`Redirects::rewrite_targets`].
pub(crate) struct RawRewriteTarget<'a> {
    pub(crate) target: &'a str,
    /// `false` when the target still carries a `:name` / `:splat` token
    /// that THIS rule would substitute per-request — i.e. the target is
    /// a family of routes, not one.
    pub(crate) is_concrete: bool,
}

/// Captures produced by a successful [`match_segments`] call: named
/// placeholder values plus an optional splat capture (`None` when the
/// rule's source has no splat segment).
struct Captures {
    placeholders: Vec<(String, String)>,
    splat: Option<String>,
}

impl Rule {
    /// Attempt to match `url_segments` against this rule's source.
    /// Returns the finished [`RedirectOutcome`] (with substitution and
    /// query-string handling already applied) on a hit.
    fn try_match(&self, url_segments: &[&str], query: Option<&str>) -> Option<RedirectOutcome> {
        let captures = match_segments(&self.source, url_segments)?;
        let substituted = substitute_target(
            &self.target,
            &captures.placeholders,
            captures.splat.as_deref(),
        );
        Some(if self.is_rewrite {
            RedirectOutcome::Rewrite {
                target: encode_location(&substituted),
            }
        } else {
            let location = match query.filter(|q| !q.is_empty()) {
                Some(q) => append_query(&substituted, q),
                None => substituted,
            };
            let location = encode_location(&location);
            RedirectOutcome::Redirect {
                status: self.status,
                location,
            }
        })
    }

    /// `true` when this rule's target contains at least one token that
    /// [`substitute_target`] would actually REPLACE for a matching
    /// request — `:splat` when the source has a splat segment, or
    /// `:name` for a placeholder this rule's source declares.
    ///
    /// Issue #2003: this is the concreteness test for pre-warming. It is
    /// deliberately keyed on *resolvable* tokens rather than "does the
    /// target contain a colon", because `substitute_target` leaves an
    /// unmatched token as literal text — so `/docs/:8080/index` under a
    /// splat-free, placeholder-free rule really is one concrete path and
    /// must not be skipped. The lexer below is the same one
    /// `substitute_target` uses (`:` followed by one or more
    /// `[A-Za-z0-9_]`); keep the two in step.
    ///
    /// Only the PATH portion is scanned. Pre-warming discards the query
    /// string (it is not part of a page-cache / filesystem lookup), so a
    /// rule like `/:id /fallback?from=:id 200` serves the single concrete
    /// path `/fallback` for every request — a token that survives only in
    /// the discarded query must not disqualify it.
    fn target_has_resolvable_token(&self) -> bool {
        let has_splat = self.source.contains(&SourceSegment::Splat);
        let path = self
            .target
            .split_once('?')
            .map(|(path, _)| path)
            .unwrap_or(&self.target);
        let chars: Vec<char> = path.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            if chars[i] == ':' {
                let start = i + 1;
                let mut j = start;
                while j < chars.len() && (chars[j] == '_' || chars[j].is_ascii_alphanumeric()) {
                    j += 1;
                }
                if j > start {
                    let name: String = chars[start..j].iter().collect();
                    let resolvable = if name == "splat" {
                        has_splat
                    } else {
                        self.source
                            .iter()
                            .any(|s| matches!(s, SourceSegment::Placeholder(p) if *p == name))
                    };
                    if resolvable {
                        return true;
                    }
                    i = j;
                    continue;
                }
            }
            i += 1;
        }
        false
    }
}

/// Split a request path into segments the same way [`parse_source`]
/// splits a rule's source, so a trailing slash produces a trailing
/// empty segment on both sides (this is what makes `/old` vs `/old/`
/// distinct — see the module docs).
fn split_path(path: &str) -> Vec<&str> {
    path.strip_prefix('/').unwrap_or(path).split('/').collect()
}

/// Match `source` segments against `url_segments`. `source` contains at
/// most one [`SourceSegment::Splat`] (enforced at parse time); when
/// present it greedily captures every URL segment between the fixed
/// prefix and suffix (so a splat may appear anywhere, not only at the
/// end, even though the common case is trailing). Returns the captured
/// placeholders and the splat capture (`None` when the rule has no
/// splat) on a match.
fn match_segments(source: &[SourceSegment], url_segments: &[&str]) -> Option<Captures> {
    let mut placeholders = Vec::new();
    if let Some(splat_idx) = source.iter().position(|s| *s == SourceSegment::Splat) {
        let prefix = &source[..splat_idx];
        let suffix = &source[splat_idx + 1..];
        // `+ 1`: the splat itself must consume at least one segment
        // (possibly empty), because the pattern's own `/` on either
        // side of `*` has to line up with a real `/` in the request.
        // Without this, a bare `/blog` (no trailing slash at all)
        // would wrongly match `/blog/*` via a zero-segment capture.
        if url_segments.len() < prefix.len() + suffix.len() + 1 {
            return None;
        }
        let suffix_start = url_segments.len() - suffix.len();
        match_fixed_segments(prefix, &url_segments[..prefix.len()], &mut placeholders)?;
        match_fixed_segments(suffix, &url_segments[suffix_start..], &mut placeholders)?;
        let splat = url_segments[prefix.len()..suffix_start].join("/");
        Some(Captures {
            placeholders,
            splat: Some(splat),
        })
    } else {
        if source.len() != url_segments.len() {
            return None;
        }
        match_fixed_segments(source, url_segments, &mut placeholders)?;
        Some(Captures {
            placeholders,
            splat: None,
        })
    }
}

/// Match a splat-free run of source segments 1:1 against the same
/// number of URL segments, appending any placeholder captures to
/// `out`. Caller guarantees equal lengths.
fn match_fixed_segments(
    source: &[SourceSegment],
    url_segments: &[&str],
    out: &mut Vec<(String, String)>,
) -> Option<()> {
    for (seg, url_seg) in source.iter().zip(url_segments.iter()) {
        match seg {
            SourceSegment::Literal(lit) => {
                if lit != url_seg {
                    return None;
                }
            }
            SourceSegment::Placeholder(name) => out.push((name.clone(), (*url_seg).to_string())),
            SourceSegment::Splat => unreachable!("splat handled by the caller"),
        }
    }
    Some(())
}

/// Replace `:name` tokens in `target` with their captured values.
/// `:splat` is only substituted when the rule actually had a splat
/// segment; an unknown or unmatched token is left as literal text
/// (e.g. a target that legitimately contains a bare `:` with no
/// corresponding capture).
fn substitute_target(
    target: &str,
    placeholders: &[(String, String)],
    splat: Option<&str>,
) -> String {
    let chars: Vec<char> = target.chars().collect();
    let mut out = String::with_capacity(target.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == ':' {
            let start = i + 1;
            let mut j = start;
            while j < chars.len() && (chars[j] == '_' || chars[j].is_ascii_alphanumeric()) {
                j += 1;
            }
            if j > start {
                let name: String = chars[start..j].iter().collect();
                let replacement = if name == "splat" {
                    splat
                } else {
                    placeholders
                        .iter()
                        .find(|(n, _)| *n == name)
                        .map(|(_, v)| v.as_str())
                };
                match replacement {
                    Some(v) => out.push_str(v),
                    None => {
                        out.push(':');
                        out.push_str(&name);
                    }
                }
                i = j;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Append the request's (already-substituted) query string to a
/// redirect target, inserting before any fragment. Merges with `&`
/// when the target already carries its own query string.
fn append_query(location: &str, query: &str) -> String {
    let (before_fragment, fragment) = match location.split_once('#') {
        Some((b, f)) => (b, Some(f)),
        None => (location, None),
    };
    let sep = if before_fragment.contains('?') {
        '&'
    } else {
        '?'
    };
    let mut out = format!("{before_fragment}{sep}{query}");
    if let Some(f) = fragment {
        out.push('#');
        out.push_str(f);
    }
    out
}

/// Parse one non-blank, non-comment `_redirects` line into a [`Rule`].
/// `None` means the line is malformed and must be skipped (with a
/// warning logged by the caller).
fn parse_rule(line: &str) -> Option<Rule> {
    let mut tokens = line.split_whitespace();
    let source_str = tokens.next()?;
    let target_str = tokens.next()?;
    let status_tok = tokens.next();
    if tokens.next().is_some() {
        // Cloudflare spec: "Only one redirect can be defined per line
        // and must follow this format, otherwise it will be ignored."
        return None;
    }
    let status: u16 = match status_tok {
        Some(tok) => {
            let parsed: u16 = tok.parse().ok()?;
            if !matches!(parsed, 200 | 301 | 302 | 303 | 307 | 308) {
                return None;
            }
            parsed
        }
        None => 302,
    };
    if !source_str.starts_with('/') {
        return None;
    }
    let is_rewrite = status == 200;
    if is_rewrite && is_external_target(target_str) {
        // Cloudflare spec: "Proxying will only support relative URLs
        // on your site. You cannot proxy external domains."
        return None;
    }
    let source = parse_source(source_str)?;
    Some(Rule {
        source,
        target: target_str.to_string(),
        status,
        is_rewrite,
    })
}

/// Split a rule's `source` into matchable segments. `None` when the
/// source contains more than one splat or an invalid placeholder name.
fn parse_source(source: &str) -> Option<Vec<SourceSegment>> {
    let trimmed = source.strip_prefix('/').unwrap_or(source);
    let mut segments = Vec::new();
    let mut splat_seen = false;
    for seg in trimmed.split('/') {
        if seg == "*" {
            if splat_seen {
                // Cloudflare spec: "You may only include a single
                // splat in the URL."
                return None;
            }
            splat_seen = true;
            segments.push(SourceSegment::Splat);
        } else if let Some(name) = seg.strip_prefix(':') {
            if !is_valid_placeholder_name(name) {
                return None;
            }
            segments.push(SourceSegment::Placeholder(name.to_string()));
        } else {
            // R14 (#5278): segments are compared in one normal form, so
            // a source written `/古` or `/%E5%8F%A4` matches either request.
            segments.push(SourceSegment::Literal(normalize_segment(seg)));
        }
    }
    Some(segments)
}

/// Bytes a path segment may carry raw: RFC 3986 unreserved and the
/// sub-delimiters, `:` and `@`. Everything else is percent-encoded.
const SEGMENT_KEEP: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~')
    .remove(b'!')
    .remove(b'$')
    .remove(b'&')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')')
    .remove(b'*')
    .remove(b'+')
    .remove(b',')
    .remove(b';')
    .remove(b'=')
    .remove(b':')
    .remove(b'@');

/// One path segment in normal form (R14, #5278): decoded once, then encoded
/// with [`SEGMENT_KEEP`]. `古`, `%E5%8F%A4` and `%e5%8f%a4` meet; an escaped
/// `/`, `?`, `#` or `%` stays escaped, so a captured value can never add a
/// path separator, a query or a fragment to a redirect target.
fn normalize_segment(raw: &str) -> String {
    let bytes: Vec<u8> = percent_encoding::percent_decode_str(raw).collect();
    percent_encoding::percent_encode(&bytes, SEGMENT_KEEP).to_string()
}

/// Make a redirect target safe for a `Location` header (R14, #5278):
/// percent-encode non-ASCII text, spaces, controls and the characters URLs
/// never carry raw, and a `%` that does not start an escape. Existing
/// `%XX` escapes and the URL delimiters stay as written. The host of an
/// absolute URL is left alone.
pub fn encode_location(location: &str) -> String {
    let (authority, rest) = match absolute_url_scheme_end(location) {
        Some(scheme_end) => {
            let after = scheme_end + 3;
            let path_start = location[after..]
                .find(['/', '?', '#'])
                .map_or(location.len(), |i| after + i);
            location.split_at(path_start)
        }
        None => ("", location),
    };
    let mut out = String::with_capacity(location.len());
    out.push_str(authority);
    let bytes = rest.as_bytes();
    for (i, &byte) in bytes.iter().enumerate() {
        let is_escape = byte == b'%'
            && bytes.get(i + 1).is_some_and(u8::is_ascii_hexdigit)
            && bytes.get(i + 2).is_some_and(u8::is_ascii_hexdigit);
        let keep = is_escape
            || (byte.is_ascii_graphic()
                && !matches!(
                    byte,
                    b'%' | b'"' | b'<' | b'>' | b'\\' | b'^' | b'`' | b'{' | b'|' | b'}'
                ));
        if keep {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The index of `://` when `location` starts with a URL scheme (a letter,
/// then letters, digits, `+`, `-` or `.`), else `None`.
fn absolute_url_scheme_end(location: &str) -> Option<usize> {
    let end = location.find("://")?;
    let scheme = &location[..end];
    let mut chars = scheme.chars();
    let starts_with_letter = chars.next().is_some_and(|c| c.is_ascii_alphabetic());
    (starts_with_letter && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')))
        .then_some(end)
}

/// Cloudflare spec: placeholder names must match `:[A-Za-z]\w*`.
fn is_valid_placeholder_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// `true` when `target` starts with a URL scheme (`scheme:`) or is
/// protocol-relative (`//host/path`), i.e. is an absolute/external URL
/// rather than a same-site relative path.
///
/// A same-site relative target starts with a single `/` followed by a
/// path segment, never by a second `/` — so the `//` check cannot
/// misclassify placeholder-bearing relative targets like `/:lang/about`.
pub(crate) fn is_external_target(target: &str) -> bool {
    if target.starts_with("//") {
        return true;
    }
    let mut chars = target.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() => {}
        _ => return false,
    }
    for c in chars {
        if c == ':' {
            return true;
        }
        if !(c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.') {
            return false;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(path: &str) -> (&str, Option<&str>, &str) {
        (path, None, "GET")
    }

    // --- exact-source match --------------------------------------------

    #[test]
    fn exact_source_matches_only_that_path() {
        let r = Redirects::parse("/about /about-us 301\n");
        assert_eq!(
            r.match_request("/about", None, "GET"),
            Some(RedirectOutcome::Redirect {
                status: 301,
                location: "/about-us".to_string(),
            })
        );
        assert_eq!(r.match_request("/about-us", None, "GET"), None);
        assert_eq!(r.match_request("/about/extra", None, "GET"), None);
    }

    // --- trailing-slash handling ----------------------------------------

    #[test]
    fn trailing_slash_is_a_distinct_source() {
        let r = Redirects::parse("/old /new 301\n/old/ /new-slash 301\n");
        let (p, q, m) = get("/old");
        assert_eq!(
            r.match_request(p, q, m),
            Some(RedirectOutcome::Redirect {
                status: 301,
                location: "/new".to_string(),
            })
        );
        assert_eq!(
            r.match_request("/old/", None, "GET"),
            Some(RedirectOutcome::Redirect {
                status: 301,
                location: "/new-slash".to_string(),
            })
        );
    }

    // --- splat capture / substitution ------------------------------------

    #[test]
    fn splat_captures_full_remaining_path_and_substitutes() {
        let r = Redirects::parse("/blog/* /news/:splat 301\n");
        assert_eq!(
            r.match_request("/blog/2024/07/hello", None, "GET"),
            Some(RedirectOutcome::Redirect {
                status: 301,
                location: "/news/2024/07/hello".to_string(),
            })
        );
        // The `/blog` prefix itself, with nothing after it, still needs
        // a (possibly empty) segment to satisfy the splat.
        assert_eq!(
            r.match_request("/blog/", None, "GET"),
            Some(RedirectOutcome::Redirect {
                status: 301,
                location: "/news/".to_string(),
            })
        );
        // A bare `/blog` with no trailing slash at all has no `/` for
        // the splat to line up with — must NOT match.
        assert_eq!(r.match_request("/blog", None, "GET"), None);
        assert_eq!(r.match_request("/other/path", None, "GET"), None);
    }

    #[test]
    fn bare_splat_is_a_catch_all_including_root() {
        // Common SPA-fallback shape: `/* /index.html 200`.
        let r = Redirects::parse("/* /index.html 200\n");
        for path in ["/", "/foo", "/foo/bar/baz"] {
            assert_eq!(
                r.match_request(path, None, "GET"),
                Some(RedirectOutcome::Rewrite {
                    target: "/index.html".to_string(),
                }),
                "path {path} must be caught by the bare splat",
            );
        }
    }

    // --- placeholder capture / substitution -------------------------------

    #[test]
    fn placeholder_captures_one_segment_and_substitutes() {
        let r = Redirects::parse("/blog/:slug /articles/:slug 301\n");
        assert_eq!(
            r.match_request("/blog/hello-world", None, "GET"),
            Some(RedirectOutcome::Redirect {
                status: 301,
                location: "/articles/hello-world".to_string(),
            })
        );
        // A placeholder matches exactly one segment — extra segments
        // (or missing ones) don't match.
        assert_eq!(r.match_request("/blog/hello/world", None, "GET"), None);
        assert_eq!(r.match_request("/blog", None, "GET"), None);
    }

    #[test]
    fn multiple_placeholders_all_substitute() {
        let r = Redirects::parse("/:lang/about /about?lang=:lang 302\n");
        assert_eq!(
            r.match_request("/fr/about", None, "GET"),
            Some(RedirectOutcome::Redirect {
                status: 302,
                location: "/about?lang=fr".to_string(),
            })
        );
    }

    // --- status parsing incl. default 302 ---------------------------------

    #[test]
    fn status_defaults_to_302_when_omitted() {
        let r = Redirects::parse("/a /b\n");
        assert_eq!(
            r.match_request("/a", None, "GET"),
            Some(RedirectOutcome::Redirect {
                status: 302,
                location: "/b".to_string(),
            })
        );
    }

    #[test]
    fn all_documented_statuses_parse() {
        for status in [301u16, 302, 303, 307, 308] {
            let r = Redirects::parse(&format!("/a /b {status}\n"));
            assert_eq!(
                r.match_request("/a", None, "GET"),
                Some(RedirectOutcome::Redirect {
                    status,
                    location: "/b".to_string(),
                }),
                "status {status} must parse and round-trip",
            );
        }
    }

    // --- 200-rewrite marker -------------------------------------------------

    #[test]
    fn status_200_produces_a_rewrite_outcome() {
        let r = Redirects::parse("/api/* /api-handler 200\n");
        assert_eq!(
            r.match_request("/api/anything", None, "GET"),
            Some(RedirectOutcome::Rewrite {
                target: "/api-handler".to_string(),
            })
        );
    }

    // --- external targets ---------------------------------------------------

    #[test]
    fn external_target_is_allowed_for_redirects() {
        let r = Redirects::parse("/old https://example.com/new 301\n");
        assert_eq!(
            r.match_request("/old", None, "GET"),
            Some(RedirectOutcome::Redirect {
                status: 301,
                location: "https://example.com/new".to_string(),
            })
        );
    }

    #[test]
    fn external_target_is_rejected_for_200_rewrites() {
        let r = Redirects::parse("/old https://example.com/new 200\n");
        assert!(r.is_empty(), "external 200-rewrite rule must be skipped");
        assert_eq!(r.match_request("/old", None, "GET"), None);
    }

    #[test]
    fn protocol_relative_target_is_allowed_for_redirects() {
        let r = Redirects::parse("/old //example.com/new 301\n");
        assert_eq!(
            r.match_request("/old", None, "GET"),
            Some(RedirectOutcome::Redirect {
                status: 301,
                location: "//example.com/new".to_string(),
            })
        );
    }

    #[test]
    fn protocol_relative_target_is_rejected_for_200_rewrites() {
        let r = Redirects::parse("/old //example.com/new 200\n");
        assert!(
            r.is_empty(),
            "protocol-relative 200-rewrite rule must be skipped"
        );
        assert_eq!(r.match_request("/old", None, "GET"), None);
    }

    // --- query-string preservation on redirects ----------------------------

    #[test]
    fn query_string_is_preserved_on_redirect() {
        let r = Redirects::parse("/old /new 301\n");
        assert_eq!(
            r.match_request("/old", Some("a=1&b=2"), "GET"),
            Some(RedirectOutcome::Redirect {
                status: 301,
                location: "/new?a=1&b=2".to_string(),
            })
        );
    }

    #[test]
    fn query_string_merges_with_targets_own_query() {
        let r = Redirects::parse("/old /new?x=1 301\n");
        assert_eq!(
            r.match_request("/old", Some("a=1"), "GET"),
            Some(RedirectOutcome::Redirect {
                status: 301,
                location: "/new?x=1&a=1".to_string(),
            })
        );
    }

    #[test]
    fn query_string_is_not_appended_for_rewrites() {
        let r = Redirects::parse("/old /new 200\n");
        assert_eq!(
            r.match_request("/old", Some("a=1"), "GET"),
            Some(RedirectOutcome::Rewrite {
                target: "/new".to_string(),
            })
        );
    }

    // --- malformed-line tolerance --------------------------------------------

    #[test]
    fn malformed_lines_are_skipped_not_fatal() {
        let input = "\
# a comment

/only-one-token
/bad-status /target 999
no-leading-slash /target 301
/double-splat/*/* /target 301
/bad-placeholder/:1abc /target 301
/proxy-external https://example.com 200
/good /target 301
";
        let r = Redirects::parse(input);
        assert_eq!(r.len(), 1, "only the single well-formed rule survives");
        assert_eq!(
            r.match_request("/good", None, "GET"),
            Some(RedirectOutcome::Redirect {
                status: 301,
                location: "/target".to_string(),
            })
        );
    }

    #[test]
    fn fully_garbage_input_never_panics_and_yields_empty() {
        let r = Redirects::parse("not a redirects file\nat all\n\n\n# just comments\n");
        assert!(r.is_empty());
        assert_eq!(r.match_request("/anything", None, "GET"), None);
    }

    // --- first-match-wins -----------------------------------------------------

    #[test]
    fn first_matching_rule_wins() {
        let r = Redirects::parse("/a /first 301\n/a /second 302\n");
        assert_eq!(
            r.match_request("/a", None, "GET"),
            Some(RedirectOutcome::Redirect {
                status: 301,
                location: "/first".to_string(),
            })
        );
    }

    #[test]
    fn rewrite_does_not_chain_into_a_later_matching_rule() {
        // Rule A rewrites /a -> /b; rule B would redirect /b if it were
        // ever looked up again. match_request must resolve /a via rule
        // A only, in one pass — never auto-chaining into rule B.
        let r = Redirects::parse("/a /b 200\n/b /c 301\n");
        assert_eq!(
            r.match_request("/a", None, "GET"),
            Some(RedirectOutcome::Rewrite {
                target: "/b".to_string(),
            })
        );
    }

    // --- method gating ----------------------------------------------------

    #[test]
    fn only_get_and_head_are_evaluated() {
        let r = Redirects::parse("/a /b 301\n");
        assert_eq!(
            r.match_request("/a", None, "GET"),
            Some(RedirectOutcome::Redirect {
                status: 301,
                location: "/b".to_string(),
            })
        );
        assert_eq!(
            r.match_request("/a", None, "HEAD"),
            Some(RedirectOutcome::Redirect {
                status: 301,
                location: "/b".to_string(),
            })
        );
        assert_eq!(r.match_request("/a", None, "POST"), None);
        assert_eq!(r.match_request("/a", None, "PUT"), None);
        assert_eq!(r.match_request("/a", None, "DELETE"), None);
    }

    // --- misc ---------------------------------------------------------------

    #[test]
    fn empty_input_yields_empty_rule_set() {
        let r = Redirects::parse("");
        assert!(r.is_empty());
        assert_eq!(r.len(), 0);
    }

    #[test]
    fn root_source_matches_root_path_only() {
        let r = Redirects::parse("/ /home 301\n");
        assert_eq!(
            r.match_request("/", None, "GET"),
            Some(RedirectOutcome::Redirect {
                status: 301,
                location: "/home".to_string(),
            })
        );
        assert_eq!(r.match_request("/foo", None, "GET"), None);
    }

    #[test]
    fn a_leading_bom_does_not_hide_the_first_rule() {
        let redirects = Redirects::parse("\u{feff}/old /new 301\n");
        assert!(redirects.match_request("/old", None, "GET").is_some());
    }

    fn location(redirects: &Redirects, path: &str, query: Option<&str>) -> Option<String> {
        match redirects.match_request(path, query, "GET")? {
            RedirectOutcome::Redirect { location, .. } => Some(location),
            RedirectOutcome::Rewrite { .. } => None,
        }
    }

    /// R14 (#5278): zfb 10.1.0 dev sent `Location: /` for these, matched the
    /// encoded source never, and put a raw space in the header.
    #[test]
    fn japanese_and_percent_encoded_paths_match_decoded_and_redirect_encoded() {
        let redirects =
            Redirects::parse("/古い /新しい 301\n/v1/* /v2/:splat 301\n/%E5%8F%A4 /moved 301\n");
        assert_eq!(
            location(&redirects, "/古い", None).as_deref(),
            Some("/%E6%96%B0%E3%81%97%E3%81%84")
        );
        assert_eq!(
            location(&redirects, "/v1/日本", None).as_deref(),
            Some("/v2/%E6%97%A5%E6%9C%AC")
        );
        assert_eq!(
            location(&redirects, "/v1/a%20b", Some("q=%20x")).as_deref(),
            Some("/v2/a%20b?q=%20x")
        );
        assert_eq!(location(&redirects, "/古", None).as_deref(), Some("/moved"));
        assert_eq!(
            location(&redirects, "/%E5%8F%A4%E3%81%84", None).as_deref(),
            Some("/%E6%96%B0%E3%81%97%E3%81%84")
        );
    }

    /// Captured values are decoded only to compare: an escaped `?`, `#`,
    /// `%` or `/` stays escaped in the target, so it cannot start a query,
    /// a fragment, a double escape or a protocol-relative URL.
    #[test]
    fn captured_values_keep_their_escapes() {
        let redirects =
            Redirects::parse("/v1/* /v2/:splat 301\n/x/* /:splat 301\n/p/:id /q/:id 301\n");
        for (request, query, expected) in [
            ("/v1/a%3Fb", None, "/v2/a%3Fb"),
            ("/v1/a%23b", None, "/v2/a%23b"),
            ("/v1/100%2525", None, "/v2/100%2525"),
            ("/v1/a/b", None, "/v2/a/b"),
            ("/x/%2Fevil.test", None, "/%2Fevil.test"),
            ("/p/a%2Fb", None, "/q/a%2Fb"),
            (
                "/v1/%E6%97%A5%E6%9C%AC",
                Some("u=https://x.test/a"),
                "/v2/%E6%97%A5%E6%9C%AC?u=https://x.test/a",
            ),
        ] {
            assert_eq!(
                location(&redirects, request, query).as_deref(),
                Some(expected),
                "{request}"
            );
        }
        let rewrite = Redirects::parse("/r/* /s/:splat 200\n");
        match rewrite.match_request("/r/a%3Fb%20c/%E6%97%A5", None, "GET") {
            Some(RedirectOutcome::Rewrite { target }) => {
                assert_eq!(target, "/s/a%3Fb%20c/%E6%97%A5");
            }
            other => panic!("expected a rewrite, got {other:?}"),
        }
    }

    #[test]
    fn encode_location_keeps_escapes_delimiters_and_the_host() {
        assert_eq!(
            encode_location("/a?u=https://x.test/日"),
            "/a?u=https://x.test/%E6%97%A5"
        );
        assert_eq!(encode_location("/a%20b/c?x=1&y=2#f"), "/a%20b/c?x=1&y=2#f");
        assert_eq!(encode_location("/100%"), "/100%25");
        assert_eq!(encode_location("/a\"b<c>"), "/a%22b%3Cc%3E");
        assert_eq!(
            encode_location("https://example.com/日本?q=日"),
            "https://example.com/%E6%97%A5%E6%9C%AC?q=%E6%97%A5"
        );
        assert_eq!(
            encode_location("https://example.com"),
            "https://example.com"
        );
    }
}
