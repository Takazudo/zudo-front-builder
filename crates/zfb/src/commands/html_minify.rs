//! Conservative HTML minification helper for production build output.
//!
//! This module intentionally exposes only a narrow "minify this rendered
//! HTML" API. Build/config wiring can decide whether to call it; callers
//! should not thread through the upstream option matrix.

use minify_html::{minify, Cfg};

use super::{html_attr_shield, mermaid_preserve};

/// The result of [`minify_rendered_html`]: the bytes to write, and why the
/// page was left unminified when it was.
pub(crate) struct MinifiedHtml {
    pub(crate) bytes: Vec<u8>,
    pub(crate) fallback: Option<MinifyFallback>,
}

/// Why a page was written with its original bytes instead of minified ones.
/// Each case is reported, so that nobody loses minification without noticing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MinifyFallback {
    /// Unresolvable markup in a page that carries mermaid content.
    UnresolvedMermaidMarkup,
    /// A mermaid body could not be put back after minifying.
    MermaidRestore,
    /// The page already contains the temporary attribute-name marker.
    AttributeMarkerInPage,
    /// An attribute could not be put back after minifying.
    AttributeRestore,
}

impl std::fmt::Display for MinifyFallback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::UnresolvedMermaidMarkup => {
                "the page carries mermaid content and has markup the minifier guard cannot resolve"
            }
            Self::MermaidRestore => "a mermaid diagram body did not survive minification",
            Self::AttributeMarkerInPage => {
                "the page contains the text `data-zfbattrq7x3k`, which the minifier guard reserves"
            }
            Self::AttributeRestore => "an attribute did not survive minification",
        })
    }
}

pub(crate) fn minify_rendered_html(html: &[u8]) -> MinifiedHtml {
    let result = minify_with_guards(html);
    match result {
        Ok(bytes) => MinifiedHtml {
            bytes,
            fallback: None,
        },
        Err(fallback) => MinifiedHtml {
            bytes: html.to_vec(),
            fallback: Some(fallback),
        },
    }
}

#[cfg(test)]
pub(crate) fn minify_rendered_html_bytes(html: &[u8]) -> Vec<u8> {
    minify_rendered_html(html).bytes
}

fn minify_with_guards(html: &[u8]) -> Result<Vec<u8>, MinifyFallback> {
    let preservation = mermaid_preserve::extract(html);
    if preservation.is_malformed() {
        // The scanner abandoned extraction wholesale because it met an
        // unresolvable construct AND the document carries mermaid content —
        // per the helper's own "Malformed HTML" policy, an unresolved mermaid
        // body may still be sitting in `html` unextracted. Minifying it
        // directly could collapse that body's whitespace, so the whole
        // document passes through untouched instead. It is not reachable at
        // all for a page with no `data-mermaid` element.
        return Err(MinifyFallback::UnresolvedMermaidMarkup);
    }
    if preservation.is_empty() {
        // No mermaid body is at risk — safe to minify normally.
        return minify_keeping_escaped_ampersands(html);
    }

    let minified = minify_keeping_escaped_ampersands(preservation.html())?;
    // A placeholder that fails to round-trip means minification mangled it in
    // a way `restore` cannot resolve safely — the module's own docs call the
    // original bytes the only safe fallback in that case.
    preservation
        .restore(&minified)
        .map_err(|_| MinifyFallback::MermaidRestore)
}

/// Stand-in for `&amp;` while minify-html runs. ASCII letters and digits
/// only, so the minifier never decodes, re-encodes, quotes or splits it.
const AMP_PLACEHOLDER: &[u8] = b"zfbAmpQ7x3kV9mPlaceholder";

/// Prefix of the per-run stand-in for whitespace between two inline
/// elements; a decimal index and [`WS_PLACEHOLDER_END`] follow it.
const WS_PLACEHOLDER: &[u8] = b"zfbWsQ7x3kV9m";
const WS_PLACEHOLDER_END: u8 = b'P';

/// Phrasing elements whose neighbouring whitespace renders as a space.
const INLINE_ELEMENTS: &[&[u8]] = &[
    b"a", b"abbr", b"b", b"bdi", b"bdo", b"button", b"cite", b"code", b"data", b"del", b"dfn",
    b"em", b"i", b"img", b"input", b"ins", b"kbd", b"label", b"mark", b"meter", b"output", b"q",
    b"s", b"samp", b"select", b"small", b"span", b"strong", b"sub", b"sup", b"svg", b"time", b"u",
    b"var",
];

/// Runs the conservative minifier without letting it unescape `&amp;`,
/// drop the whitespace between two inline elements, or remove or change an
/// authored attribute.
///
/// minify-html decodes every character reference and re-encodes an `&`
/// only where the WHATWG parser would read it as the start of a reference,
/// so `a &amp; b` comes out as `a & b`. That is spec-valid but fails
/// html-validate's default `no-raw-characters` rule (#4650). The renderer
/// escapes every literal `&` as `&amp;`, so shielding that exact sequence
/// keeps the escape the page was rendered with.
///
/// minify-html also removes whitespace-only text between children of
/// layout elements (`div`, `nav`, `header`, …). Between two inline elements
/// that whitespace is a rendered space, so `<nav><a>Home</a> <a>Blog</a>`
/// would read "HomeBlog" (#5120). Each such run is replaced by an indexed
/// placeholder word before minifying and restored verbatim afterwards.
///
/// minify-html removes attributes it considers redundant, such as an empty
/// `sandbox` (#5194); [`html_attr_shield`] carries every attribute across.
fn minify_keeping_escaped_ampersands(html: &[u8]) -> Result<Vec<u8>, MinifyFallback> {
    const AMP: &[u8] = b"&amp;";
    let (shielded, whitespace) = shield_inline_whitespace(html);
    let (shielded, attributes) =
        html_attr_shield::shield(&shielded).ok_or(MinifyFallback::AttributeMarkerInPage)?;
    let shield_amp = contains(&shielded, AMP) && !contains(&shielded, AMP_PLACEHOLDER);
    let input = if shield_amp {
        replace_all(&shielded, AMP, AMP_PLACEHOLDER)
    } else {
        shielded
    };
    let mut minified = minify(&input, &conservative_cfg());
    if shield_amp {
        minified = replace_all(&minified, AMP_PLACEHOLDER, AMP);
    }
    let minified = attributes
        .restore(&minified)
        .map_err(|_| MinifyFallback::AttributeRestore)?;
    Ok(restore_inline_whitespace(&minified, &whitespace))
}

/// Replace each whitespace-only run that sits between the end of an inline
/// element (`</a>`, or an `<img …>` / `<input …>` tag) and the start of
/// another inline element with `WS_PLACEHOLDER<index>P`. Returns the input
/// unchanged, with no recorded runs, when it already contains the
/// placeholder prefix.
fn shield_inline_whitespace(html: &[u8]) -> (Vec<u8>, Vec<Vec<u8>>) {
    if contains(html, WS_PLACEHOLDER) {
        return (html.to_vec(), Vec::new());
    }
    let mut out = Vec::with_capacity(html.len());
    let mut runs = Vec::new();
    let mut i = 0;
    while i < html.len() {
        if html[i] == b'>' && ends_inline_element(&html[..=i]) {
            let ws_end = html[i + 1..]
                .iter()
                .position(|b| !b.is_ascii_whitespace())
                .map_or(html.len(), |n| i + 1 + n);
            if ws_end > i + 1 && starts_inline_element(&html[ws_end..]) {
                out.push(b'>');
                out.extend_from_slice(WS_PLACEHOLDER);
                out.extend_from_slice(runs.len().to_string().as_bytes());
                out.push(WS_PLACEHOLDER_END);
                runs.push(html[i + 1..ws_end].to_vec());
                i = ws_end;
                continue;
            }
        }
        out.push(html[i]);
        i += 1;
    }
    (out, runs)
}

/// Put every recorded whitespace run back in place of its placeholder.
fn restore_inline_whitespace(html: &[u8], runs: &[Vec<u8>]) -> Vec<u8> {
    if runs.is_empty() {
        return html.to_vec();
    }
    let mut out = Vec::with_capacity(html.len());
    let mut rest = html;
    while let Some(pos) = rest
        .windows(WS_PLACEHOLDER.len())
        .position(|w| w == WS_PLACEHOLDER)
    {
        out.extend_from_slice(&rest[..pos]);
        let after = &rest[pos + WS_PLACEHOLDER.len()..];
        let digits = after.iter().take_while(|b| b.is_ascii_digit()).count();
        let index = std::str::from_utf8(&after[..digits])
            .ok()
            .and_then(|d| d.parse::<usize>().ok());
        match (index, after.get(digits)) {
            (Some(index), Some(&WS_PLACEHOLDER_END)) if index < runs.len() => {
                out.extend_from_slice(&runs[index]);
                rest = &after[digits + 1..];
            }
            _ => {
                out.extend_from_slice(WS_PLACEHOLDER);
                rest = after;
            }
        }
    }
    out.extend_from_slice(rest);
    out
}

/// True when `upto` (ending in `>`) closes an inline element: `</name>`, or
/// an `<img …>` / `<input …>` start tag (void inline elements).
fn ends_inline_element(upto: &[u8]) -> bool {
    let Some(open) = upto.iter().rposition(|&b| b == b'<') else {
        return false;
    };
    let tag = &upto[open + 1..upto.len() - 1];
    if let Some(name) = tag.strip_prefix(b"/") {
        return is_inline_name(name.trim_ascii());
    }
    let name_len = tag
        .iter()
        .position(|b| b.is_ascii_whitespace() || *b == b'/')
        .unwrap_or(tag.len());
    let name = &tag[..name_len];
    name.eq_ignore_ascii_case(b"img") || name.eq_ignore_ascii_case(b"input")
}

/// True when `rest` begins with the start tag of an inline element.
fn starts_inline_element(rest: &[u8]) -> bool {
    let Some(tag) = rest.strip_prefix(b"<") else {
        return false;
    };
    let name_len = tag
        .iter()
        .position(|b| b.is_ascii_whitespace() || *b == b'>' || *b == b'/')
        .unwrap_or(tag.len());
    name_len < tag.len() && is_inline_name(&tag[..name_len])
}

fn is_inline_name(name: &[u8]) -> bool {
    INLINE_ELEMENTS
        .iter()
        .any(|inline| name.eq_ignore_ascii_case(inline))
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn replace_all(input: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.windows(from.len()).position(|w| w == from) {
        out.extend_from_slice(&rest[..pos]);
        out.extend_from_slice(to);
        rest = &rest[pos + from.len()..];
    }
    out.extend_from_slice(rest);
    out
}

#[cfg(test)]
pub(crate) fn minify_rendered_html_string(html: &str) -> String {
    String::from_utf8(minify_rendered_html_bytes(html.as_bytes()))
        .expect("minify-html returned non-UTF-8 for UTF-8 HTML input")
}

/// The one minifier configuration this module ever uses. Visible to sibling
/// modules so their tests can drive the raw minifier with the identical
/// config instead of an approximation of it.
pub(super) fn conservative_cfg() -> Cfg {
    let mut cfg = Cfg::new();
    cfg.keep_comments = true;
    cfg.keep_closing_tags = true;
    cfg.keep_html_and_head_opening_tags = true;
    cfg.keep_input_type_text_attr = true;
    cfg.minify_css = false;
    cfg.minify_js = false;
    cfg
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_minify_reduces_basic_whitespace() {
        let input = "<main>\n  <h1> Hello </h1>\n  <p>  Welcome   home. </p>\n</main>";

        let output = minify_rendered_html_string(input);

        assert!(output.len() < input.len(), "{output}");
        assert_eq!(output, "<main><h1>Hello</h1><p>Welcome home.</p></main>");
    }

    /// #5120 — whitespace between two inline elements is rendered as a
    /// space; dropping it inside a layout container (`nav`, `div`, …) glues
    /// the words together ("HomeBlog").
    #[test]
    fn html_minify_keeps_space_between_inline_elements_in_layout_containers() {
        for container in [
            "div",
            "nav",
            "header",
            "footer",
            "section",
            "article",
            "main",
            "aside",
            "blockquote",
        ] {
            let input = format!(
                r#"<{container}><a href="/">Home</a> <a href="/blog">Blog</a></{container}>"#
            );
            let output = minify_rendered_html_string(&input);
            assert!(
                output.contains(r#"Home</a> <a href=/blog>Blog"#),
                "{container}: {output}"
            );
        }
        let output = minify_rendered_html_string(
            "<div><span>a</span>\n  <strong>b</strong> <img src=x alt=y> <em>c</em></div>",
        );
        assert!(output.contains("</span>\n  <strong>"), "{output}");
        assert!(output.contains("</strong> <img"), "{output}");
        assert!(output.contains("src=x> <em>"), "{output}");
    }

    /// The shield leaves raw-text and preformatted content byte-identical and
    /// never leaks a placeholder.
    #[test]
    fn html_minify_inline_whitespace_shield_round_trips() {
        let input = concat!(
            "<pre><b>x</b>\n   <i>y</i></pre>",
            "<script>const s = \"</a> <a\";</script>",
            "<p>a &amp; <a href=/x>b</a> <code>c</code></p>"
        );
        let output = minify_rendered_html_string(input);
        assert!(
            output.contains("<pre><b>x</b>\n   <i>y</i></pre>"),
            "{output}"
        );
        assert!(output.contains(r#"const s = "</a> <a";"#), "{output}");
        assert!(
            output.contains("a &amp; <a href=/x>b</a> <code>c</code>"),
            "{output}"
        );
        assert!(!output.contains("zfbWsQ7x3kV9m"), "{output}");
    }

    /// Whitespace between block-level children is still removed.
    #[test]
    fn html_minify_still_drops_whitespace_between_block_elements() {
        let output = minify_rendered_html_string("<div>\n  <p>a</p>\n  <p>b</p>\n</div>");
        assert_eq!(output, "<div><p>a</p><p>b</p></div>");
    }

    #[test]
    fn html_minify_preserves_comments() {
        let output =
            minify_rendered_html_string("<main>  <!-- keep this comment -->  <p>Hi</p></main>");

        assert!(output.contains("<!-- keep this comment -->"), "{output}");
    }

    #[test]
    fn html_minify_preserves_html_and_head_opening_tags() {
        let output = minify_rendered_html_string(
            "<!doctype html><html><head><title>Hi</title></head><body>Hello</body></html>",
        );

        assert!(output.contains("<html><head>"), "{output}");
    }

    #[test]
    fn html_minify_preserves_optional_closing_tags() {
        let output = minify_rendered_html_string("<ul>\n  <li>One</li>\n  <li>Two</li>\n</ul>");

        assert!(output.contains("</li>"), "{output}");
        assert_eq!(output.matches("</li>").count(), 2, "{output}");
    }

    #[test]
    fn html_minify_keeps_input_type_text_attr() {
        let output = minify_rendered_html_string(r#"<form><input type="text" value="x"></form>"#);

        assert!(output.contains(r#"<input type=text value=x>"#), "{output}");
    }

    #[test]
    fn html_minify_does_not_corrupt_raw_text_contexts() {
        let input = concat!(
            "<pre>  keep\n    spacing  </pre>",
            "<script>if (a < b) { console.log(\"  keep js spacing  \"); }</script>",
            "<style>.x > .y { content: \"  keep css spacing  \"; }</style>"
        );

        let output = minify_rendered_html_string(input);

        assert!(
            output.contains("<pre>  keep\n    spacing  </pre>"),
            "{output}"
        );
        assert!(
            output
                .contains(r#"<script>if (a < b) { console.log("  keep js spacing  "); }</script>"#),
            "{output}"
        );
        assert!(
            output.contains(r#"<style>.x > .y { content: "  keep css spacing  "; }</style>"#),
            "{output}"
        );
    }

    #[test]
    fn html_minify_preserves_mermaid_source_whitespace() {
        // `zfb-md-extras::mermaid` emits this exact shape (see
        // `crates/zfb-content/tests/fixtures/snapshots/08-mermaid.html` for the real
        // serializer's output): a `<div class="mermaid" data-mermaid="">` whose text
        // content is the mermaid DSL body run through the ordinary HTML text-node
        // escaper — `-->` serializes as `--&gt;`, matching hast-util-to-html's default
        // for an empty attribute value and for `>` in text. Mermaid's grammar is
        // newline-significant, so the minifier must not collapse whitespace inside it
        // the way it would for an ordinary `<div>`.
        //
        // `subgraph build["…"]` is the deliberately chosen shape: zudo-doc's client-side
        // `normalizeCollapsedMermaidSource` repair heuristic requires whitespace between a
        // subgraph id and what follows it, and here the id (`build`) is immediately
        // followed by `[` with no space — so a fix that only reinserts newlines between
        // top-level statements (but not inside/around bracketed labels sitting flush
        // against an id) would still leave this exact line unparseable. A weaker fixture
        // using only simple `A --> B` node declarations would pass under such a fix.
        let mermaid_body = concat!(
            "graph TD;\n",
            "  subgraph build[\"zfb build — your machine\"]\n",
            "    A[Content] --&gt; B[Bundle]\n",
            "  end\n",
            "  subgraph deploy[\"edge\"]\n",
            "    C[Deploy]\n",
            "  end\n"
        );
        let input = format!(
            "<div class=\"mermaid\" data-mermaid=\"\">{mermaid_body}</div>",
            mermaid_body = mermaid_body
        );

        let output = minify_rendered_html_string(&input);

        // Assert on the mermaid BODY only, not the whole element. Minifying the
        // wrapper's attributes (`class="mermaid"` -> `class=mermaid`,
        // `data-mermaid=""` -> `data-mermaid`) is correct and desirable — it is
        // ordinary HTML, not whitespace-significant DSL. Asserting
        // `output == input` would demand the attributes survive un-minified too,
        // so a CORRECT fix (preserve the body, keep minifying the wrapper) would
        // still fail it, forcing #2033 to edit this assertion. The whole point of
        // a red test is that the implementing wave flips it green without
        // touching an assertion, so it must specify exactly the property under
        // test and nothing more.
        let body = output
            .split_once('>')
            .and_then(|(_, rest)| rest.rsplit_once("</div>"))
            .map(|(body, _)| body)
            .unwrap_or_else(|| panic!("no <div>…</div> in minifier output: {output}"));

        assert_eq!(
            body, mermaid_body,
            "mermaid body must survive minification byte-identically \
             (newline positions preserved), got: {output}"
        );
    }

    #[test]
    fn html_minify_is_deterministic_for_fixed_input() {
        let input = "<html><head><title>Hi</title></head><body><p> Hello </p></body></html>";

        let first = minify_rendered_html_bytes(input.as_bytes());
        let second = minify_rendered_html_bytes(input.as_bytes());

        assert_eq!(first, second);
    }

    #[test]
    fn html_minify_of_a_no_mermaid_page_is_unchanged_by_the_mermaid_wrapper() {
        // The mermaid extract/restore wrapper must be a no-op for the common
        // case: a page with no `data-mermaid` element at all. This pins the
        // output byte-for-byte against `minify_html::minify` called directly
        // with the same conservative config, bypassing the wrapper entirely —
        // so a wrapper that perturbs the common path (a stray placeholder, an
        // extra allocation-driven reordering, etc.) fails this test even
        // though every other test above only checks properties of the
        // wrapped output, not its exact bytes against the unwrapped baseline.
        let input = concat!(
            "<!doctype html><html><head><title>Hi</title></head><body>\n",
            "  <main>\n",
            "    <h1> Hello </h1>\n",
            "    <p>  Welcome   home. </p>\n",
            "    <ul>\n      <li>One</li>\n      <li>Two</li>\n    </ul>\n",
            "  </main>\n",
            "</body></html>"
        );

        let baseline = minify(input.as_bytes(), &conservative_cfg());
        let wrapped = minify_rendered_html_bytes(input.as_bytes());

        assert_eq!(wrapped, baseline);
    }

    #[test]
    fn html_minify_leaves_a_malformed_document_with_a_mermaid_body_completely_untouched() {
        // A document with a real mermaid body PLUS an unresolvable
        // construct elsewhere (here: a dangling, never-terminated comment)
        // makes `mermaid_preserve::extract` abandon extraction wholesale —
        // `MermaidPreservation::is_empty()` is true, exactly as it would be
        // for a page with no mermaid content at all. Minifying the raw
        // bytes directly in that case (as a plain `is_empty()` check would)
        // would still collapse the unextracted mermaid body's whitespace,
        // contradicting `mermaid_preserve`'s own documented "malformed
        // input passes through untouched" policy. This must come out
        // byte-identical to the input — not merely "mermaid body intact".
        let input = "<div data-mermaid>graph TD;\n  A\n  B\n</div><!-- dangling";

        let output = minify_rendered_html_string(input);

        assert_eq!(output, input);
    }

    #[test]
    fn html_minify_still_minifies_a_malformed_document_that_has_no_mermaid_content() {
        // The counterpart to the test above, and the case that matters far
        // more often: odd markup with NO `data-mermaid` element anywhere.
        // The scanner is deliberately strict because an unresolved mermaid
        // body must never be collapsed — but with no mermaid content there is
        // nothing to protect, and bailing would silently ship the whole page
        // unminified with no error, no warning, and no symptom but size.
        // Each input below makes `collect_mermaid_bodies` give up, and each
        // must still come out byte-identical to the raw minifier's own output.
        for input in [
            // unterminated raw-text element
            "<main>\n  <h1> Hi </h1>\n  <script>never closed",
            // a self-closed <script src=…/>, which is NOT self-closing in HTML
            "<main>\n  <h1> Hi </h1>\n  <script src=\"/a.js\" />\n  <p> x </p>",
            // unterminated quote in an attribute value
            "<main>\n  <h1> Hi </h1>\n  <div class=\"x",
            // unterminated comment
            "<main>\n  <h1> Hi </h1>\n</main><!-- dangling",
            // an unbalanced inner tag with no end tag of its own
            "<main>\n  <h1> Hi </h1>\n  <section>\n    <p> x </p>\n</main>",
        ] {
            let baseline = minify(input.as_bytes(), &conservative_cfg());
            let wrapped = minify_rendered_html_bytes(input.as_bytes());

            assert_eq!(
                wrapped, baseline,
                "a mermaid-free document must minify normally however odd its markup: {input:?}"
            );
            assert!(
                wrapped.len() < input.len(),
                "…and minification must actually have happened: {input:?}"
            );
        }
    }

    #[test]
    fn html_minify_keeps_escaped_ampersands_in_text() {
        // #4650: the renderer emits `&amp;` for every literal `&`; minify-html
        // alone would turn the unambiguous ones back into a raw `&`.
        let input = concat!(
            "<p>Plain AMP1 &amp; text.</p>",
            "<p><strong>AMP2 &amp; text</strong></p>",
            "<p><code>AMP3 &amp; text</code></p>",
            "<p><a href=\"https://example.com\">AMP4 &amp; text</a></p>",
            "<p>AMP6 &lt; text and AT&amp;T; and &amp;copy end</p>",
            "<title>Privacy &amp; Security</title>"
        );

        let raw = String::from_utf8(minify(input.as_bytes(), &conservative_cfg())).unwrap();
        assert!(
            raw.contains("AMP1 & text"),
            "precondition: minify-html unescapes: {raw}"
        );

        let output = minify_rendered_html_string(input);

        for expected in [
            "AMP1 &amp; text.",
            "<strong>AMP2 &amp; text</strong>",
            "<code>AMP3 &amp; text</code>",
            ">AMP4 &amp; text</a>",
            "AMP6 &lt; text and AT&amp;T; and &amp;copy end",
            "<title>Privacy &amp; Security</title>",
        ] {
            assert!(
                output.contains(expected),
                "missing {expected:?} in {output}"
            );
        }
        assert!(!output.contains(AMP_PLACEHOLDER_STR), "{output}");
    }

    #[test]
    fn html_minify_keeps_escaped_ampersands_in_attributes_and_raw_text() {
        let input = concat!(
            "<a href=\"/search?a=1&amp;b=2\" title=\"Tom &amp; Jerry\">x</a>",
            "<script>if (a &amp;&amp; b) {}</script>",
            "<!-- c &amp; d -->"
        );

        let output = minify_rendered_html_string(input);

        assert!(output.contains("/search?a=1&amp;b=2"), "{output}");
        assert!(output.contains("Tom &amp; Jerry"), "{output}");
        assert!(
            output.contains("<script>if (a &amp;&amp; b) {}</script>"),
            "{output}"
        );
        assert!(output.contains("<!-- c &amp; d -->"), "{output}");
    }

    #[test]
    fn html_minify_does_not_rewrite_a_document_that_already_holds_the_placeholder() {
        let input = format!("<p> {AMP_PLACEHOLDER_STR} &amp; x </p>");

        let output = minify_rendered_html_string(&input);
        let baseline = String::from_utf8(minify(input.as_bytes(), &conservative_cfg())).unwrap();

        assert_eq!(output, baseline);
    }

    /// #5194: an attribute whose empty or keyword value has meaning must
    /// survive minification. Every row of the issue's tables.
    #[test]
    fn html_minify_keeps_attributes_whose_empty_or_keyword_value_has_meaning() {
        let lost: Vec<String> = [
            (r#"<iframe sandbox="" src="/x"></iframe>"#, " sandbox"),
            (r#"<iframe srcdoc="" src="/x"></iframe>"#, " srcdoc"),
            (r#"<input type="checkbox" name="n" value="">"#, " value"),
            (r#"<input type="radio" name="n" value="">"#, " value"),
            (r#"<input type="submit" value="">"#, " value"),
            (r#"<input form="" name="n">"#, " form"),
            (r#"<input pattern="" name="n">"#, " pattern"),
            (r#"<button formmethod="">x</button>"#, " formmethod"),
            (r#"<p lang="">x</p>"#, " lang"),
            (r#"<p title="">x</p>"#, " title"),
            (r#"<progress value=""></progress>"#, " value"),
            (r#"<button formtarget="">x</button>"#, " formtarget"),
            (r#"<button type="submit">x</button>"#, " type=submit"),
            (
                r#"<button formenctype="application/x-www-form-urlencoded">x</button>"#,
                "formenctype=application/x-www-form-urlencoded",
            ),
            (
                r#"<iframe referrerpolicy="no-referrer-when-downgrade"></iframe>"#,
                "referrerpolicy=no-referrer-when-downgrade",
            ),
            (
                concat!("<", r#"img crossorigin="use-credentials" src="/a">"#),
                "use-credentials",
            ),
            (r#"<div hidden="until-found">x</div>"#, "until-found"),
            (r#"<input type="file" capture="user">"#, "capture=user"),
            (
                r#"<base target="_blank"><a target="_self" href="/x">x</a>"#,
                "_self",
            ),
            (r#"<a download="" href="/f">x</a>"#, " download"),
            (
                concat!("<", r#"img crossorigin="" alt="" src="/a">"#),
                " crossorigin",
            ),
            (
                concat!("<", r#"img crossorigin="" alt="" src="/a">"#),
                " alt",
            ),
            (r#"<div popover="" inert="" data-x="">x</div>"#, " popover"),
            (r#"<div popover="" inert="" data-x="">x</div>"#, " inert"),
            (r#"<div popover="" inert="" data-x="">x</div>"#, " data-x"),
            (
                concat!("<", r#"video controls="" src="/v"></"#, "video>"),
                " controls",
            ),
            (r#"<option value="">x</option>"#, " value"),
            (r#"<svg viewBox="0 0 1 1"></svg>"#, " viewBox="),
        ]
        .iter()
        .filter_map(|(input, kept)| {
            let output = minify_rendered_html_string(input);
            (!output.contains(kept)).then(|| format!("{input} -> {output}"))
        })
        .collect();
        assert!(lost.is_empty(), "lost:\n{}", lost.join("\n"));
    }

    /// Every element keeps its attributes (names, and values as the browser
    /// decodes them) across minification. The minifier sorts attributes by
    /// name, so each list is compared sorted.
    #[test]
    fn html_minify_keeps_every_attribute_list_of_the_minifier_fixtures() {
        let fixtures = [
            concat!(
                "<!doctype html><html lang=\"en\"><head><title>T</title>",
                "<meta charset=\"utf-8\"><link rel=\"stylesheet\" href=\"/a.css\" media=\"\">",
                "<script type=\"module\" src=\"/m.js\" async=\"\"></script>",
                "<script>const s = '<b c=d>';</script></head>",
                "<body class=\"  a   b \" style=\"color: red ; \">",
                "<form method=\"get\" action=\"\" enctype=\"application/x-www-form-urlencoded\">",
                "<input type=\"text\" name=\"q\" value=\"\" autocomplete=\"on\">",
                "<input type=\"checkbox\" checked=\"\" value=\"\">",
                "<button type=\"submit\" formmethod=\"get\">Go</button>",
                "<select name=\"s\"><option value=\"\" selected=\"selected\">x</option></select>",
                "<textarea name=\"t\" wrap=\"soft\">a <b c=d></textarea></form>",
                "<a href=\"/search?a=1&amp;b=2\" title=\"Tom &amp; Jerry\" target=\"_self\">x</a>",
                "<iframe sandbox=\"\" srcdoc=\"\" loading=\"eager\" referrerpolicy=\"\"></iframe>",
                "<svg viewBox=\"0 0 24 24\" fill=\"none\"><path d=\"M0 0h24\" stroke-width=\"2\"/></svg>",
                "<div class=\"mermaid\" data-mermaid=\"\">graph TD;\n  A --&gt; B\n</div>",
                "<!-- <p hidden=\"\"> -->",
                "</body></html>"
            ),
            "<main>\n  <h1 id=\"x\"> Hello </h1>\n  <p dir=\"auto\" translate=\"yes\">  Welcome </p>\n</main>",
        ];
        for input in fixtures {
            let output = minify_rendered_html_string(input);
            assert_eq!(
                attribute_lists(&output),
                attribute_lists(input),
                "attribute lists differ:\n{input}\n->\n{output}"
            );
        }
    }

    #[test]
    fn html_minify_falls_back_to_the_original_bytes_when_the_marker_is_in_the_page() {
        let input = "<p title=\"\"> data-zfbattrq7x3k </p>";
        let result = minify_rendered_html(input.as_bytes());
        assert_eq!(result.bytes, input.as_bytes());
        assert_eq!(result.fallback, Some(MinifyFallback::AttributeMarkerInPage));
        assert!(minify_rendered_html(b"<p title=\"\"> x </p>")
            .fallback
            .is_none());
    }

    /// `(element, [(name, decoded value)])` for every start tag outside raw
    /// text and comments, using a minimal tokenizer that matches the HTML
    /// rules for quoted, unquoted and missing values.
    fn attribute_lists(html: &str) -> Vec<(String, Vec<(String, String)>)> {
        let b = html.as_bytes();
        let mut out = Vec::new();
        let mut i = 0;
        let decode = |v: &str| {
            v.replace("&amp;", "&")
                .replace("&quot;", "\"")
                .replace("&gt;", ">")
        };
        while let Some(off) = html[i..].find('<') {
            i += off;
            if html[i..].starts_with("<!--") {
                i += html[i..].find("-->").unwrap() + 3;
                continue;
            }
            if !b.get(i + 1).is_some_and(u8::is_ascii_alphabetic) {
                i += 1;
                continue;
            }
            let mut p = i + 1;
            while !matches!(b[p], b' ' | b'\n' | b'\t' | b'>' | b'/') {
                p += 1;
            }
            let name = html[i + 1..p].to_ascii_lowercase();
            let mut attrs = Vec::new();
            loop {
                while b[p].is_ascii_whitespace() || b[p] == b'/' {
                    p += 1;
                }
                if b[p] == b'>' {
                    p += 1;
                    break;
                }
                let s = p;
                while !matches!(b[p], b' ' | b'\n' | b'\t' | b'>' | b'/' | b'=') {
                    p += 1;
                }
                let attr = html[s..p].to_string();
                let mut value = String::new();
                if b[p] == b'=' {
                    p += 1;
                    if b[p] == b'"' || b[p] == b'\'' {
                        let q = b[p];
                        let e = p + 1 + b[p + 1..].iter().position(|&c| c == q).unwrap();
                        value = decode(&html[p + 1..e]);
                        p = e + 1;
                    } else {
                        let s = p;
                        while !b[p].is_ascii_whitespace() && b[p] != b'>' {
                            p += 1;
                        }
                        value = decode(&html[s..p]);
                    }
                }
                attrs.push((attr, value));
            }
            attrs.sort();
            i = p;
            if matches!(name.as_str(), "script" | "style" | "textarea" | "title") {
                i += html[i..].find(&format!("</{name}")).unwrap();
            }
            out.push((name, attrs));
        }
        out
    }

    const AMP_PLACEHOLDER_STR: &str = match std::str::from_utf8(AMP_PLACEHOLDER) {
        Ok(s) => s,
        Err(_) => panic!("placeholder must be UTF-8"),
    };
}
