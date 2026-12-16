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
/// (`docs/.../custom-directives.mdx`) build and render their attributes.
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
