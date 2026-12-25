//! Stylesheet edits in a real `zfb dev` process (perf-4, #5360).
//!
//! zfb 10.1.0 bundled the SSR renderer and the islands twice each for every
//! edit, a stylesheet edit included, although no bundle reads a stylesheet
//! that only the CSS pass uses (the CSS entry and its `@import`s). Such an
//! edit now runs the CSS pass alone. A stylesheet a module imports still
//! reaches the islands build token that the SSR render embeds, and a `?raw`
//! import or a `.module.css` class map reads its bytes, so those keep the
//! full refresh; this test edits each kind and checks what the browser gets.
//!
//! The terminal line and the reload event of a stylesheet-only edit are the
//! same as before, and a broken stylesheet still reports its error and
//! recovers once it is fixed. A stylesheet edit after a failed tick still
//! retries the work that tick left undone.
//!
//! Takes the cross-binary flock, so the binary is in nextest's
//! `e2e-heavy-locked` group.
#![cfg(unix)]

use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use zfb_test_utils::{zfb_binary, CrossBinaryE2eLock};

const BOOT_DEADLINE: Duration = Duration::from_secs(120);
const REBUILD_DEADLINE: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(50);

const COUNTER: &str = r#""use client";
import snippet from "./snippet.css?raw";
import "./plain.css";
export default function Counter() { return <pre data-island="counter-v1">{snippet}</pre>; }
"#;

const INDEX: &str = r#"import { Island } from "@takazudo/zfb";
import Counter from "../components/counter";
import styles from "../components/card.module.css";
export default function Home() {
  return <html><head><title>t</title></head><body><h1>home v1</h1><p class={styles.card}>card</p><p class={styles.extra ?? "no-extra"}>extra</p><Island when="load"><Counter /></Island></body></html>;
}
"#;

fn project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for folder in ["pages", "components", "styles"] {
        fs::create_dir_all(root.join(folder)).unwrap();
    }
    fs::write(root.join("zfb.config.json"), "{}").unwrap();
    fs::write(
        root.join("styles/global.css"),
        "@import \"./tokens.css\";\n.global-v1 { color: red; }\n",
    )
    .unwrap();
    fs::write(
        root.join("styles/tokens.css"),
        ".tokens-v1 { color: red; }\n",
    )
    .unwrap();
    fs::write(
        root.join("components/snippet.css"),
        ".raw-v1 { color: blue; }\n",
    )
    .unwrap();
    fs::write(
        root.join("components/plain.css"),
        ".plain-v1 { color: teal; }\n",
    )
    .unwrap();
    fs::write(
        root.join("components/card.module.css"),
        ".card { color: green; }\n",
    )
    .unwrap();
    fs::write(root.join("components/counter.tsx"), COUNTER).unwrap();
    fs::write(root.join("pages/index.tsx"), INDEX).unwrap();
    dir
}

struct Server {
    child: Child,
    stdout: PathBuf,
    stderr: PathBuf,
    _logs: tempfile::TempDir,
}

impl Server {
    fn spawn(root: &Path) -> Self {
        let logs = tempfile::tempdir().unwrap();
        let stdout = logs.path().join("stdout.log");
        let stderr = logs.path().join("stderr.log");
        let child = Command::new(zfb_binary!())
            .current_dir(root)
            .args(["dev", "--port", "0"])
            .env("NO_COLOR", "1")
            .env("ZFB_DEV_TIMING", "1")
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
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn wait_until<T>(server: &Server, what: &str, mut probe: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    while start.elapsed() < REBUILD_DEADLINE {
        if let Some(value) = probe() {
            return value;
        }
        std::thread::sleep(POLL);
    }
    panic!("timed out waiting for {what}\n{}", server.logs());
}

fn get(port: u16, path: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(60)))
        .unwrap();
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: localhost:{port}\r\nAccept: text/html,*/*\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let status = response
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or(0);
    let body = response
        .split_once("\r\n\r\n")
        .map(|(_, body)| body.to_string())
        .unwrap_or_default();
    (status, body)
}

/// Every byte of the live-reload event stream, appended as it arrives.
/// Returns once the response headers are in, so later edits are observed.
fn subscribe(port: u16) -> Arc<Mutex<String>> {
    let events = Arc::new(Mutex::new(String::new()));
    let sink = Arc::clone(&events);
    let (subscribed, ready) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("SSE runtime");
        runtime.block_on(async move {
            let mut response = zfb_test_utils::open_sse(&format!("http://127.0.0.1:{port}")).await;
            let status = response.status().as_u16();
            // Callers wait for the raw status line, as the stream used to be read over TCP.
            sink.lock()
                .unwrap()
                .push_str(&format!("HTTP/1.1 {status}\r\n\r\n"));
            subscribed.send(status).unwrap();
            while let Ok(Some(chunk)) = response.chunk().await {
                sink.lock()
                    .unwrap()
                    .push_str(&String::from_utf8_lossy(&chunk));
            }
        });
    });
    let status = ready
        .recv_timeout(Duration::from_secs(10))
        .expect("SSE subscription opened");
    assert_eq!(status, 200, "SSE subscription status");
    events
}

fn event_names(stream: &str) -> Vec<&str> {
    stream
        .lines()
        .filter_map(|line| line.strip_prefix("event: "))
        .collect()
}

fn build_token(html: &str) -> &str {
    html.split("data-zfb-build=\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .unwrap_or_else(|| panic!("no data-zfb-build in {html}"))
}

/// What one edit did: its terminal line, the timing lines and reload
/// events it produced.
struct Edit {
    line: String,
    timing: String,
    events: String,
}

struct Session {
    server: Server,
    root: PathBuf,
    port: u16,
    events: Arc<Mutex<String>>,
}

impl Session {
    /// Write `contents` to `relative`, wait for the rebuild line naming it
    /// and for `served` to hold, and return what the tick did.
    fn edit(&self, relative: &str, contents: &str, served: impl Fn(u16) -> bool) -> Edit {
        let lines_before = self.rebuild_lines().len();
        let stderr_before = self.server.stderr().len();
        let events_before = self.events.lock().unwrap().len();
        fs::write(self.root.join(relative), contents).unwrap();
        let line = wait_until(
            &self.server,
            &format!("the rebuild line for {relative}"),
            || self.rebuild_lines().get(lines_before).cloned(),
        );
        assert!(
            line.starts_with(&format!("↻ {relative} → ")),
            "{line}\n{}",
            self.server.logs()
        );
        wait_until(
            &self.server,
            &format!("the served result of {relative}"),
            || served(self.port).then_some(()),
        );
        let events = wait_until(&self.server, "a reload event", || {
            let stream = self.events.lock().unwrap();
            let fresh = &stream[events_before..];
            fresh.contains("\n\n").then(|| fresh.to_string())
        });
        Edit {
            line,
            timing: self.server.stderr()[stderr_before..].to_string(),
            events,
        }
    }

    fn rebuild_lines(&self) -> Vec<String> {
        self.server
            .stdout()
            .lines()
            .filter(|line| line.starts_with("↻ "))
            .map(String::from)
            .collect()
    }

    fn page(&self) -> String {
        let (status, body) = get(self.port, "/");
        assert_eq!(status, 200, "{body}\n{}", self.server.logs());
        body
    }

    fn asset(&self, path: &str) -> String {
        get(self.port, path).1
    }

    /// The page and the islands bundle carry the same build token.
    fn assert_tokens_agree(&self) {
        let page = self.page();
        let token = build_token(&page).to_string();
        let islands = self.asset("/assets/islands.js");
        assert!(
            islands.contains(&token),
            "islands.js lacks the page's build token {token}\n{}",
            self.server.logs()
        );
    }
}

fn no_bundle(edit: &Edit) -> bool {
    !edit.timing.contains("ssr-bundle: start") && !edit.timing.contains("rolldown-prototype:")
}

#[test]
fn stylesheet_edits_rebuild_what_reads_them() {
    let _lock = CrossBinaryE2eLock::acquire();
    let dir = project();
    let root = dir.path().to_path_buf();
    let server = Server::spawn(&root);
    let start = Instant::now();
    let ready = loop {
        let stdout = server.stdout();
        if let Some(line) = stdout.lines().find(|line| line.contains("ready on ")) {
            break line.to_string();
        }
        if server.stderr().contains("direct-v8 = off") {
            eprintln!("skipping: binary built without V8");
            return;
        }
        assert!(
            start.elapsed() < BOOT_DEADLINE,
            "no ready line\n{}",
            server.logs()
        );
        std::thread::sleep(POLL);
    };
    let port: u16 = ready
        .rsplit_once(':')
        .and_then(|(_, rest)| rest.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|port| port.parse().ok())
        .unwrap_or_else(|| panic!("no port in {ready:?}"));
    let session = Session {
        server,
        root,
        port,
        events: subscribe(port),
    };
    let first_page = session.page();
    session.assert_tokens_agree();
    wait_until(&session.server, "the live-reload stream", || {
        session
            .events
            .lock()
            .unwrap()
            .starts_with("HTTP/1.1 200")
            .then_some(())
    });

    // The CSS entry and a file it imports: the CSS pass alone, with the same
    // terminal line and reload event as before.
    for (relative, contents, marker) in [
        (
            "styles/global.css",
            "@import \"./tokens.css\";\n.global-v2 { color: red; }\n",
            "global-v2",
        ),
        (
            "styles/tokens.css",
            ".tokens-v2 { color: red; }\n",
            "tokens-v2",
        ),
    ] {
        let edit = session.edit(relative, contents, |port| {
            get(port, "/assets/styles.css").1.contains(marker)
        });
        assert!(
            edit.line.starts_with(&format!("↻ {relative} → CSS (")),
            "{}",
            edit.line
        );
        assert!(no_bundle(&edit), "{relative} bundled\n{}", edit.timing);
        assert_eq!(event_names(&edit.events), ["css"], "{}", edit.events);
        assert_eq!(session.page(), first_page, "{relative} changed the page");
    }

    // A broken stylesheet reports its error and keeps the last good CSS;
    // the fix publishes again.
    let stderr_before = session.server.stderr().len();
    fs::write(
        session.root.join("styles/global.css"),
        ".global-v3 { color: red; ",
    )
    .unwrap();
    wait_until(&session.server, "the CSS error", || {
        session.server.stderr()[stderr_before..]
            .contains("this `{` is never closed")
            .then_some(())
    });
    assert!(session.asset("/assets/styles.css").contains("global-v2"));
    let edit = session.edit(
        "styles/global.css",
        "@import \"./tokens.css\";\n.global-v4 { color: red; }\n",
        |port| get(port, "/assets/styles.css").1.contains("global-v4"),
    );
    assert!(
        edit.line.starts_with("↻ styles/global.css → CSS ("),
        "{}",
        edit.line
    );
    assert!(
        event_names(&edit.events).contains(&"css"),
        "{}",
        edit.events
    );

    // A stylesheet a module imports: its bytes are in the islands build
    // token, so the page and the islands bundle move together.
    let token_before = build_token(&session.page()).to_string();
    let edit = session.edit(
        "components/plain.css",
        ".plain-v2 { color: teal; }\n",
        |port| build_token(&get(port, "/").1) != token_before,
    );
    assert!(!no_bundle(&edit), "the imported stylesheet must rebundle");
    session.assert_tokens_agree();

    // A `?raw` import reads the bytes.
    session.edit(
        "components/snippet.css",
        ".raw-v2 { color: blue; }\n",
        |port| {
            get(port, "/assets/islands.js").1.contains("raw-v2")
                && get(port, "/").1.contains("raw-v2")
        },
    );
    session.assert_tokens_agree();

    // A CSS Module's class map reaches the page.
    session.edit(
        "components/card.module.css",
        ".card { color: green; }\n.extra { color: pink; }\n",
        |port| get(port, "/").1.contains("_extra\""),
    );

    // After the stylesheet-only edits, module edits still rebuild the SSR
    // renderer and the islands.
    session.edit(
        "components/counter.tsx",
        &COUNTER.replace("counter-v1", "counter-v2"),
        |port| {
            get(port, "/assets/islands.js").1.contains("counter-v2")
                && get(port, "/").1.contains("counter-v2")
        },
    );
    session.edit(
        "pages/index.tsx",
        &INDEX.replace("home v1", "home v2"),
        |port| get(port, "/").1.contains("home v2"),
    );
    session.assert_tokens_agree();

    // A stylesheet edit after a failed tick: the work the failed tick left
    // undone joins the stylesheet tick and is retried, and the stylesheet
    // reaches the browser once the module is fixed.
    let stderr_before = session.server.stderr().len();
    fs::write(
        session.root.join("components/counter.tsx"),
        // An import that does not resolve fails the tick; a syntax error
        // would only stub the module (#5350).
        COUNTER.replace("counter-v1", "counter-v3").replacen(
            "\"use client\";\n",
            "\"use client\";\nimport \"./does-not-exist-5350\";\n",
            1,
        ),
    )
    .unwrap();
    wait_until(&session.server, "the failed module tick", || {
        session.server.stderr()[stderr_before..]
            .contains("rebuild tick failed")
            .then_some(())
    });
    let stderr_before = session.server.stderr().len();
    fs::write(
        session.root.join("styles/global.css"),
        "@import \"./tokens.css\";\n.global-v5 { color: red; }\n",
    )
    .unwrap();
    let retried = wait_until(&session.server, "the retried tick", || {
        let fresh = &session.server.stderr()[stderr_before..];
        fresh
            .contains("rebuild tick failed")
            .then(|| fresh.to_string())
    });
    assert!(
        retried.contains("styles/global.css:Modified")
            && retried.contains("failed-tick carry:")
            && retried.contains("ssr_reload=true")
            && retried.contains("ssr-bundle: start"),
        "the stylesheet tick must retry the carried refresh\n{}",
        session.server.logs()
    );
    session.edit(
        "components/counter.tsx",
        &COUNTER.replace("counter-v1", "counter-v4"),
        |port| {
            get(port, "/assets/islands.js").1.contains("counter-v4")
                && get(port, "/assets/styles.css").1.contains("global-v5")
        },
    );
    session.assert_tokens_agree();
}
