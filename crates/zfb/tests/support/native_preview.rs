//! #5170/#5171. Keep the fixture independent of Unix plugin infrastructure.
use super::{build, dump, fs, marker_page, process_guard::ProcessTreeGuard, zfb_binary, Path};
use reqwest::blocking::Client;
use std::{
    net::TcpListener,
    process::Command,
    time::{Duration, Instant},
};

// Canonical manifest URL, literal directory, distinct rendered marker.
const ROUTES: &[(&str, &str, &str)] = &[
    ("/%E6%97%A5%E6%9C%AC%E8%AA%9E", "日本語", "static-ja"),
    ("/caf%C3%A9", "café", "static-nfc"),
    ("/nfd/cafe%CC%81", "nfd/cafe\u{301}", "static-nfd"),
    ("/hello%20world", "hello world", "static-space"),
    (
        "/posts/%E6%9D%B1%E4%BA%AC",
        "posts/東京",
        "CROSS_MODE_BLOG_SLUG[東京]",
    ),
    ("/posts/a%20b", "posts/a b", "CROSS_MODE_BLOG_SLUG[a b]"),
    ("/posts/%2541", "posts/%41", "CROSS_MODE_BLOG_SLUG[%41]"),
    ("/posts/x%2By", "posts/x+y", "CROSS_MODE_BLOG_SLUG[x+y]"),
    ("/posts/a%2Cb", "posts/a,b", "CROSS_MODE_BLOG_SLUG[a,b]"),
    (
        "/docs/%E3%82%AC%E3%82%A4%E3%83%89/a%20b",
        "docs/ガイド/a b",
        "CROSS_MODE_DOCS_REST[ガイド|a b]",
    ),
    (
        "/docs/plain/page",
        "docs/plain/page",
        "CROSS_MODE_DOCS_REST[plain|page]",
    ),
];

fn indexes(dir: &Path, paths: &mut Vec<std::path::PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            indexes(&entry.path(), paths);
        } else if entry.file_name() == "index.html" {
            paths.push(entry.path());
        }
    }
}

#[test]
fn decoded_native_build_preview() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let pages = root.join("pages");
    fs::write(root.join("zfb.config.json"), "{}").unwrap();
    for (_, dir, marker) in &ROUTES[..4] {
        let file = pages.join(format!("{dir}.tsx"));
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, marker_page(marker)).unwrap();
    }
    for (file, source) in [
        (
            "posts/[slug].tsx",
            include_str!("../fixtures/preview-cross-mode/pages/posts/[slug].tsx"),
        ),
        (
            "docs/[...rest].tsx",
            include_str!("../fixtures/preview-cross-mode/pages/docs/[...rest].tsx"),
        ),
    ] {
        let file = pages.join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, source).unwrap();
    }
    let dist = root.join("dist");
    fs::create_dir_all(dist.join("caf%C3%A9")).unwrap();
    fs::write(dist.join("caf%C3%A9/index.html"), "stale").unwrap();
    let out = build(root);
    assert!(out.status.success(), "{}", dump(&out));
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(dist.join("__zfb/routes.json")).unwrap()).unwrap();
    let routes = manifest["routes"].as_array().unwrap();
    assert_eq!(routes.len(), ROUTES.len(), "{manifest}");
    let mut files = Vec::new();
    indexes(&dist, &mut files);
    eprintln!("{} enumerated {files:?}", zfb_binary!().display());
    assert_eq!(files.len(), ROUTES.len());
    for &(url, dir, marker) in ROUTES {
        let output = Path::new(dir).join("index.html");
        let file = dist.join(&output);
        assert!(files.contains(&file), "{file:?}");
        assert!(
            fs::read_to_string(file).unwrap().contains(marker),
            "{marker}"
        );
        if &url[1..] != dir {
            assert!(!dist.join(&url[1..]).exists(), "encoded duplicate {url}");
        }
        assert!(
            routes.iter().any(|r| r["url"] == url
                && r["output"].as_str().map(Path::new) == Some(output.as_path())),
            "{url}: {manifest}"
        );
    }
    serve(
        true,
        root,
        Command::new(zfb_binary!()).args(["preview", "--host", "127.0.0.1", "--port"]),
    );
    #[cfg(target_os = "macos")]
    serve(
        false,
        &dist,
        Command::new("python3").args(["-m", "http.server", "--bind", "127.0.0.1"]),
    );
}

fn serve(preview: bool, root: &Path, cmd: &mut Command) {
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let base = format!("http://127.0.0.1:{port}");
    let mut server = ProcessTreeGuard::spawn(cmd.current_dir(root).arg(port.to_string())).unwrap();
    let client = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        assert!(server.try_wait().unwrap().is_none(), "{cmd:?} exited");
        if client.get(format!("{base}/hello%20world/")).send().is_ok() {
            break;
        }
        assert!(Instant::now() < deadline, "{cmd:?} not ready");
        std::thread::sleep(Duration::from_millis(100));
    }
    for &(url, _, marker) in ROUTES {
        let response = client.get(format!("{base}{url}")).send().unwrap();
        assert_eq!(response.status(), 301, "{url}");
        assert_eq!(response.headers()["location"], format!("{url}/"));
        let response = client.get(format!("{base}{url}/")).send().unwrap();
        assert_eq!(response.status(), 200, "{url}");
        assert!(
            response.text().unwrap().contains(marker),
            "{url} missing {marker}"
        );
        eprintln!("{cmd:?} {url} -> 301 -> 200 {marker}");
    }
    for miss in ["/caf%25C3%25A9/", "/posts/a%2520b/", "/posts/%252541/"] {
        assert_eq!(
            client.get(format!("{base}{miss}")).send().unwrap().status(),
            404,
            "{miss}"
        );
    }
    // Python unquotes the entire path. Segment rejection is a preview contract.
    if preview {
        for separator in ["%2F", "%5C"] {
            assert_eq!(
                client
                    .get(format!("{base}/docs/plain{separator}page/"))
                    .send()
                    .unwrap()
                    .status(),
                404
            );
        }
    }
    server.kill_tree().unwrap();
}
