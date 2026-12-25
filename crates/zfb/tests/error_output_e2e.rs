//! Real `zfb build` processes for each class of authoring mistake (#5248).
//!
//! Each case must print its message once, with the authored
//! `file:line:column` and a source frame, both through a pipe (no colour)
//! and with colour forced as in a terminal. Stage names and generated
//! `file:///zfb/bundle.mjs` frames stay hidden without `--verbose`.
//!
//! Runs real `zfb build` processes without the cross-binary flock, so the
//! binary is in nextest's `e2e-heavy-unlocked` group.
use std::fs;
use std::path::Path;
use std::process::Command;

use zfb_test_utils::zfb_binary;

const PAGE: &str =
    "export default function P() { return <html><head><title>t</title></head><body>x</body></html>; }\n";

struct Case {
    name: &'static str,
    files: &'static [(&'static str, &'static str)],
    /// The error's first line, after `error: `.
    message: &'static str,
    /// `file:line:column` of the frame.
    location: &'static str,
    /// Text of the framed source line.
    source_line: &'static str,
    /// Further lines the output must contain.
    extra: &'static [&'static str],
}

const COLLECTION_CONFIG: &str = r#"{"collections":[{"name":"posts","path":"content/posts"}]}"#;

const CASES: &[Case] = &[
    Case {
        name: "tsx syntax",
        files: &[(
            "pages/bad.tsx",
            "export default function P() {\n  const a = 1;\n  return <div>{a</div>;\n}\n",
        )],
        message: "syntax error: Unterminated regexp literal",
        location: "pages/bad.tsx:3:18",
        source_line: "  return <div>{a</div>;",
        extra: &[],
    },
    Case {
        name: "mdx expression (R20)",
        files: &[(
            "pages/bad.mdx",
            "---\ntitle: x\n---\n\n# Hi\n\nSome text {1 +} more\n",
        )],
        message: "Could not parse expression: Expression expected",
        location: "pages/bad.mdx:7:15",
        source_line: "Some text {1 +} more",
        extra: &["help: MDX reads `{…}` as a JavaScript expression; write `\\{` for a literal brace"],
    },
    Case {
        name: "mdx prose that starts with export (R7)",
        files: &[(
            "pages/esm.mdx",
            "---\ntitle: x\n---\n\n# Hi\n\nexport your data as CSV.\n",
        )],
        message: "This block starts with `export` but is not a valid JavaScript `export` statement: Expected '{', got 'ident'",
        location: "pages/esm.mdx:7:8",
        source_line: "export your data as CSV.",
        extra: &["help: MDX reads a paragraph that starts with `import ` or `export ` as JavaScript"],
    },
    Case {
        name: "markdown heading attribute in a collection entry (R20)",
        files: &[
            ("zfb.config.json", COLLECTION_CONFIG),
            (
                "content/posts/x.md",
                "---\ntitle: x\n---\n\nIntro\n\n## Heading {#custom}\n\nText\n",
            ),
            (
                "pages/index.tsx",
                "export async function getStaticProps({ content }) { const p = await content.list(\"posts\"); return { props: { n: p.length } }; }\nexport default function P({ n }) { return <html><body>{n}</body></html>; }\n",
            ),
        ],
        message: "Could not parse expression: `#name` is only valid inside a class",
        location: "content/posts/x.md:7:13",
        source_line: "## Heading {#custom}",
        extra: &[],
    },
    Case {
        name: "frontmatter YAML (R18)",
        files: &[
            ("zfb.config.json", COLLECTION_CONFIG),
            (
                "content/posts/a.md",
                "---\ntitle: ok\nbad: [1, 2\nother: 3\n---\n\nbody\n",
            ),
        ],
        message: "invalid YAML in frontmatter: did not find expected ',' or ']' at line 5 column 1, while parsing a flow sequence at line 3 column 6",
        location: "content/posts/a.md:5:1",
        source_line: "---",
        extra: &[],
    },
    Case {
        name: "config throws (R18)",
        files: &[(
            "zfb.config.ts",
            "export default {\n  outDir: \"dist\",\n  foo: (() => { throw new Error(\"config boom\"); })(),\n};\n",
        )],
        message: "Error: config boom",
        location: "zfb.config.ts:3:23",
        source_line: "  foo: (() => { throw new Error(\"config boom\"); })(),",
        extra: &["= while evaluating the project configuration"],
    },
    Case {
        name: "config JSON",
        files: &[("zfb.config.json", "{\n  \"outDir\": \"dist\",\n  oops\n}\n")],
        message: "invalid config JSON: key must be a string",
        location: "zfb.config.json:3:3",
        source_line: "  oops",
        extra: &[],
    },
    Case {
        name: "getStaticProps throws",
        files: &[(
            "pages/g.tsx",
            "export async function getStaticProps() {\n  const x = 1;\n  throw new Error(\"gsp boom\");\n}\nexport default function P() { return <html><body>x</body></html>; }\n",
        )],
        message: "getStaticProps() threw: Error: gsp boom",
        location: "pages/g.tsx:3:9",
        source_line: "  throw new Error(\"gsp boom\");",
        extra: &["= while rendering /g"],
    },
    Case {
        name: "render throws",
        files: &[(
            "pages/r.tsx",
            "function Inner() {\n  const o = null;\n  return <p>{o.field}</p>;\n}\nexport default function P() { return <html><body><Inner /></body></html>; }\n",
        )],
        message: "render threw: TypeError: Cannot read properties of null (reading 'field')",
        location: "pages/r.tsx:3:16",
        source_line: "  return <p>{o.field}</p>;",
        extra: &["= while rendering /r"],
    },
    Case {
        name: "render error with a cause (R18)",
        files: &[(
            "pages/r.tsx",
            "function Inner() {\n  throw new Error(\"outer\", { cause: new Error(\"inner cause\") });\n}\nexport default function P() { return <html><body><Inner /></body></html>; }\n",
        )],
        message: "render threw: Error: outer",
        location: "pages/r.tsx:2:9",
        source_line: "  throw new Error(\"outer\", { cause: new Error(\"inner cause\") });",
        extra: &["= caused by: Error: inner cause"],
    },
    Case {
        name: "CSS syntax in an imported file (R18)",
        files: &[
            ("styles/global.css", "@import \"./part.css\";\n"),
            ("styles/part.css", ".a{}\n.b{}\n.c{}\n.d { --x: ]; }\n"),
            (
                "pages/index.tsx",
                "import \"../styles/global.css\";\nexport default function P() { return <html><body>x</body></html>; }\n",
            ),
        ],
        message: "CSS: Unexpected token CloseSquareBracket",
        location: "styles/part.css:4:11",
        source_line: ".d { --x: ]; }",
        extra: &[],
    },
    Case {
        name: "missing CSS import (R18)",
        files: &[
            (
                "styles/global.css",
                ".a{}\n.b{}\n.c{}\n.d{}\n@import \"./missing.css\";\n",
            ),
            (
                "pages/index.tsx",
                "import \"../styles/global.css\";\nexport default function P() { return <html><body>x</body></html>; }\n",
            ),
        ],
        message: "CSS: failed to resolve authored CSS import \"./missing.css\" from styles/global.css: relative CSS file \"styles/./missing.css\" does not exist",
        location: "styles/global.css:5:1",
        source_line: "@import \"./missing.css\";",
        extra: &[],
    },
    Case {
        name: "Wind typo",
        files: &[
            ("zfb.config.json", r#"{"wind":{"spec":1}}"#),
            (
                "pages/index.tsx",
                "export default function P() { return <html><body><div className=\"flex justify-centre\">x</div></body></html>; }\n",
            ),
        ],
        message: "ZW006 justify-centre: unknown value or token centre (did you mean `justify-center`?)",
        location: "pages/index.tsx:1:",
        source_line: "export default function P()",
        extra: &[],
    },
    Case {
        name: "window at island module scope (R18)",
        files: &[
            (
                "components/C.tsx",
                "const w = window.innerWidth;\nexport default function C() { return <b>{w}</b>; }\n",
            ),
            (
                "pages/index.tsx",
                "import C from \"../components/C.tsx\";\nexport default function P() { return <html><body><C client:load /></body></html>; }\n",
            ),
        ],
        message: "ReferenceError: window is not defined",
        location: "components/C.tsx:1:11",
        source_line: "const w = window.innerWidth;",
        extra: &["help: `window` exists only in the browser; read it inside an event handler or effect"],
    },
];

fn project(case: &Case) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("pages")).unwrap();
    fs::write(root.join("pages/index.tsx"), PAGE).unwrap();
    if !case
        .files
        .iter()
        .any(|(path, _)| path.starts_with("zfb.config"))
    {
        fs::write(root.join("zfb.config.json"), "{}").unwrap();
    }
    for (path, body) in case.files {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    dir
}

/// `zfb build` in `root`; `None` on a binary built without V8.
///
/// Colour is decided entirely by this helper, not by the host environment.
/// `supports-color` consults `FORCE_COLOR` before `CLICOLOR_FORCE`, and
/// `TERM=dumb` disables colour when neither force variable is set, so both
/// modes override those variables explicitly.
fn build(root: &Path, colour: bool) -> Option<(i32, String)> {
    let mut command = Command::new(zfb_binary!());
    command
        .arg("build")
        .current_dir(root)
        .env_remove("NO_COLOR");
    if colour {
        command
            .env("FORCE_COLOR", "1")
            .env("CLICOLOR_FORCE", "1")
            .env("TERM", "xterm-256color");
    } else {
        command
            .env_remove("CLICOLOR_FORCE")
            .env_remove("FORCE_COLOR")
            .env("TERM", "dumb");
    }
    let output = command.output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if stderr.contains("direct-v8 = off") {
        return None;
    }
    Some((output.status.code().unwrap_or(-1), stderr))
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            for inner in chars.by_ref() {
                if inner.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn check(case: &Case, stderr: &str, mode: &str) {
    let context = format!("[{} / {mode}]\n{stderr}", case.name);
    assert_eq!(
        stderr.matches(case.message).count(),
        1,
        "message printed once {context}"
    );
    assert_eq!(
        stderr.matches(&format!("error: {}", case.message)).count(),
        1,
        "one error prefix {context}"
    );
    assert!(
        stderr.contains(&format!(" --> {}", case.location)),
        "authored location {context}"
    );
    assert!(
        stderr
            .lines()
            .any(|line| line.contains(" | ") && line.contains(case.source_line)),
        "source frame {context}"
    );
    for extra in case.extra {
        assert!(stderr.contains(extra), "missing {extra:?} {context}");
    }
    for internal in [
        "file:///zfb/",
        "file:///zfb-config-eval/",
        "zfb-bundler-",
        "renderer step failed",
        "\n  caused by: ",
    ] {
        assert!(!stderr.contains(internal), "leaked {internal:?} {context}");
    }
}

#[test]
fn each_mistake_is_reported_once_with_its_authored_location() {
    for case in CASES {
        let dir = project(case);
        let Some((code, piped)) = build(dir.path(), false) else {
            return;
        };
        assert_eq!(code, 1, "[{}] exit code\n{piped}", case.name);
        assert!(
            !piped.contains('\u{1b}'),
            "[{}] no colour in a pipe\n{piped}",
            case.name
        );
        check(case, &piped, "pipe");

        let (code, coloured) = build(dir.path(), true).unwrap();
        assert_eq!(code, 1, "[{}] exit code\n{coloured}", case.name);
        assert!(
            coloured.contains('\u{1b}'),
            "[{}] colour forced\n{coloured}",
            case.name
        );
        check(case, &strip_ansi(&coloured), "colour");
    }
}

#[test]
fn verbose_shows_the_internal_chain() {
    let case = CASES
        .iter()
        .find(|c| c.name == "getStaticProps throws")
        .unwrap();
    let dir = project(case);
    let Some(_) = build(dir.path(), false) else {
        return;
    };
    let output = Command::new(zfb_binary!())
        .args(["--verbose", "build"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(" --> pages/g.tsx:3:9"), "{stderr}");
    assert!(
        stderr.contains("caused by: renderer step failed"),
        "{stderr}"
    );
    assert!(stderr.contains("file:///zfb/"), "{stderr}");
}

#[test]
fn a_dynamic_markdown_page_is_skipped_with_a_warning() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("pages")).unwrap();
    fs::write(root.join("pages/index.tsx"), PAGE).unwrap();
    fs::write(root.join("pages/[slug].md"), "# x\n").unwrap();
    let Some((code, stderr)) = build(root, false) else {
        return;
    };
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(
        stderr
            .matches("zfb warn: ZB032 pages/[slug].md: dynamic .md / .html page routes are not supported")
            .count(),
        1,
        "{stderr}"
    );
}

#[test]
fn page_console_output_is_printed_once() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("pages")).unwrap();
    fs::write(
        root.join("pages/index.tsx"),
        "export default function P() { console.log(\"CONSOLE-MARKER\"); throw new Error(\"x\"); }\n",
    )
    .unwrap();
    fs::write(
        root.join("pages/ok.tsx"),
        "export default function P() { console.log(\"GREEN-MARKER\"); return <html><body>x</body></html>; }\n",
    )
    .unwrap();
    let Some(_) = build(root, false) else {
        return;
    };
    let output = Command::new(zfb_binary!())
        .arg("build")
        .current_dir(root)
        .output()
        .unwrap();
    let failed = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    // Once as the console line; the source frame quotes the call too.
    assert_eq!(
        failed
            .lines()
            .filter(|l| l.contains("CONSOLE-MARKER") && !l.contains(" | "))
            .count(),
        1,
        "{failed}"
    );
    assert!(
        !failed.contains("backend logs at render failure"),
        "{failed}"
    );

    fs::remove_file(root.join("pages/index.tsx")).unwrap();
    fs::write(root.join("pages/index.tsx"), PAGE).unwrap();
    let output = Command::new(zfb_binary!())
        .arg("build")
        .current_dir(root)
        .output()
        .unwrap();
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "{all}");
    assert_eq!(
        all.lines().filter(|l| l.contains("GREEN-MARKER")).count(),
        1,
        "{all}"
    );
    assert!(!all.contains("runtime logs:"), "{all}");
}
