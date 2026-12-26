//! Content index and content view end-to-end verification under the
//! embedded-V8 host.
//!
//! ## What this test suite covers
//!
//! 1. **Bundler index embedding** — `bundle()` accepts a real
//!    `build_content_index()` result as `content_index_json`, and the index
//!    is serde-stable so the bundler can embed it verbatim.
//!
//! 2. **Determinism** — two `build_snapshot()` / `build_content_index()`
//!    calls over the same fixture directory produce byte-identical JSON.
//!    SHA-256 hashes must match. This pins the sort-by-(collection, id)
//!    contract documented in `crates/zfb-content/src/content_bridge.rs`.
//!
//! 3. **EmbeddedV8 render path** (gated on the default `direct-v8` JS
//!    runtime feature) — a bundle built natively renders a page that calls
//!    `ctx.content.list("blog")` and `ctx.content.prepare(ref)`, and the HTML
//!    contains indexed metadata plus the prepared body.
//!    Skips gracefully when pnpm deps are missing.
//!
//! ## Dependency note
//!
//! The bundler-level tests (groups 1 and 2) do NOT require esbuild or a
//! running JS runtime — they exercise only the `bundle()` codepath
//! with `mock_bundle_output` so they run in CI without any external
//! binary. The EmbeddedV8 render tests (groups 3–5) are gated on
//! `direct-v8` and skip when esbuild
//! or the pnpm store is unavailable.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[cfg(feature = "direct-v8")]
use zfb_build::ContentCollectionSpec;
use zfb_build::{
    bundle, render_all, Backend, BundleManifest, BundleMode, BundlerInput, RendererInput,
    RouteUniverseEntry,
};
use zfb_content::content_index::build_content_index;
use zfb_content::{build_snapshot, CollectionConfig};
#[cfg(feature = "direct-v8")]
use zfb_content::{build_snapshot_with_config, PipelineSpec};

// ---------------------------------------------------------------------------
// Shared fixture helpers
// ---------------------------------------------------------------------------

/// Write a minimal content fixture with two `.md` files into `dir`.
/// Returns the collection path (`dir/blog`).
fn write_blog_fixture(dir: &std::path::Path) -> PathBuf {
    let blog = dir.join("blog");
    fs::create_dir_all(&blog).unwrap();
    fs::write(
        blog.join("alpha.md"),
        "---\ntitle: \"Alpha Post\"\ndate: \"2026-01-01\"\n---\nBody of alpha.\n",
    )
    .unwrap();
    fs::write(
        blog.join("zulu.md"),
        "---\ntitle: \"Zulu Post\"\ndate: \"2026-03-01\"\n---\nBody of zulu.\n",
    )
    .unwrap();
    blog
}

#[cfg(feature = "direct-v8")]
fn owned_pipeline_spec() -> PipelineSpec {
    PipelineSpec {
        ..PipelineSpec::default()
    }
}

#[cfg(feature = "direct-v8")]
fn link_test_dir(target: &Path, link: &Path) {
    // A Windows junction makes nested relative pnpm links resolve from the
    // junction path, so `packages/zfb` cannot see `@takazudo/zfb-slugify`.
    // Directory symlinks keep the Unix fixture layout.
    #[cfg(unix)]
    let result = std::os::unix::fs::symlink(target, link);
    #[cfg(windows)]
    let result = std::path::absolute(target)
        .and_then(|absolute| std::os::windows::fs::symlink_dir(absolute, link));
    #[cfg(not(any(unix, windows)))]
    let result = zfb_types::directory_link::create(target, link);
    result.unwrap_or_else(|e| {
        panic!(
            "link package dir {} -> {}: {e}",
            link.display(),
            target.display()
        )
    });
}

#[cfg(feature = "direct-v8")]
fn unlink_test_dir_if_present(link: &Path) {
    if fs::symlink_metadata(link).is_ok() {
        zfb_types::directory_link::remove(link)
            .unwrap_or_else(|e| panic!("unlink package dir {}: {e}", link.display()));
    }
}

#[cfg(feature = "direct-v8")]
fn link_copied_symlink(target: &Path, source_link: &Path, dest_link: &Path) -> std::io::Result<()> {
    let resolved = if target.is_absolute() {
        target.to_path_buf()
    } else {
        source_link
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(target)
    };
    // Unix `symlink` covers files and directories with one call. Windows
    // needs `symlink_dir` vs `symlink_file`, so the directory check stays
    // behind that cfg.
    #[cfg(unix)]
    {
        let _ = resolved;
        std::os::unix::fs::symlink(target, dest_link)
    }
    #[cfg(windows)]
    {
        if resolved.is_dir() {
            std::path::absolute(&resolved)
                .and_then(|absolute| std::os::windows::fs::symlink_dir(absolute, dest_link))
        } else {
            std::os::windows::fs::symlink_file(&resolved, dest_link)
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        if resolved.is_dir() {
            zfb_types::directory_link::create(&resolved, dest_link)
        } else {
            let _ = dest_link;
            Ok(())
        }
    }
}

/// Build a minimal `BundlerInput` that uses `mock_bundle_output` so
/// the test doesn't need a real bundler pass. The mock output satisfies
/// the bundler's post-processing expectations (routes export).
fn make_mock_input(tmp: &tempfile::TempDir, index_json: Option<String>) -> BundlerInput {
    let root = tmp.path().to_path_buf();
    fs::create_dir_all(root.join("pages")).unwrap();
    fs::create_dir_all(root.join("content")).unwrap();
    fs::create_dir_all(root.join("components")).unwrap();
    fs::create_dir_all(root.join("layouts")).unwrap();
    fs::write(
        root.join("pages/index.tsx"),
        "export default function Home() { return null; }\n",
    )
    .unwrap();
    BundlerInput {
        main_fields: Vec::new(),
        extra_loader_args: Vec::new(),
        project_root: root.clone(),
        mdx_module_cache: None,
        authored_css_paths: Default::default(),
        pages_dir: PathBuf::from("pages"),
        injected_pages_root: None,
        injected_route_entrypoints: Vec::new(),
        content_dir: PathBuf::from("content"),
        content_collections: Vec::new(),
        components_dir: PathBuf::from("components"),
        layouts_dir: PathBuf::from("layouts"),
        zudo_react_island_names: Some(vec![]),
        zudo_react_build: None,
        define_vars: std::collections::BTreeMap::new(),
        public_env_vars: HashMap::new(),
        tsconfig_paths: BTreeMap::new(),
        external: vec![],
        outdir: root.join("dist"),
        mode: BundleMode::Production,
        minify: false,
        mock_bundle_output: Some("// mock bundle\nexport const routes = {};\n".to_string()),
        content_snapshot_json: None,
        content_index_json: index_json,
        runtime_content_collections: Default::default(),
        dev_host_content_collections: None,
        node_modules_dir: None,
        node_modules_preserve_symlinks: false,
        pipeline_spec: zfb_content::PipelineSpec::default(),
        resolve_markdown_links: None,
        site: None,
        prefetch_disabled: false,
        emit_render_artifacts: false,
        plugin_alias_entries: Vec::new(),
        plugin_virtual_modules: Vec::new(),
        worker_only_routes: None,
        native_ssr_routes: None,
        bundle_basename: None,
        css_module_class_maps: std::collections::HashMap::new(),
        mdx_components_file: None,
        bundle_exclude: Vec::new(),
        base_prefix: None,
        dev_trailing_slash_dispatch: false,
        ssr_assets: None,
    }
}

// ---------------------------------------------------------------------------
// Group 1 — bundler accepts a real content index
// ---------------------------------------------------------------------------

/// Build a real `ContentIndex` from a fixture, serialise it, pass it to
/// `bundle()` as `content_index_json`, and assert the bundle pipeline
/// accepts it and that the JSON is stable across a serde round-trip.
///
/// The shadow `entry.mjs` is an internal tempdir artefact cleaned up inside
/// `bundle()`; the emitted index literal itself is pinned by the bundler's
/// `entry_module_*` unit tests and by the real bundle in group 3.
#[test]
fn bundle_accepts_real_content_index() {
    let fixture_tmp = tempfile::tempdir().unwrap();
    let blog_dir = write_blog_fixture(fixture_tmp.path());

    let index = build_content_index(&[CollectionConfig::new("blog", &blog_dir)])
        .expect("build_content_index from fixture");
    let index_json = index.to_json().expect("serialise index");

    let value: serde_json::Value = serde_json::from_str(&index_json).unwrap();
    assert!(
        value["revision"]
            .as_str()
            .is_some_and(|r| r.starts_with('s')),
        "index must carry a revision; got: {index_json}"
    );
    let ids: Vec<&str> = value["collections"]["blog"]
        .as_array()
        .expect("blog collection present")
        .iter()
        .filter_map(|entry| entry["id"].as_str())
        .collect();
    assert_eq!(ids, vec!["alpha", "zulu"], "entries sorted by id");
    assert_eq!(
        value["collections"]["blog"][0]["data"]["title"],
        "Alpha Post"
    );
    assert!(
        value["sources"]["blog"]["alpha"]
            .as_str()
            .is_some_and(|raw| raw.contains("Body of alpha.")),
        "raw sources are keyed by collection then id; got: {index_json}"
    );
    assert!(
        !index_json.contains("module_specifier") && !index_json.contains("\"slug\""),
        "the index is metadata only; got: {index_json}"
    );

    let bundle_tmp = tempfile::tempdir().unwrap();
    let input = make_mock_input(&bundle_tmp, Some(index_json.clone()));
    let out = bundle(input).expect("mock bundle should succeed with a real index");
    assert!(
        out.bundle_path.exists(),
        "bundle.mjs must be written even in mock mode"
    );
    assert_eq!(out.manifest.routes.len(), 1, "single route expected");

    let back: zfb_content::content_index::ContentIndex =
        serde_json::from_str(&index_json).expect("index JSON round-trips through serde");
    assert_eq!(
        back.to_json().expect("re-serialise"),
        index_json,
        "index JSON must be stable across serde round-trips (bundler embeds verbatim)"
    );
}

/// A `content_index_json` that is not an index object must not fail the
/// build: the bundler embeds the empty index instead.
#[test]
fn bundle_falls_back_gracefully_for_invalid_index() {
    let tmp = tempfile::tempdir().unwrap();
    let input = make_mock_input(&tmp, Some("[\"not\", \"an\", \"object\"]".to_string()));
    let out = bundle(input).expect("bundle must succeed even with a malformed index");
    assert!(out.bundle_path.exists());
}

// ---------------------------------------------------------------------------
// Group 2 — snapshot determinism
// ---------------------------------------------------------------------------

/// `build_snapshot()` must produce byte-identical JSON across two calls
/// over the same fixture. This pins the sort-by-(collection, slug)
/// guarantee documented in `crates/zfb-content/src/content_bridge.rs`.
///
/// We use SHA-256 of the serialized JSON as the equality witness so the
/// test catches any non-determinism in BTreeMap iteration or Vec ordering.
#[test]
fn snapshot_json_is_deterministic_across_calls() {
    use sha2::{Digest, Sha256};

    let fixture_tmp = tempfile::tempdir().unwrap();
    // Two collections with several entries in intentionally
    // non-alphabetical creation order.
    let docs = fixture_tmp.path().join("docs");
    let blog = fixture_tmp.path().join("blog");
    fs::create_dir_all(&docs).unwrap();
    fs::create_dir_all(&blog).unwrap();

    fs::write(docs.join("zz-last.md"), "---\ntitle: \"Z\"\n---\nlast\n").unwrap();
    fs::write(docs.join("aa-first.md"), "---\ntitle: \"A\"\n---\nfirst\n").unwrap();
    fs::write(
        blog.join("beta.md"),
        "---\ntitle: \"Beta\"\n---\nbeta body\n",
    )
    .unwrap();
    fs::write(
        blog.join("alpha.md"),
        "---\ntitle: \"Alpha\"\n---\nalpha body\n",
    )
    .unwrap();

    let cfgs = vec![
        // Intentionally supply in reverse alphabetical order to confirm
        // BTreeMap normalisation.
        CollectionConfig::new("docs", &docs),
        CollectionConfig::new("blog", &blog),
    ];

    let snap1 = build_snapshot(&cfgs).expect("snapshot call 1");
    let snap2 = build_snapshot(&cfgs).expect("snapshot call 2");

    let json1 = serde_json::to_string(&snap1).expect("serialise 1");
    let json2 = serde_json::to_string(&snap2).expect("serialise 2");

    let hash1 = {
        let mut h = Sha256::new();
        h.update(json1.as_bytes());
        hex::encode(h.finalize())
    };
    let hash2 = {
        let mut h = Sha256::new();
        h.update(json2.as_bytes());
        hex::encode(h.finalize())
    };

    assert_eq!(
        hash1, hash2,
        "two build_snapshot() calls over the same fixture must produce identical SHA-256:\n\
         call1 JSON: {json1}\n\
         call2 JSON: {json2}"
    );

    // Also verify the sort order within each collection.
    let blog_entries = snap1
        .collections
        .get("blog")
        .expect("blog collection present");
    let slugs: Vec<&str> = blog_entries.iter().map(|e| e.slug.as_str()).collect();
    assert_eq!(
        slugs,
        vec!["alpha", "beta"],
        "entries within a collection must be sorted ascending by slug"
    );

    let doc_entries = snap1
        .collections
        .get("docs")
        .expect("docs collection present");
    let doc_slugs: Vec<&str> = doc_entries.iter().map(|e| e.slug.as_str()).collect();
    assert_eq!(
        doc_slugs,
        vec!["aa-first", "zz-last"],
        "doc entries must be sorted ascending by slug"
    );

    // Verify collection order in the JSON itself: BTreeMap → keys in
    // alphabetical order → "blog" before "docs".
    let blog_pos = json1.find("\"blog\"").expect("blog key in JSON");
    let docs_pos = json1.find("\"docs\"").expect("docs key in JSON");
    assert!(
        blog_pos < docs_pos,
        "collections must appear in alphabetical key order in JSON (blog before docs)"
    );
}

/// Snapshot determinism across reversed config-order supply — BTreeMap
/// normalisation must absorb the config-order noise.
#[test]
fn snapshot_json_is_stable_under_reversed_config_order() {
    use sha2::{Digest, Sha256};

    let fixture_tmp = tempfile::tempdir().unwrap();
    let a_dir = fixture_tmp.path().join("a");
    let b_dir = fixture_tmp.path().join("b");
    fs::create_dir_all(&a_dir).unwrap();
    fs::create_dir_all(&b_dir).unwrap();
    fs::write(a_dir.join("one.md"), "---\ntitle: \"One\"\n---\none\n").unwrap();
    fs::write(b_dir.join("two.md"), "---\ntitle: \"Two\"\n---\ntwo\n").unwrap();

    let forward = vec![
        CollectionConfig::new("a", &a_dir),
        CollectionConfig::new("b", &b_dir),
    ];
    let reversed = vec![
        CollectionConfig::new("b", &b_dir),
        CollectionConfig::new("a", &a_dir),
    ];

    let json_fwd = serde_json::to_string(&build_snapshot(&forward).expect("forward snapshot"))
        .expect("serialize forward");
    let json_rev = serde_json::to_string(&build_snapshot(&reversed).expect("reversed snapshot"))
        .expect("serialize reversed");

    let hash_fwd = {
        let mut h = Sha256::new();
        h.update(json_fwd.as_bytes());
        hex::encode(h.finalize())
    };
    let hash_rev = {
        let mut h = Sha256::new();
        h.update(json_rev.as_bytes());
        hex::encode(h.finalize())
    };

    assert_eq!(
        hash_fwd, hash_rev,
        "config order must not affect snapshot bytes:\n\
         forward:  {json_fwd}\n\
         reversed: {json_rev}"
    );
}

/// `build_content_index()` over the same inputs, supplied in either config
/// order, is byte-identical, including its revision.
#[test]
fn content_index_json_is_deterministic() {
    let fixture_tmp = tempfile::tempdir().unwrap();
    let a_dir = fixture_tmp.path().join("a");
    let b_dir = fixture_tmp.path().join("b");
    fs::create_dir_all(&a_dir).unwrap();
    fs::create_dir_all(&b_dir).unwrap();
    fs::write(a_dir.join("two.md"), "---\ntitle: \"Two\"\n---\ntwo\n").unwrap();
    fs::write(a_dir.join("one.md"), "---\ntitle: \"One\"\n---\none\n").unwrap();
    fs::write(
        b_dir.join("three.md"),
        "---\ntitle: \"Three\"\n---\nthree\n",
    )
    .unwrap();

    let forward = vec![
        CollectionConfig::new("a", &a_dir),
        CollectionConfig::new("b", &b_dir),
    ];
    let reversed = vec![
        CollectionConfig::new("b", &b_dir),
        CollectionConfig::new("a", &a_dir),
    ];
    let first = build_content_index(&forward).unwrap().to_json().unwrap();
    let second = build_content_index(&forward).unwrap().to_json().unwrap();
    let rev = build_content_index(&reversed).unwrap().to_json().unwrap();
    assert_eq!(first, second, "two index builds must be byte-identical");
    assert_eq!(first, rev, "config order must not affect index bytes");
    let one = first.find("\"one\"").expect("one id");
    let two = first.find("\"two\"").expect("two id");
    assert!(one < two, "entries sorted by id: {first}");
}

// ---------------------------------------------------------------------------
// Group 3 — EmbeddedV8 render path
// ---------------------------------------------------------------------------

#[cfg(feature = "direct-v8")]
/// Workspace root (two levels up from `CARGO_MANIFEST_DIR`).
fn workspace_root() -> PathBuf {
    let here = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    here.parent()
        .and_then(|p| p.parent())
        .expect("workspace root from CARGO_MANIFEST_DIR")
        .to_path_buf()
}

#[cfg(feature = "direct-v8")]
/// Locate a `node_modules/.pnpm/node_modules` directory that contains the
/// runtime deps (`hono`) the bundle needs.
///
/// First tries the worktree root (where `pnpm install` would normally
/// drop it). If that path is missing — common in a fresh `/x-wt-teams`
/// worktree that has not been `pnpm install`-ed because the manager
/// session shares the main repo's `node_modules` — walks upwards looking
/// for a sibling main-repo checkout. Returns `None` when no candidate
/// exists; the test skips in that case.
fn locate_pnpm_node_modules() -> Option<PathBuf> {
    let primary = workspace_root().join("node_modules/.pnpm/node_modules");
    if primary.exists() {
        return Some(primary);
    }
    // Walk the worktree ancestry to find a main checkout. The
    // `/x-wt-teams` layout puts worktrees at `<repo>/worktrees/<name>/`,
    // so the main repo is at `<worktree>/../../`.
    let mut cursor = workspace_root();
    for _ in 0..4 {
        let candidate = cursor.join("node_modules/.pnpm/node_modules");
        if candidate.exists() {
            return Some(candidate);
        }
        let Some(parent) = cursor.parent() else {
            break;
        };
        cursor = parent.to_path_buf();
    }
    None
}

#[cfg(feature = "direct-v8")]
/// Build a custom `node_modules` directory for the test bundle.
///
/// Mirrors `integration_e2e_routing_rendering::make_test_node_modules`:
/// generic packages (`hono`) symlink
/// to the pnpm virtual store; `@takazudo/zfb-runtime` and `zfb` symlink
/// to the worktree copies so the bundle picks up the source under test.
fn make_test_node_modules() -> Option<tempfile::TempDir> {
    let worktree_root = workspace_root();
    let pnpm_store = locate_pnpm_node_modules()?;

    let tmp = tempfile::tempdir().expect("tempdir for test node_modules");
    let nm = tmp.path();

    let from_store: &[&str] = &["hono"];
    for pkg in from_store {
        let src = pnpm_store.join(pkg);
        if !src.exists() {
            eprintln!(
                "[embedded_v8_snapshot_e2e] missing runtime dep `{pkg}` at {} — \
                 skipping test (run `pnpm install` at the repo root).",
                src.display(),
            );
            return None;
        }
        let dst = nm.join(pkg);
        link_test_dir(&src, &dst);
    }

    // `@takazudo/zfb-runtime` and `@takazudo/zfb` both come from the
    // worktree so the test exercises the source under review. The bundler
    // rewrites bare `zfb` specifiers to `@takazudo/zfb` (see
    // `crates/zfb-build/src/bundler.rs` around `--alias:zfb=@takazudo/zfb`),
    // so both forms need the scoped package to exist.
    let takazudo_dir = nm.join("@takazudo");
    fs::create_dir_all(&takazudo_dir).expect("create @takazudo dir");
    let zfb_runtime_src = worktree_root.join("packages/zfb-runtime");
    let zfb_runtime_dst = takazudo_dir.join("zfb-runtime");
    link_test_dir(&zfb_runtime_src, &zfb_runtime_dst);

    let zfb_src = worktree_root.join("packages/zfb");
    let zfb_dst_scoped = takazudo_dir.join("zfb");
    link_test_dir(&zfb_src, &zfb_dst_scoped);
    // Also keep the bare `zfb` name available for any code path that
    // still resolves it directly (the bundler's alias targets the scoped
    // form for production builds, but unit tests sometimes import the
    // bare form).
    let zfb_dst_bare = nm.join("zfb");
    link_test_dir(&zfb_src, &zfb_dst_bare);

    Some(tmp)
}

#[cfg(feature = "direct-v8")]
/// Create a minimal fixture project on disk: a `pages/index.tsx` that
/// lists a `blog` content collection through `ctx.content.list("blog")`,
/// prepares the first post with `ctx.content.prepare(ref)` and renders
/// post titles plus that post's `Content`, plus a `content/blog/` directory
/// with two `.md` posts.
///
/// The alpha post body uses `**bold alpha**` (GFM strong) so the rendered
/// HTML contains `<strong>bold alpha</strong>`. This allows the
/// `embedded_v8_renders_page_through_content_view` test to assert on rendered
/// body HTML rather than raw markdown source.
fn write_blog_fixture_project(root: &Path) -> PathBuf {
    fs::create_dir_all(root.join("pages")).unwrap();
    fs::create_dir_all(root.join("content/blog")).unwrap();
    fs::create_dir_all(root.join("components")).unwrap();
    fs::create_dir_all(root.join("layouts")).unwrap();

    fs::write(
        root.join("pages/index.tsx"),
        r#"import { defaultComponents } from "zfb";
import type { EntryMeta, PreparedEntry, StaticPropsContext } from "zfb/content";

type PostData = { title: string };

export async function getStaticProps({ content }: StaticPropsContext) {
  const posts = await content.list<"blog", PostData>("blog");
  const first = posts[0] ? await content.prepare<PostData>(posts[0].ref) : undefined;
  return { props: { posts, first } };
}

type Props = {
  posts: EntryMeta<PostData>[];
  first?: PreparedEntry<PostData>;
};

export default function HomePage({ posts, first }: Props) {
  return (
    <html lang="en">
      <head>
        <title>blog-content-view-fixture</title>
      </head>
      <body>
        <h1>Posts</h1>
        <ul>
          {posts.map((p) => (
            <li key={p.id}>{p.data.title}</li>
          ))}
        </ul>
        {first ? (
          <article>
            <first.Content components={{ ...defaultComponents }} />
          </article>
        ) : null}
      </body>
    </html>
  );
}
"#,
    )
    .unwrap();

    // alpha.md uses `**bold alpha**` (GFM strong emphasis) so the rendered
    // HTML contains `<strong>bold alpha</strong>` — a discriminating marker
    // that proves the prepared Content rendered the markdown rather than
    // printing the raw source.
    fs::write(
        root.join("content/blog/alpha.md"),
        "---\ntitle: \"Alpha Post\"\ndate: \"2026-01-01\"\n---\nBody of **bold alpha**.\n",
    )
    .unwrap();
    fs::write(
        root.join("content/blog/zulu.md"),
        "---\ntitle: \"Zulu Post\"\ndate: \"2026-03-01\"\n---\nBody of zulu.\n",
    )
    .unwrap();

    root.to_path_buf()
}

/// End-to-end render test: a bundle built with a populated
/// `content_index_json` and dispatched through the in-process V8 host
/// renders a page whose `getStaticProps` lists `ctx.content.list("blog")`
/// and prepares the first entry. The rendered HTML must contain the post
/// titles from the index and the prepared body, proving:
///
/// 1. `bundle()` embeds the index literal into `entry.mjs` and registers
///    the collection's entries with `createSnapshotProvider`.
/// 2. The generated `createPageRouter({ pages, content })` hands the content
///    runtime to the router, which passes a view to `getStaticProps(ctx)`.
/// 3. `ctx.content.prepare(ref)` renders the entry's body.
///
/// Drives the host directly via `EmbeddedV8RenderHost` rather than
/// `render_all(Backend::EmbeddedV8 { .. })`: the `EmbeddedV8Host` trait
/// requires `Send`, and the only impl (`ThreadedV8Host`) lives in the `zfb`
/// crate, which is downstream of this crate — depending on it from here
/// would form a cycle. Driving the host directly gives the same proof with
/// no extra wiring.
///
/// Skips with an `eprintln!` when the pnpm runtime deps are missing.
/// Gated on `direct-v8`; only the V8-off (`--no-default-features`) build
/// drops it.
#[cfg(feature = "direct-v8")]
#[tokio::test]
async fn embedded_v8_renders_page_through_content_view() {
    use zfb_render::{BundleModuleLoader, EmbeddedV8RenderHost, HttpRequestLike};

    // --- Fixture: pages/index.tsx + content/blog/*.md ---
    let fixture_tmp = tempfile::tempdir().expect("fixture tempdir");
    let project_root = write_blog_fixture_project(fixture_tmp.path());
    let blog_dir = project_root.join("content/blog");

    // --- Snapshot + index: built off disk as the build pipeline does ---
    let pipeline_spec = owned_pipeline_spec();
    let collections = [CollectionConfig::new("blog", &blog_dir)];
    let snap = build_snapshot_with_config(&collections, &pipeline_spec)
        .expect("build_snapshot from fixture");
    let snap_json = serde_json::to_string(&snap).expect("serialise snapshot");
    let index_json = build_content_index(&collections)
        .expect("build_content_index from fixture")
        .to_json()
        .expect("serialise index");

    // Sanity: the index must carry both entries with their titles in the
    // frontmatter — otherwise the in-bundle render below cannot surface
    // them either.
    assert!(
        index_json.contains("Alpha Post") && index_json.contains("Zulu Post"),
        "index JSON should embed both titles from frontmatter; got: {index_json}"
    );

    // --- Bundle: real bundler, real node_modules symlinks ---
    let Some(node_modules) = make_test_node_modules() else {
        eprintln!(
            "[embedded_v8_snapshot_e2e] missing runtime deps in pnpm store; \
             skipping test (run `pnpm install` at the repo root)."
        );
        return;
    };
    let dist_tmp = tempfile::tempdir().expect("dist tempdir");

    let input = BundlerInput {
        main_fields: Vec::new(),
        extra_loader_args: Vec::new(),
        project_root: project_root.clone(),
        mdx_module_cache: None,
        authored_css_paths: Default::default(),
        pages_dir: PathBuf::from("pages"),
        injected_pages_root: None,
        injected_route_entrypoints: Vec::new(),
        content_dir: PathBuf::from("content"),
        content_collections: vec![ContentCollectionSpec::new(
            "blog",
            project_root.join("content/blog"),
        )],
        components_dir: PathBuf::from("components"),
        layouts_dir: PathBuf::from("layouts"),
        zudo_react_island_names: Some(vec![]),
        zudo_react_build: None,
        define_vars: std::collections::BTreeMap::new(),
        public_env_vars: HashMap::new(),
        tsconfig_paths: BTreeMap::new(),
        external: vec![],
        outdir: dist_tmp.path().to_path_buf(),
        mode: BundleMode::Production,
        minify: false,
        mock_bundle_output: None,
        content_snapshot_json: Some(snap_json.clone()),
        content_index_json: Some(index_json.clone()),
        runtime_content_collections: Default::default(),
        dev_host_content_collections: None,
        node_modules_dir: Some(node_modules.path().to_path_buf()),
        // false (production default): esbuild resolves symlinks to realpaths,
        // collapsing the nested packages/zfb-runtime/node_modules/@takazudo/zfb
        // symlink and the top-level @takazudo/zfb symlink into a single
        // packages/zfb/src/content.ts — preventing a dual-module instance.
        // true would cause the zfb/content module to be bundled twice (once per
        // symlink path) (tracked in #413).
        node_modules_preserve_symlinks: false,
        pipeline_spec,
        resolve_markdown_links: None,
        site: None,
        prefetch_disabled: false,
        emit_render_artifacts: false,
        plugin_alias_entries: Vec::new(),
        plugin_virtual_modules: Vec::new(),
        worker_only_routes: None,
        native_ssr_routes: None,
        bundle_basename: None,
        css_module_class_maps: std::collections::HashMap::new(),
        mdx_components_file: None,
        bundle_exclude: Vec::new(),
        base_prefix: None,
        dev_trailing_slash_dispatch: false,
        ssr_assets: None,
    };

    let out = bundle(input).expect("bundle should succeed for fixture project");
    let bundle_source = fs::read_to_string(&out.bundle_path).expect("read produced bundle.mjs");

    // Spot-check the bundler-level wiring; the V8 host dispatch below
    // proves the runtime side.
    let index_revision = serde_json::from_str::<serde_json::Value>(&index_json).unwrap()
        ["revision"]
        .as_str()
        .expect("index revision")
        .to_string();
    assert!(
        bundle_source.contains("__zfb_content_index") && bundle_source.contains(&index_revision),
        "bundle.mjs must embed the index literal (revision {index_revision}); \
         got (first 500 chars):\n{}",
        &bundle_source[..bundle_source.len().min(500)],
    );
    assert!(
        bundle_source.contains("__zfb_content_documents")
            && bundle_source.contains("__zfb_content_modules"),
        "bundle must register the collection's prepared representations; fallback pages: {:?}",
        out.content_bridge_fallback_pages
    );
    assert!(
        bundle_source.contains("createContentRuntime")
            && bundle_source.contains("createSnapshotProvider"),
        "bundle must construct the content runtime"
    );
    assert!(
        !bundle_source.contains("globalThis.__zfb.content ="),
        "bundle must not install an ambient content global"
    );

    // --- Dispatch through the embedded V8 host ---
    let mut host = EmbeddedV8RenderHost::with_loader(BundleModuleLoader::new())
        .expect("EmbeddedV8RenderHost boot");
    host.execute_module("bundle.mjs", &bundle_source)
        .await
        .unwrap_or_else(|e| panic!("bundle failed to load in V8 host: {e}"));

    let resp = host
        .dispatch_fetch(HttpRequestLike::get("http://zfb.local/"))
        .await
        .unwrap_or_else(|e| panic!("dispatch / failed: {e}"));

    assert_eq!(
        resp.status,
        200,
        "homepage must render 200; got status {}, body={:?}",
        resp.status,
        resp.body_utf8(),
    );
    let body = resp
        .body_utf8()
        .expect("response body must be valid UTF-8")
        .to_string();
    // The load-bearing assertion: post titles from the index are present
    // in the rendered HTML. If `content.list("blog")` returned nothing the
    // `<ul>` would be empty and these substrings would be absent.
    assert!(
        body.contains("Alpha Post"),
        "rendered homepage must contain 'Alpha Post' from content.list(\"blog\"); \
         got body:\n{body}",
    );
    assert!(
        body.contains("Zulu Post"),
        "rendered homepage must contain 'Zulu Post' from content.list(\"blog\"); \
         got body:\n{body}",
    );

    // Body-content rendering assertion: the fixture's alpha.md body contains
    // `**bold alpha**`. The prepared `Content` must produce
    // `<strong>bold alpha</strong>`; raw markdown must not pass through.
    assert!(
        body.contains("<strong>bold alpha</strong>"),
        "rendered homepage must contain '<strong>bold alpha</strong>' from the prepared \
         Content; raw markdown '**bold alpha**' must not pass through literally. \
         got body:\n{body}",
    );
    assert!(
        !body.contains("**bold alpha**"),
        "raw markdown must not reach the HTML; got body:\n{body}"
    );
}

// ---------------------------------------------------------------------------
// Group 4 — .md and .html page end-to-end (confirm gate for #408 + #409)
// ---------------------------------------------------------------------------

/// Build a minimal fixture project that has a `.md` page (pages/about.md)
/// and a `.html` page (pages/legal.html) to drive the #408 + #409 pipelines.
fn write_md_html_page_fixture(root: &Path) {
    fs::create_dir_all(root.join("pages")).unwrap();
    fs::create_dir_all(root.join("content")).unwrap();
    fs::create_dir_all(root.join("components")).unwrap();
    fs::create_dir_all(root.join("layouts")).unwrap();

    // pages/about.md — heading, GFM strong, relative link.
    // The heading `# Hello` → <h1>Hello</h1> and `**bold**` →
    // <strong>bold</strong> prove the MDX pipeline ran (#408).
    fs::write(
        root.join("pages/about.md"),
        "---\ntitle: About\nlang: en\n---\n\n# Hello\n\nThis is **bold** text.\n\nSee [link](./other).\n",
    )
    .unwrap();

    // pages/legal.html — verbatim HTML with a YAML frontmatter block.
    // The frontmatter must be stripped; the HTML body must pass through
    // verbatim (#409).
    fs::write(
        root.join("pages/legal.html"),
        "---\ntitle: Legal\n---\n<!doctype html>\n<html lang=\"en\">\n\
         <head><meta charset=\"utf-8\"><title>Legal</title></head>\n\
         <body><h1>Legal Notice</h1><p>verbatim content</p></body>\n\
         </html>\n",
    )
    .unwrap();
}

/// End-to-end: a `.md` page in `pages/` renders to HTML with the markdown
/// body compiled to real tags via the MDX pipeline.
///
/// Asserts:
/// - `<h1>Hello</h1>` (from `# Hello`) — MDX heading compiled correctly.
/// - `<strong>bold</strong>` (from `**bold**`) — GFM strong emphasis compiled.
///   Without #408's `materialise_shadow` fix the route would be absent or the
///   body would be raw markdown / a `<pre>` fallback, and both substrings
///   would be absent.
///
/// Gated on `direct-v8` (same as the rest of this group).
/// Skips when esbuild is unavailable or pnpm runtime deps are missing.
#[cfg(feature = "direct-v8")]
#[tokio::test]
async fn embedded_v8_md_page_renders_to_html() {
    use zfb_render::{BundleModuleLoader, EmbeddedV8RenderHost, HttpRequestLike};

    let fixture_tmp = tempfile::tempdir().expect("fixture tempdir");
    let project_root = fixture_tmp.path();
    write_md_html_page_fixture(project_root);

    let Some(node_modules) = make_test_node_modules() else {
        eprintln!(
            "[embedded_v8_snapshot_e2e] missing runtime deps in pnpm store; \
             skipping md-page test (run `pnpm install` at the repo root)."
        );
        return;
    };

    let dist_tmp = tempfile::tempdir().expect("dist tempdir");

    let input = BundlerInput {
        main_fields: Vec::new(),
        extra_loader_args: Vec::new(),
        project_root: project_root.to_path_buf(),
        mdx_module_cache: None,
        authored_css_paths: Default::default(),
        pages_dir: PathBuf::from("pages"),
        injected_pages_root: None,
        injected_route_entrypoints: Vec::new(),
        content_dir: PathBuf::from("content"),
        content_collections: Vec::new(),
        components_dir: PathBuf::from("components"),
        layouts_dir: PathBuf::from("layouts"),
        zudo_react_island_names: Some(vec![]),
        zudo_react_build: None,
        define_vars: std::collections::BTreeMap::new(),
        public_env_vars: HashMap::new(),
        tsconfig_paths: BTreeMap::new(),
        external: vec![],
        outdir: dist_tmp.path().to_path_buf(),
        mode: BundleMode::Production,
        minify: false,
        mock_bundle_output: None,
        content_snapshot_json: None,
        content_index_json: None,
        runtime_content_collections: Default::default(),
        dev_host_content_collections: None,
        node_modules_dir: Some(node_modules.path().to_path_buf()),
        node_modules_preserve_symlinks: true,
        pipeline_spec: zfb_content::PipelineSpec::default(),
        resolve_markdown_links: None,
        site: None,
        prefetch_disabled: false,
        emit_render_artifacts: false,
        plugin_alias_entries: Vec::new(),
        plugin_virtual_modules: Vec::new(),
        worker_only_routes: None,
        native_ssr_routes: None,
        bundle_basename: None,
        css_module_class_maps: std::collections::HashMap::new(),
        mdx_components_file: None,
        bundle_exclude: Vec::new(),
        base_prefix: None,
        dev_trailing_slash_dispatch: false,
        ssr_assets: None,
    };

    let out = bundle(input).expect("bundle with pages/about.md should succeed");
    let bundle_source = fs::read_to_string(&out.bundle_path).expect("read bundle.mjs");

    // Sanity: the compiled markdown body must be present in the bundle.
    // `# Hello` compiles to an h1 reference and `**bold**` to a strong
    // reference. If #408 is reverted, this file won't be in the route at all.
    assert!(
        bundle_source.contains("Hello"),
        "bundle.mjs must embed the compiled about.md body containing 'Hello'; \
         got (first 500 chars):\n{}",
        &bundle_source[..bundle_source.len().min(500)],
    );

    // Dispatch via the embedded V8 host.
    let mut host = EmbeddedV8RenderHost::with_loader(BundleModuleLoader::new())
        .expect("EmbeddedV8RenderHost boot");
    host.execute_module("bundle.mjs", &bundle_source)
        .await
        .unwrap_or_else(|e| panic!("bundle failed to load in V8 host: {e}"));

    let resp = host
        .dispatch_fetch(HttpRequestLike::get("http://zfb.local/about"))
        .await
        .unwrap_or_else(|e| panic!("dispatch /about failed: {e}"));

    assert_eq!(
        resp.status,
        200,
        "/about must render 200; got status {}, body={:?}",
        resp.status,
        resp.body_utf8(),
    );

    let body = resp
        .body_utf8()
        .expect("response body must be valid UTF-8")
        .to_string();

    // `# Hello` must compile to <h1>Hello</h1>.
    // Raw markdown would produce literal `# Hello` or nothing; this string
    // only appears when the MDX heading compiler ran (#408 path).
    assert!(
        body.contains("<h1>Hello</h1>"),
        "rendered /about must contain '<h1>Hello</h1>' from compiled markdown; \
         raw '# Hello' must not pass through literally. \
         This would fail without #408's materialise_shadow .md support. \
         got body:\n{body}",
    );

    // `**bold**` must compile to <strong>bold</strong>.
    // A raw-body fallback would contain `**bold**`, not the HTML tag.
    assert!(
        body.contains("<strong>bold</strong>"),
        "rendered /about must contain '<strong>bold</strong>' from GFM strong; \
         raw '**bold**' must not pass through literally. \
         This would fail without #408's materialise_shadow .md support. \
         got body:\n{body}",
    );
}

/// End-to-end: a `.html` page in `pages/` is written verbatim to dist with
/// YAML frontmatter stripped. Uses `Backend::Stub` (never called — the static-
/// HTML bypass in `render_one_inner` reads from disk directly).
///
/// Asserts:
/// - `dist/legal/index.html` is written.
/// - The YAML frontmatter block (`title: Legal`) is absent in the output.
/// - `<!doctype html>` is present (first line after frontmatter strip).
/// - `<h1>Legal Notice</h1>` is present (verbatim body preserved).
///
/// Removing #409's `static_html` bypass would route the `.html` page through
/// the backend, the stub would panic, and the test would fail.
#[test]
fn html_page_written_verbatim_via_render_all() {
    let project_tmp = tempfile::tempdir().expect("project tempdir");
    let dist_tmp = tempfile::tempdir().expect("dist tempdir");

    write_md_html_page_fixture(project_tmp.path());

    // Backend::Stub that panics if called — the static_html bypass must
    // never reach the backend for the legal route.
    let backend = Backend::Stub {
        handler: Arc::new(|path: &str| {
            panic!("backend must not be dispatched for static_html routes; got path: {path}")
        }),
    };

    let universe = vec![RouteUniverseEntry {
        url_path: "/legal".into(),
        output_path: PathBuf::from("legal/index.html"),
        route_key: "/legal".into(),
        static_html: true,
        source_path: Some(PathBuf::from("pages/legal.html")),
    }];

    let out = render_all(RendererInput {
        bundle_path: PathBuf::from("/dev/null"),
        sourcemap_path: PathBuf::from("/dev/null"),
        manifest: BundleManifest {
            bundle_basename: "bundle.mjs".into(),
            routes: vec![],
        },
        dist_dir: dist_tmp.path().to_path_buf(),
        project_root: project_tmp.path().to_path_buf(),
        route_universe: universe,
        prerender_map: BTreeMap::new(),
        backend,
        request_timeout: None,
        prod_head_assets: None,
    })
    .expect("render_all must succeed for static-HTML route");

    assert_eq!(
        out.ssg_files_written.len(),
        1,
        "exactly one file should be written for the legal route"
    );

    let dest = dist_tmp.path().join("legal/index.html");
    assert!(dest.exists(), "dist/legal/index.html must be written");

    let content = fs::read_to_string(&dest).expect("read dist/legal/index.html");

    // YAML frontmatter must be stripped — not present in the output.
    assert!(
        !content.contains("title: Legal"),
        "YAML frontmatter 'title: Legal' must be stripped from the output. \
         got content:\n{content}",
    );

    // The verbatim HTML body must be present.
    assert!(
        content.contains("<!doctype html>"),
        "output must contain '<!doctype html>' (frontmatter stripped, body verbatim); \
         This would fail without #409's static_html bypass. \
         got content:\n{content}",
    );
    assert!(
        content.contains("<h1>Legal Notice</h1>"),
        "output must contain '<h1>Legal Notice</h1>' (verbatim HTML body preserved); \
         This would fail without #409's static_html bypass. \
         got content:\n{content}",
    );
}

// ---------------------------------------------------------------------------
// Group 5 — `paths()` worker dispatch over a dual-`zfb/content` instance bundle
// ---------------------------------------------------------------------------

#[cfg(feature = "direct-v8")]
/// Build a `node_modules` directory that mimics the pnpm-strict layout
/// real consumers ship: `@takazudo/zfb` is reachable via TWO physical
/// paths so esbuild + `--preserve-symlinks` will end up inlining
/// `content.js` twice.
///
/// Layout:
///
/// ```text
/// <tmp>/
///   hono/                                    -> pnpm store /hono
///   @takazudo/
///     zfb/                                   -> packages/zfb            (path A)
///     zfb-runtime/                           -> packages/zfb-runtime
///       node_modules/@takazudo/
///         zfb/                               -> packages/zfb            (path B)
///   zfb/                                     -> packages/zfb            (bare alias)
/// ```
///
/// Both `path A` and `path B` resolve to the same source file
/// (`packages/zfb/dist/content.js`), but under `--preserve-symlinks`
/// esbuild treats them as distinct sources and inlines the module
/// body once per path. That is the dual-instance shape #442 / #449 hit:
/// the runtime is constructed on the instance reached from
/// `@takazudo/zfb-runtime` while the user `paths()` imports the other one.
/// The content view reaches `paths(ctx)` as an argument, so the two
/// instances share no module-level state that could diverge.
fn make_dual_zfb_node_modules() -> Option<tempfile::TempDir> {
    let worktree_root = workspace_root();
    let pnpm_store = locate_pnpm_node_modules()?;

    let tmp = tempfile::tempdir().expect("tempdir for dual-zfb node_modules");
    let nm = tmp.path();

    // Generic deps from the pnpm store.
    let from_store: &[&str] = &["hono"];
    for pkg in from_store {
        let src = pnpm_store.join(pkg);
        if !src.exists() {
            eprintln!(
                "[embedded_v8_snapshot_e2e] missing runtime dep `{pkg}` at {} — \
                 skipping paths-dual-instance test (run `pnpm install`).",
                src.display(),
            );
            return None;
        }
        link_test_dir(&src, &nm.join(pkg));
    }

    let takazudo_dir = nm.join("@takazudo");
    fs::create_dir_all(&takazudo_dir).expect("create @takazudo dir");

    let zfb_src = worktree_root.join("packages/zfb");
    let zfb_runtime_src = worktree_root.join("packages/zfb-runtime");

    // Path A — the consumer's top-level @takazudo/zfb.
    link_test_dir(&zfb_src, &takazudo_dir.join("zfb"));
    // Top-level @takazudo/zfb-runtime.
    link_test_dir(&zfb_runtime_src, &takazudo_dir.join("zfb-runtime"));

    // Path B — the nested @takazudo/zfb inside zfb-runtime's own
    // node_modules. We materialise this as `node_modules/@takazudo/zfb-runtime-nested/`
    // because we can't create a `node_modules/` inside the real workspace
    // package without polluting it. Instead we symlink a directory tree:
    // the test only needs esbuild to see TWO distinct paths to the
    // zfb package. Easiest reliable way: a sibling top-level dir that
    // also gets `@takazudo/zfb` and is reachable from zfb-runtime's
    // resolution chain.
    //
    // The simplest reproducer that does NOT depend on writing inside
    // packages/ is: alias the bare package name `zfb-shadow` to the
    // same packages/zfb directory, and have the runtime resolve from
    // there. But that requires bundler tweaks.
    //
    // What esbuild's `--preserve-symlinks` actually keys on is the
    // post-resolution physical path. We can synthesize a second
    // physical path by putting the same target behind a **second**
    // node_modules entry whose package.json points back to the same
    // module. The simplest is `@takazudo/zfb-nested-copy/` → same
    // packages/zfb source — but esbuild resolves bare specifiers
    // through package.json name fields, so we need the consumer's
    // import to LITERALLY traverse a different filesystem path. The
    // most reliable way without modifying packages/ is to give zfb-runtime
    // its own private node_modules tree under the test tempdir.
    //
    // Implementation: copy zfb-runtime into the tempdir (NOT a symlink),
    // then write a private `node_modules/@takazudo/zfb` symlink inside
    // that copy. Now both the top-level lookup and the runtime-private
    // lookup walk distinct physical paths to packages/zfb. esbuild +
    // `--preserve-symlinks` will see two distinct sources for
    // `@takazudo/zfb/content` and inline content.js twice. This is
    // the production-pnpm-strict shape.
    let zfb_runtime_copy = nm.join(".zfb-runtime-copy");
    copy_dir_recursive(&zfb_runtime_src, &zfb_runtime_copy).expect("copy zfb-runtime into tempdir");
    let copy_takazudo = zfb_runtime_copy.join("node_modules/@takazudo");
    fs::create_dir_all(&copy_takazudo).expect("create copy/node_modules/@takazudo");
    // The source `packages/zfb-runtime/node_modules/@takazudo/zfb` may
    // already exist in the workspace as a pnpm-installed symlink to the
    // workspace's `packages/zfb`. The recursive copy preserves it. Remove
    // it before re-creating so this helper is idempotent regardless of
    // whether pnpm has linked the workspace dep.
    let nested_zfb = copy_takazudo.join("zfb");
    unlink_test_dir_if_present(&nested_zfb);
    let _ = fs::remove_dir_all(&nested_zfb);
    link_test_dir(&zfb_src, &nested_zfb);
    // Replace the top-level @takazudo/zfb-runtime symlink with one pointing
    // at the copy so resolution from `import "@takazudo/zfb-runtime"`
    // lands inside our private node_modules tree.
    unlink_test_dir_if_present(&takazudo_dir.join("zfb-runtime"));
    link_test_dir(&zfb_runtime_copy, &takazudo_dir.join("zfb-runtime"));

    // Also keep the bare `zfb` name available — `bundler.rs` rewrites
    // some specifiers to `zfb` and esbuild expects that to resolve.
    link_test_dir(&zfb_src, &nm.join("zfb"));

    Some(tmp)
}

#[cfg(feature = "direct-v8")]
/// Recursive directory copy (regular files + symlinks). We need a real
/// copy of zfb-runtime so we can attach a private `node_modules/` inside
/// it without contaminating the workspace package.
fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let dst_path = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive(&entry.path(), &dst_path)?;
        } else if ty.is_symlink() {
            // Skip pre-existing symlinks (e.g. dangling ones in dist/). The
            // resolver only needs package.json + dist source files; the
            // copy doesn't have to mirror symlinks 1:1.
            let target = fs::read_link(entry.path())?;
            let _ = link_copied_symlink(&target, &entry.path(), &dst_path);
        } else {
            fs::copy(entry.path(), &dst_path)?;
        }
    }
    Ok(())
}

#[cfg(feature = "direct-v8")]
/// Write a fixture project that has a dynamic route `[slug].tsx` whose
/// `paths(ctx)` calls `ctx.content.list("blog")`. The synthetic
/// `/__paths__/<encoded-route-key>` endpoint should return the resolved
/// path list when dispatched against this bundle.
fn write_paths_via_collection_fixture(root: &Path) {
    fs::create_dir_all(root.join("pages")).unwrap();
    fs::create_dir_all(root.join("content/blog")).unwrap();
    fs::create_dir_all(root.join("components")).unwrap();
    fs::create_dir_all(root.join("layouts")).unwrap();

    fs::write(
        root.join("pages/[slug].tsx"),
        r#"import type { PathsContext } from "@takazudo/zfb/content";

export async function paths({ content }: PathsContext) {
  const posts = await content.list<"blog", { title: string }>("blog");
  return posts.map((p) => ({ params: { slug: p.id }, props: { title: p.data.title } }));
}

type Props = { title: string; params: { slug: string } };

export default function PostPage({ title, params }: Props) {
  return (
    <html lang="en">
      <head><title>{title}</title></head>
      <body><h1>{title}</h1><p>slug: {params.slug}</p></body>
    </html>
  );
}
"#,
    )
    .unwrap();

    fs::write(
        root.join("content/blog/alpha.md"),
        "---\ntitle: \"Alpha Post\"\n---\nAlpha body.\n",
    )
    .unwrap();
    fs::write(
        root.join("content/blog/zulu.md"),
        "---\ntitle: \"Zulu Post\"\n---\nZulu body.\n",
    )
    .unwrap();
}

/// Regression test for #442 / #449 — `paths()` worker must resolve the
/// collection when the bundle ends up with two `zfb/content` module
/// instances.
///
/// Reproduces the production-pnpm-strict shape: a consumer project whose
/// `node_modules` exposes two physical paths to `@takazudo/zfb`
/// (top-level + nested inside zfb-runtime's private `node_modules`).
/// The runtime builds the content runtime on one instance and the user
/// `paths()` imports the other; because the view arrives as `paths(ctx)`,
/// the `/__paths__/` endpoint must return 200 + a JSON list with both ids.
#[cfg(feature = "direct-v8")]
#[tokio::test]
async fn paths_worker_resolves_collection_across_dual_zfb_instances() {
    use zfb_render::{BundleModuleLoader, EmbeddedV8RenderHost, HttpRequestLike};

    let fixture_tmp = tempfile::tempdir().expect("fixture tempdir");
    let project_root = fixture_tmp.path();
    write_paths_via_collection_fixture(project_root);
    let blog_dir = project_root.join("content/blog");

    // Build the snapshot (bundler compile input) and the index (embedded
    // content data) the build pipeline would pass.
    let pipeline_spec = owned_pipeline_spec();
    let collections = [CollectionConfig::new("blog", &blog_dir)];
    let snap = build_snapshot_with_config(&collections, &pipeline_spec)
        .expect("build_snapshot from paths-dual fixture");
    let snap_json = serde_json::to_string(&snap).expect("serialise snapshot");
    let index_json = build_content_index(&collections)
        .expect("build_content_index from paths-dual fixture")
        .to_json()
        .expect("serialise index");
    assert!(
        index_json.contains("\"alpha\""),
        "index must contain the alpha id; got: {index_json}"
    );

    let Some(node_modules) = make_dual_zfb_node_modules() else {
        eprintln!(
            "[embedded_v8_snapshot_e2e] could not set up dual-zfb node_modules; \
             skipping."
        );
        return;
    };

    let dist_tmp = tempfile::tempdir().expect("dist tempdir");

    let input = BundlerInput {
        main_fields: Vec::new(),
        extra_loader_args: Vec::new(),
        project_root: project_root.to_path_buf(),
        mdx_module_cache: None,
        authored_css_paths: Default::default(),
        pages_dir: PathBuf::from("pages"),
        injected_pages_root: None,
        injected_route_entrypoints: Vec::new(),
        content_dir: PathBuf::from("content"),
        content_collections: vec![ContentCollectionSpec::new(
            "blog",
            project_root.join("content/blog"),
        )],
        components_dir: PathBuf::from("components"),
        layouts_dir: PathBuf::from("layouts"),
        zudo_react_island_names: Some(vec![]),
        zudo_react_build: None,
        define_vars: std::collections::BTreeMap::new(),
        public_env_vars: HashMap::new(),
        tsconfig_paths: BTreeMap::new(),
        external: vec![],
        outdir: dist_tmp.path().to_path_buf(),
        mode: BundleMode::Production,
        minify: false,
        mock_bundle_output: None,
        content_snapshot_json: Some(snap_json.clone()),
        content_index_json: Some(index_json.clone()),
        runtime_content_collections: Default::default(),
        dev_host_content_collections: None,
        node_modules_dir: Some(node_modules.path().to_path_buf()),
        // `node_modules_preserve_symlinks` is a no-op today (see
        // `crates/zfb-build/src/bundler.rs` field doc) — the bundler
        // ALWAYS passes `--preserve-symlinks` whenever `node_modules_dir`
        // is set. We leave the value here for documentation parity with
        // the other tests.
        node_modules_preserve_symlinks: true,
        pipeline_spec,
        resolve_markdown_links: None,
        site: None,
        prefetch_disabled: false,
        emit_render_artifacts: false,
        plugin_alias_entries: Vec::new(),
        plugin_virtual_modules: Vec::new(),
        worker_only_routes: None,
        native_ssr_routes: None,
        bundle_basename: None,
        css_module_class_maps: std::collections::HashMap::new(),
        mdx_components_file: None,
        bundle_exclude: Vec::new(),
        base_prefix: None,
        dev_trailing_slash_dispatch: false,
        ssr_assets: None,
    };

    let out = bundle(input).expect("bundle should succeed for paths-dual fixture");
    let bundle_source = fs::read_to_string(&out.bundle_path).expect("read bundle.mjs");

    // Spot-check: the index literal made it into the bundle.
    assert!(
        bundle_source.contains("__zfb_content_index") && bundle_source.contains("alpha"),
        "bundle.mjs must embed the index literal containing 'alpha'; \
         got (first 500 chars):\n{}",
        &bundle_source[..bundle_source.len().min(500)],
    );

    // Boot the embedded V8 host with the bundle and dispatch the
    // synthetic `/__paths__/<encoded-route-key>` endpoint.
    let mut host = EmbeddedV8RenderHost::with_loader(BundleModuleLoader::new())
        .expect("EmbeddedV8RenderHost boot");
    host.execute_module("bundle.mjs", &bundle_source)
        .await
        .unwrap_or_else(|e| panic!("bundle failed to load in V8 host: {e}"));

    // The route key is the Hono pattern (the bundler converts the
    // file-system `[slug].tsx` to `/:slug`). Percent-encode it so the
    // `/__paths__/:routeKey{.+}` capture decodes back to the same
    // string.
    let route_key = "/:slug";
    let encoded = route_key.replace('/', "%2F").replace(':', "%3A");
    let url = format!("http://zfb.local/__paths__/{encoded}");
    let resp = host
        .dispatch_fetch(HttpRequestLike::get(&url))
        .await
        .unwrap_or_else(|e| panic!("dispatch /__paths__ failed: {e}"));

    let body = resp
        .body_utf8()
        .map(|s| s.to_string())
        .unwrap_or_else(|| String::from("<non-utf8>"));

    assert_eq!(
        resp.status, 200,
        "/__paths__/{route_key} must return 200; got status {} body: {body}",
        resp.status,
    );

    let json: serde_json::Value = serde_json::from_str(&body)
        .unwrap_or_else(|e| panic!("paths() body is not JSON: {e} — body: {body}"));
    let arr = json
        .as_array()
        .unwrap_or_else(|| panic!("paths() must return a JSON array; got: {body}"));
    assert_eq!(
        arr.len(),
        2,
        "paths() must return one entry per blog post (alpha, zulu); got: {body}"
    );

    // Either order is fine — assert by content rather than position.
    let slugs: std::collections::BTreeSet<&str> = arr
        .iter()
        .filter_map(|e| e.get("params"))
        .filter_map(|p| p.get("slug"))
        .filter_map(|s| s.as_str())
        .collect();
    assert!(
        slugs.contains("alpha"),
        "paths() must include slug 'alpha'; got body: {body}"
    );
    assert!(
        slugs.contains("zulu"),
        "paths() must include slug 'zulu'; got body: {body}"
    );
}
