//! Exercise the .md and .mdx page renderers through the installed CLI entry point.
#![cfg(feature = "direct-v8")]

use std::{fs, process::Command};

use zfb_test_utils::{zfb_binary, CrossBinaryE2eLock};

#[test]
fn build_preserves_markdown_references_spacing_and_link_roots() {
    let _lock = CrossBinaryE2eLock::acquire();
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
