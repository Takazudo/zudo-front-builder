//! rob-3 (#5277): config shapes, unknown keys, missing collection folders
//! and `base` values that zfb 10.1.0 accepted silently (exit 0, no message).
//!
//! - R12: `export default Promise.resolve({...})` and `export default []`
//!   built with every default; a misspelled key such as `outDirr` was
//!   ignored; a missing collection folder was an empty collection.
//! - R10: a UTF-8 byte order mark broke JSON configs and JSON imports.
//! - R11: symlinked pages, content files and public files were skipped.
//! - R17: `base: "/../../"` copied public files above the output folder and
//!   `"/a?b#c/"` became a folder name.
//!
//! - #5266: a plugin's `ctx.config` carried `null` for every optional field
//!   the user did not set (`base`, `site`, `bundle.exclude`, ...), where the
//!   published `ZfbConfig` type says the field is absent.
//!
//! Each case runs the real `zfb build` and checks the exit code, the
//! message and, for `base`, that nothing was written outside the project.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use zfb_test_utils::zfb_binary;

fn project(root: &Path, config_name: &str, config: &str) {
    fs::create_dir_all(root.join("pages")).unwrap();
    fs::create_dir_all(root.join("public")).unwrap();
    fs::write(
        root.join("pages/index.tsx"),
        "export default function Page() {\n  return <html><body><p>home</p></body></html>;\n}\n",
    )
    .unwrap();
    fs::write(root.join("public/f.txt"), "f\n").unwrap();
    fs::write(root.join(config_name), config).unwrap();
}

fn build(root: &Path) -> Output {
    Command::new(zfb_binary!())
        .arg("build")
        .current_dir(root)
        .output()
        .expect("spawn `zfb build`")
}

fn walk_files(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(walk_files(&path));
        } else {
            out.push(path);
        }
    }
    out
}

fn dump(out: &Output) -> String {
    format!(
        "status={:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn assert_refused(config_name: &str, config: &str, expected: &[&str]) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    project(&root, config_name, config);
    let out = build(&root);
    assert!(
        !out.status.success(),
        "the config must be refused\n{}",
        dump(&out)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    for needle in expected {
        assert!(
            stderr.contains(needle),
            "expected {needle:?}\n{}",
            dump(&out)
        );
    }
    assert!(
        !tmp.path().join("f.txt").exists(),
        "nothing may be written outside the project"
    );
}

fn assert_warned(config: &str, expected: &[&str]) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    project(&root, "zfb.config.json", config);
    let out = build(&root);
    assert!(
        out.status.success(),
        "a warning must not fail the build\n{}",
        dump(&out)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    for needle in expected {
        assert!(
            stderr.contains(needle),
            "expected {needle:?}\n{}",
            dump(&out)
        );
    }
}

#[test]
fn a_promise_default_export_is_refused() {
    assert_refused(
        "zfb.config.ts",
        "export default Promise.resolve({ outDir: \"zz\" });\n",
        &["the default export is a Promise", "top-level `await`"],
    );
}

#[test]
fn an_array_default_export_is_refused() {
    assert_refused("zfb.config.ts", "export default [];\n", &["plain object"]);
}

#[test]
fn an_array_json_config_is_refused() {
    assert_refused("zfb.config.json", "[]\n", &["is an array, not an object"]);
}

#[test]
fn a_misspelled_top_level_key_is_warned_about() {
    assert_warned(
        "{ \"outDirr\": \"zz\" }\n",
        &[
            "ZB035",
            "unknown config key `outDirr` is ignored; did you mean `outDir`?",
        ],
    );
}

#[test]
fn misspelled_top_level_and_markdown_keys_are_warned_about() {
    assert_warned(
        "{ \"trailingSlashh\": true, \"markdown\": { \"hardBreak\": true } }\n",
        &[
            "did you mean `trailingSlash`?",
            "did you mean `markdown.hardBreaks`?",
        ],
    );
}

#[test]
fn a_missing_collection_folder_is_warned_about() {
    assert_warned(
        "{ \"collections\": [{ \"name\": \"posts\", \"path\": \"content/posts\" }] }\n",
        &["ZB036", "collection \"posts\"", "does not exist"],
    );
}

#[test]
fn a_base_with_dot_dot_segments_is_refused() {
    assert_refused(
        "zfb.config.json",
        "{ \"base\": \"/../../\", \"copyPublicWithBase\": true }\n",
        &["contains a `.` or `..` segment", "zfb 10.1.0"],
    );
}

#[test]
fn a_base_with_query_or_fragment_is_refused() {
    assert_refused(
        "zfb.config.json",
        "{ \"base\": \"/a?b#c/\", \"copyPublicWithBase\": true }\n",
        &["contains `?` or `#`"],
    );
}

// R10: zfb 10.1.0 failed both builds below with "expected value at line 1
// column 1" because the UTF-8 byte order mark stayed in the text.

#[test]
fn a_config_json_with_a_bom_loads() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    project(
        &root,
        "zfb.config.json",
        "\u{feff}{ \"outDir\": \"out\" }\n",
    );
    let out = build(&root);
    assert!(out.status.success(), "{}", dump(&out));
    assert!(root.join("out/index.html").is_file(), "{}", dump(&out));
}

#[test]
fn a_json_import_with_a_bom_builds() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    project(&root, "zfb.config.json", "{}\n");
    fs::write(
        root.join("pages/data.json"),
        "\u{feff}{ \"v\": \"BOM_VALUE\" }",
    )
    .unwrap();
    fs::write(
        root.join("pages/index.tsx"),
        "import data from \"./data.json\";\nexport default function Page() {\n  return <html><body><p>{data.v}</p></body></html>;\n}\n",
    )
    .unwrap();
    let out = build(&root);
    assert!(out.status.success(), "{}", dump(&out));
    let html = fs::read_to_string(root.join("dist/index.html")).unwrap();
    assert!(html.contains("BOM_VALUE"), "{html}");
}

// R11: zfb 10.1.0 skipped every symlinked page, content file and public
// file without a message (exit 0). Links that stay inside the project are
// now followed; links out of the project are skipped with ZB038.
#[cfg(unix)]
#[test]
fn links_inside_the_project_are_built_and_links_outside_are_named() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    project(
        &root,
        "zfb.config.json",
        "{ \"collections\": [{ \"name\": \"posts\", \"path\": \"content/posts\" }] }\n",
    );
    let shared = root.join("shared");
    fs::create_dir_all(&shared).unwrap();
    fs::create_dir_all(root.join("content/posts")).unwrap();
    let post = |title: &str| format!("---\ntitle: {title}\n---\n\nbody\n");
    fs::write(root.join("content/posts/plain.md"), post("PLAIN_POST")).unwrap();
    fs::write(shared.join("linked.md"), post("LINKED_POST")).unwrap();
    fs::write(tmp.path().join("outside.md"), post("OUTSIDE_POST")).unwrap();
    symlink(
        shared.join("linked.md"),
        root.join("content/posts/linked.md"),
    )
    .unwrap();
    symlink(
        tmp.path().join("outside.md"),
        root.join("content/posts/outside.md"),
    )
    .unwrap();
    // A linked folder of MDX entries: the body must render, not only the
    // title (base/robust CI review). A broken link is skipped, not fatal.
    fs::create_dir_all(shared.join("more")).unwrap();
    fs::write(
        shared.join("more/deep.mdx"),
        "---\ntitle: DEEP_POST\n---\n\nLINKED_MDX_BODY\n",
    )
    .unwrap();
    symlink(shared.join("more"), root.join("content/posts/more")).unwrap();
    symlink(shared.join("gone.md"), root.join("content/posts/broken.md")).unwrap();
    fs::create_dir_all(root.join("pages/posts")).unwrap();
    fs::write(
        root.join("pages/posts/[...slug].tsx"),
        r#"import { defaultComponents } from "@takazudo/zfb";
import type { EntryMeta, PathsContext, StaticPropsContext } from "@takazudo/zfb/content";

export async function paths({ content }: PathsContext) {
  const posts = await content.list<"posts", { title: string }>("posts");
  return posts.map((post) => ({ params: { slug: post.id.split("/") }, props: { post } }));
}

export async function getStaticProps({ content, props }: StaticPropsContext) {
  const { post } = props as { post: EntryMeta<{ title: string }> };
  return { props: { prepared: await content.prepare(post.ref) } };
}

export default function Post({ prepared }: { prepared: any }) {
  return <html><body><article><prepared.Content components={{ ...defaultComponents }} /></article></body></html>;
}
"#,
    )
    .unwrap();
    fs::write(
        root.join("pages/index.tsx"),
        r#"import type { StaticPropsContext } from "@takazudo/zfb/content";

export async function getStaticProps({ content }: StaticPropsContext) {
  const posts = await content.list<"posts", { title: string }>("posts");
  return { props: { titles: posts.map((p) => p.data.title).sort() } };
}

export default function Home({ titles }: { titles: string[] }) {
  return <html><body><p>{titles.join(",")}</p></body></html>;
}
"#,
    )
    .unwrap();
    let page = "export default function Page() {\n  return <html><body><p>LINKED_PAGE</p></body></html>;\n}\n";
    // The linked page holds an Island: its component must ship in the
    // islands bundle, not only render on the server.
    fs::create_dir_all(root.join("components")).unwrap();
    fs::write(
        root.join("components/mark.tsx"),
        "'use client';\nexport function Mark() {\n  return <b>LINKED_ISLAND_MARK</b>;\n}\n",
    )
    .unwrap();
    fs::write(
        shared.join("about.tsx"),
        "import { Island } from '@takazudo/zfb';\nimport { Mark } from '../components/mark';\n\nexport default function Page() {\n  return <html><body><p>LINKED_PAGE</p><Island when=\"load\"><Mark /></Island></body></html>;\n}\n",
    )
    .unwrap();
    fs::write(tmp.path().join("escape.tsx"), page).unwrap();
    symlink(shared.join("about.tsx"), root.join("pages/about.tsx")).unwrap();
    symlink(shared.join("gone.tsx"), root.join("pages/broken.tsx")).unwrap();
    symlink(tmp.path().join("escape.tsx"), root.join("pages/escape.tsx")).unwrap();
    fs::write(shared.join("f.txt"), "LINKED_PUBLIC").unwrap();
    fs::write(tmp.path().join("secret.txt"), "SECRET").unwrap();
    fs::remove_file(root.join("public/f.txt")).unwrap();
    symlink(shared.join("f.txt"), root.join("public/f.txt")).unwrap();
    symlink(
        tmp.path().join("secret.txt"),
        root.join("public/secret.txt"),
    )
    .unwrap();

    let out = build(&root);
    assert!(out.status.success(), "{}", dump(&out));
    let dist = root.join("dist");
    let home = fs::read_to_string(dist.join("index.html")).unwrap();
    assert!(home.contains("DEEP_POST,LINKED_POST,PLAIN_POST"), "{home}");
    let deep = fs::read_to_string(dist.join("posts/more/deep/index.html"))
        .or_else(|_| fs::read_to_string(dist.join("posts/more/deep.html")))
        .unwrap_or_default();
    assert!(deep.contains("LINKED_MDX_BODY"), "{}", dump(&out));
    assert!(!home.contains("OUTSIDE_POST"), "{home}");
    let about = fs::read_to_string(dist.join("about/index.html"))
        .or_else(|_| fs::read_to_string(dist.join("about.html")))
        .unwrap_or_default();
    assert!(about.contains("LINKED_PAGE"), "{}", dump(&out));
    let island_shipped = walk_files(&dist).into_iter().any(|path| {
        path.extension().is_some_and(|ext| ext == "js")
            && fs::read_to_string(&path).is_ok_and(|js| js.contains("LINKED_ISLAND_MARK"))
    });
    assert!(
        island_shipped,
        "the linked page's island is not in any script\n{}",
        dump(&out)
    );
    assert!(!dist.join("escape").exists() && !dist.join("escape.html").exists());
    assert_eq!(
        fs::read_to_string(dist.join("f.txt")).unwrap(),
        "LINKED_PUBLIC"
    );
    assert!(!dist.join("secret.txt").exists());
    let stderr = String::from_utf8_lossy(&out.stderr);
    for link in [
        "outside.md",
        "escape.tsx",
        "secret.txt",
        "broken.md",
        "broken.tsx",
    ] {
        assert!(
            stderr
                .lines()
                .any(|line| line.contains("ZB038") && line.contains(link)),
            "expected a ZB038 warning naming {link}\n{}",
            dump(&out)
        );
    }
}

// #5280: zfb 10.1.0 wrote an empty file for a page whose default export
// returned null or undefined, with exit 0.
#[test]
fn a_page_that_returns_nothing_fails_and_an_empty_string_is_written() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    project(&root, "zfb.config.json", "{}\n");
    fs::write(
        root.join("pages/blank.txt.tsx"),
        "export default function Blank() {\n  return \"\";\n}\n",
    )
    .unwrap();
    let out = build(&root);
    assert!(out.status.success(), "{}", dump(&out));
    assert_eq!(fs::read_to_string(root.join("dist/blank.txt")).unwrap(), "");

    for (name, value) in [("empty.tsx", "null"), ("data.json.tsx", "undefined")] {
        let page = root.join("pages").join(name);
        fs::write(
            &page,
            format!("export default function Nothing() {{\n  return {value};\n}}\n"),
        )
        .unwrap();
        let out = build(&root);
        assert!(!out.status.success(), "{name} must fail\n{}", dump(&out));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(&format!("returned {value}"))
                && stderr.contains("\"\" for an intentionally empty file"),
            "{name}\n{}",
            dump(&out)
        );
        fs::remove_file(&page).unwrap();
    }
}

const PRINT_CONFIG_PLUGIN: &str = "export default {\n  name: \"print-config\",\n  setup(ctx) {\n    console.log(\"CONFIG \" + JSON.stringify(ctx.config));\n  },\n};\n";

/// `ctx.config` as the `print-config` plugin saw it in a real `zfb build`;
/// `None` when the binary has no plugin host.
fn plugin_config(config: &str) -> Option<serde_json::Value> {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    project(&root, "zfb.config.ts", config);
    fs::create_dir_all(root.join("plugins")).unwrap();
    fs::write(root.join("plugins/print-config.mjs"), PRINT_CONFIG_PLUGIN).unwrap();
    fs::create_dir_all(root.join("content/docs")).unwrap();
    let out = build(&root);
    let stderr = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if !out.status.success()
        && zfb_test_utils::skip_if_v8_off("build_config_robustness_e2e", &stderr)
    {
        return None;
    }
    assert!(out.status.success(), "{}", dump(&out));
    let json = stderr
        .lines()
        .find_map(|line| {
            line.split_once("plugin:print-config: CONFIG ")
                .map(|(_, j)| j)
        })
        .unwrap_or_else(|| panic!("no CONFIG line\n{}", dump(&out)));
    Some(serde_json::from_str(json).unwrap())
}

/// JSON paths of every `null` in `value`.
fn null_paths(value: &serde_json::Value, path: &str, out: &mut Vec<String>) {
    match value {
        serde_json::Value::Null => out.push(path.to_string()),
        serde_json::Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                null_paths(item, &format!("{path}[{i}]"), out);
            }
        }
        serde_json::Value::Object(map) => {
            for (key, item) in map {
                null_paths(item, &format!("{path}.{key}"), out);
            }
        }
        _ => {}
    }
}

fn assert_no_nulls(config: &serde_json::Value) {
    let mut nulls = Vec::new();
    null_paths(config, "config", &mut nulls);
    assert!(nulls.is_empty(), "null fields {nulls:?} in {config}");
}

#[test]
fn a_plugin_sees_unset_top_level_fields_as_absent() {
    let Some(config) = plugin_config(
        "export default {\n  plugins: [{ name: \"./plugins/print-config.mjs\" }],\n};\n",
    ) else {
        return;
    };
    // The fields #5266 found as `null` with zfb 10.1.0.
    for key in [
        "host",
        "port",
        "prefetch",
        "bundle",
        "adapter",
        "codeHighlight",
        "resolveMarkdownLinks",
        "base",
        "markdown",
        "emitRoutesManifest",
        "site",
        "pluginHookTimeoutSecs",
        "watchPollIntervalMs",
    ] {
        assert!(
            config.get(key).is_none(),
            "{key} must be absent in {config}"
        );
    }
    assert_no_nulls(&config);
    assert_eq!(config["outDir"], "dist", "{config}");
}

#[test]
fn a_plugin_sees_unset_nested_fields_as_absent_and_set_fields_as_written() {
    let Some(config) = plugin_config(
        r#"export default {
  plugins: [{ name: "./plugins/print-config.mjs" }],
  base: "/docs/",
  site: "https://example.com",
  collections: [{ name: "docs", path: "content/docs" }],
  prefetch: {},
  bundle: {},
  codeHighlight: {},
  resolveMarkdownLinks: {},
  markdown: { externalLinks: {}, gfm: {} },
};
"#,
    ) else {
        return;
    };
    assert_no_nulls(&config);
    assert_eq!(config["base"], "/docs/", "{config}");
    assert_eq!(config["site"], "https://example.com", "{config}");
    assert_eq!(config["collections"][0]["name"], "docs", "{config}");
    for (parent, key) in [
        ("prefetch", "disabled"),
        ("bundle", "exclude"),
        ("bundle", "define"),
        ("codeHighlight", "theme"),
        ("markdown", "toc"),
    ] {
        assert!(
            config[parent].is_object() && config[parent].get(key).is_none(),
            "{parent}.{key} must be absent in {config}"
        );
    }
}
