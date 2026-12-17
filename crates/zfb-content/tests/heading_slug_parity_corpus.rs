//! zfb#5125: `headings[].slug` (what `prepared.headings` and the TOC
//! export carry) must equal the `id` the same heading renders with, over a
//! corpus of heading shapes.
//!
//! Before the fix the slug was taken from the TOC text projection, which
//! includes image alt text and drops footnote references, while the
//! rendered `id` comes from the heading's DOM text. A heading with an image
//! or a footnote reference therefore got a different slug, and the
//! difference renumbered every later duplicate.

use zfb_content::mdx_jsx_emit::{mdx_to_jsx_module_with_pipeline, MdxJsxOptions};
use zfb_content::pipeline::{Pipeline, ResolvedGfmConstructs};

const CORPUS: &str = "\
## Logo ![alt text](/x.png) here

## Note[^1]

## Note

## Logo here

## Logo  here

## `code` and *em* [link](/l) $x$

### Logo ![alt text](/x.png) here

<Note>

## Inside ![pic](/p.png) note

## Note

</Note>

## Note[^1] again[^2]

## Logo here

[^1]: First.

[^2]: Second.
";

/// The `slug` values of the emitted `export const headings` array, h2+.
fn exported_slugs(jsx: &str) -> Vec<String> {
    let start = jsx
        .find("export const headings = [")
        .expect("headings export");
    let end = start + jsx[start..].find("];").expect("end of headings");
    jsx[start..end]
        .lines()
        .filter(|l| !l.contains("depth: 1,"))
        .filter_map(|l| {
            let s = l.find("slug: \"")? + "slug: \"".len();
            Some(l[s..s + l[s..].find('"')?].to_string())
        })
        .collect()
}

/// The `id` of every rendered `<_components.hN id="…">`, in document order.
fn rendered_ids(jsx: &str) -> Vec<String> {
    let mut ids = Vec::new();
    let mut rest = jsx;
    while let Some(i) = rest.find("<_components.h") {
        rest = &rest[i + "<_components.h".len()..];
        if !rest.starts_with(|c: char| c.is_ascii_digit()) {
            continue;
        }
        let tag_end = rest.find('>').unwrap();
        let tag = &rest[..tag_end];
        if let Some(s) = tag.find("id=\"") {
            let s = s + "id=\"".len();
            ids.push(tag[s..s + tag[s..].find('"').unwrap()].to_string());
        }
    }
    ids
}

#[test]
fn exported_heading_slugs_equal_rendered_ids() {
    let mut p = Pipeline::with_defaults_and_gfm(ResolvedGfmConstructs::ALL_ON);
    let jsx = mdx_to_jsx_module_with_pipeline(CORPUS, MdxJsxOptions::default(), &mut p).unwrap();
    let slugs = exported_slugs(&jsx);
    let ids = rendered_ids(&jsx);
    assert_eq!(slugs.len(), 11, "every h2+ heading is exported: {jsx}");
    assert_eq!(slugs, ids, "slug list must equal rendered ids:\n{jsx}");
    // Spot-check the shapes the defect was about.
    assert_eq!(slugs[0], "logo-here");
    assert_eq!(slugs[1], "note1");
}

#[test]
fn toc_text_keeps_image_alt_text() {
    let mut p = Pipeline::with_defaults_and_gfm(ResolvedGfmConstructs::ALL_ON);
    let jsx = mdx_to_jsx_module_with_pipeline(CORPUS, MdxJsxOptions::default(), &mut p).unwrap();
    assert!(
        jsx.contains("{ depth: 2, slug: \"logo-here\", text: \"Logo alt text here\" }"),
        "the TOC text is unchanged; only the slug follows the rendered text: {jsx}"
    );
}
