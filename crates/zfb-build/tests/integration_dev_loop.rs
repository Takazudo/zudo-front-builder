//! End-to-end integration tests for `zfb-build`.
//!
//! Each test sets up a small project fixture in a temp dir, builds an
//! orchestrator, and exercises the dev loop with synthetic file changes
//! (via the orchestrator's `tick` method — no watcher spin-up needed,
//! which keeps these tests fast and deterministic).
//!
//! The renderer / CSS / islands callbacks are fakes that record what
//! they were asked to do. The orchestrator + plan + atomic-write path
//! are all real.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tempfile::tempdir;
use zfb_build::{
    AssetPipeline, BuildContext, BuildOrchestrator, DevAssetPipeline, DiscoveryChanges,
    DiscoveryHook, DiscoveryOutcome, OrchestratorConfig, PageSelection, RebuildPlan,
    RefreshOutcome, RelDistPath, RenderedPage,
};
use zfb_graph::{DepKind, DependencyGraph, PageDeps, PageId};
use zfb_watcher::{ChangeKind, Watcher};

fn pid(p: PathBuf) -> PageId {
    PageId::new(p)
}

fn make_graph_with_md_page(project_root: &std::path::Path) -> Arc<Mutex<DependencyGraph>> {
    // One page (`pages/post.tsx`) consumes one markdown content file
    // (`content/post.md`).
    let page_src = project_root.join("pages/post.tsx");
    let md_src = project_root.join("content/post.md");

    let mut g = DependencyGraph::new();
    g.upsert(PageDeps::new(
        pid(page_src.clone()),
        vec![(md_src, DepKind::Content)],
    ));
    Arc::new(Mutex::new(g))
}

#[test]
fn touching_a_md_file_only_rerenders_its_page() {
    let dir = tempdir().unwrap();
    let project = dir.path();

    // Set up the fixture project tree.
    std::fs::create_dir_all(project.join("pages")).unwrap();
    std::fs::create_dir_all(project.join("content")).unwrap();
    std::fs::write(project.join("pages/post.tsx"), "// page\n").unwrap();
    std::fs::write(project.join("content/post.md"), "# hello\n").unwrap();
    std::fs::create_dir_all(project.join("dist")).unwrap();

    let graph = make_graph_with_md_page(project);
    let render_calls: Arc<Mutex<Vec<Vec<PageId>>>> = Arc::new(Mutex::new(Vec::new()));
    let render_calls_for_cb = render_calls.clone();

    let pipeline = DevAssetPipeline::new();
    let orch = BuildOrchestrator::new(
        OrchestratorConfig::new(project, vec![PathBuf::from("content")]),
        graph,
        pipeline,
    );

    let project_path = project.to_path_buf();
    let ctx = BuildContext {
        dist_root: project.join("dist"),
        render_pages: Arc::new(move |pages: &[PageId], _narrowing| {
            render_calls_for_cb.lock().unwrap().push(pages.to_vec());
            Ok(pages
                .iter()
                .map(|p| {
                    let stem = p
                        .path()
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("idx");
                    RenderedPage {
                        page: p.clone(),
                        output_path: RelDistPath::new(format!("{stem}.html"))
                            .expect("test stem is a relative html path"),
                        html: format!("<h1>{stem}</h1>"),
                        content_type: None,
                    }
                })
                .collect())
        }),
        run_css: None,
        run_islands: None,
        run_client_scripts: None,
        reload_renderer: None,
    };

    // Tick: the markdown file changed.
    let outcome = orch
        .tick(vec![project_path.join("content/post.md")], &ctx)
        .expect("tick succeeded")
        .expect("non-noop");

    assert_eq!(outcome.pages_rendered, 1, "exactly one page re-rendered");
    assert_eq!(outcome.pages_written.len(), 1);
    assert_eq!(
        outcome.pages_written[0],
        pid(project_path.join("pages/post.tsx"))
    );
    assert!(!outcome.css_rerun);
    assert!(!outcome.islands_rerun);

    // The renderer was called with exactly one page.
    let calls = render_calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].len(), 1);

    // The post.html exists on disk.
    let post_html = project.join("dist/post.html");
    assert!(post_html.exists(), "post.html should exist");
    assert_eq!(
        std::fs::read_to_string(&post_html).unwrap(),
        "<h1>post</h1>"
    );
}

#[test]
fn editing_a_global_css_file_triggers_css_only_rebuild() {
    let dir = tempdir().unwrap();
    let project = dir.path();

    std::fs::create_dir_all(project.join("styles")).unwrap();
    std::fs::create_dir_all(project.join("pages")).unwrap();
    std::fs::write(project.join("styles/main.css"), ".x{}").unwrap();
    std::fs::write(project.join("pages/index.tsx"), "// page\n").unwrap();

    // Graph has one page that does NOT depend on the CSS file directly.
    let mut g = DependencyGraph::new();
    g.upsert(PageDeps::new(pid(project.join("pages/index.tsx")), vec![]));
    let graph = Arc::new(Mutex::new(g));

    let css_runs = Arc::new(AtomicUsize::new(0));
    let css_runs_cb = css_runs.clone();
    let render_runs = Arc::new(AtomicUsize::new(0));
    let render_runs_cb = render_runs.clone();
    let islands_runs = Arc::new(AtomicUsize::new(0));
    let islands_runs_cb = islands_runs.clone();

    let pipeline = DevAssetPipeline::new();
    let orch = BuildOrchestrator::new(
        OrchestratorConfig::new(project, vec![PathBuf::from("styles")]),
        graph,
        pipeline,
    );

    let ctx = BuildContext {
        dist_root: project.join("dist"),
        render_pages: Arc::new(move |_, _| {
            render_runs_cb.fetch_add(1, Ordering::SeqCst);
            Ok(vec![])
        }),
        run_css: Some(Arc::new(move |_request| {
            css_runs_cb.fetch_add(1, Ordering::SeqCst);
            Ok(true)
        })),
        run_islands: Some(Arc::new(move || {
            islands_runs_cb.fetch_add(1, Ordering::SeqCst);
            Ok(None)
        })),
        run_client_scripts: None,
        reload_renderer: None,
    };

    let outcome = orch
        .tick(vec![project.join("styles/main.css")], &ctx)
        .expect("tick succeeded")
        .expect("non-noop");

    assert!(outcome.css_rerun, "css must run");
    assert!(outcome.css_changed, "css callback returned true");
    assert!(!outcome.islands_rerun, "islands must NOT run");
    assert_eq!(
        outcome.pages_rendered, 0,
        "no pages depend on this CSS file → no render"
    );

    assert_eq!(css_runs.load(Ordering::SeqCst), 1);
    assert_eq!(islands_runs.load(Ordering::SeqCst), 0);
    assert_eq!(render_runs.load(Ordering::SeqCst), 0);
}

#[test]
fn editing_a_use_client_component_re_bundles_islands_without_full_rerender() {
    let dir = tempdir().unwrap();
    let project = dir.path();

    std::fs::create_dir_all(project.join("components")).unwrap();
    std::fs::create_dir_all(project.join("pages")).unwrap();
    std::fs::write(
        project.join("components/Counter.tsx"),
        "\"use client\"\nexport default function Counter(){}",
    )
    .unwrap();
    std::fs::write(project.join("pages/a.tsx"), "// a").unwrap();
    std::fs::write(project.join("pages/b.tsx"), "// b").unwrap();

    // Graph: only page a imports Counter; page b does not. So editing
    // Counter.tsx should re-render exactly page a (graph) AND re-bundle
    // islands (policy: components/ is an islands root).
    let mut g = DependencyGraph::new();
    g.upsert(PageDeps::new(
        pid(project.join("pages/a.tsx")),
        vec![(project.join("components/Counter.tsx"), DepKind::Module)],
    ));
    g.upsert(PageDeps::new(pid(project.join("pages/b.tsx")), vec![]));
    let graph = Arc::new(Mutex::new(g));

    let render_calls: Arc<Mutex<Vec<Vec<PageId>>>> = Arc::new(Mutex::new(Vec::new()));
    let render_calls_cb = render_calls.clone();
    let islands_runs = Arc::new(AtomicUsize::new(0));
    let islands_runs_cb = islands_runs.clone();
    let css_runs = Arc::new(AtomicUsize::new(0));
    let css_runs_cb = css_runs.clone();

    let pipeline = DevAssetPipeline::new();
    let orch = BuildOrchestrator::new(
        OrchestratorConfig::new(project, vec![PathBuf::from("components")]),
        graph,
        pipeline,
    );

    let ctx = BuildContext {
        dist_root: project.join("dist"),
        render_pages: Arc::new(move |pages: &[PageId], _narrowing| {
            render_calls_cb.lock().unwrap().push(pages.to_vec());
            Ok(pages
                .iter()
                .map(|p| RenderedPage {
                    page: p.clone(),
                    output_path: RelDistPath::new(format!(
                        "{}.html",
                        p.path().file_stem().unwrap().to_string_lossy()
                    ))
                    .expect("test stem is a relative html path"),
                    html: "<p>x</p>".into(),
                    content_type: None,
                })
                .collect())
        }),
        run_css: Some(Arc::new(move |_request| {
            css_runs_cb.fetch_add(1, Ordering::SeqCst);
            Ok(false)
        })),
        run_islands: Some(Arc::new(move || {
            islands_runs_cb.fetch_add(1, Ordering::SeqCst);
            Ok(Some(zfb_build::IslandsBundleInfo {
                changed: true,
                bundle_url: "/assets/islands-test.js".to_string(),
                components: vec!["Counter".to_string()],
            }))
        })),
        run_client_scripts: None,
        reload_renderer: None,
    };

    let outcome = orch
        .tick(vec![project.join("components/Counter.tsx")], &ctx)
        .expect("tick succeeded")
        .expect("non-noop");

    assert!(outcome.islands_rerun, "islands must rerun");
    // #1288 — a component (`Module`) edit now also re-runs the CSS content
    // scan: a new wind utility class authored inside the component must be
    // emitted into `/assets/styles.css` without touching the CSS entry
    // (symptom C of #1284). This flipped from the previous "css must NOT rerun".
    assert!(
        outcome.css_rerun,
        "css re-runs so a new utility class is emitted"
    );
    assert_eq!(outcome.pages_rendered, 1, "only page a re-rendered");

    let calls = render_calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    let rendered_pages: BTreeSet<_> = calls[0].iter().cloned().collect();
    assert!(rendered_pages.contains(&pid(project.join("pages/a.tsx"))));
    assert!(!rendered_pages.contains(&pid(project.join("pages/b.tsx"))));

    assert_eq!(
        css_runs.load(Ordering::SeqCst),
        1,
        "css callback runs once for the component edit (#1288 symptom-C re-scan)"
    );
    assert_eq!(islands_runs.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn touching_md_via_real_watcher_triggers_one_page_rebuild() {
    // Same as the first test, but driven by the real watcher rather
    // than a synthetic `tick`. Validates the watcher → orchestrator →
    // pipeline path end-to-end.
    //
    // Timing notes — the test is intentionally generous because a busy
    // CI box (or a filesystem with low-resolution mtimes) was observed
    // to flake when the windows were tighter:
    //
    // * Debounce: 200ms. The watcher's debouncer uses a `interval(d/2)`
    //   wake-up, so worst-case latency from write→emit is roughly
    //   `debounce + debounce/2`. 200ms keeps that under ~300ms with
    //   plenty of headroom over the 2s `recv` timeout.
    // * Initial settle: 200ms after `start_with_debounce` returns. The
    //   inotify hook is installed synchronously inside `start_*`, but
    //   the spawned debouncer task may not have scheduled its first
    //   wake yet on a contended runtime, and notify itself sometimes
    //   needs a beat before delivering events for a path that was
    //   created only moments before the watch was installed.
    // * Channel drain: after the first `recv` returns, we drain any
    //   extra `Change`s the platform may emit for a single logical
    //   write (e.g. notify can split a single editor-style write into
    //   multiple kernel events). The orchestrator collapses duplicates
    //   on the same path, so this is purely defensive.
    let dir = tempdir().unwrap();
    let project = dir.path();

    std::fs::create_dir_all(project.join("pages")).unwrap();
    std::fs::create_dir_all(project.join("content")).unwrap();
    std::fs::write(project.join("pages/post.tsx"), "// page\n").unwrap();
    let md_path = project.join("content/post.md");
    std::fs::write(&md_path, "# v1\n").unwrap();

    let graph = make_graph_with_md_page(project);
    let render_calls: Arc<Mutex<Vec<Vec<PageId>>>> = Arc::new(Mutex::new(Vec::new()));
    let render_calls_cb = render_calls.clone();

    let debounce = Duration::from_millis(200);

    let orch = BuildOrchestrator::new(
        OrchestratorConfig::new(project, vec![PathBuf::from("content")]).with_debounce(debounce),
        graph.clone(),
        TestPipeline {
            inner: DevAssetPipeline::new(),
            applied: Arc::new(Mutex::new(0)),
        },
    );

    let ctx = BuildContext {
        dist_root: project.join("dist"),
        render_pages: Arc::new(move |pages: &[PageId], _narrowing| {
            render_calls_cb.lock().unwrap().push(pages.to_vec());
            Ok(pages
                .iter()
                .map(|p| RenderedPage {
                    page: p.clone(),
                    output_path: RelDistPath::new("post.html")
                        .expect("post.html is a relative html path"),
                    html: "<h1>v2</h1>".into(),
                    content_type: None,
                })
                .collect())
        }),
        run_css: None,
        run_islands: None,
        run_client_scripts: None,
        reload_renderer: None,
    };

    // Spawn watcher manually so the test can observe the channel and
    // then drive a single tick. We do NOT call `orch.run` here because
    // the test wants explicit control over when the rebuild happens.
    let (watcher, mut rx) =
        Watcher::start_with_debounce(project, ["content"], debounce).expect("watcher start");

    // Prove the watcher is live before mutating the real file, instead of
    // a fixed settle sleep that races the notify startup dead window under
    // load. Write fresh-named markers under the watched `content/` dir
    // until one lands on the channel (#1338 shared helper), then drain the
    // leftover warmup events so the recv below observes the post.md edit.
    let handshake = zfb_test_utils::watcher_live_handshake(
        zfb_test_utils::HandshakeOpts::new(Duration::from_secs(10)),
        |idx| {
            std::fs::write(
                project.join(format!("content/__warmup_{idx}.md")),
                b"# warmup\n",
            )
            .expect("write warmup file");
        },
        || rx.try_recv().is_ok(),
    )
    .await;
    assert!(
        handshake.live,
        "watcher never delivered a warmup event within {:?} ({} markers) — \
         the notify stream never started delivering events",
        handshake.elapsed, handshake.markers_written,
    );
    while rx.try_recv().is_ok() {}

    std::fs::write(&md_path, "# v2\n").unwrap();

    // Wait for the change that corresponds to the post.md edit
    // SPECIFICALLY — not merely the first event delivered on the channel.
    // A warmup marker's (#1338 handshake) debounced event can still be
    // in flight when the drain above runs and land here instead, which
    // would let the test proceed without ever observing the real edit.
    // This is the same race class already fixed in
    // `crates/zfb-server/tests/combined_gap_integration.rs` — loop and
    // filter on the canonicalized path until the post.md event
    // specifically arrives, within the same 2s deadline used before.
    // Every event seen along the way (including any stray warmup event)
    // is still collected into `paths` so the orchestrator exercises the
    // same batching path that `BuildOrchestrator::run` uses in
    // production.
    let md_path_canon = std::fs::canonicalize(&md_path).expect("canonicalize md_path");
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let mut paths: Vec<PathBuf> = Vec::new();
    loop {
        let remaining = deadline
            .checked_duration_since(std::time::Instant::now())
            .expect("timed out waiting for the post.md change event");
        let change = tokio::time::timeout(remaining, rx.recv())
            .await
            .expect("watcher emitted within 2s")
            .expect("channel still open");
        // canonicalize can fail for a transient/removed path; treat that
        // as "not our file" and keep draining.
        let is_target = std::fs::canonicalize(&change.path)
            .map(|canon| canon == md_path_canon)
            .unwrap_or(false);
        paths.push(change.path);
        if is_target {
            break;
        }
    }

    // Drain any further events the platform happened to coalesce into
    // a separate emit. We feed all of them to the orchestrator so the
    // test exercises the same batching path that `BuildOrchestrator::run`
    // uses in production.
    while let Ok(extra) = rx.try_recv() {
        paths.push(extra.path);
    }

    let outcome = orch.tick(paths, &ctx).expect("tick ok").expect("non-noop");
    assert_eq!(outcome.pages_rendered, 1);
    assert_eq!(outcome.pages_written.len(), 1);

    let html_path = project.join("dist/post.html");
    assert!(html_path.exists());
    assert_eq!(std::fs::read_to_string(&html_path).unwrap(), "<h1>v2</h1>");

    // Drop the watcher to stop the OS-level watch. `Watcher::shutdown` is
    // now safe to call (the circular-wait deadlock was fixed in #708/#759
    // and is covered by a timeout-guarded test in zfb-watcher), but we keep
    // `drop` here because it matches the production shutdown path
    // (`BuildOrchestrator::run` ends by dropping its watcher).
    drop(watcher);
}

/// Wrapper pipeline that delegates to `DevAssetPipeline` but counts
/// `apply` calls so async tests can verify the pipeline really ran.
struct TestPipeline {
    inner: DevAssetPipeline,
    applied: Arc<Mutex<usize>>,
}

impl AssetPipeline for TestPipeline {
    fn apply(
        &self,
        plan: &RebuildPlan,
        ctx: &BuildContext,
    ) -> anyhow::Result<zfb_build::BuildOutcome> {
        *self.applied.lock().unwrap() += 1;
        self.inner.apply(plan, ctx)
    }
}

// ---------------------------------------------------------------------------
// Issue #659 — live watch-ADD discovery of a newly-created content file.
//
// Mechanism under test (resolved against the CURRENT tree): a content
// file like `content/blog/foo.mdx` is NOT a `pages/`-scanned route. It is
// reached through a dynamic `pages/blog/[slug].tsx` page whose `paths()`
// export enumerates the `blog` content collection (see
// `crates/zfb/templates/basic-blog/pages/blog/[slug].tsx`). So "adding a
// content file" must make the dynamic `[slug]` SOURCE page re-render with
// one more concrete URL — it never adds a new `pages/` source.
//
// The defect (#659): while `zfb dev` runs, the orchestrator's `run()`
// folds only the changed *path* into a plan and discards the
// `ChangeKind`. A brand-new content file has no reverse edge in the dep
// graph yet, so the path-only fold dirties no page and the new route
// 404s until restart. Editing an EXISTING content file works because its
// `[slug]` consumer edge already lives in the graph.
//
// The fix (#659): `tick_with_kinds` carries `ChangeKind` and, on a
// `Created` change, runs a discovery hook that (in `zfb dev`) rebundles
// the content snapshot, reloads the embedded V8 host in place, re-expands
// `paths()`, rebuilds the source→route table, and returns the dynamic
// source `PageId`s that became renderable. The orchestrator folds those
// ids into the plan so the new page renders through the same render→write
// path an edit traverses.
//
// This is an orchestrator-level proxy: the real snapshot/rebundle/reload
// lives in `zfb`'s dev command and needs a live V8 host, so it is not
// unit-testable here. The fake hook stands in for that side effect (and
// mirrors the graph upsert the real hook performs). Sub-issue #649-B's
// real-watcher e2e is the stronger net for the actual GET path.

/// Build a dev fixture whose only page is the dynamic `[slug]` consumer
/// of a `blog` content collection. Mirrors the basic-blog template shape.
fn make_dynamic_blog_fixture(project: &std::path::Path) {
    std::fs::create_dir_all(project.join("pages/blog")).unwrap();
    std::fs::create_dir_all(project.join("content/blog")).unwrap();
    std::fs::write(
        project.join("pages/blog/[slug].tsx"),
        "export async function paths(){return []}\nexport default function P(){}\n",
    )
    .unwrap();
    // One pre-existing post so the project boots with a non-empty graph.
    std::fs::write(
        project.join("content/blog/hello.mdx"),
        "---\ntitle: Hello\n---\nhi\n",
    )
    .unwrap();
    std::fs::create_dir_all(project.join("dist")).unwrap();
}

/// Graph seeded the way `boot_dev_renderer` seeds it: the `[slug]` source
/// page node plus its edge to the one pre-existing post. A post added
/// AFTER boot has no edge here — the #659 cold spot.
fn seed_blog_graph(project: &std::path::Path) -> Arc<Mutex<DependencyGraph>> {
    let slug_page = project.join("pages/blog/[slug].tsx");
    let hello_md = project.join("content/blog/hello.mdx");
    let mut g = DependencyGraph::new();
    g.upsert(PageDeps::new(
        pid(slug_page),
        vec![(hello_md, DepKind::Content)],
    ));
    Arc::new(Mutex::new(g))
}

/// The dev session's frozen-at-boot route table, modelled faithfully:
/// source page → the concrete output paths its `paths()` expanded to.
/// `render_one` fans out over exactly this Vec, so the discriminator for
/// #659 is whether the table gains `/blog/foo` BEFORE the fan-out runs —
/// not whether the `[slug]` page is "rendered" (the All-fallback renders
/// it either way). Keyed by source `PathBuf`, value is dist-relative
/// output paths.
type RouteTable = Arc<Mutex<std::collections::HashMap<PathBuf, Vec<String>>>>;

/// Route table seeded the way `boot_dev_renderer` freezes
/// `routes_by_source` at boot: the dynamic `[slug]` source maps to the
/// ONE concrete URL its `paths()` resolved from the single pre-existing
/// post. A post added after boot is absent here — the #659 cold spot.
fn seed_route_table(project: &std::path::Path) -> RouteTable {
    let mut t = std::collections::HashMap::new();
    t.insert(
        project.join("pages/blog/[slug].tsx"),
        vec!["blog/hello.html".to_string()],
    );
    Arc::new(Mutex::new(t))
}

/// A `BuildContext` whose renderer FANS OUT over the shared route table —
/// one `RenderedPage` (and one dist file) per output path the requested
/// source page maps to. This mirrors `DevRenderSession::render_one`'s real
/// fan-out, so a frozen table writes only the URLs known at boot and a
/// rebuilt table writes the new URL too. Records which source pages it was
/// asked to render.
fn fanout_ctx(
    project: &std::path::Path,
    routes: RouteTable,
    render_calls: Arc<Mutex<Vec<Vec<PageId>>>>,
) -> BuildContext {
    BuildContext {
        dist_root: project.join("dist"),
        render_pages: Arc::new(move |pages: &[PageId], _narrowing| {
            render_calls.lock().unwrap().push(pages.to_vec());
            let table = routes.lock().unwrap();
            let mut out = Vec::new();
            for p in pages {
                // Fan out over the source page's frozen/rebuilt route Vec.
                // Unknown source (no table entry) yields nothing — exactly
                // `render_one`'s "empty Vec for an unknown source" contract.
                for output in table.get(p.path()).into_iter().flatten() {
                    out.push(RenderedPage {
                        // Each concrete URL gets a distinct synthetic PageId
                        // keyed on its output path, mirroring `render_one_with`.
                        page: PageId::new(PathBuf::from(output)),
                        output_path: RelDistPath::new(output.clone())
                            .expect("test output is a relative html path"),
                        html: format!("<h1>{output}</h1>"),
                        content_type: None,
                    });
                }
            }
            Ok(out)
        }),
        run_css: None,
        run_islands: None,
        run_client_scripts: None,
        reload_renderer: None,
    }
}

/// A discovery hook faithful to `zfb dev`'s real `discover_created`: for a
/// created file under `content/blog/`, REBUILD THE ROUTE TABLE so the
/// dynamic `[slug]` source now also maps to the new `/blog/foo` URL (this
/// is the load-bearing side effect — the real hook rebundles the content
/// snapshot, reloads the V8 host, and re-expands `paths()` to produce this
/// same table mutation), upsert the graph, and return the `[slug]` source
/// `PageId`. Records the created-path batches so a test can assert it is
/// NOT called on an edit tick.
fn fake_blog_discovery_hook(
    project: &std::path::Path,
    routes: RouteTable,
    graph: Arc<Mutex<DependencyGraph>>,
    invocations: Arc<Mutex<Vec<Vec<PathBuf>>>>,
) -> DiscoveryHook {
    let slug_page = project.join("pages/blog/[slug].tsx");
    let content_blog = project.join("content/blog");
    Arc::new(move |changes: &DiscoveryChanges| {
        // Like a hook that leaves removals to the pipeline's reload.
        let created = changes.created.as_slice();
        if created.is_empty() {
            return Ok(DiscoveryOutcome::default());
        }
        invocations.lock().unwrap().push(created.to_vec());
        let mut out = Vec::new();
        for c in created {
            if c.starts_with(&content_blog) {
                let page = pid(slug_page.clone());
                let slug = c.file_stem().and_then(|s| s.to_str()).unwrap_or("post");
                // Rebuild the route table: the dynamic source now also
                // resolves the new concrete URL (mirrors the real
                // `routes_by_source` rebuild after a rebundle + paths()
                // re-expansion).
                if let Ok(mut t) = routes.lock() {
                    t.entry(slug_page.clone())
                        .or_default()
                        .push(format!("blog/{slug}.html"));
                }
                // Mirror the real hook's graph upsert.
                if let Ok(mut g) = graph.lock() {
                    g.upsert(PageDeps::new(
                        page.clone(),
                        vec![(c.clone(), DepKind::Content)],
                    ));
                }
                out.push(page);
            }
        }
        Ok(DiscoveryOutcome {
            pages: out,
            renderer_reloaded: true,
            vanished_output_paths: vec![],
            prepared: None,
            refresh_deferred: false,
        })
    })
}

/// BUG CHARACTERISATION: a content file CREATED after boot, fed through
/// the legacy path-only `tick` (no discovery), re-renders the `[slug]`
/// page (via the All-fallback) BUT the frozen route table never gained
/// `/blog/foo`, so `blog/foo.html` is never written — the new route 404s
/// until restart. This pins the precise discovery defect: the missing
/// output file, not a missing render.
#[test]
fn created_content_file_without_discovery_does_not_emit_new_url() {
    let dir = tempdir().unwrap();
    let project = dir.path();
    make_dynamic_blog_fixture(project);

    let routes = seed_route_table(project);
    let graph = seed_blog_graph(project);
    let render_calls: Arc<Mutex<Vec<Vec<PageId>>>> = Arc::new(Mutex::new(Vec::new()));
    let ctx = fanout_ctx(project, routes, render_calls);

    let orch = BuildOrchestrator::new(
        OrchestratorConfig::new(project, vec![PathBuf::from("content")]),
        graph,
        DevAssetPipeline::new(),
    );

    // A brand-new post appears on disk after boot.
    let new_post = project.join("content/blog/foo.mdx");
    std::fs::write(&new_post, "---\ntitle: Foo\n---\nfoo\n").unwrap();

    // Legacy path-only tick (the pre-#659 `run()` behaviour).
    let _ = orch.tick(vec![new_post], &ctx).expect("tick ok");

    assert!(
        !project.join("dist/blog/foo.html").exists(),
        "pre-fix: the new /blog/foo URL must NOT be emitted (frozen route table) — \
         this is the 404-until-restart bug",
    );
    // The pre-existing URL is still emitted (the [slug] page did re-render).
    assert!(
        project.join("dist/blog/hello.html").exists(),
        "the pre-existing /blog/hello URL is still served",
    );
}

/// THE FIX (red→green): the same created post, fed through
/// `tick_with_kinds` as a `ChangeKind::Created` change with the discovery
/// hook wired, rebuilds the route table and emits `dist/blog/foo.html` —
/// closing the watch-ADD 404. Falsifiability: with the discovery branch
/// removed from `tick_with_kinds` (or the hook not invoked), the table
/// stays frozen and `blog/foo.html` is never written, failing the central
/// assertion.
#[test]
fn created_content_file_with_discovery_emits_new_url() {
    let dir = tempdir().unwrap();
    let project = dir.path();
    make_dynamic_blog_fixture(project);

    let routes = seed_route_table(project);
    let graph = seed_blog_graph(project);
    let render_calls: Arc<Mutex<Vec<Vec<PageId>>>> = Arc::new(Mutex::new(Vec::new()));
    let ctx = fanout_ctx(project, routes.clone(), render_calls);

    let hook_invocations: Arc<Mutex<Vec<Vec<PathBuf>>>> = Arc::new(Mutex::new(Vec::new()));
    let discover =
        fake_blog_discovery_hook(project, routes, graph.clone(), hook_invocations.clone());

    let orch = BuildOrchestrator::new(
        OrchestratorConfig::new(project, vec![PathBuf::from("content")]),
        graph,
        DevAssetPipeline::new(),
    );

    let new_post = project.join("content/blog/foo.mdx");
    std::fs::write(&new_post, "---\ntitle: Foo\n---\nfoo\n").unwrap();

    orch.tick_with_kinds(
        vec![(new_post.clone(), ChangeKind::Created)],
        &ctx,
        Some(&discover),
    )
    .expect("tick_with_kinds ok")
    .expect("a Created content file must produce a non-noop tick");

    // The central acceptance check: the new URL is now emitted to dist.
    assert!(
        project.join("dist/blog/foo.html").exists(),
        "the discovery hook must rebuild the route table so /blog/foo is written",
    );
    // The pre-existing URL survives the rebuild.
    assert!(
        project.join("dist/blog/hello.html").exists(),
        "the pre-existing /blog/hello URL must still be emitted",
    );

    // The discovery hook saw exactly the created path, once.
    let invs = hook_invocations.lock().unwrap();
    assert_eq!(
        invs.len(),
        1,
        "discovery hook called once for the Created tick"
    );
    assert_eq!(invs[0], vec![new_post]);
}

/// EDIT PATH NOT REGRESSED: editing an EXISTING content file is a
/// `ChangeKind::Modified` change. Its consumer page still hot-reloads
/// (the pre-existing URL re-renders), the discovery hook is NEVER invoked
/// (add-only stays add-only), and no new URL is invented.
#[test]
fn modified_content_file_does_not_invoke_discovery_and_still_hot_reloads() {
    let dir = tempdir().unwrap();
    let project = dir.path();
    make_dynamic_blog_fixture(project);

    let routes = seed_route_table(project);
    let graph = seed_blog_graph(project);
    let render_calls: Arc<Mutex<Vec<Vec<PageId>>>> = Arc::new(Mutex::new(Vec::new()));
    let ctx = fanout_ctx(project, routes.clone(), render_calls.clone());

    let hook_invocations: Arc<Mutex<Vec<Vec<PathBuf>>>> = Arc::new(Mutex::new(Vec::new()));
    let discover =
        fake_blog_discovery_hook(project, routes, graph.clone(), hook_invocations.clone());

    let orch = BuildOrchestrator::new(
        OrchestratorConfig::new(project, vec![PathBuf::from("content")]),
        graph,
        DevAssetPipeline::new(),
    );

    // Edit the EXISTING post (it already has a graph edge to [slug].tsx).
    let existing = project.join("content/blog/hello.mdx");
    std::fs::write(&existing, "---\ntitle: Hello\n---\nedited\n").unwrap();

    orch.tick_with_kinds(
        vec![(existing.clone(), ChangeKind::Modified)],
        &ctx,
        Some(&discover),
    )
    .expect("tick_with_kinds ok")
    .expect("editing an existing post must still produce a non-noop tick");

    // Hot-reload still works: the consumer [slug] page re-rendered its URL.
    let calls = render_calls.lock().unwrap();
    assert!(
        calls[0].contains(&pid(project.join("pages/blog/[slug].tsx"))),
        "the edit must re-render the dynamic [slug] consumer; got {:?}",
        calls[0],
    );
    assert!(
        project.join("dist/blog/hello.html").exists(),
        "editing an existing post must still emit its URL (hot reload)",
    );

    // The discovery hook was NOT consulted — the edit path is untouched.
    assert!(
        hook_invocations.lock().unwrap().is_empty(),
        "a Modified change must never invoke the watch-ADD discovery hook",
    );
    // No phantom URL was invented for the edit.
    assert!(
        !project.join("dist/blog/edited.html").exists(),
        "editing a post must not invent a new URL",
    );
}

#[allow(dead_code)]
fn _ensure_unused_imports_used(_: PageSelection) {}

// ---------------------------------------------------------------------------
// Route-prune: stale HTML removal when routes disappear or rename (issue #804)
//
// These tests exercise three scenarios described in the issue:
//
// 1. Route deleted: a content-driven route existed and was rendered; then the
//    source file is deleted (ChangeKind::Removed) and reload_renderer returns
//    the vanished absolute path. After the tick the HTML file must be gone from
//    disk, and `pages_pruned` must contain the path.
//
// 2. Route renamed: reload_renderer returns the old URL as vanished while the
//    render loop writes the new URL. Old HTML gone, new HTML present.
//
// 3. Lose-/x/-gain-/x/ swap: route A loses /x while route B simultaneously
//    gains /x. The vanished set includes /x but the live_dests set from the
//    render loop also includes /x — so /x must NOT be deleted.
//
// A fourth test verifies that ChangeKind::Removed drops the dependency-graph
// edge so the deleted content file no longer dirties its consumer page.
// ---------------------------------------------------------------------------

/// Build a simple fixture with one page source and one content file.
fn simple_page_content_fixture(project: &std::path::Path) -> Arc<Mutex<DependencyGraph>> {
    std::fs::create_dir_all(project.join("pages")).unwrap();
    std::fs::create_dir_all(project.join("content")).unwrap();
    std::fs::create_dir_all(project.join("dist")).unwrap();
    std::fs::write(project.join("pages/post.tsx"), "// page\n").unwrap();
    std::fs::write(project.join("content/post.md"), "# hello\n").unwrap();

    let mut g = DependencyGraph::new();
    let page = pid(project.join("pages/post.tsx"));
    let md = project.join("content/post.md");
    g.upsert(PageDeps::new(page, vec![(md, DepKind::Content)]));
    Arc::new(Mutex::new(g))
}

/// Build a `BuildContext` that renders each requested page to a fixed output
/// path determined by `routes`, with a `reload_renderer` that returns the
/// `vanished` set and simultaneously mutates `routes` to the new state.
fn ctx_with_route_prune(
    project: &std::path::Path,
    routes: RouteTable,
    vanished: Arc<Mutex<Vec<PathBuf>>>,
) -> BuildContext {
    let dist = project.join("dist");
    let dist_for_reload = dist.clone();
    let routes_for_render = routes.clone();
    let vanished_for_reload = vanished.clone();
    BuildContext {
        dist_root: dist,
        render_pages: Arc::new(move |pages: &[PageId], _narrowing| {
            let table = routes_for_render.lock().unwrap();
            let mut out = Vec::new();
            for p in pages {
                for output in table.get(p.path()).into_iter().flatten() {
                    out.push(RenderedPage {
                        page: PageId::new(PathBuf::from(output)),
                        output_path: RelDistPath::new(output.clone())
                            .expect("test output is a relative html path"),
                        html: format!("<h1>{output}</h1>"),
                        content_type: None,
                    });
                }
            }
            Ok(out)
        }),
        run_css: None,
        run_islands: None,
        run_client_scripts: None,
        reload_renderer: Some(Arc::new(move |_: &zfb_build::RebuildPlan| {
            // Return the vanished absolute paths and clear the shared cell
            // so subsequent ticks don't re-prune the same paths.
            let paths: Vec<PathBuf> = vanished_for_reload
                .lock()
                .unwrap()
                .drain(..)
                .map(|rel| dist_for_reload.join(rel))
                .collect();
            Ok(RefreshOutcome::Refreshed {
                vanished: paths,
                changed_sources: vec![],
            })
        })),
    }
}

/// Scenario 1: a content-driven route existed, was rendered, then the source
/// file is deleted. reload_renderer reports the vanished output path.
/// After the tick the HTML file must be gone and `pages_pruned` must list it.
#[test]
fn route_deletion_prunes_stale_html() {
    let dir = tempdir().unwrap();
    let project = dir.path();
    let graph = simple_page_content_fixture(project);

    // Seed route table: post.tsx → dist/post.html
    let mut t = std::collections::HashMap::new();
    t.insert(
        project.join("pages/post.tsx"),
        vec!["post.html".to_string()],
    );
    let routes = Arc::new(Mutex::new(t));

    // Vanished set: initially empty (boot render)
    let vanished: Arc<Mutex<Vec<PathBuf>>> = Arc::new(Mutex::new(Vec::new()));

    let orch = BuildOrchestrator::new(
        OrchestratorConfig::new(project, vec![PathBuf::from("content")]),
        graph.clone(),
        DevAssetPipeline::new(),
    );
    let ctx = ctx_with_route_prune(project, routes.clone(), vanished.clone());

    // Tick 1: initial render → writes dist/post.html
    let md_path = project.join("content/post.md");
    let outcome1 = orch
        .tick(vec![md_path.clone()], &ctx)
        .expect("tick ok")
        .expect("non-noop");
    assert_eq!(
        outcome1.pages_written.len(),
        1,
        "initial render wrote post.html"
    );
    assert!(
        project.join("dist/post.html").exists(),
        "post.html must exist after initial render",
    );

    // Simulate content file deletion: clear the route table (as
    // `refresh_bundle_and_routes` would do) and set the vanished path so
    // reload_renderer reports it.
    routes
        .lock()
        .unwrap()
        .remove(&project.join("pages/post.tsx"));
    vanished.lock().unwrap().push(PathBuf::from("post.html"));

    // Tick 2: content file Removed.
    //
    // remove_node(md_path) returns {pages/post.tsx} (the former consumer),
    // which is folded into the plan so the tick is non-noop and
    // reload_renderer fires. reload_renderer drains the vanished set,
    // returning [dist/post.html]. The route table is empty so the render
    // produces nothing. The prune loop then deletes dist/post.html.
    let outcome2 = orch
        .tick_with_kinds(vec![(md_path, ChangeKind::Removed)], &ctx, None)
        .expect("tick ok")
        .expect("Removed tick must be non-noop — former consumer is in the plan");

    assert!(
        !project.join("dist/post.html").exists(),
        "post.html must be deleted after route vanishes; pages_pruned={:?}",
        outcome2.pages_pruned,
    );
    assert!(
        outcome2
            .pages_pruned
            .contains(&project.join("dist/post.html")),
        "pages_pruned must contain dist/post.html; got {:?}",
        outcome2.pages_pruned,
    );
}

/// Scenario 2: route rename — old URL dies, new URL serves.
/// reload_renderer returns the old path as vanished while render writes the new path.
#[test]
fn route_rename_prunes_old_and_writes_new() {
    let dir = tempdir().unwrap();
    let project = dir.path();
    std::fs::create_dir_all(project.join("pages")).unwrap();
    std::fs::create_dir_all(project.join("content")).unwrap();
    std::fs::create_dir_all(project.join("dist")).unwrap();
    std::fs::write(project.join("pages/slug.tsx"), "// page\n").unwrap();
    std::fs::write(project.join("content/old.md"), "# old\n").unwrap();

    let mut g = DependencyGraph::new();
    g.upsert(PageDeps::new(
        pid(project.join("pages/slug.tsx")),
        vec![(project.join("content/old.md"), DepKind::Content)],
    ));
    let graph = Arc::new(Mutex::new(g));

    // Initial: slug.tsx → old.html
    let mut t = std::collections::HashMap::new();
    t.insert(project.join("pages/slug.tsx"), vec!["old.html".to_string()]);
    let routes = Arc::new(Mutex::new(t));
    let vanished: Arc<Mutex<Vec<PathBuf>>> = Arc::new(Mutex::new(Vec::new()));

    let orch = BuildOrchestrator::new(
        OrchestratorConfig::new(project, vec![PathBuf::from("content")]),
        graph,
        DevAssetPipeline::new(),
    );
    let ctx = ctx_with_route_prune(project, routes.clone(), vanished.clone());

    // Tick 1: initial render → dist/old.html
    let outcome1 = orch
        .tick(vec![project.join("content/old.md")], &ctx)
        .expect("tick ok")
        .expect("non-noop");
    assert_eq!(outcome1.pages_written.len(), 1);
    assert!(
        project.join("dist/old.html").exists(),
        "old.html must exist"
    );

    // Rename: route table changes to new.html; old.html is vanished.
    {
        let mut t = routes.lock().unwrap();
        t.insert(project.join("pages/slug.tsx"), vec!["new.html".to_string()]);
    }
    vanished.lock().unwrap().push(PathBuf::from("old.html"));

    // Tick 2: content file Modified → triggers reload_renderer which returns
    // the vanished set, AND render writes new.html.
    let outcome2 = orch
        .tick_with_kinds(
            vec![(project.join("content/old.md"), ChangeKind::Modified)],
            &ctx,
            None,
        )
        .expect("tick ok")
        .expect("non-noop");

    assert!(
        !project.join("dist/old.html").exists(),
        "old.html must be pruned after rename; pages_pruned={:?}",
        outcome2.pages_pruned,
    );
    assert!(
        project.join("dist/new.html").exists(),
        "new.html must exist after rename",
    );
    assert!(
        outcome2
            .pages_pruned
            .contains(&project.join("dist/old.html")),
        "pages_pruned must contain old.html",
    );
}

/// Scenario 3: lose-/x/-gain-/x/ swap — route A loses /x, route B gains /x
/// simultaneously. The vanished set includes /x but the render loop also
/// writes /x (via route B), so /x must NOT be deleted.
#[test]
fn lose_gain_same_path_keeps_html_alive() {
    let dir = tempdir().unwrap();
    let project = dir.path();
    std::fs::create_dir_all(project.join("pages")).unwrap();
    std::fs::create_dir_all(project.join("content")).unwrap();
    std::fs::create_dir_all(project.join("dist")).unwrap();
    std::fs::write(project.join("pages/a.tsx"), "// a\n").unwrap();
    std::fs::write(project.join("pages/b.tsx"), "// b\n").unwrap();
    std::fs::write(project.join("content/trigger.md"), "# t\n").unwrap();

    let mut g = DependencyGraph::new();
    g.upsert(PageDeps::new(
        pid(project.join("pages/a.tsx")),
        vec![(project.join("content/trigger.md"), DepKind::Content)],
    ));
    g.upsert(PageDeps::new(
        pid(project.join("pages/b.tsx")),
        vec![(project.join("content/trigger.md"), DepKind::Content)],
    ));
    let graph = Arc::new(Mutex::new(g));

    // Initial state: A → shared.html; B → b.html
    let mut t = std::collections::HashMap::new();
    t.insert(project.join("pages/a.tsx"), vec!["shared.html".to_string()]);
    t.insert(project.join("pages/b.tsx"), vec!["b.html".to_string()]);
    let routes = Arc::new(Mutex::new(t));
    let vanished: Arc<Mutex<Vec<PathBuf>>> = Arc::new(Mutex::new(Vec::new()));

    let orch = BuildOrchestrator::new(
        OrchestratorConfig::new(project, vec![PathBuf::from("content")]),
        graph,
        DevAssetPipeline::new(),
    );
    let ctx = ctx_with_route_prune(project, routes.clone(), vanished.clone());

    // Tick 1: initial render
    let outcome1 = orch
        .tick(vec![project.join("content/trigger.md")], &ctx)
        .expect("tick ok")
        .expect("non-noop");
    assert_eq!(outcome1.pages_written.len(), 2);
    assert!(project.join("dist/shared.html").exists());
    assert!(project.join("dist/b.html").exists());

    // Swap: A loses shared.html (→ a.html), B gains shared.html.
    // The globally-vanished set is {shared.html} (it was in A's old set).
    // But B now produces shared.html, so it must NOT be deleted.
    {
        let mut t = routes.lock().unwrap();
        t.insert(project.join("pages/a.tsx"), vec!["a.html".to_string()]);
        t.insert(project.join("pages/b.tsx"), vec!["shared.html".to_string()]);
    }
    vanished.lock().unwrap().push(PathBuf::from("shared.html"));

    // Tick 2: content Modified → both A and B re-render; reload_renderer
    // returns shared.html as vanished. The render loop writes shared.html
    // (via B), so the prune guard must skip it.
    let outcome2 = orch
        .tick_with_kinds(
            vec![(project.join("content/trigger.md"), ChangeKind::Modified)],
            &ctx,
            None,
        )
        .expect("tick ok")
        .expect("non-noop");

    assert!(
        project.join("dist/shared.html").exists(),
        "shared.html must NOT be deleted — B now claims it; pages_pruned={:?}",
        outcome2.pages_pruned,
    );
    assert!(
        !outcome2
            .pages_pruned
            .contains(&project.join("dist/shared.html")),
        "shared.html must not appear in pages_pruned; got {:?}",
        outcome2.pages_pruned,
    );
    assert!(
        project.join("dist/a.html").exists(),
        "a.html must exist after A moves to it",
    );
    assert_eq!(
        std::fs::read_to_string(project.join("dist/shared.html")).unwrap(),
        "<h1>shared.html</h1>",
    );
}

/// Scenario 4: ChangeKind::Removed drops the dependency-graph edge so
/// the removed content file no longer dirties its consumer page on later
/// ticks. This verifies the `remove_node` call in `tick_with_kinds`.
#[test]
fn removed_content_file_drops_graph_edge() {
    let dir = tempdir().unwrap();
    let project = dir.path();
    let graph = simple_page_content_fixture(project);

    let orch = BuildOrchestrator::new(
        OrchestratorConfig::new(project, vec![PathBuf::from("content")]),
        graph.clone(),
        DevAssetPipeline::new(),
    );
    let render_calls: Arc<Mutex<Vec<Vec<PageId>>>> = Arc::new(Mutex::new(Vec::new()));
    let render_calls_cb = render_calls.clone();
    let ctx = BuildContext {
        dist_root: project.join("dist"),
        render_pages: Arc::new(move |pages: &[PageId], _narrowing| {
            render_calls_cb.lock().unwrap().push(pages.to_vec());
            Ok(pages
                .iter()
                .map(|p| RenderedPage {
                    page: p.clone(),
                    output_path: RelDistPath::new("post.html").unwrap(),
                    html: "<p>x</p>".into(),
                    content_type: None,
                })
                .collect())
        }),
        run_css: None,
        run_islands: None,
        run_client_scripts: None,
        reload_renderer: None,
    };

    let md_path = project.join("content/post.md");

    // Tick 1: Modified → consumer page re-renders.
    orch.tick_with_kinds(vec![(md_path.clone(), ChangeKind::Modified)], &ctx, None)
        .expect("tick ok")
        .expect("non-noop");
    assert_eq!(
        render_calls.lock().unwrap().len(),
        1,
        "tick 1 must have rendered the consumer page",
    );

    // Tick 2: Removed → remove_node drops the graph edge. The former consumer
    // (pages/post.tsx) is folded into the plan so reload_renderer can fire
    // and prune vanished HTML. The renderer is called once more for the
    // consumer, but future ticks that modify the removed content file will
    // no longer dirty the consumer (the edge is gone).
    let outcome2 = orch
        .tick_with_kinds(vec![(md_path.clone(), ChangeKind::Removed)], &ctx, None)
        .expect("tick ok");
    // The tick is non-noop because the former consumer is in the plan.
    assert!(
        outcome2.is_some(),
        "Removed tick must be non-noop — former consumer is added to plan to allow reload_renderer to fire",
    );
    // The renderer was called for the former consumer.
    assert_eq!(
        render_calls.lock().unwrap().len(),
        2,
        "renderer must be called once more for the former consumer on the Removed tick",
    );

    // After remove_node, the deleted content path is no longer in the graph.
    // A later edit of the same path must NOT dirty the consumer.
    let outcome3 = orch
        .tick_with_kinds(vec![(md_path, ChangeKind::Modified)], &ctx, None)
        .expect("tick ok");
    // The path is now an unknown in the graph, so plan_for_changes falls
    // back to All (conservative policy for unknowns). This is acceptable —
    // the important invariant is that subsequent edits do not permanently
    // block on a route that was removed. Users who do Removed+Modified
    // (unusual) will see a conservative rebuild.
    //
    // We just verify the renderer was called at most once more (for the All rebuild).
    let calls_after_removal = render_calls.lock().unwrap().len();
    assert!(
        calls_after_removal <= 3,
        "after removal the renderer may run once more for a conservative All rebuild; got {} total calls",
        calls_after_removal,
    );
    let _ = outcome3;
}

// ---------------------------------------------------------------------------
// Per-tick renderer reload (`BuildContext::reload_renderer` ×
// `RebuildPlan::renderer_fresh`).
//
// The content snapshot and page modules are baked into the SSR bundle, so
// an EDIT tick that only re-renders against the boot-time bundle emits
// byte-identical stale HTML — the dev server never reflected in-place
// saves until restart. The pipeline must therefore invoke
// `reload_renderer` before rendering on a normal edit tick, and must NOT
// invoke it when the tick's bundle is already fresh (boot initial render,
// or a watch-ADD discovery re-bundle in the same tick).
// ---------------------------------------------------------------------------

/// Shared scaffolding for the reload tests: one md page fixture, a
/// recording reload hook, and a recording renderer.
struct ReloadProbe {
    events: Arc<Mutex<Vec<&'static str>>>,
}

impl ReloadProbe {
    fn new() -> Self {
        Self {
            events: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn ctx(&self, project: &std::path::Path) -> BuildContext {
        let render_events = self.events.clone();
        let reload_events = self.events.clone();
        BuildContext {
            dist_root: project.join("dist"),
            render_pages: Arc::new(move |pages: &[PageId], _narrowing| {
                render_events.lock().unwrap().push("render");
                Ok(pages
                    .iter()
                    .map(|p| RenderedPage {
                        page: p.clone(),
                        output_path: RelDistPath::new(format!(
                            "{}.html",
                            p.path().file_stem().unwrap().to_string_lossy()
                        ))
                        .expect("test stem is a relative html path"),
                        html: "<p>x</p>".into(),
                        content_type: None,
                    })
                    .collect())
            }),
            run_css: None,
            run_islands: None,
            run_client_scripts: None,
            reload_renderer: Some(Arc::new(move |_: &zfb_build::RebuildPlan| {
                reload_events.lock().unwrap().push("reload");
                Ok(RefreshOutcome::Refreshed {
                    vanished: vec![],
                    changed_sources: vec![],
                })
            })),
        }
    }

    fn events(&self) -> Vec<&'static str> {
        self.events.lock().unwrap().clone()
    }
}

fn md_page_fixture(project: &std::path::Path) -> Arc<Mutex<DependencyGraph>> {
    std::fs::create_dir_all(project.join("pages")).unwrap();
    std::fs::create_dir_all(project.join("content")).unwrap();
    std::fs::write(project.join("pages/post.tsx"), "// page\n").unwrap();
    std::fs::write(project.join("content/post.md"), "# hello\n").unwrap();
    std::fs::create_dir_all(project.join("dist")).unwrap();
    make_graph_with_md_page(project)
}

/// An in-place EDIT (`Modified`) must reload the renderer BEFORE
/// rendering — otherwise the render runs against the stale boot bundle
/// and the output is byte-identical to the previous tick.
#[test]
fn modified_content_tick_reloads_renderer_before_render() {
    let dir = tempdir().unwrap();
    let project = dir.path();
    let graph = md_page_fixture(project);

    let orch = BuildOrchestrator::new(
        OrchestratorConfig::new(project, vec![PathBuf::from("content")]),
        graph,
        DevAssetPipeline::new(),
    );
    let probe = ReloadProbe::new();
    let ctx = probe.ctx(project);

    orch.tick_with_kinds(
        vec![(project.join("content/post.md"), ChangeKind::Modified)],
        &ctx,
        None,
    )
    .expect("tick succeeded")
    .expect("non-noop");

    assert_eq!(
        probe.events(),
        vec!["reload", "render"],
        "edit tick must reload the renderer exactly once, before rendering"
    );
}

/// A Created tick whose discovery hook already re-bundled + reloaded
/// (`DiscoveryOutcome::renderer_reloaded == true`) must NOT trigger the
/// pipeline's own reload — one bundle per tick.
#[test]
fn discovery_reload_suppresses_pipeline_reload_in_same_tick() {
    let dir = tempdir().unwrap();
    let project = dir.path();
    let graph = md_page_fixture(project);

    let orch = BuildOrchestrator::new(
        OrchestratorConfig::new(project, vec![PathBuf::from("content")]),
        graph,
        DevAssetPipeline::new(),
    );
    let probe = ReloadProbe::new();
    let ctx = probe.ctx(project);

    let new_post = project.join("content/new-post.md");
    std::fs::write(&new_post, "# new\n").unwrap();

    let hook_pages = vec![pid(project.join("pages/post.tsx"))];
    let hook: DiscoveryHook = Arc::new(move |_changes: &DiscoveryChanges| {
        Ok(DiscoveryOutcome {
            pages: hook_pages.clone(),
            renderer_reloaded: true,
            vanished_output_paths: vec![],
            prepared: None,
            refresh_deferred: false,
        })
    });

    orch.tick_with_kinds(
        vec![(new_post.clone(), ChangeKind::Created)],
        &ctx,
        Some(&hook),
    )
    .expect("tick succeeded")
    .expect("non-noop");

    assert_eq!(
        probe.events(),
        vec!["render"],
        "discovery already refreshed the bundle — the pipeline must not reload again"
    );
}

/// Boot's eager initial render runs right after the boot bundle — the
/// renderer is already fresh, so `initial_build` must not reload.
#[test]
fn initial_build_does_not_reload_renderer() {
    let dir = tempdir().unwrap();
    let project = dir.path();
    let graph = md_page_fixture(project);

    let orch = BuildOrchestrator::new(
        OrchestratorConfig::new(project, vec![PathBuf::from("content")]),
        graph,
        DevAssetPipeline::new(),
    );
    let probe = ReloadProbe::new();
    let ctx = probe.ctx(project);

    orch.initial_build(&ctx)
        .expect("initial build succeeded")
        .expect("non-empty graph renders");

    assert_eq!(
        probe.events(),
        vec!["render"],
        "initial render must reuse the boot bundle, not re-bundle"
    );
}

/// A collection configured under a custom root (`src/mdx/notes`) plans a
/// Content rebuild — pages re-render, islands do NOT re-bundle (before
/// the `content_roots` policy, the `src` segment classified the entry as
/// Module and re-bundled islands on every edit).
#[test]
fn modified_entry_under_custom_collection_root_skips_islands() {
    let dir = tempdir().unwrap();
    let project = dir.path();

    std::fs::create_dir_all(project.join("pages")).unwrap();
    std::fs::create_dir_all(project.join("src/mdx/notes")).unwrap();
    std::fs::write(project.join("pages/post.tsx"), "// page\n").unwrap();
    std::fs::write(project.join("src/mdx/notes/foo.mdx"), "# hi\n").unwrap();
    std::fs::create_dir_all(project.join("dist")).unwrap();

    let mut g = DependencyGraph::new();
    g.upsert(PageDeps::new(
        pid(project.join("pages/post.tsx")),
        vec![(project.join("src/mdx/notes/foo.mdx"), DepKind::Content)],
    ));
    let graph = Arc::new(Mutex::new(g));

    let islands_runs = Arc::new(AtomicUsize::new(0));
    let islands_runs_cb = islands_runs.clone();

    let orch = BuildOrchestrator::new(
        OrchestratorConfig::new(
            project,
            vec![PathBuf::from("pages"), PathBuf::from("src/mdx/notes")],
        )
        .with_policy(
            zfb_build::GranularityPolicy::default()
                .with_content_roots(vec![PathBuf::from("src/mdx/notes")]),
        ),
        graph,
        DevAssetPipeline::new(),
    );

    let probe = ReloadProbe::new();
    let mut ctx = probe.ctx(project);
    ctx.run_islands = Some(Arc::new(move || {
        islands_runs_cb.fetch_add(1, Ordering::SeqCst);
        Ok(None)
    }));

    let outcome = orch
        .tick_with_kinds(
            vec![(project.join("src/mdx/notes/foo.mdx"), ChangeKind::Modified)],
            &ctx,
            None,
        )
        .expect("tick succeeded")
        .expect("non-noop");

    assert_eq!(outcome.pages_rendered, 1, "consumer page re-rendered");
    assert!(
        !outcome.islands_rerun,
        "a content entry under a configured collection root must not re-bundle islands"
    );
    assert_eq!(islands_runs.load(Ordering::SeqCst), 0);
    assert_eq!(
        probe.events(),
        vec!["reload", "render"],
        "content edit still refreshes the renderer bundle"
    );
}

// ---------------------------------------------------------------------------
// SSR-only project reload (issue #807).
//
// Gap: for a project where every page is `prerender = false` (zero SSG
// pages), `plan.pages` is always empty after `resolve_all`. The old
// DevAssetPipeline gate `!pages.is_empty()` never fired, so the V8 host
// was never refreshed and SSR requests continued to serve stale output
// until a restart.
//
// Fix: the orchestrator now sets `plan.ssr_reload_needed = true` for
// Content/Page/Module/Data changes, the plan is not a no-op when only
// that flag is set, and DevAssetPipeline fires the renderer reload even
// when `pages` is empty.
// ---------------------------------------------------------------------------

/// An SSR-only project (zero SSG pages): editing a content file must still
/// reload the renderer. Without the fix the tick was a no-op for SSR-only
/// projects (empty pages → no reload → stale bundle forever).
#[test]
fn ssr_only_project_edit_tick_reloads_renderer() {
    let dir = tempdir().unwrap();
    let project = dir.path();

    // Set up a fixture with one page source and one content file.
    std::fs::create_dir_all(project.join("pages")).unwrap();
    std::fs::create_dir_all(project.join("content")).unwrap();
    std::fs::write(project.join("pages/post.tsx"), "// page\n").unwrap();
    std::fs::write(project.join("content/post.md"), "# hello\n").unwrap();
    std::fs::create_dir_all(project.join("dist")).unwrap();

    // Graph has the page node but with NO dep edges yet — cold-start, same
    // as an SSR-only project that seeded page nodes without resolving deps.
    let mut g = DependencyGraph::new();
    g.upsert(PageDeps::new(
        pid(project.join("pages/post.tsx")),
        vec![(project.join("content/post.md"), DepKind::Content)],
    ));
    // Crucially: mark the page as "all pages in graph" but when resolve_all
    // runs, it will find the page. We simulate an SSR-only project by having
    // render_pages return an empty Vec — SSR pages never appear in the
    // render output (the dispatcher handles them at request time).
    let graph = Arc::new(Mutex::new(g));

    let reload_events: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
    let reload_events_cb = reload_events.clone();

    let orch = BuildOrchestrator::new(
        OrchestratorConfig::new(project, vec![PathBuf::from("content")]),
        graph,
        DevAssetPipeline::new(),
    );
    let ctx = BuildContext {
        dist_root: project.join("dist"),
        // SSR-only: render_pages returns nothing (no SSG pages).
        render_pages: Arc::new(|_pages, _| Ok(vec![])),
        run_css: None,
        run_islands: None,
        run_client_scripts: None,
        reload_renderer: Some(Arc::new(move |_: &zfb_build::RebuildPlan| {
            reload_events_cb.lock().unwrap().push("reload");
            Ok(RefreshOutcome::Refreshed {
                vanished: vec![],
                changed_sources: vec![],
            })
        })),
    };

    let outcome = orch
        .tick_with_kinds(
            vec![(project.join("content/post.md"), ChangeKind::Modified)],
            &ctx,
            None,
        )
        .expect("tick succeeded")
        .expect("SSR-only edit tick must be non-noop (issue #807)");

    // The reload must have fired even though no SSG pages were rendered.
    assert_eq!(
        *reload_events.lock().unwrap(),
        vec!["reload"],
        "SSR-only edit tick must trigger reload_renderer even when no SSG pages exist"
    );
    assert_eq!(
        outcome.pages_rendered, 0,
        "SSR-only project: render_pages returns nothing (no SSG pages)"
    );
}

/// CSS-only change on an SSR-only project: the renderer must NOT be
/// reloaded for a `Style` change (CSS doesn't affect the V8 bundle).
#[test]
fn ssr_only_project_css_only_tick_does_not_reload_renderer() {
    let dir = tempdir().unwrap();
    let project = dir.path();

    std::fs::create_dir_all(project.join("styles")).unwrap();
    std::fs::write(project.join("styles/main.css"), ".x{}").unwrap();
    std::fs::create_dir_all(project.join("dist")).unwrap();

    // Empty graph — SSR-only, no SSG page nodes.
    let graph = Arc::new(Mutex::new(DependencyGraph::new()));

    let reload_events: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
    let reload_events_cb = reload_events.clone();

    let orch = BuildOrchestrator::new(
        OrchestratorConfig::new(project, vec![PathBuf::from("styles")]),
        graph,
        DevAssetPipeline::new(),
    );
    let css_runs = Arc::new(AtomicUsize::new(0));
    let css_runs_cb = css_runs.clone();
    let ctx = BuildContext {
        dist_root: project.join("dist"),
        render_pages: Arc::new(|_, _| Ok(vec![])),
        run_css: Some(Arc::new(move |_request| {
            css_runs_cb.fetch_add(1, Ordering::SeqCst);
            Ok(true)
        })),
        run_islands: None,
        run_client_scripts: None,
        reload_renderer: Some(Arc::new(move |_: &zfb_build::RebuildPlan| {
            reload_events_cb.lock().unwrap().push("reload");
            Ok(RefreshOutcome::Refreshed {
                vanished: vec![],
                changed_sources: vec![],
            })
        })),
    };

    let outcome = orch
        .tick_with_kinds(
            vec![(project.join("styles/main.css"), ChangeKind::Modified)],
            &ctx,
            None,
        )
        .expect("tick succeeded")
        .expect("CSS change must be non-noop");

    assert!(outcome.css_rerun, "CSS must rerun");
    assert!(
        reload_events.lock().unwrap().is_empty(),
        "CSS-only change must NOT reload the renderer; got {:?}",
        reload_events.lock().unwrap()
    );
    assert_eq!(
        css_runs.load(Ordering::SeqCst),
        1,
        "CSS callback must run once"
    );
}

/// Global change on an SSR-only project: `full_rebuild` sets `ssr_reload_needed`,
/// so the renderer must reload even with zero SSG pages.
#[test]
fn ssr_only_project_global_change_reloads_renderer() {
    let dir = tempdir().unwrap();
    let project = dir.path();

    std::fs::create_dir_all(project.join("dist")).unwrap();

    // Mark zfb.config.ts as global.
    let mut g = DependencyGraph::new();
    g.mark_global(project.join("zfb.config.ts"));
    let graph = Arc::new(Mutex::new(g));

    let reload_events: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
    let reload_events_cb = reload_events.clone();

    let orch = BuildOrchestrator::new(
        OrchestratorConfig::new(project, vec![]),
        graph,
        DevAssetPipeline::new(),
    );
    let ctx = BuildContext {
        dist_root: project.join("dist"),
        render_pages: Arc::new(|_, _| Ok(vec![])),
        run_css: None,
        run_islands: None,
        run_client_scripts: None,
        reload_renderer: Some(Arc::new(move |_: &zfb_build::RebuildPlan| {
            reload_events_cb.lock().unwrap().push("reload");
            Ok(RefreshOutcome::Refreshed {
                vanished: vec![],
                changed_sources: vec![],
            })
        })),
    };

    // Global change → full_rebuild plan which includes ssr_reload_needed.
    let outcome = orch
        .tick_with_kinds(
            vec![(project.join("zfb.config.ts"), ChangeKind::Modified)],
            &ctx,
            None,
        )
        .expect("tick succeeded")
        .expect("global change must be non-noop");

    assert_eq!(
        *reload_events.lock().unwrap(),
        vec!["reload"],
        "global change must trigger reload_renderer on SSR-only project"
    );
    let _ = outcome;
}

// ---------------------------------------------------------------------------
// Deletion-only ticks must preserve sub-pipeline rerun/reload flags
// (review-fix, codex finding 1).
//
// Gap: `tick_with_kinds` excludes `ChangeKind::Removed` paths from
// `plan_for_changes` (so the deletion does not trigger the cold-start
// All-fallback), and the `removed_consumers` fold only adds page ids. So
// when a deletion is the ONLY change, `rerun_css` / `rerun_islands` /
// `ssr_reload_needed` never fired — a deleted stylesheet, islands module,
// or SSR-relevant source stayed stale until the next non-removed edit.
//
// Fix: classify each removed path and reinstate just its rerun/reload
// flags (not the page fallback).
// ---------------------------------------------------------------------------

/// A deletion-only tick for a stylesheet must rerun CSS.
#[test]
fn removed_stylesheet_only_tick_reruns_css() {
    let dir = tempdir().unwrap();
    let project = dir.path();

    std::fs::create_dir_all(project.join("styles")).unwrap();
    std::fs::create_dir_all(project.join("dist")).unwrap();

    // SSR-only-ish: empty graph, no SSG pages.
    let graph = Arc::new(Mutex::new(DependencyGraph::new()));

    let css_runs = Arc::new(AtomicUsize::new(0));
    let css_runs_cb = css_runs.clone();
    let reload_events: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
    let reload_events_cb = reload_events.clone();

    let orch = BuildOrchestrator::new(
        OrchestratorConfig::new(project, vec![PathBuf::from("styles")]),
        graph,
        DevAssetPipeline::new(),
    );
    let ctx = BuildContext {
        dist_root: project.join("dist"),
        render_pages: Arc::new(|_, _| Ok(vec![])),
        run_css: Some(Arc::new(move |_request| {
            css_runs_cb.fetch_add(1, Ordering::SeqCst);
            Ok(true)
        })),
        run_islands: None,
        run_client_scripts: None,
        reload_renderer: Some(Arc::new(move |_: &zfb_build::RebuildPlan| {
            reload_events_cb.lock().unwrap().push("reload");
            Ok(RefreshOutcome::Refreshed {
                vanished: vec![],
                changed_sources: vec![],
            })
        })),
    };

    let outcome = orch
        .tick_with_kinds(
            vec![(project.join("styles/main.css"), ChangeKind::Removed)],
            &ctx,
            None,
        )
        .expect("tick succeeded")
        .expect("deletion-only stylesheet tick must be non-noop");

    assert!(
        outcome.css_rerun,
        "deleting a stylesheet must rerun CSS so the removed rule disappears"
    );
    assert_eq!(css_runs.load(Ordering::SeqCst), 1, "CSS callback runs once");
    assert!(
        reload_events.lock().unwrap().is_empty(),
        "a Style deletion must NOT reload the renderer; got {:?}",
        reload_events.lock().unwrap()
    );
}

/// A deletion-only tick for an islands module must rerun islands.
#[test]
fn removed_islands_module_only_tick_reruns_islands() {
    let dir = tempdir().unwrap();
    let project = dir.path();

    // `components/` is a default islands root → a `.tsx` there classifies
    // as a `Module` that `is_islands_candidate` accepts.
    std::fs::create_dir_all(project.join("components")).unwrap();
    std::fs::create_dir_all(project.join("dist")).unwrap();

    let graph = Arc::new(Mutex::new(DependencyGraph::new()));

    let islands_runs = Arc::new(AtomicUsize::new(0));
    let islands_runs_cb = islands_runs.clone();

    let orch = BuildOrchestrator::new(
        OrchestratorConfig::new(project, vec![PathBuf::from("components")]),
        graph,
        DevAssetPipeline::new(),
    );
    let ctx = BuildContext {
        dist_root: project.join("dist"),
        render_pages: Arc::new(|_, _| Ok(vec![])),
        run_css: None,
        run_islands: Some(Arc::new(move || {
            islands_runs_cb.fetch_add(1, Ordering::SeqCst);
            Ok(None)
        })),
        run_client_scripts: None,
        reload_renderer: Some(Arc::new(|_: &zfb_build::RebuildPlan| {
            Ok(RefreshOutcome::Refreshed {
                vanished: vec![],
                changed_sources: vec![],
            })
        })),
    };

    let outcome = orch
        .tick_with_kinds(
            vec![(project.join("components/Counter.tsx"), ChangeKind::Removed)],
            &ctx,
            None,
        )
        .expect("tick succeeded")
        .expect("deletion-only islands module tick must be non-noop");

    assert!(
        outcome.islands_rerun,
        "deleting an islands module must rerun the islands bundler"
    );
    assert_eq!(
        islands_runs.load(Ordering::SeqCst),
        1,
        "islands callback runs once"
    );
}

/// A deletion-only tick for an SSR-relevant source must reload the
/// renderer even on an SSR-only project (zero SSG pages).
#[test]
fn removed_ssr_source_only_tick_reloads_renderer() {
    let dir = tempdir().unwrap();
    let project = dir.path();

    std::fs::create_dir_all(project.join("content")).unwrap();
    std::fs::create_dir_all(project.join("dist")).unwrap();

    // Empty graph: no consumers, so `removed_consumers` is empty and the
    // ONLY thing keeping the tick non-noop is `ssr_reload_needed`.
    let graph = Arc::new(Mutex::new(DependencyGraph::new()));

    let reload_events: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
    let reload_events_cb = reload_events.clone();

    let orch = BuildOrchestrator::new(
        OrchestratorConfig::new(project, vec![PathBuf::from("content")]),
        graph,
        DevAssetPipeline::new(),
    );
    let ctx = BuildContext {
        dist_root: project.join("dist"),
        render_pages: Arc::new(|_, _| Ok(vec![])),
        run_css: None,
        run_islands: None,
        run_client_scripts: None,
        reload_renderer: Some(Arc::new(move |_: &zfb_build::RebuildPlan| {
            reload_events_cb.lock().unwrap().push("reload");
            Ok(RefreshOutcome::Refreshed {
                vanished: vec![],
                changed_sources: vec![],
            })
        })),
    };

    orch.tick_with_kinds(
        vec![(project.join("content/post.md"), ChangeKind::Removed)],
        &ctx,
        None,
    )
    .expect("tick succeeded")
    .expect("deletion-only SSR source tick must be non-noop (review-fix)");

    assert_eq!(
        *reload_events.lock().unwrap(),
        vec!["reload"],
        "deleting an SSR-relevant source must reload the renderer so a now-removed SSR route stops serving stale output"
    );
}

// ── Client-scripts dev-loop: edit → rebuild → stable file rewritten → Page reload (issue #979) ─

/// End-to-end dev-loop test: editing a `*.client.ts` file under `src/`
/// triggers a client-scripts rebuild, rewrites the stable
/// `dist/assets/client/<name>.js` file, and sets `client_scripts_changed`
/// (which `outcome_to_events` in `zfb-server` maps to `ReloadEvent::Page`).
///
/// Uses a `run_client_scripts` callback that writes a fixed JS string to
/// the stable path and returns `true` (changed). Tests:
/// - `outcome.client_scripts_rerun == true`
/// - `outcome.client_scripts_changed == true`
/// - Stable file on disk matches the callback output
#[test]
fn client_script_edit_triggers_rebuild_and_stable_file_rewritten() {
    use zfb_build::ClientScriptsRunner;
    use zfb_types::{DIST_ASSETS_DIR, DIST_CLIENT_SCRIPTS_DIR};

    let dir = tempdir().unwrap();
    let project = dir.path();

    // Create the fixture — a project with a client script under `src/`.
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::create_dir_all(project.join("pages")).unwrap();
    std::fs::write(project.join("src/search.client.ts"), "// initial").unwrap();
    std::fs::write(project.join("pages/index.tsx"), "// page").unwrap();

    // Ensure the client output dir exists before the runner writes to it.
    let client_dir = project
        .join("dist")
        .join(DIST_ASSETS_DIR)
        .join(DIST_CLIENT_SCRIPTS_DIR);
    std::fs::create_dir_all(&client_dir).unwrap();

    // Track how many times the runner was called.
    let runner_calls = Arc::new(AtomicUsize::new(0));
    let runner_calls_cb = runner_calls.clone();

    // Stable output path the runner will write.
    let stable_path = client_dir.join("search.js");
    let stable_path_for_runner = stable_path.clone();

    // The runner writes a deterministic string so we can assert the content.
    let run_client_scripts: ClientScriptsRunner = Arc::new(move || -> anyhow::Result<bool> {
        runner_calls_cb.fetch_add(1, Ordering::SeqCst);
        std::fs::write(&stable_path_for_runner, "// bundled").unwrap();
        Ok(true) // report "changed"
    });

    let graph = Arc::new(Mutex::new(DependencyGraph::new()));
    let pipeline = DevAssetPipeline::new();
    let orch = BuildOrchestrator::new(
        OrchestratorConfig::new(project, vec![PathBuf::from("src")]),
        graph,
        pipeline,
    );

    let ctx = BuildContext {
        dist_root: project.join("dist"),
        render_pages: Arc::new(|_, _| Ok(vec![])),
        run_css: None,
        run_islands: None,
        run_client_scripts: Some(run_client_scripts),
        reload_renderer: None,
    };

    // Tick: the client script changed.
    let outcome = orch
        .tick(vec![project.join("src/search.client.ts")], &ctx)
        .expect("tick succeeded")
        .expect("client-script edit must be non-noop");

    // 1. The runner was invoked.
    assert_eq!(
        runner_calls.load(Ordering::SeqCst),
        1,
        "runner must be called once"
    );

    // 2. The outcome flags are set correctly.
    assert!(
        outcome.client_scripts_rerun,
        "client_scripts_rerun must be true"
    );
    assert!(
        outcome.client_scripts_changed,
        "client_scripts_changed must be true"
    );

    // 3. The stable file was written to disk.
    let on_disk = std::fs::read_to_string(&stable_path)
        .expect("stable client-script file must exist after rebuild");
    assert_eq!(
        on_disk, "// bundled",
        "stable file must contain the bundled JS"
    );

    // 4. `client_scripts_changed = true` is the signal that `zfb-server`'s
    //    `outcome_to_events` maps to `ReloadEvent::Page` (see livereload.rs).
    //    We validate the field directly here to avoid a circular crate dep.
    assert!(
        outcome.client_scripts_changed,
        "client_scripts_changed must be set so outcome_to_events emits ReloadEvent::Page"
    );
}

/// Same as above but the `*.client.ts` file is under `pages/` — the
/// historically-problematic root where the file classifies as `PathClass::Page`,
/// not `Module`, so the islands-candidate gate doesn't fire. The per-issue
/// fix adds the `is_client_script_candidate` check OUTSIDE the PathClass match
/// so `pages/*.client.ts` edits still trigger the client-scripts pass.
#[test]
fn client_script_under_pages_triggers_rebuild_and_page_reload() {
    use zfb_build::ClientScriptsRunner;
    use zfb_types::{DIST_ASSETS_DIR, DIST_CLIENT_SCRIPTS_DIR};

    let dir = tempdir().unwrap();
    let project = dir.path();

    std::fs::create_dir_all(project.join("pages")).unwrap();
    std::fs::write(project.join("pages/analytics.client.ts"), "// initial").unwrap();

    let client_dir = project
        .join("dist")
        .join(DIST_ASSETS_DIR)
        .join(DIST_CLIENT_SCRIPTS_DIR);
    std::fs::create_dir_all(&client_dir).unwrap();

    let runner_calls = Arc::new(AtomicUsize::new(0));
    let runner_calls_cb = runner_calls.clone();
    let stable_path = client_dir.join("analytics.js");
    let stable_path_for_runner = stable_path.clone();

    let run_client_scripts: ClientScriptsRunner = Arc::new(move || -> anyhow::Result<bool> {
        runner_calls_cb.fetch_add(1, Ordering::SeqCst);
        std::fs::write(&stable_path_for_runner, "// bundled analytics").unwrap();
        Ok(true)
    });

    let graph = Arc::new(Mutex::new(DependencyGraph::new()));
    let pipeline = DevAssetPipeline::new();
    let orch = BuildOrchestrator::new(
        OrchestratorConfig::new(project, vec![PathBuf::from("pages")]),
        graph,
        pipeline,
    );

    let ctx = BuildContext {
        dist_root: project.join("dist"),
        render_pages: Arc::new(|_, _| Ok(vec![])),
        run_css: None,
        run_islands: None,
        run_client_scripts: Some(run_client_scripts),
        reload_renderer: None,
    };

    let outcome = orch
        .tick(vec![project.join("pages/analytics.client.ts")], &ctx)
        .expect("tick succeeded")
        .expect("pages/ *.client.ts edit must be non-noop");

    assert_eq!(
        runner_calls.load(Ordering::SeqCst),
        1,
        "runner must be called once for pages/ client script"
    );
    assert!(outcome.client_scripts_rerun);
    // `client_scripts_changed = true` is the signal that `zfb-server`'s
    // `outcome_to_events` maps to `ReloadEvent::Page` (see livereload.rs).
    // We validate the field directly to avoid a circular crate dep.
    assert!(
        outcome.client_scripts_changed,
        "pages/ *.client.ts change must set client_scripts_changed so outcome_to_events emits ReloadEvent::Page"
    );
}

/// `run_client_scripts` returning `false` (no bytes changed) must NOT
/// emit a Page reload event — avoids spurious reloads on no-op saves.
#[test]
fn client_script_unchanged_does_not_emit_reload() {
    use zfb_build::ClientScriptsRunner;

    let dir = tempdir().unwrap();
    let project = dir.path();
    std::fs::create_dir_all(project.join("components")).unwrap();
    std::fs::write(project.join("components/widget.client.ts"), "// same").unwrap();
    std::fs::create_dir_all(project.join("dist")).unwrap();

    let run_client_scripts: ClientScriptsRunner = Arc::new(|| Ok(false)); // no change

    let graph = Arc::new(Mutex::new(DependencyGraph::new()));
    let pipeline = DevAssetPipeline::new();
    let orch = BuildOrchestrator::new(
        OrchestratorConfig::new(project, vec![PathBuf::from("components")]),
        graph,
        pipeline,
    );

    let ctx = BuildContext {
        dist_root: project.join("dist"),
        render_pages: Arc::new(|_, _| Ok(vec![])),
        run_css: None,
        run_islands: None,
        run_client_scripts: Some(run_client_scripts),
        reload_renderer: None,
    };

    let outcome = orch
        .tick(vec![project.join("components/widget.client.ts")], &ctx)
        .expect("tick succeeded")
        .expect("client-script edit is non-noop even when unchanged");

    assert!(outcome.client_scripts_rerun, "runner must have run");
    // `client_scripts_changed = false` means `zfb-server`'s `outcome_to_events`
    // will NOT emit a Page reload event (see livereload.rs).
    assert!(
        !outcome.client_scripts_changed,
        "no-change runner must report false so outcome_to_events does NOT emit Page reload"
    );
}
