//! Carries every authored attribute across `minify-html` unchanged (#5194).
//!
//! `minify-html` 0.18.1 has a built-in table of attributes it treats as
//! "redundant if empty" or equal to a default, and its `Cfg` cannot turn that
//! table off. Those rules are wrong for HTML that a browser reads: an empty
//! `sandbox` is the strictest sandbox, `value=""` on a checkbox submits an
//! empty string instead of `on`, `type="submit"` on a `<button>` is what
//! `button[type=submit]` matches, `crossorigin="use-credentials"` is not
//! `crossorigin`, and so on. The minifier leaves `data-*` attributes alone, so
//! [`shield`] gives every attribute name in every start tag a temporary
//! indexed `data-` name and [`AttributeShield::restore`] puts the authored
//! names back after minifying. Values still get the minifier's quoting and
//! entity normalisation, which never changes what they mean.
//!
//! The one name that stays is `type` on `<script>`: the minifier reads it to
//! decide how to treat the script body.
//!
//! The content of `script`, `style`, `textarea` and `title`, comments, CDATA
//! sections, doctypes and processing instructions is copied untouched, which
//! is how `minify-html` itself reads them. A construct that never closes stops
//! the scan and the rest of the document is copied untouched.

/// Temporary attribute-name prefix. A temporary name is
/// `MARKER` + the lower-cased authored name + `-` + a zero-padded index.
///
/// `minify-html` lower-cases attribute names and sorts them by name, so the
/// authored name inside the temporary one keeps that order (the output is
/// laid out as before), and the fixed-width index keeps repeated names in
/// source order (the browser uses the first). The authored spelling,
/// including the case of SVG names such as `viewBox`, lives in
/// [`AttributeShield`].
const MARKER: &[u8] = b"data-zfbattrq7x3k";
const INDEX_WIDTH: usize = 10;

/// Elements whose content `minify-html` parses as raw text, not markup.
const RAW_TEXT_ELEMENTS: [&[u8]; 4] = [b"script", b"style", b"textarea", b"title"];

/// The authored attribute names, indexed by the number in their temporary
/// name.
#[derive(Debug)]
pub(super) struct AttributeShield {
    names: Vec<Vec<u8>>,
}

/// Why [`AttributeShield::restore`] could not account for every attribute.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum AttributeRestoreError {
    /// A temporary name the shield never issued, or one issued twice.
    Unexpected,
    /// A temporary name the minifier dropped.
    Missing,
}

/// Rename every attribute. `None` when the document already contains the
/// marker (in any letter case), so a restore could not tell the two apart.
pub(super) fn shield(html: &[u8]) -> Option<(Vec<u8>, AttributeShield)> {
    if html
        .windows(MARKER.len())
        .any(|window| window.eq_ignore_ascii_case(MARKER))
    {
        return None;
    }
    let mut out = Vec::with_capacity(html.len() + html.len() / 4);
    let mut names = Vec::new();
    let mut i = 0;
    while i < html.len() {
        let Some(offset) = html[i..].iter().position(|&b| b == b'<') else {
            out.extend_from_slice(&html[i..]);
            break;
        };
        out.extend_from_slice(&html[i..i + offset]);
        i += offset;
        match scan_markup(html, i) {
            Markup::Unterminated => {
                out.extend_from_slice(&html[i..]);
                break;
            }
            Markup::Verbatim(next) => {
                out.extend_from_slice(&html[i..next]);
                i = next;
            }
            Markup::Start(tag) => {
                emit_start_tag(html, &tag, &mut out, &mut names);
                i = tag.end;
                let name = &html[tag.name.clone()];
                if RAW_TEXT_ELEMENTS
                    .iter()
                    .any(|raw| name.eq_ignore_ascii_case(raw))
                {
                    let body_end = find_raw_text_end(html, i, name).unwrap_or(html.len());
                    out.extend_from_slice(&html[i..body_end]);
                    i = body_end;
                }
            }
        }
    }
    Some((out, AttributeShield { names }))
}

impl AttributeShield {
    /// Put every authored name back in place of its temporary one.
    pub(super) fn restore(&self, minified: &[u8]) -> Result<Vec<u8>, AttributeRestoreError> {
        let mut seen = vec![false; self.names.len()];
        let mut out = Vec::with_capacity(minified.len());
        let mut rest = minified;
        let finder = memchr::memmem::Finder::new(MARKER);
        while let Some(pos) = finder.find(rest) {
            out.extend_from_slice(&rest[..pos]);
            let after = &rest[pos + MARKER.len()..];
            let token_len = after
                .iter()
                .position(|&b| is_attr_name_terminator(b))
                .unwrap_or(after.len());
            let token = &after[..token_len];
            let index = token
                .len()
                .checked_sub(INDEX_WIDTH + 1)
                .filter(|&dash| token[dash] == b'-')
                .and_then(|dash| std::str::from_utf8(&token[dash + 1..]).ok())
                .filter(|digits| digits.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|digits| digits.parse::<usize>().ok());
            match index {
                Some(index) if index < self.names.len() && !seen[index] => {
                    seen[index] = true;
                    out.extend_from_slice(&self.names[index]);
                    rest = &after[token_len..];
                }
                _ => return Err(AttributeRestoreError::Unexpected),
            }
        }
        out.extend_from_slice(rest);
        if seen.iter().all(|&s| s) {
            Ok(out)
        } else {
            Err(AttributeRestoreError::Missing)
        }
    }
}

enum Markup {
    /// Copy up to this index untouched (comment, doctype, end tag, a bare `<`).
    Verbatim(usize),
    Start(StartTag),
    Unterminated,
}

struct StartTag {
    name: std::ops::Range<usize>,
    /// Name ranges of every attribute, in source order.
    attributes: Vec<std::ops::Range<usize>>,
    /// Index just past the tag's `>`.
    end: usize,
}

fn scan_markup(html: &[u8], i: usize) -> Markup {
    let terminated_by = |start: usize, needle: &[u8]| match find_sub(&html[start..], needle) {
        Some(offset) => Markup::Verbatim(start + offset + needle.len()),
        None => Markup::Unterminated,
    };
    let rest = &html[i..];
    if rest.starts_with(b"<!--") {
        return terminated_by(i + 4, b"-->");
    }
    if rest.starts_with(b"<![CDATA[") {
        return terminated_by(i + 9, b"]]>");
    }
    match html.get(i + 1) {
        Some(b'!' | b'?' | b'/') => terminated_by(i + 1, b">"),
        Some(byte) if byte.is_ascii_alphabetic() => match parse_start_tag(html, i) {
            Some(tag) => Markup::Start(tag),
            None => Markup::Unterminated,
        },
        _ => Markup::Verbatim(i + 1),
    }
}

/// Parse `<name attr=… >`. `None` when the tag never closes.
fn parse_start_tag(html: &[u8], i: usize) -> Option<StartTag> {
    let mut p = i + 1;
    while p < html.len() && !is_name_terminator(html[p]) {
        p += 1;
    }
    let name = i + 1..p;
    let mut attributes = Vec::new();
    loop {
        while html.get(p).is_some_and(u8::is_ascii_whitespace) {
            p += 1;
        }
        match html.get(p)? {
            b'>' => {
                return Some(StartTag {
                    name,
                    attributes,
                    end: p + 1,
                })
            }
            b'/' => p += 1,
            _ => {
                let attr_start = p;
                // A leading `=` belongs to the name, as in the HTML tokenizer.
                p += 1;
                while p < html.len() && !is_attr_name_terminator(html[p]) {
                    p += 1;
                }
                attributes.push(attr_start..p);
                let mut q = p;
                while html.get(q).is_some_and(u8::is_ascii_whitespace) {
                    q += 1;
                }
                if html.get(q) == Some(&b'=') {
                    q += 1;
                    while html.get(q).is_some_and(u8::is_ascii_whitespace) {
                        q += 1;
                    }
                    match *html.get(q)? {
                        quote @ (b'"' | b'\'') => {
                            q += 1 + find_sub(&html[q + 1..], &[quote])? + 1;
                        }
                        _ => {
                            while html
                                .get(q)
                                .is_some_and(|b| !b.is_ascii_whitespace() && *b != b'>')
                            {
                                q += 1;
                            }
                        }
                    }
                    p = q;
                }
            }
        }
    }
}

fn emit_start_tag(html: &[u8], tag: &StartTag, out: &mut Vec<u8>, names: &mut Vec<Vec<u8>>) {
    let is_script = html[tag.name.clone()].eq_ignore_ascii_case(b"script");
    let mut copied = tag.name.start - 1;
    for attr in &tag.attributes {
        let attr_name = &html[attr.clone()];
        if is_script && attr_name.eq_ignore_ascii_case(b"type") {
            continue;
        }
        out.extend_from_slice(&html[copied..attr.start]);
        out.extend_from_slice(MARKER);
        out.extend_from_slice(&attr_name.to_ascii_lowercase());
        out.extend_from_slice(format!("-{:0width$}", names.len(), width = INDEX_WIDTH).as_bytes());
        names.push(attr_name.to_vec());
        copied = attr.end;
    }
    out.extend_from_slice(&html[copied..tag.end]);
}

/// Index of the `<` of the end tag closing the raw-text element `name`.
fn find_raw_text_end(html: &[u8], from: usize, name: &[u8]) -> Option<usize> {
    let mut p = from;
    loop {
        let candidate = p + find_sub(&html[p..], b"</")?;
        let name_end = candidate + 2 + name.len();
        if html
            .get(candidate + 2..name_end)
            .is_some_and(|found| found.eq_ignore_ascii_case(name))
            && html.get(name_end).is_none_or(|&b| is_name_terminator(b))
        {
            return Some(candidate);
        }
        p = candidate + 2;
    }
}

fn is_name_terminator(byte: u8) -> bool {
    byte.is_ascii_whitespace() || matches!(byte, b'/' | b'>')
}

fn is_attr_name_terminator(byte: u8) -> bool {
    byte.is_ascii_whitespace() || matches!(byte, b'/' | b'>' | b'=')
}

fn find_sub(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    memchr::memmem::find(haystack, needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shield_and_restore_without_minifying_is_the_identity() {
        for input in [
            r#"<iframe sandbox="" src="/x"></iframe>"#,
            r#"<svg viewBox="0 0 1 1"><path d="M0 0"/></svg>"#,
            "<input disabled><p title='a>b' class=x>t</p>",
            r#"<script type="module">const a = "<b c=d>";</script><b x>y</b>"#,
            "<!-- <a b=c> --><!doctype html><textarea><i j=k></textarea>",
            "a < b <p\n  lang=en\n>x</p>",
        ] {
            let (shielded, shield) = shield(input.as_bytes()).unwrap();
            assert_eq!(
                String::from_utf8(shield.restore(&shielded).unwrap()).unwrap(),
                input
            );
        }
    }

    #[test]
    fn raw_text_comments_and_script_type_keep_their_names() {
        let (shielded, _) = shield(
            br#"<script type="module" src="/a.js">x = "<b c=d>"</script><!-- <e f=g> --><title><h i></title>"#,
        )
        .unwrap();
        let shielded = String::from_utf8(shielded).unwrap();
        assert!(
            shielded
                .starts_with(r#"<script type="module" data-zfbattrq7x3ksrc-0000000000="/a.js">"#),
            "{shielded}"
        );
        assert!(shielded.contains(r#"x = "<b c=d>""#), "{shielded}");
        assert!(shielded.contains("<!-- <e f=g> -->"), "{shielded}");
        assert!(shielded.contains("<title><h i></title>"), "{shielded}");
    }

    #[test]
    fn an_unterminated_tag_leaves_the_rest_untouched() {
        let (shielded, shield) = shield(br#"<p a=b>x</p><div class="x"#).unwrap();
        assert_eq!(
            shielded,
            br#"<p data-zfbattrq7x3ka-0000000000=b>x</p><div class="x"#
        );
        assert_eq!(shield.names, vec![b"a".to_vec()]);
    }

    #[test]
    fn a_document_holding_the_marker_is_not_shielded() {
        assert!(shield(b"<p>DATA-ZFBATTRQ7X3K0</p>").is_none());
    }

    #[test]
    fn restore_rejects_dropped_duplicated_and_unknown_names() {
        let (shielded, shield) = shield(b"<p a b>x</p>").unwrap();
        assert_eq!(
            shielded,
            b"<p data-zfbattrq7x3ka-0000000000 data-zfbattrq7x3kb-0000000001>x</p>"
        );
        assert_eq!(
            shield.restore(b"<p data-zfbattrq7x3ka-0000000000>x</p>"),
            Err(AttributeRestoreError::Missing)
        );
        assert_eq!(
            shield.restore(b"<p data-zfbattrq7x3ka-0000000000 data-zfbattrq7x3ka-0000000000>x</p>"),
            Err(AttributeRestoreError::Unexpected)
        );
        assert_eq!(
            shield.restore(b"<p data-zfbattrq7x3ka-0000000000 data-zfbattrq7x3kb-0000000007>x</p>"),
            Err(AttributeRestoreError::Unexpected)
        );
        assert_eq!(
            shield.restore(b"<p data-zfbattrq7x3ka-0000000000 data-zfbattrq7x3kb-1>x</p>"),
            Err(AttributeRestoreError::Unexpected)
        );
    }
}
