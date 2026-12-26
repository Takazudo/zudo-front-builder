//! `zfb dev` started while one page has a syntax error or one collection
//! entry is half-written (#5327).
//!
//! zfb 10.1.0 failed the whole dev bundle in both cases and answered 404 on
//! every route until the file was fixed. Now only the broken page fails,
//! the half-written entry is left out (reported once, with its file and
//! line), the other files keep updating, and each recovers once fixed. An
//! entry that was read correctly and is then broken keeps its last content,
//! as before. A syntax error in a module pages import fails only the pages
//! that use it (#5350). A route page that breaks while dev runs keeps open
//! tabs on their page under the error overlay until the fix (#5381).
//!
//! Takes the cross-binary flock, so the binary is in nextest's
//! `e2e-heavy-locked` group.
#![cfg(unix)]

use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use zfb_test_utils::{zfb_binary, CrossBinaryE2eLock};

const BOOT_DEADLINE: Duration = Duration::from_secs(120);
const REBUILD_DEADLINE: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(100);

const CONFIG: &str = r#"{ "collections": [{ "name": "posts", "path": "content/posts" }] }"#;

const INDEX: &str = r#"import type { EntryMeta, StaticPropsContext } from "@takazudo/zfb/content";

type PostData = { title: string };

export async function getStaticProps({ content }: StaticPropsContext) {
  const posts = await content.list<"posts", PostData>("posts");
  return { props: { posts: [...posts].sort((a, b) => a.id.localeCompare(b.id)) } };
}

export default function Home({ posts }: { posts: EntryMeta<PostData>[] }) {
  return (
    <html><body><ul>{posts.map((p) => <li>{`POST:${p.data.title}`}</li>)}</ul></body></html>
  );
}
"#;

const POST: &str = r#"import type { EntryMeta, PathsContext } from "@takazudo/zfb/content";

type PostData = { title: string };

export async function paths({ content }: PathsContext) {
  const posts = await content.list<"posts", PostData>("posts");
  return posts.map((post) => ({ params: { slug: post.id }, props: { post } }));
}

export default function Post({ post }: { post: EntryMeta<PostData> }) {
  return <html><body><h1>{`TITLE:${post.data.title}`}</h1></body></html>;
}
"#;

const BROKEN_PAGE: &str = "export default function Broken() {\n  return <main>;\n}\n";
/// The fixed page brings an island no other page uses.
const FIXED_PAGE: &str = "import { Island } from \"@takazudo/zfb\";\n\
     import { FixedProbe } from \"../components/fixed-probe\";\n\
     export default function Broken() { return <html><head><title>fixed</title></head>\
     <body>BROKEN_FIXED<Island when=\"load\"><FixedProbe /></Island></body></html>; }\n";
const FIXED_PROBE: &str = "\"use client\";\nexport function FixedProbe() { return <button>FIXED_ISLAND_MARKER</button>; }\n";
const HALF_ENTRY: &str = "---\ntitle: Half\n\nno closing line yet\n";

fn about(marker: &str) -> String {
    format!(
        "import {{ Island }} from \"@takazudo/zfb\";\n\
         import {{ Probe }} from \"../components/probe\";\n\
         export default function About() {{ return <html><head><title>about</title></head>\
         <body>{marker}<Island when=\"load\"><Probe /></Island></body></html>; }}\n"
    )
}

const PROBE: &str = "\"use client\";\nexport function Probe() { return <button>probe</button>; }\n";

/// The other pages keep their islands while one page is broken.
fn assert_island_script(body: &str) {
    assert!(
        body.contains("<script type=\"module\""),
        "no islands script: {body}"
    );
}

/// The islands bundle a page loads.
fn islands_bundle(port: u16, body: &str) -> String {
    let tag = "<script type=\"module\" src=\"";
    let start = body
        .find(tag)
        .unwrap_or_else(|| panic!("no islands script: {body}"))
        + tag.len();
    let src = &body[start..start + body[start..].find('"').unwrap()];
    let (status, bundle) = get(port, src, "*/*");
    assert_eq!(status, 200, "{src}: {bundle}");
    bundle
}

fn post(title: &str) -> String {
    format!("---\ntitle: {title}\n---\n\nbody\n")
}

fn project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("pages/posts")).unwrap();
    fs::create_dir_all(root.join("content/posts")).unwrap();
    fs::write(root.join("zfb.config.json"), CONFIG).unwrap();
    fs::write(root.join("pages/index.tsx"), INDEX).unwrap();
    fs::write(root.join("pages/posts/[slug].tsx"), POST).unwrap();
    fs::create_dir_all(root.join("components")).unwrap();
    fs::write(root.join("components/probe.tsx"), PROBE).unwrap();
    fs::write(root.join("components/fixed-probe.tsx"), FIXED_PROBE).unwrap();
    fs::write(root.join("pages/about.tsx"), about("ABOUT_V1")).unwrap();
    fs::write(root.join("content/posts/a.md"), post("Alpha")).unwrap();
    fs::write(root.join("content/posts/b.md"), post("Beta")).unwrap();
    dir
}

struct Server {
    child: Child,
    stdout: PathBuf,
    stderr: PathBuf,
    _logs: tempfile::TempDir,
}

impl Server {
    fn spawn(command: &mut Command) -> Self {
        let logs = tempfile::tempdir().unwrap();
        let stdout = logs.path().join("stdout.log");
        let stderr = logs.path().join("stderr.log");
        let child = command
            .env("NO_COLOR", "1")
            .env_remove("CLICOLOR_FORCE")
            .env_remove("FORCE_COLOR")
            .stdin(Stdio::null())
            .stdout(fs::File::create(&stdout).unwrap())
            .stderr(fs::File::create(&stderr).unwrap())
            .spawn()
            .expect("spawn zfb");
        Self {
            child,
            stdout,
            stderr,
            _logs: logs,
        }
    }

    fn stdout(&self) -> String {
        fs::read_to_string(&self.stdout).unwrap_or_default()
    }

    fn stderr(&self) -> String {
        fs::read_to_string(&self.stderr).unwrap_or_default()
    }

    fn logs(&self) -> String {
        format!(
            "--- stdout ---\n{}\n--- stderr ---\n{}",
            self.stdout(),
            self.stderr()
        )
    }

    fn v8_off(&self) -> bool {
        self.stderr().contains("direct-v8 = off")
    }

    /// Wait until stdout holds a line matching `want`, or the process exits.
    fn wait_for_line(&mut self, deadline: Duration, want: impl Fn(&str) -> bool) -> Option<String> {
        let start = Instant::now();
        while start.elapsed() < deadline {
            if let Some(line) = self.stdout().lines().find(|line| want(line)) {
                return Some(line.to_string());
            }
            if self.child.try_wait().unwrap().is_some() {
                return self
                    .stdout()
                    .lines()
                    .find(|line| want(line))
                    .map(String::from);
            }
            std::thread::sleep(POLL);
        }
        None
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn zfb(root: &Path) -> Command {
    let mut command = Command::new(zfb_binary!());
    command.current_dir(root);
    command
}

fn ready_port(line: &str) -> u16 {
    let url = line
        .split("http://")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .unwrap_or_else(|| panic!("no URL in {line:?}"));
    let port = url.rsplit_once(':').unwrap().1.trim_end_matches('/');
    port.parse()
        .unwrap_or_else(|_| panic!("no port in {line:?}"))
}

/// One HTTP/1.1 GET; returns the status and body.
fn get(port: u16, path: &str, accept: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(60)))
        .unwrap();
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: localhost:{port}\r\nAccept: {accept}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let status = response
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or_else(|| panic!("no status in {response:?}"));
    let body = response
        .split_once("\r\n\r\n")
        .map(|(_, body)| body.to_string())
        .unwrap_or_default();
    (status, body)
}

/// Poll `path` until `check` accepts the response.
fn poll(port: u16, path: &str, check: impl Fn(u16, &str) -> bool) -> (u16, String) {
    let start = Instant::now();
    loop {
        let (status, body) = get(port, path, "text/html");
        if check(status, &body) || start.elapsed() > REBUILD_DEADLINE {
            return (status, body);
        }
        std::thread::sleep(POLL);
    }
}

fn boot(root: &Path) -> Option<(Server, u16)> {
    let mut server = Server::spawn(zfb(root).arg("dev").args(["--port", "0"]));
    let ready = server.wait_for_line(BOOT_DEADLINE, |line| line.contains("ready on "));
    if server.v8_off() {
        eprintln!("skipping: binary built without V8");
        return None;
    }
    let ready = ready.unwrap_or_else(|| panic!("no ready line\n{}", server.logs()));
    let port = ready_port(&ready);
    Some((server, port))
}

/// Start `zfb --verbose dev` and wait only for the bound port: a module
/// broken at boot fails the whole first bundle, so `ready on` comes only
/// after the fix.
fn boot_listening(root: &Path) -> Option<(Server, u16)> {
    let mut server = Server::spawn(zfb(root).args(["--verbose", "dev", "--port", "0"]));
    let listening = server.wait_for_line(BOOT_DEADLINE, |line| line.contains("listening on "));
    if server.v8_off() {
        eprintln!("skipping: binary built without V8");
        return None;
    }
    let listening = listening.unwrap_or_else(|| panic!("no listening line\n{}", server.logs()));
    let port = listening
        .split("listening on ")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|address| address.rsplit_once(':'))
        .and_then(|(_, port)| port.parse().ok())
        .unwrap_or_else(|| panic!("no port in {listening:?}"));
    Some((server, port))
}

#[test]
fn a_broken_page_and_a_half_written_entry_at_boot_leave_the_rest_served() {
    let _lock = CrossBinaryE2eLock::acquire();
    let dir = project();
    let root = dir.path();
    fs::write(root.join("pages/broken.tsx"), BROKEN_PAGE).unwrap();
    fs::write(root.join("content/posts/half.md"), HALF_ENTRY).unwrap();
    let Some((server, port)) = boot(root) else {
        return;
    };

    let (status, body) = poll(port, "/", |status, _| status == 200);
    assert_eq!(status, 200, "{body}\n{}", server.logs());
    assert!(
        body.contains("POST:Alpha") && body.contains("POST:Beta"),
        "{body}"
    );
    assert!(!body.contains("POST:Half"), "{body}");
    let (status, body) = get(port, "/posts/a", "text/html");
    assert_eq!(status, 200, "{body}\n{}", server.logs());
    assert!(body.contains("TITLE:Alpha"), "{body}");
    let (status, body) = get(port, "/broken", "text/html");
    assert!(status >= 500, "{status} {body}\n{}", server.logs());

    let page_report = "syntax error in pages/broken.tsx:3:1";
    let entry_report = "ZB024 content/posts/half.md:1: frontmatter unterminated";
    let stderr = server.stderr();
    assert_eq!(stderr.matches(page_report).count(), 1, "{}", server.logs());
    assert_eq!(stderr.matches(entry_report).count(), 1, "{}", server.logs());

    // Other files keep updating while both stay broken, without new reports.
    fs::write(root.join("pages/about.tsx"), about("ABOUT_V2")).unwrap();
    let (_, body) = poll(port, "/about", |_, body| body.contains("ABOUT_V2"));
    assert!(body.contains("ABOUT_V2"), "{body}\n{}", server.logs());
    assert_island_script(&body);
    assert!(
        !islands_bundle(port, &body).contains("FIXED_ISLAND_MARKER"),
        "the broken page's island is not bundled yet"
    );
    fs::write(root.join("content/posts/a.md"), post("Alpha two")).unwrap();
    let (_, body) = poll(port, "/", |_, body| body.contains("POST:Alpha two"));
    assert!(body.contains("POST:Alpha two"), "{body}\n{}", server.logs());
    let stderr = server.stderr();
    assert_eq!(stderr.matches(page_report).count(), 1, "{}", server.logs());
    assert_eq!(stderr.matches(entry_report).count(), 1, "{}", server.logs());

    // Each recovers once fixed.
    fs::write(root.join("pages/broken.tsx"), FIXED_PAGE).unwrap();
    let (status, body) = poll(port, "/broken", |status, _| status == 200);
    assert_eq!(status, 200, "{body}\n{}", server.logs());
    assert!(body.contains("BROKEN_FIXED"), "{body}");
    // Its island joins the islands bundle without a restart.
    let start = Instant::now();
    loop {
        let (_, body) = get(port, "/broken", "text/html");
        let bundle = islands_bundle(port, &body);
        if bundle.contains("FIXED_ISLAND_MARKER") {
            break;
        }
        assert!(
            start.elapsed() < REBUILD_DEADLINE,
            "the fixed page's island never joined the bundle\n{}",
            server.logs()
        );
        std::thread::sleep(POLL);
    }
    fs::write(root.join("content/posts/half.md"), post("Half")).unwrap();
    let (_, body) = poll(port, "/", |_, body| body.contains("POST:Half"));
    assert!(body.contains("POST:Half"), "{body}\n{}", server.logs());
    let (status, body) = poll(port, "/posts/half", |status, _| status == 200);
    assert_eq!(status, 200, "{body}\n{}", server.logs());
    assert!(body.contains("TITLE:Half"), "{body}");
}

const DOC_PAGE: &str = "export function paths() {\n  return [{ params: { slug: \"one\" } }];\n}\n\nexport default function Doc() {\n  return <html><body>DOC_PAGE</body></html>;\n}\n";
const LIVE_PAGE: &str = "export const prerender = false;\n\nexport default function Live() {\n  return <html><body>LIVE_PAGE</body></html>;\n}\n";

/// Breaks `page` by leaving its first JSX element unclosed.
fn broken(page: &str, marker: &str) -> String {
    page.replace(&format!("<html><body>{marker}</body></html>"), "<main>")
}

/// A broken dynamic page has no `paths()` once it stands in for its error,
/// and a broken `prerender = false` page cannot say it is server-rendered.
/// Neither may fail the other routes.
#[test]
fn a_broken_dynamic_or_server_rendered_page_at_boot_leaves_the_rest_served() {
    let _lock = CrossBinaryE2eLock::acquire();
    let dir = project();
    let root = dir.path();
    fs::create_dir_all(root.join("pages/docs")).unwrap();
    fs::write(
        root.join("pages/docs/[slug].tsx"),
        broken(DOC_PAGE, "DOC_PAGE"),
    )
    .unwrap();
    fs::write(root.join("pages/live.tsx"), broken(LIVE_PAGE, "LIVE_PAGE")).unwrap();
    let Some((server, port)) = boot(root) else {
        return;
    };

    let (status, body) = poll(port, "/", |status, _| status == 200);
    assert_eq!(status, 200, "{body}\n{}", server.logs());
    assert!(body.contains("POST:Alpha"), "{body}");
    let (status, body) = get(port, "/about", "text/html");
    assert_eq!(status, 200, "{body}\n{}", server.logs());
    assert_island_script(&body);
    let (status, body) = get(port, "/docs/one", "text/html");
    assert_eq!(status, 404, "{body}\n{}", server.logs());
    let (status, body) = get(port, "/live", "text/html");
    assert!(status >= 500, "{status} {body}\n{}", server.logs());
    let stderr = server.stderr();
    for report in [
        "syntax error in pages/docs/[slug].tsx:",
        "syntax error in pages/live.tsx:",
    ] {
        assert_eq!(
            stderr.matches(report).count(),
            1,
            "{report}\n{}",
            server.logs()
        );
    }

    fs::write(root.join("pages/docs/[slug].tsx"), DOC_PAGE).unwrap();
    let (status, body) = poll(port, "/docs/one", |status, _| status == 200);
    assert_eq!(status, 200, "{body}\n{}", server.logs());
    assert!(body.contains("DOC_PAGE"), "{body}");
    fs::write(root.join("pages/live.tsx"), LIVE_PAGE).unwrap();
    let (status, body) = poll(port, "/live", |status, _| status == 200);
    assert_eq!(status, 200, "{body}\n{}", server.logs());
    assert!(body.contains("LIVE_PAGE"), "{body}");
}

#[test]
fn breaking_an_entry_that_was_read_keeps_its_last_content() {
    let _lock = CrossBinaryE2eLock::acquire();
    let dir = project();
    let root = dir.path();
    let Some((server, port)) = boot(root) else {
        return;
    };
    let (status, body) = poll(port, "/", |status, _| status == 200);
    assert_eq!(status, 200, "{body}\n{}", server.logs());
    assert!(body.contains("POST:Alpha"), "{body}");

    // Mid-save: the closing `---` is not written yet.
    fs::write(
        root.join("content/posts/a.md"),
        "---\ntitle: Alpha new\n\nbody\n",
    )
    .unwrap();
    // Requests keep the last content until the edit has been seen and
    // rejected.
    let start = Instant::now();
    loop {
        let (status, body) = get(port, "/", "text/html");
        assert_eq!(status, 200, "{body}\n{}", server.logs());
        assert!(
            body.contains("POST:Alpha") && body.contains("POST:Beta"),
            "{body}"
        );
        assert!(!body.contains("POST:Alpha new"), "{body}");
        if server.stderr().contains("content/posts/a.md") || start.elapsed() > REBUILD_DEADLINE {
            break;
        }
        std::thread::sleep(POLL);
    }
    assert!(
        server.stderr().contains("content/posts/a.md"),
        "the broken entry was never reported\n{}",
        server.logs()
    );
    assert!(
        !server.stderr().contains("this entry is left out"),
        "{}",
        server.logs()
    );
    let (status, body) = get(port, "/posts/a", "text/html");
    assert_eq!(status, 200, "{body}\n{}", server.logs());
    assert!(body.contains("TITLE:Alpha"), "{body}");

    fs::write(root.join("content/posts/a.md"), post("Alpha new")).unwrap();
    let (_, body) = poll(port, "/", |_, body| body.contains("POST:Alpha new"));
    assert!(body.contains("POST:Alpha new"), "{body}\n{}", server.logs());
}

const BROKEN_PROBE: &str = "\"use client\";\nexport function Probe() { return <button>probe; }\n";
const PROBE_V2: &str =
    "\"use client\";\nexport function Probe() { return <button>PROBE_V2</button>; }\n";

/// #5315: one syntax error in an island used to be printed by the islands
/// scanner (ZB015), the owned-island preflight and the bundles. It is now
/// printed once, the other reports name it as reported above, and the
/// island returns to the islands bundle once fixed, without a restart.
#[test]
fn a_syntax_error_in_an_island_is_reported_once_and_its_island_returns() {
    let _lock = CrossBinaryE2eLock::acquire();
    let dir = project();
    let root = dir.path();
    let Some((server, port)) = boot(root) else {
        return;
    };
    let (status, body) = poll(port, "/about", |status, body| {
        status == 200 && body.contains("<script type=\"module\"")
    });
    assert_eq!(status, 200, "{body}\n{}", server.logs());
    assert_island_script(&body);

    fs::write(root.join("components/probe.tsx"), BROKEN_PROBE).unwrap();
    let start = Instant::now();
    while !server.logs().contains("(reported above)") {
        assert!(
            start.elapsed() < REBUILD_DEADLINE,
            "no later report pointed back at the first\n{}",
            server.logs()
        );
        std::thread::sleep(POLL);
    }
    let logs = server.logs();
    let full_reports = logs
        .matches("syntax error in components/probe.tsx:")
        .count()
        + logs.matches("Rolldown native diagnostic").count();
    assert_eq!(full_reports, 1, "{logs}");
    assert!(!logs.contains("ZB015"), "{logs}");
    assert!(!logs.contains("not exported"), "{logs}");

    fs::write(root.join("components/probe.tsx"), PROBE_V2).unwrap();
    let start = Instant::now();
    loop {
        let (status, body) = get(port, "/about", "text/html");
        if status == 200
            && body.contains("<script type=\"module\"")
            && islands_bundle(port, &body).contains("PROBE_V2")
        {
            break;
        }
        assert!(
            start.elapsed() < REBUILD_DEADLINE,
            "the fixed island never returned to the bundle\n{}",
            server.logs()
        );
        std::thread::sleep(POLL);
    }
}

const WIDGETS_PAGE: &str = "import { Island } from \"@takazudo/zfb\";\n\
     import { Panel } from \"../components/widgets\";\n\
     export default function Widgets() { return <html><head><title>widgets</title></head>\
     <body>WIDGETS<Island when=\"load\"><Panel /></Island></body></html>; }\n";
const WIDGETS: &str = "export { Panel } from \"./panel\";\n";
const BROKEN_WIDGETS: &str = "export { Panel } from \"./panel\";\nexport const broken = ;\n";

fn panel(marker: &str) -> String {
    format!("\"use client\";\nexport function Panel() {{ return <button>{marker}</button>; }}\n")
}

/// Write the widgets page, whose island is reached only through
/// `components/widgets.ts`.
fn add_widgets(root: &Path, widgets: &str) {
    fs::write(root.join("pages/widgets.tsx"), WIDGETS_PAGE).unwrap();
    fs::write(root.join("components/widgets.ts"), widgets).unwrap();
    fs::write(root.join("components/panel.tsx"), panel("PANEL_V1")).unwrap();
}

/// Poll `/widgets` until its islands bundle holds `marker`.
fn wait_for_panel(server: &Server, port: u16, marker: &str) {
    let start = Instant::now();
    loop {
        let (status, body) = get(port, "/widgets", "text/html");
        if status == 200
            && body.contains("<script type=\"module\"")
            && islands_bundle(port, &body).contains(marker)
        {
            return;
        }
        assert!(
            start.elapsed() < REBUILD_DEADLINE,
            "the island behind widgets.ts never showed {marker}\n{}",
            server.logs()
        );
        std::thread::sleep(POLL);
    }
}

/// Wait until the broken `widgets.ts` has been reported.
fn wait_for_widgets_report(server: &Server) {
    let start = Instant::now();
    while !server.logs().contains("components/widgets.ts") {
        assert!(
            start.elapsed() < REBUILD_DEADLINE,
            "widgets.ts was never reported\n{}",
            server.logs()
        );
        std::thread::sleep(POLL);
    }
}

/// Edit the hidden island while `widgets.ts` is broken, and give dev the
/// chance to process that edit on its own before the fix: wait for the next
/// rebuild to finish (it fails while the module is broken). The final check
/// does not depend on this wait.
fn edit_panel_while_broken(server: &Server, root: &Path) {
    let finished = |logs: &str| {
        logs.matches("rebuild tick failed").count() + logs.matches("panel.tsx").count()
    };
    let before = finished(&server.logs());
    fs::write(root.join("components/panel.tsx"), panel("PANEL_V2")).unwrap();
    let start = Instant::now();
    while finished(&server.logs()) == before && start.elapsed() < REBUILD_DEADLINE / 4 {
        std::thread::sleep(POLL);
    }
}

/// #5315: a module the islands scan leaves out hides its imports from the
/// scan. Broken at boot, its island returns once it is fixed, without a
/// restart, with an edit made to that island while it was hidden.
#[test]
fn a_module_broken_at_boot_brings_its_islands_back_when_fixed() {
    let _lock = CrossBinaryE2eLock::acquire();
    let dir = project();
    let root = dir.path();
    add_widgets(root, BROKEN_WIDGETS);
    let Some((mut server, port)) = boot_listening(root) else {
        return;
    };
    wait_for_widgets_report(&server);

    edit_panel_while_broken(&server, root);
    let report = "syntax error in components/widgets.ts:2:23";
    assert_eq!(
        server.stderr().matches(report).count(),
        1,
        "{}",
        server.logs()
    );
    fs::write(root.join("components/widgets.ts"), WIDGETS).unwrap();
    let ready = server.wait_for_line(REBUILD_DEADLINE, |line| line.contains("ready on "));
    assert!(
        ready.is_some(),
        "no ready line after the fix\n{}",
        server.logs()
    );
    wait_for_panel(&server, port, "PANEL_V2");
}

/// #5315: the same when the module breaks while dev runs.
#[test]
fn a_module_broken_while_running_brings_its_islands_back_when_fixed() {
    let _lock = CrossBinaryE2eLock::acquire();
    let dir = project();
    let root = dir.path();
    add_widgets(root, WIDGETS);
    let Some((server, port)) = boot(root) else {
        return;
    };
    wait_for_panel(&server, port, "PANEL_V1");

    fs::write(root.join("components/widgets.ts"), BROKEN_WIDGETS).unwrap();
    wait_for_widgets_report(&server);
    edit_panel_while_broken(&server, root);
    fs::write(root.join("components/widgets.ts"), WIDGETS).unwrap();
    wait_for_panel(&server, port, "PANEL_V2");
}

const CARD: &str = "export function Card() { return <div>CARD_V2</div>; }\n\
     export const label = \"LABEL_V2\";\n\
     export const config = { title: \"TITLE_V2\" };\n";
const BROKEN_CARD: &str = "export function Card() { return <div>; }\n\
     export const label = \"LABEL\";\n\
     export const config = { title: \"TITLE\" };\n";

/// Pages that use `components/card.tsx` in each way a page reads an
/// export: as a component, as child text, through a property, in a
/// template string and spread into props.
const CARD_USES: [(&str, &str); 5] = [
    ("component", "<Card />"),
    ("child", "<p>{label}</p>"),
    ("property", "<p>{config.title}</p>"),
    ("template", "<p>{`T:${label}`}</p>"),
    ("spread", "<p {...config}>spread</p>"),
];

fn add_card_pages(root: &Path, card: &str) {
    fs::write(root.join("components/card.tsx"), card).unwrap();
    fs::write(
        root.join("components/unused.tsx"),
        "export const Unused = () => <p>;\n",
    )
    .unwrap();
    for (name, body) in CARD_USES {
        fs::write(
            root.join(format!("pages/use-{name}.tsx")),
            format!(
                "import {{ Card, label, config }} from \"../components/card\";\n\
                 export default function Use() {{ return <html><body>{body}</body></html>; }}\n"
            ),
        )
        .unwrap();
    }
    fs::write(
        root.join("pages/plain.tsx"),
        "export default function Plain() { return <html><body>PLAIN_PAGE</body></html>; }\n",
    )
    .unwrap();
}

/// Every page that uses the card answers 500 with its error and position,
/// and the page that does not answers 200.
fn assert_card_pages_fail(server: &Server, port: u16) {
    for (name, _) in CARD_USES {
        let (status, body) = poll(port, &format!("/use-{name}"), |status, body| {
            status == 500 && body.contains("components/card.tsx:1:")
        });
        assert_eq!(status, 500, "/use-{name}: {body}\n{}", server.logs());
        assert!(
            body.contains("components/card.tsx:1:"),
            "/use-{name}: {body}"
        );
    }
    let (status, body) = poll(port, "/plain", |status, _| status == 200);
    assert_eq!(status, 200, "{body}\n{}", server.logs());
    assert!(body.contains("PLAIN_PAGE"), "{body}");
}

/// #5350: zfb 10.1.0 answered every page with the error of a broken
/// component one page imports. Broken at boot, fixed and broken again
/// while dev runs: only the pages that use it fail, in every way they read
/// it, and a broken file no page imports is not reported.
#[test]
fn a_broken_component_fails_only_the_pages_that_use_it() {
    let _lock = CrossBinaryE2eLock::acquire();
    let dir = project();
    let root = dir.path();
    add_card_pages(root, BROKEN_CARD);
    let Some((server, port)) = boot(root) else {
        return;
    };
    assert_card_pages_fail(&server, port);

    fs::write(root.join("components/card.tsx"), CARD).unwrap();
    for (name, want) in [
        ("component", "CARD_V2"),
        ("child", "LABEL_V2"),
        ("property", "TITLE_V2"),
        ("template", "T:LABEL_V2"),
        ("spread", "spread"),
    ] {
        let (status, body) = poll(port, &format!("/use-{name}"), |status, body| {
            status == 200 && body.contains(want)
        });
        assert_eq!(status, 200, "/use-{name}: {body}\n{}", server.logs());
        assert!(body.contains(want), "/use-{name}: {body}");
    }

    fs::write(root.join("components/card.tsx"), BROKEN_CARD).unwrap();
    assert_card_pages_fail(&server, port);
    assert!(!server.logs().contains("unused.tsx"), "{}", server.logs());
}

/// The live-reload events a tab receives, read from the SSE endpoint on a
/// background thread.
struct Events {
    text: std::sync::Arc<std::sync::Mutex<String>>,
}

impl Events {
    fn connect(port: u16) -> Self {
        let text = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let sink = std::sync::Arc::clone(&text);
        let (opened, wait_opened) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async move {
                let mut response =
                    zfb_test_utils::open_sse(&format!("http://127.0.0.1:{port}")).await;
                let _ = opened.send(());
                while let Ok(Some(chunk)) = response.chunk().await {
                    sink.lock()
                        .unwrap()
                        .push_str(&String::from_utf8_lossy(&chunk));
                }
            });
        });
        wait_opened
            .recv_timeout(Duration::from_secs(30))
            .expect("SSE stream opened");
        Self { text }
    }

    fn len(&self) -> usize {
        self.text.lock().unwrap().len()
    }

    /// The `(name, data)` events received after byte `from`.
    fn since(&self, from: usize) -> Vec<(String, String)> {
        let text = self.text.lock().unwrap();
        text.get(from..)
            .unwrap_or_default()
            .split("\n\n")
            .filter_map(|block| {
                let name = block.lines().find_map(|l| l.strip_prefix("event: "))?;
                let data = block
                    .lines()
                    .find_map(|l| l.strip_prefix("data: "))
                    .unwrap_or_default();
                Some((name.to_string(), data.to_string()))
            })
            .collect()
    }

    /// Wait until an event after byte `from` matches, and return it.
    fn wait(
        &self,
        server: &Server,
        from: usize,
        what: &str,
        want: impl Fn(&str, &str) -> bool,
    ) -> String {
        let start = Instant::now();
        loop {
            if let Some((_, data)) = self
                .since(from)
                .into_iter()
                .rev()
                .find(|(name, data)| want(name, data))
            {
                return data;
            }
            assert!(
                start.elapsed() < REBUILD_DEADLINE,
                "no {what} event: {:?}\n{}",
                self.since(from),
                server.logs()
            );
            std::thread::sleep(POLL);
        }
    }
}

const OTHER: &str = "export function Other() { return <b>OTHER_V2</b>; }\n";
const BROKEN_OTHER: &str = "export function Other() { return <b>; }\n";

/// #5350: open tabs while a component is broken. The dev bundle succeeds
/// with a stub, but tabs are not reloaded into the error (which would drop
/// typed input, also on pages that do not use the component): they get the
/// error over the page, one entry per broken module, as for a failed
/// rebuild. Fixing one of two keeps the other shown; fixing both clears it
/// and reloads.
#[test]
fn open_tabs_keep_their_page_while_a_component_is_broken() {
    let _lock = CrossBinaryE2eLock::acquire();
    let dir = project();
    let root = dir.path();
    add_card_pages(root, BROKEN_CARD);
    fs::write(root.join("components/other.tsx"), OTHER).unwrap();
    fs::write(
        root.join("pages/use-other.tsx"),
        "import { Other } from \"../components/other\";\n\
         export default function UseOther() { return <html><body><Other /></body></html>; }\n",
    )
    .unwrap();
    let Some((server, port)) = boot(root) else {
        return;
    };
    let card_error = |data: &str| data.contains("components/card.tsx:1:");
    let other_error = |data: &str| data.contains("components/other.tsx:1:");

    // Broken at boot: a tab that connects is shown the card's error.
    let events = Events::connect(port);
    events.wait(&server, 0, "boot error", |name, data| {
        name == "error" && card_error(data)
    });

    // Fixed: the overlay clears and tabs reload.
    let from = events.len();
    fs::write(root.join("components/card.tsx"), CARD).unwrap();
    events.wait(&server, from, "clear", |name, _| name == "clear");
    events.wait(&server, from, "page", |name, _| name == "page");

    // Two modules broken while running: both shown, no reload.
    let from = events.len();
    fs::write(root.join("components/card.tsx"), BROKEN_CARD).unwrap();
    fs::write(root.join("components/other.tsx"), BROKEN_OTHER).unwrap();
    events.wait(&server, from, "both errors", |name, data| {
        name == "error" && card_error(data) && other_error(data)
    });
    assert_card_pages_fail(&server, port);
    // A good edit elsewhere still does not reload, as for a failed rebuild.
    fs::write(
        root.join("pages/plain.tsx"),
        "export default function Plain() { return <html><body>PLAIN_V2</body></html>; }\n",
    )
    .unwrap();
    poll(port, "/plain", |status, body| {
        status == 200 && body.contains("PLAIN_V2")
    });
    assert!(
        !events.since(from).iter().any(|(name, _)| name == "page"),
        "a tab reloaded while a component was broken: {:?}",
        events.since(from)
    );

    // One fixed: the other's error stays, still no reload.
    let from = events.len();
    fs::write(root.join("components/card.tsx"), CARD).unwrap();
    events.wait(&server, from, "the remaining error", |name, data| {
        name == "error" && other_error(data) && !card_error(data)
    });
    let (status, body) = poll(port, "/use-component", |status, body| {
        status == 200 && body.contains("CARD_V2")
    });
    assert_eq!(status, 200, "{body}\n{}", server.logs());
    assert!(
        !events.since(from).iter().any(|(name, _)| name == "page"),
        "{:?}",
        events.since(from)
    );

    // Both fixed: cleared and reloaded.
    let from = events.len();
    fs::write(root.join("components/other.tsx"), OTHER).unwrap();
    events.wait(&server, from, "clear", |name, _| name == "clear");
    events.wait(&server, from, "page", |name, _| name == "page");
}

const PAGE_C: &str =
    "export default function C() { return <html><body>PAGE_C<input id=\"typed\" /></body></html>; }\n";
const BROKEN_PAGE_C: &str = "export default function C() { return <html><body>PAGE_C; }\n";
const PAGE_B: &str =
    "export default function B() { return <html><body>PAGE_B<input id=\"typed\" /></body></html>; }\n";
const PAGE_B_V2: &str = "export default function B() { return <html><body>PAGE_B_V2<input id=\"typed\" /></body></html>; }\n";

/// #5381: a route page that gets a syntax error while dev runs used to
/// succeed the tick and send `page` to every open tab, so the broken page
/// reloaded into the 500 page and other tabs dropped typed input. The
/// same rule as a live module stub (#5350) now applies: tabs keep their
/// page, the overlay shows the error, a good edit elsewhere does not
/// reload, and the first clean tick clears the overlay and reloads.
#[test]
fn open_tabs_keep_their_page_while_a_page_is_broken() {
    let _lock = CrossBinaryE2eLock::acquire();
    let dir = project();
    let root = dir.path();
    fs::write(root.join("pages/b.tsx"), PAGE_B).unwrap();
    fs::write(root.join("pages/c.tsx"), PAGE_C).unwrap();
    let Some((server, port)) = boot(root) else {
        return;
    };
    let (status, body) = poll(port, "/b", |status, body| {
        status == 200 && body.contains("PAGE_B")
    });
    assert_eq!(status, 200, "{body}\n{}", server.logs());
    let (status, body) = poll(port, "/c", |status, body| {
        status == 200 && body.contains("PAGE_C")
    });
    assert_eq!(status, 200, "{body}\n{}", server.logs());

    let events = Events::connect(port);
    let from = events.len();
    fs::write(root.join("pages/c.tsx"), BROKEN_PAGE_C).unwrap();
    events.wait(&server, from, "page error", |name, data| {
        name == "error" && data.contains("pages/c.tsx:")
    });
    let (status, body) = poll(port, "/c", |status, body| {
        status == 500 && body.contains("pages/c.tsx:")
    });
    assert_eq!(status, 500, "{body}\n{}", server.logs());
    let (status, body) = poll(port, "/b", |status, body| {
        status == 200 && body.contains("PAGE_B")
    });
    assert_eq!(status, 200, "{body}\n{}", server.logs());

    // A good edit on another page still does not reload, as for a failed
    // rebuild: a reload would drop typed input on every open tab.
    fs::write(root.join("pages/b.tsx"), PAGE_B_V2).unwrap();
    poll(port, "/b", |status, body| {
        status == 200 && body.contains("PAGE_B_V2")
    });
    assert!(
        !events.since(from).iter().any(|(name, _)| name == "page"),
        "a tab reloaded while a page was broken: {:?}",
        events.since(from)
    );

    let from = events.len();
    fs::write(root.join("pages/c.tsx"), PAGE_C).unwrap();
    events.wait(&server, from, "clear", |name, _| name == "clear");
    events.wait(&server, from, "page", |name, _| name == "page");
    let (status, body) = poll(port, "/c", |status, body| {
        status == 200 && body.contains("PAGE_C")
    });
    assert_eq!(status, 200, "{body}\n{}", server.logs());
}
