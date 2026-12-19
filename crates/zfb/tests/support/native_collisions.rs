//! #5170: use distinct source locations even on a case- and
//! normalization-insensitive volume.

use super::{
    assert_build_output, build, dump, fs, marker_page, page_with_paths, write_project, Path,
};

fn write_slug(root: &Path, slug: &str) {
    let value = serde_json::to_string(slug).unwrap();
    write_project(
        root,
        &page_with_paths(&format!(
            "export function paths() {{ return [{{ params: {{ slug: {value} }} }}]; }}"
        )),
    );
}

fn assert_collision(root: &Path, first: &str, second: &str, other_origin: &str) {
    let out = build(root);
    assert!(!out.status.success(), "{}", dump(&out));
    let stderr = String::from_utf8_lossy(&out.stderr).replace('\\', "/");
    for expected in [
        "output-path collision",
        "route /:slug",
        other_origin,
        &format!("{first}/index.html"),
        &format!("{second}/index.html"),
    ] {
        assert!(
            stderr.contains(expected),
            "missing {expected:?}\n{}",
            dump(&out)
        );
    }
    for dir in [first, second] {
        assert!(
            !root.join("dist").join(dir).join("index.html").exists(),
            "wrote {dir} before collision check"
        );
    }
}

#[test]
fn static_and_dynamic_outputs_collide_before_write() {
    for (page, slug) in [
        ("About", "about"),
        ("Straße", "STRASSE"),
        ("café", "cafe\u{301}"),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_slug(root, slug);
        fs::write(
            root.join(format!("pages/{page}.tsx")),
            marker_page("static"),
        )
        .unwrap();
        assert_collision(root, page, slug, &format!("route /{page}"));
    }
}

#[test]
fn public_output_must_match_exactly_for_page_precedence() {
    for name in ["About", "about"] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_slug(root, "about");
        let public = root.join("public").join(name);
        fs::create_dir_all(&public).unwrap();
        fs::write(public.join("index.html"), "public copy").unwrap();
        if name == "about" {
            assert_build_output(root, &build(root), &[("about", "post-about")]);
        } else {
            assert_collision(root, "about", name, "public/About/index.html");
        }
    }
}

#[test]
fn encoded_looking_separators_stay_in_one_component() {
    for slug in ["a%2Fb", "a%5Cb"] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_slug(root, slug);
        assert_build_output(root, &build(root), &[(slug, &format!("post-{slug}"))]);
        assert!(!root.join("dist/a/b").exists());
    }
}
