//! Windows-only decoded output validation (#5171). No illegal source filename
//! ever reaches the filesystem. Give each value its own build so an earlier
//! diagnostic cannot mask a missing rejection.
use super::{build, dump, page_with_paths, write_project};

#[test]
fn decoded_native_windows_rejections() {
    let forbidden = "contains a character Windows cannot store";
    let ending = "ends with a dot or space";
    let device = "is a reserved Windows device name";
    for (slug, reason) in [
        ("a<b", forbidden),
        ("a>b", forbidden),
        ("a:b", forbidden),
        ("a\"b", forbidden),
        ("a|b", forbidden),
        ("a?b", forbidden),
        ("a*b", forbidden),
        ("ending.", ending),
        ("ending ", ending),
        ("CON", device),
        ("PRN", device),
        ("AUX", device),
        ("NUL", device),
        ("COM1", device),
        ("LPT1", device),
        ("cOn.txt", device),
        ("NuL.tar.gz", device),
        ("Com9.dat", device),
        ("LpT9", device),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let paths = format!(
            "export function paths() {{ return [{{ params: {{ slug: {} }} }}]; }}",
            serde_json::to_string(slug).unwrap()
        );
        write_project(tmp.path(), &page_with_paths(&paths));
        let output = build(tmp.path());
        let url = format!("/{}", zfb_render::paths::canonical_encode_path(slug));
        let expected =
            format!("cannot write URL {url:?} to disk: output path component {slug:?} {reason}");
        assert!(
            !output.status.success() && String::from_utf8_lossy(&output.stderr).contains(&expected),
            "expected build failure containing {expected:?}\n{}",
            dump(&output)
        );
        assert!(
            !tmp.path().join("dist/index.html").try_exists().unwrap(),
            "published a page despite {slug:?}"
        );
        eprintln!("rejected {url} ({slug:?}): {reason}");
    }
}
