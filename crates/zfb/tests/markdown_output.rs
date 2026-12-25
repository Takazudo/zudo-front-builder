//! Exercise the .md and .mdx page renderers through the installed CLI entry point.
#![cfg(feature = "direct-v8")]

use std::{fs, process::Command};

use zfb_test_utils::zfb_binary;

#[test]
fn build_preserves_markdown_references_spacing_and_link_roots() {
    let site = tempfile::tempdir().unwrap();
    let pages = site.path().join("pages");
    fs::create_dir_all(pages.join("section")).unwrap();
    let references = r#"[D1][d1] [D1][] [D1] ![Logo][img] ![img][] ![img] [inline](/inline) [undefined][missing]

[d1]: /database
[img]: /icon.png "Logo title"
"#;
    for filename in ["refs.md", "mrefs.mdx"] {
        fs::write(pages.join(filename), references).unwrap();
    }
    let paragraph = "as a\n**distinct Worker** and\n`code`\nafter;tight**bold**!";
    fs::write(
        pages.join("spacing.mdx"),
        format!("{paragraph}\n\n<div>\n{paragraph}\n</div>\n"),
    )
    .unwrap();
    for filename in ["target.mdx", "section/target.mdx"] {
        fs::write(pages.join(filename), "# Target").unwrap();
    }
    fs::write(
        pages.join("section/start.mdx"),
        "[absolute](/target/?q=1#fragment) [relative](./target.mdx)",
    )
    .unwrap();

    // #5119 — resource URLs written in a TSX page must follow `base` too.
    fs::write(
        pages.join("media.tsx"),
        r#"export default function Media() {
  return (
    <html lang="en">
      <head>
        <title>media</title>
        <link rel="icon" href="/favicon.svg" />
      </head>
      <body>
        <img src="/img/a.png" srcset="/img/a.png 1x, /img/a@2x.png 2x" alt="a" />
        <video poster="/img/poster.jpg"><source src="/v/clip.mp4" /></video>
        <img src="/img/opt-out.png" data-no-base alt="b" />
      </body>
    </html>
  );
}
"#,
    )
    .unwrap();

    for base in ["", "/prefix"] {
        let config = serde_json::json!({
            "base": base,
            "resolveMarkdownLinks": {"enabled":true,"dirs":[{"dir":"pages","routePrefix":"/"}]}
        });
        fs::write(site.path().join("zfb.config.json"), config.to_string()).unwrap();
        let result = Command::new(zfb_binary!())
            .arg("build")
            .current_dir(site.path())
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        let read = |route: &str| {
            fs::read_to_string(site.path().join("dist").join(route).join("index.html")).unwrap()
        };
        let links = read("section/start");
        assert!(
            links.contains(&format!("href=\"{base}/target/?q=1#fragment\"")),
            "{links}"
        );
        assert!(
            links.contains(&format!("href=\"{base}/section/target/\"")),
            "{links}"
        );
        let media = read("media");
        for expected in [
            format!("href=\"{base}/favicon.svg\""),
            format!("src=\"{base}/img/a.png\""),
            format!("srcset=\"{base}/img/a.png 1x, {base}/img/a@2x.png 2x\""),
            format!("poster=\"{base}/img/poster.jpg\""),
            format!("src=\"{base}/v/clip.mp4\""),
            "src=\"/img/opt-out.png\"".to_string(),
        ] {
            assert!(media.contains(&expected), "{expected} missing:\n{media}");
        }
        for route in ["refs", "mrefs"] {
            let html = read(route);
            assert_eq!(
                html.matches(&format!("src=\"{base}/icon.png\"")).count(),
                3,
                "markdown images must carry the base prefix: {html}"
            );
        }
        if base.is_empty() {
            for route in ["refs", "mrefs"] {
                let html = read(route);
                assert_eq!(
                    html.matches("<a href=\"/database\">D1</a>").count(),
                    3,
                    "{html}"
                );
                assert_eq!(html.matches("src=\"/icon.png\"").count(), 3, "{html}");
                assert_eq!(html.matches("title=\"Logo title\"").count(), 3, "{html}");
                assert_eq!(html.matches("alt=\"Logo\"").count(), 1, "{html}");
                assert_eq!(html.matches("alt=\"img\"").count(), 2, "{html}");
                assert!(
                    html.contains("<a href=\"/inline\">inline</a> [undefined][missing]"),
                    "{html}"
                );
                assert!(
                    !html.contains("[d1]:") && !html.contains("[img]:"),
                    "{html}"
                );
            }
            let spaced = read("spacing")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let expected = "<p>as a <strong>distinct Worker</strong> and <code>code</code> after;tight<strong>bold</strong>!</p>";
            assert_eq!(spaced.matches(expected).count(), 2, "{spaced}");
        }
    }
}

/// zfb#5122: the three documented braced-attribute directive shapes
/// (`docs/.../markdown-features/directives.mdx`) build and render their attributes.
/// Before the fix the build failed with `ReferenceError: title is not
/// defined`, because MDX parsed `{title="Custom"}` as an expression.
#[test]
fn build_renders_braced_directive_attributes() {
    let site = tempfile::tempdir().unwrap();
    let root = site.path();
    fs::write(
        root.join("zfb.config.json"),
        serde_json::json!({
            "collections": [{ "name": "docs", "path": "content/docs" }],
            "markdown": { "features": { "directives": {
                "note": "Note",
                "youtube": { "component": "Youtube", "kind": "leaf" },
                "badge": { "component": "Badge", "kind": "text", "titleFromLabel": false }
            } } }
        })
        .to_string(),
    )
    .unwrap();
    fs::create_dir_all(root.join("content/docs")).unwrap();
    fs::create_dir_all(root.join("pages/docs")).unwrap();
    let body = ":::note{title=\"Custom\"}\n\nNote body.\n\n:::\n\n\
                ::youtube[Intro to zfb]{id=\"abc123\" start=\"42\"}\n\n\
                The new feature is :badge[new]{tone=\"green\"} now in beta.\n";
    fs::write(root.join("content/docs/attrs.mdx"), body).unwrap();
    fs::write(root.join("content/docs/attrs-md.md"), body).unwrap();
    fs::write(
        root.join("pages/docs/[slug].tsx"),
        r#"function Note({ title, children }) {
  return <aside data-note-title={title}>{children}</aside>;
}
function Youtube({ title, id, start }) {
  return <figure data-yt-title={title} data-yt-id={id} data-yt-start={start} />;
}
function Badge({ tone, children }) {
  return <span data-badge-tone={tone}>{children}</span>;
}

export async function paths({ content }) {
  const docs = await content.list("docs");
  return docs.map((d) => ({ params: { slug: d.id }, props: { doc: d } }));
}

export async function getStaticProps({ content, props }) {
  return { props: { prepared: await content.prepare(props.doc.ref) } };
}

export default function DocPage({ prepared }) {
  return (
    <main>
      <prepared.Content components={{ Note, Youtube, Badge }} />
    </main>
  );
}
"#,
    )
    .unwrap();

    let result = Command::new(zfb_binary!())
        .arg("build")
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "zfb build failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    for route in ["docs/attrs", "docs/attrs-md"] {
        let path = root.join("dist").join(route).join("index.html");
        let html = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        for needle in [
            "<aside data-note-title=\"Custom\"><p>Note body.</p></aside>",
            "data-yt-title=\"Intro to zfb\"",
            "data-yt-id=\"abc123\"",
            "data-yt-start=\"42\"",
            "<span data-badge-tone=\"green\">new</span> now in beta.",
        ] {
            assert!(html.contains(needle), "{route} lacks {needle}: {html}");
        }
        assert!(
            !html.contains(":::") && !html.contains("::youtube"),
            "{html}"
        );
    }
}

/// R8 (#5282): with `markdown.mdDialect: "markdown"`, `.md` pages and `.md`
/// collection entries are plain Markdown. In 10.1.0, where `.md` is always
/// MDX, all but two of these snippets stop the build.
#[test]
fn md_dialect_markdown_builds_plain_markdown_pages_and_entries() {
    let cases: &[(&str, &str, &[&str])] = &[
        (
            "autolink",
            "See <https://example.com> now.",
            &["href=\"https://example.com\""],
        ),
        (
            "comment",
            "Before <!-- comment --> after.",
            &["<!-- comment -->", "after."],
        ),
        ("br", "Line one<br>line two.", &["Line one", "<br>", "line two."]),
        (
            "img",
            "An image: <img src=\"/a.png\" alt=\"a\">",
            &["<img src=\"/a.png\" alt=\"a\">"],
        ),
        ("heart", "I <3 this.", &["I &lt;3 this."]),
        ("generic", "Use Map<K, V> here.", &["Use Map&lt;K, V"]),
        ("brace", "Hello {name}.", &["Hello {name}."]),
        (
            "double-brace",
            "Template {{ x }} here.",
            &["Template {{ x }} here."],
        ),
        (
            "style",
            "<style>\np { color: red; }\n</style>\n\nText.",
            &["<style>", "color: red;"],
        ),
        ("attr", "## Heading {#id}", &["Heading {#id}"]),
        ("empty-braces", "Empty {} braces.", &["Empty {} braces."]),
        (
            "indented-code",
            "Intro.\n\n    indented code\n    more\n\nEnd.",
            &["<pre><code>indented code\nmore"],
        ),
        (
            "bold-html",
            "Some <b>bold</b> text.",
            &["Some ", "<b>bold</b>", " text."],
        ),
        (
            "details",
            "<details>\n<summary>More</summary>\n\nSome **bold** text.\n\n</details>",
            &["<details>\n<summary>More</summary><p>Some <strong>bold</strong> text.</p></details>"],
        ),
        (
            "table",
            "| a | b |\n|---|---|\n| <br> | {x} |",
            &["<table>", "<br>", "{x}"],
        ),
    ];
    let site = tempfile::tempdir().unwrap();
    let root = site.path();
    fs::create_dir_all(root.join("pages/notes")).unwrap();
    fs::create_dir_all(root.join("content/notes")).unwrap();
    for (name, source, _) in cases {
        fs::write(root.join(format!("pages/{name}.md")), format!("{source}\n")).unwrap();
    }
    fs::write(
        root.join("content/notes/entry.md"),
        "---\ntitle: Entry\n---\n\nAn entry with <br> and {braces}.\n",
    )
    .unwrap();
    fs::write(
        root.join("pages/notes/[slug].tsx"),
        r#"export async function paths({ content }) {
  const notes = await content.list("notes");
  return notes.map((n) => ({ params: { slug: n.id }, props: { note: n } }));
}

export async function getStaticProps({ content, props }) {
  return { props: { prepared: await content.prepare(props.note.ref) } };
}

export default function NotePage({ prepared }) {
  return (
    <main>
      <prepared.Content />
    </main>
  );
}
"#,
    )
    .unwrap();
    let build = |md_dialect: Option<&str>| {
        let mut config = serde_json::json!({
            "collections": [{ "name": "notes", "path": "content/notes" }],
        });
        if let Some(dialect) = md_dialect {
            config["markdown"] = serde_json::json!({ "mdDialect": dialect });
        }
        fs::write(root.join("zfb.config.json"), config.to_string()).unwrap();
        Command::new(zfb_binary!())
            .arg("build")
            .current_dir(root)
            .output()
            .unwrap()
    };

    let result = build(Some("markdown"));
    assert!(
        result.status.success(),
        "zfb build failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    let read = |route: &str| {
        fs::read_to_string(root.join("dist").join(route).join("index.html"))
            .unwrap_or_else(|e| panic!("{route}: {e}"))
    };
    for (name, _, expected) in cases {
        let html = read(name);
        for want in *expected {
            assert!(html.contains(want), "{name}: missing {want:?}\n{html}");
        }
    }
    let entry = read("notes/entry");
    assert!(
        entry.contains("<br>") && entry.contains("{braces}"),
        "{entry}"
    );

    // Without the setting `.md` is MDX, as in 10.1.0, and the build stops.
    let result = build(None);
    assert!(!result.status.success(), "the MDX reading must still fail");
}

/// #5339: with `markdown.mdDialect: "markdown"`, a `<details>` split by
/// blank lines inside a directive body was joined before headings were
/// collected and code was highlighted: its `h2` had no id and no `headings`
/// entry, and its code block lacked the highlighting markup the same block
/// gets outside the directive. Level: the built HTML, read back.
#[test]
fn details_inside_a_directive_body_matches_the_page_body() {
    let site = tempfile::tempdir().unwrap();
    let root = site.path();
    fs::write(
        root.join("zfb.config.json"),
        serde_json::json!({
            "collections": [{ "name": "docs", "path": "content/docs" }],
            "markdown": {
                "mdDialect": "markdown",
                "features": { "directives": { "note": "Note" } }
            }
        })
        .to_string(),
    )
    .unwrap();
    fs::create_dir_all(root.join("content/docs")).unwrap();
    fs::create_dir_all(root.join("pages/docs")).unwrap();
    fs::write(
        root.join("content/docs/details.md"),
        "## Outside\n\n```js\nconst a = 1;\n```\n\n\
         :::note\n<details>\n<summary>More</summary>\n\n## Inside\n\n\
         ```js\nconst a = 1;\n```\n\n</details>\n\n:::\n",
    )
    .unwrap();
    fs::write(
        root.join("pages/docs/[slug].tsx"),
        r#"function Note({ children }) {
  return <aside data-note="">{children}</aside>;
}

export async function paths({ content }) {
  const docs = await content.list("docs");
  return docs.map((d) => ({ params: { slug: d.id }, props: { doc: d } }));
}

export async function getStaticProps({ content, props }) {
  return { props: { prepared: await content.prepare(props.doc.ref) } };
}

export default function DocPage({ prepared }) {
  return (
    <main>
      <nav>{prepared.headings.map((h) => <span data-toc={h.slug}>{h.text}</span>)}</nav>
      <prepared.Content components={{ Note }} />
    </main>
  );
}
"#,
    )
    .unwrap();

    let result = Command::new(zfb_binary!())
        .arg("build")
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "zfb build failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    let path = root.join("dist/docs/details/index.html");
    let html = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    for needle in [
        "<span data-toc=\"outside\">Outside</span>",
        "<span data-toc=\"inside\">Inside</span>",
        "<h2 id=\"inside\">Inside<a href=\"#inside\" class=\"hash-link\"",
        "<aside data-note=\"\">",
    ] {
        assert!(html.contains(needle), "lacks {needle}: {html}");
    }
    let blocks: Vec<&str> = html
        .match_indices("<pre")
        .map(|(start, _)| {
            let end = html[start..].find("</pre>").expect("closed pre") + start;
            &html[start..end]
        })
        .collect();
    assert_eq!(blocks.len(), 2, "{html}");
    // The page body wraps each highlighted line's tokens in one more bare
    // `<span>` (a raw fragment inside JSX); compare what the reader sees:
    // the colours in order and the text.
    let styles = |block: &str| -> Vec<String> {
        block
            .match_indices("style=\"")
            .map(|(at, _)| {
                let rest = &block[at + 7..];
                rest[..rest.find('"').unwrap()].to_string()
            })
            .collect()
    };
    let text = |block: &str| -> String {
        let mut out = String::new();
        let mut in_tag = false;
        for c in block.chars() {
            match c {
                '<' => in_tag = true,
                '>' => in_tag = false,
                c if !in_tag => out.push(c),
                _ => {}
            }
        }
        out
    };
    assert!(styles(blocks[0]).len() > 1, "not highlighted: {html}");
    assert_eq!(styles(blocks[0]), styles(blocks[1]), "{html}");
    assert_eq!(text(blocks[0]), text(blocks[1]), "{html}");
    let inside = html.find("<details>").expect("details");
    assert!(html.find("<aside").expect("aside") < inside, "{html}");
}
