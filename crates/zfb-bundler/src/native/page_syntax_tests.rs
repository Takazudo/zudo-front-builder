//! #5327: the dev page syntax check must agree with the bundle. Every case is
//! bundled for real; a file the bundle accepts must pass the check, and a
//! file it rejects must fail it.
use super::page_syntax::script_syntax_error;
use crate::request::{BundleRequest, External, Loader, OutputLayout, Platform};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "zfb-native-page-syntax-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        let root = fs::canonicalize(path).unwrap();
        fs::write(
            root.join("tsconfig.json"),
            r#"{"compilerOptions":{"baseUrl":".","paths":{},"jsx":"react-jsx","jsxImportSource":"preact"}}"#,
        )
        .unwrap();
        Self(root)
    }

    /// Bundle `pages/<name>` alone, the way the SSR pass loads a page.
    fn bundles(&self, name: &str, body: &str, loaders: &[(String, Loader)]) -> bool {
        let page = self.0.join("pages").join(name);
        fs::create_dir_all(page.parent().unwrap()).unwrap();
        fs::write(&page, body).unwrap();
        fs::write(
            self.0.join("entry.mjs"),
            format!("import * as page from \"./pages/{name}\";\nexport default page;\n"),
        )
        .unwrap();
        let mut request = BundleRequest::new(
            &self.0,
            "entry.mjs",
            OutputLayout::file("out/bundle.mjs"),
            Platform::Neutral,
        );
        request.externals = vec![External::Prefix("preact".into())];
        request.tsconfig = Some("tsconfig.json".into());
        request.loaders = loaders.to_vec();
        crate::bundle(&request).is_ok()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn check(name: &str, body: &str, loaders: &[(String, Loader)]) -> Option<String> {
    script_syntax_error(Path::new("pages").join(name).as_path(), body, loaders)
}

const VALID: &[(&str, &str)] = &[
    (
        "generic.tsx",
        "type P<T> = { items: T[] };\nexport default function Page<T,>({ items }: P<T>) {\n  return <ul>{items.map((i) => <li>{String(i)}</li>)}</ul>;\n}\n",
    ),
    (
        "typed.ts",
        "enum Kind { A = 1 }\nconst x = <number>(1 as unknown);\nexport default function Page(): string { return `${Kind.A}${x}`; }\n",
    ),
    (
        "plain.js",
        "const re = /<p>[a-z]+<\\/p>/u;\nexport default function Page() { return re.source; }\n",
    ),
    ("view.jsx", "export default function Page() { return <><p>hi</p></>; }\n"),
    ("top.mjs", "const v = await Promise.resolve(1);\nexport default () => v;\n"),
    (
        "bom.tsx",
        "\u{feff}export default function Page() { return <main>bom</main>; }\n",
    ),
];

const BROKEN: &[(&str, &str)] = &[
    (
        "broken.tsx",
        "export default function Page() {\n  return <main>;\n}\n",
    ),
    (
        "jsx-in.js",
        "export default function Page() { return <p>no jsx in .js</p>; }\n",
    ),
    (
        "types-in.jsx",
        "const n: number = 1;\nexport default () => n;\n",
    ),
    (
        "arrow.ts",
        "export default () => <div>no jsx in .ts</div>;\n",
    ),
    (
        "unclosed.mts",
        "export default function Page() {\n  return 1;\n",
    ),
];

#[test]
fn a_page_the_bundle_accepts_passes_the_check() {
    let fixture = Fixture::new();
    for (name, body) in VALID {
        assert!(fixture.bundles(name, body, &[]), "{name} should bundle");
        assert_eq!(check(name, body, &[]), None, "{name}");
    }
}

#[test]
fn a_page_the_bundle_rejects_fails_the_check_with_its_position() {
    let fixture = Fixture::new();
    for (name, body) in BROKEN {
        assert!(
            !fixture.bundles(name, body, &[]),
            "{name} should not bundle"
        );
        assert!(check(name, body, &[]).is_some(), "{name}");
    }
    let error = check(BROKEN[0].0, BROKEN[0].1, &[]).unwrap();
    assert!(
        error.starts_with("2:") || error.starts_with("3:"),
        "{error}"
    );
}

#[test]
fn the_request_loaders_decide_how_a_page_is_parsed() {
    let fixture = Fixture::new();
    let (name, body) = ("jsx-in.js", BROKEN[1].1);
    let jsx = vec![(".js".to_string(), Loader::Jsx)];
    assert!(fixture.bundles(name, body, &jsx));
    assert_eq!(check(name, body, &jsx), None);
    // A file not loaded as a script is never reported.
    let text = vec![(".js".to_string(), Loader::Text)];
    assert_eq!(check(name, "not { js", &text), None);
    assert_eq!(check("data.json", "{", &[]), None);
}
