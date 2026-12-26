//! Integration-style tests for the public surface of `zfb-islands` (Sub 2).
//!
//! These exercise the bundler trait, the native Rolldown engine, and the URL
//! helper. Since #4635 nothing here needs an external bundler binary, so the
//! whole suite runs in the ordinary T1 nextest step.

use std::path::{Path, PathBuf};

use zfb_islands::{
    bundle_link_href, manifest_json, module_worker_filename, scan_islands, BundleConfig,
    BundleOutput, ClientBundler, FsResolver, Island, IslandsBundleBuildIdentityError,
    IslandsBundler, IslandsBundlerConfig, Manifest, ModuleWorkerBundleEntry, NativeRustBundler,
    StageAuditPolicy,
};
#[cfg(unix)]
use zfb_islands::{
    scan_islands_with_meta, scan_islands_with_meta_and_first_party_root, WorkspacePackageImportEdge,
};

const TEST_BUILD_TOKEN: &str = "0123456789abcdef";

fn island(name: &str, path: &str) -> Island {
    Island::new(name, PathBuf::from(path))
}

#[test]
fn native_bundler_returns_not_implemented_error() {
    let bundler = NativeRustBundler::new();
    let err = bundler
        .bundle(
            &[island("Counter", "components/counter.tsx")],
            &BundleConfig::default(),
        )
        .expect_err("NativeRustBundler must return an error");
    let msg = format!("{err}");
    assert!(
        msg.contains("not yet implemented"),
        "expected 'not yet implemented' in error, got: {msg}"
    );
}

#[test]
fn public_owned_bundle_requires_real_identity_before_emitting_assets() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let outdir = tmp.path().join("dist");
    let island = island("Counter", "components/counter.tsx");
    // The island source does not exist, so an accidental bundle attempt fails
    // with the wrong error; identity validation must happen first.
    let bundler = IslandsBundler::new(IslandsBundlerConfig::default());
    let missing = BundleConfig::default().with_outdir(&outdir);
    let err = bundler
        .bundle(std::slice::from_ref(&island), &missing)
        .unwrap_err();
    assert_eq!(
        err.downcast_ref::<IslandsBundleBuildIdentityError>(),
        Some(&IslandsBundleBuildIdentityError::Missing)
    );
    assert!(!outdir.exists(), "missing token must not emit assets");

    for invalid in [
        "",
        "test-build",
        "0123456789abcde",
        "0123456789abcdef0",
        "0123456789abcdeF",
    ] {
        let config = BundleConfig::default()
            .with_zudo_react_build(Some(invalid.to_string()))
            .with_outdir(&outdir);
        let err = bundler
            .bundle(std::slice::from_ref(&island), &config)
            .unwrap_err();
        assert_eq!(
            err.downcast_ref::<IslandsBundleBuildIdentityError>(),
            Some(&IslandsBundleBuildIdentityError::Invalid),
            "invalid token {invalid:?}"
        );
        assert!(!outdir.exists(), "invalid token must not emit assets");
    }

    // Mock mode with empty output echoes the generated entry source. The
    // public path must carry the supplied token into both identity sites.
    let bundler = IslandsBundler::new(IslandsBundlerConfig::default().with_mock_output(""));
    let valid = BundleConfig::default()
        .with_zudo_react_build(Some(TEST_BUILD_TOKEN.to_string()))
        .with_outdir(&outdir);
    let output = bundler
        .bundle(&[island], &valid)
        .expect("valid owned bundle");
    let glue = String::from_utf8(output.bytes).expect("JS source");
    assert_eq!(
        glue.matches(&format!("build: \"{TEST_BUILD_TOKEN}\""))
            .count(),
        2
    );
    assert!(!glue.contains("test-build"));
    assert!(
        !outdir.exists(),
        "bundler returns bytes without emitting assets"
    );
}

#[test]
fn client_router_only_bundle_allows_missing_owned_identity() {
    let bundler = IslandsBundler::new(IslandsBundlerConfig::default().with_mock_output(""));
    let config = BundleConfig::default().with_client_router(true);
    let output = bundler.bundle(&[], &config).expect("router-only bundle");
    let source = String::from_utf8(output.bytes).expect("JS source");
    assert!(source.contains("@takazudo/zfb-runtime/client-router"));
    assert!(!source.contains("mountIslands"));
    assert!(!source.contains("test-build"));
}

#[test]
fn subprocess_bundler_mock_short_circuits_command() {
    // Use the mock-output escape hatch so this test does not require the
    // esbuild binary to be present.
    let tmp = tempfile::tempdir().expect("tempdir");
    let cfg =
        IslandsBundlerConfig::default().with_mock_output("export const Counter = () => null;\n");
    let bundler = IslandsBundler::new(cfg);
    let bundle_cfg = BundleConfig::default()
        .with_zudo_react_build(Some(TEST_BUILD_TOKEN.to_string()))
        .with_outdir(tmp.path());
    let out: BundleOutput = bundler
        .bundle(&[island("Counter", "components/counter.tsx")], &bundle_cfg)
        .expect("mock bundler should succeed");
    // Bundler carries bytes in memory — asset_path is the canonical
    // write target but the bundler itself does NOT write to disk.
    assert!(
        out.asset_path.starts_with(tmp.path()),
        "asset_path must be rooted under outdir: {}",
        out.asset_path.display()
    );
    assert!(!out.asset_path.exists(), "bundler must not write to disk");
    let bytes = String::from_utf8(out.bytes.clone()).expect("bytes are valid UTF-8");
    assert!(bytes.contains("Counter"));
    assert_eq!(out.module_ids, vec!["Counter".to_string()]);
    // S0 contract: stable filename + URL, no hash. Production hashing
    // happens in `ProductionAssetPipeline`.
    assert_eq!(out.asset_url, "/assets/islands.js");
    assert_eq!(out.asset_path, tmp.path().join("assets").join("islands.js"));
}

#[test]
fn bundle_filename_is_stable_regardless_of_payload() {
    // Under the S0 contract the bundler returns a stable `asset_path`
    // canonical form — the bytes vary with input, but the filename and
    // public URL never do. Hashing is the `ProductionAssetPipeline`'s
    // job. The bundler carries bytes in memory; no disk write occurs.
    let make = |payload: &str, root: &Path| {
        let cfg = IslandsBundlerConfig::default().with_mock_output(payload);
        let bundler = IslandsBundler::new(cfg);
        let bundle_cfg = BundleConfig::default()
            .with_zudo_react_build(Some(TEST_BUILD_TOKEN.to_string()))
            .with_outdir(root);
        bundler
            .bundle(&[island("X", "components/x.tsx")], &bundle_cfg)
            .expect("bundle")
    };

    let tmp1 = tempfile::tempdir().expect("tempdir");
    let tmp2 = tempfile::tempdir().expect("tempdir");
    let a = make("export const X = 1;\n", tmp1.path());
    let b = make("export const X = 2;\n", tmp2.path());
    assert_eq!(a.asset_path.file_name(), b.asset_path.file_name());
    assert_eq!(a.asset_url, b.asset_url);
    assert_eq!(a.asset_url, "/assets/islands.js");

    // In-memory bytes still differ even though the asset paths share the
    // same filename shape.
    assert_ne!(a.bytes, b.bytes);
}

#[test]
fn bundle_output_layout_is_stable_assets_islands_js() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let cfg = IslandsBundlerConfig::default().with_mock_output("export {};\n");
    let bundler = IslandsBundler::new(cfg);
    let bundle_cfg = BundleConfig::default()
        .with_zudo_react_build(Some(TEST_BUILD_TOKEN.to_string()))
        .with_outdir(tmp.path());
    let out = bundler
        .bundle(&[island("X", "x.tsx")], &bundle_cfg)
        .expect("bundle");

    // Canonical path layout: {outdir}/assets/islands.js (stable; the
    // bundler does NOT write to disk — the caller owns the write).
    // Hashing is performed downstream by `ProductionAssetPipeline`.
    let parent = out
        .asset_path
        .parent()
        .expect("asset path has a parent")
        .to_path_buf();
    assert_eq!(parent, tmp.path().join("assets"));
    let filename = out
        .asset_path
        .file_name()
        .expect("asset path has a filename")
        .to_string_lossy()
        .into_owned();
    assert_eq!(filename, "islands.js");
    // No disk write — file must not exist.
    assert!(!out.asset_path.exists(), "bundler must not write to disk");
}

#[test]
fn bundle_link_href_derives_public_url_from_asset_path() {
    // The helper itself is content-agnostic — feed it the stable
    // asset path the bundler now emits.
    let p = PathBuf::from("dist/assets/islands.js");
    assert_eq!(bundle_link_href("/", &p), "/assets/islands.js");
    assert_eq!(
        bundle_link_href("https://cdn.example.com", &p),
        "https://cdn.example.com/assets/islands.js"
    );
}

#[test]
fn module_ids_list_preserves_island_order() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let cfg = IslandsBundlerConfig::default().with_mock_output("export {};\n");
    let bundler = IslandsBundler::new(cfg);
    let bundle_cfg = BundleConfig::default()
        .with_zudo_react_build(Some(TEST_BUILD_TOKEN.to_string()))
        .with_outdir(tmp.path());
    let out = bundler
        .bundle(
            &[
                island("Counter", "components/counter.tsx"),
                island("Tabs", "components/tabs.tsx"),
            ],
            &bundle_cfg,
        )
        .expect("bundle");
    assert_eq!(
        out.module_ids,
        vec!["Counter".to_string(), "Tabs".to_string()]
    );
}

#[test]
fn asset_url_uses_configured_base_url() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let cfg = IslandsBundlerConfig::default().with_mock_output("export {};\n");
    let bundler = IslandsBundler::new(cfg);
    let bundle_cfg = BundleConfig::default()
        .with_zudo_react_build(Some(TEST_BUILD_TOKEN.to_string()))
        .with_outdir(tmp.path())
        .with_base_url("https://cdn.example.com");
    let out = bundler
        .bundle(&[island("X", "x.tsx")], &bundle_cfg)
        .expect("bundle");
    // Stable filename, configurable base URL.
    assert_eq!(
        out.asset_url, "https://cdn.example.com/assets/islands.js",
        "got: {}",
        out.asset_url
    );
}

#[test]
fn bundle_output_bytes_carries_js_in_memory() {
    // Acceptance criterion for zudolab/zzmod#497: the bundler returns the
    // entry JS in `BundleOutput::bytes` and does NOT write to disk.
    // The duplicate `islands.js` + `islands-<hash>.js` pair in production
    // was caused by the old `bundle()` writing to the stable path as a
    // side effect; Option A removes that write entirely.
    let tmp = tempfile::tempdir().expect("tempdir");
    let payload = "// bundled islands JS\nexport const x = 1;\n";
    let cfg = IslandsBundlerConfig::default().with_mock_output(payload);
    let bundler = IslandsBundler::new(cfg);
    let bundle_cfg = BundleConfig::default()
        .with_zudo_react_build(Some(TEST_BUILD_TOKEN.to_string()))
        .with_outdir(tmp.path());
    let out = bundler
        .bundle(&[island("X", "x.tsx")], &bundle_cfg)
        .expect("bundle");

    // Bytes land in memory.
    assert_eq!(out.bytes, payload.as_bytes());
    // Nothing written to disk — the caller (dev server / prod pipeline)
    // owns all disk writes.
    assert!(!out.asset_path.exists(), "bundler must not write to disk");
    assert!(
        !tmp.path().join("assets").exists(),
        "dist/assets/ must not be created by the bundler"
    );
}

#[test]
fn subprocess_bundler_against_real_binary() {
    let tmp = tempfile::tempdir().expect("tempdir");
    // Production mode wraps every island in the shared-bundle entry, which
    // imports `mountIslands` from `@takazudo/zfb/runtime` and client helpers
    // from `@takazudo/zfb/zudo-react/client` (see
    // `shared_bundle_keeps_islands_with_no_top_level_side_effect` below) —
    // esbuild needs those specifiers resolvable via node_modules.
    stage_minimal_node_modules(tmp.path());
    let bundler = IslandsBundler::new(IslandsBundlerConfig::default().with_working_dir(tmp.path()));

    // The caller would normally pass real island source paths here. For
    // the gated smoke test we ship a one-line ESM file in a temp dir.
    let entry = tmp.path().join("entry.js");
    std::fs::write(&entry, "export const Counter = () => null;\n").expect("write entry");

    let bundle_cfg = BundleConfig::production()
        .with_zudo_react_build(Some(TEST_BUILD_TOKEN.to_string()))
        .with_outdir(tmp.path());
    let out = bundler
        .bundle(&[Island::new("Counter", entry)], &bundle_cfg)
        .expect("real esbuild binary should produce a bundle");
    // Bundler carries bytes in memory — no disk write.
    assert!(!out.asset_path.exists(), "bundler must not write to disk");
    assert!(!out.bytes.is_empty(), "bundled bytes must be non-empty");
}

/// Regression for issue #144 (zudolab/zudo-doc#1355 Wave 5).
///
/// Pre-#144, the production shared-bundle entry was N pure side-effect
/// imports:
///
/// ```ignore
/// import "/abs/.../host-island.tsx";
/// ```
///
/// esbuild ran that with `--bundle --tree-shaking=true`. Modules whose
/// body had no top-level side-effecting statement (the common case for
/// `export default function ComponentName(...) { ... }` — including
/// host-side islands like `SidebarToggle`, `ThemeToggle`, `SidebarTree`
/// in the downstream zudo-doc consumer) got tree-shaken away in their
/// entirety, so the on-disk `dist/assets/islands.js` did not contain
/// the component code the runtime needed for `data-zfb-island="…"`
/// hydration.
///
/// The fix changes the synthesis to namespace-import each island and
/// reference the namespaces from a top-level `mountIslands(...)`
/// invocation; the call is a side effect esbuild MUST preserve, and
/// the namespace references inside the manifest descriptors keep every
/// export of every island alive. (Issue #146 / Wave 6 then leveraged
/// the same anchor as the actual hydration entry-point so SSR'd
/// markers get hydrated end-to-end — the previous
/// `(globalThis).__zfb_islands ??= [...]` shape only kept code alive,
/// it never ran the hydration glue.)
///
/// This test pins the contract end-to-end against the real esbuild
/// binary: write two synthetic island modules — one with a top-level
/// side effect (the v2 shape) and one without (the host shape) —
/// bundle them, and assert BOTH module bodies survive tree-shaking.
/// Pre-fix this test would have the second island missing from the
/// bundle.
#[test]
fn shared_bundle_keeps_islands_with_no_top_level_side_effect() {
    let tmp = tempfile::tempdir().expect("tempdir");
    // Production mode wraps every island in the shared-bundle entry, which
    // imports `mountIslands` from `@takazudo/zfb/runtime` and client helpers
    // from `@takazudo/zfb/zudo-react/client` — esbuild needs those specifiers
    // resolvable via node_modules.
    stage_minimal_node_modules(tmp.path());
    let bundler = IslandsBundler::new(IslandsBundlerConfig::default().with_working_dir(tmp.path()));

    // Island A: v2 shape — a top-level `Inner.displayName = "Foo"`
    // assignment. Pre-fix this survived tree-shaking and was the
    // behaviour the regression hid behind.
    let with_effect = tmp.path().join("with-effect.tsx");
    std::fs::write(
        &with_effect,
        r#"
export function WithEffectInner() { return null; }
WithEffectInner.displayName = "WithEffect";
export default WithEffectInner;
"#,
    )
    .expect("write with-effect");

    // Island B: host shape — bare `export default function Foo() {}`,
    // no top-level side effect. Pre-fix esbuild dropped its body
    // entirely from the bundle.
    let no_effect = tmp.path().join("no-effect.tsx");
    std::fs::write(
        &no_effect,
        r#"
export default function NoEffectFn() { return null; }
"#,
    )
    .expect("write no-effect");

    let bundle_cfg = BundleConfig::production()
        .with_zudo_react_build(Some(TEST_BUILD_TOKEN.to_string()))
        .with_outdir(tmp.path())
        // Disable minification so we can grep the output by source-name
        // identifiers rather than mangled symbols.
        .with_minify(false);
    let out = bundler
        .bundle(
            &[
                Island::new("WithEffect", with_effect),
                Island::new("NoEffectFn", no_effect),
            ],
            &bundle_cfg,
        )
        .expect("real esbuild bundle");
    // Bundler carries bytes in memory — no disk write.
    assert!(!out.asset_path.exists(), "bundler must not write to disk");

    let bundled = String::from_utf8(out.bytes).expect("bundled bytes are valid UTF-8");
    assert!(
        bundled.contains("WithEffectInner"),
        "v2-shape island lost from bundle (pre-existing regression?): {bundled}"
    );
    assert!(
        bundled.contains("NoEffectFn"),
        "host-shape island still tree-shaken — issue #144 fix did not land. Bundle:\n{bundled}"
    );
}

/// Stage a minimal `node_modules` under `root` that satisfies the bare
/// imports the synthesized shared-bundle entry emits (`@takazudo/zfb/runtime`
/// and `@takazudo/zfb/zudo-react` entry points), so the real-esbuild splitting
/// tests below are hermetic (no dependency on the workspace's own install).
/// The runtime entry points are stubbed, alongside a neutral third-party
/// package fixture.
fn stage_minimal_node_modules(root: &Path) {
    let nm = root.join("node_modules");

    let zfb_runtime = nm.join("@takazudo/zfb");
    std::fs::create_dir_all(&zfb_runtime).unwrap();
    std::fs::write(
        zfb_runtime.join("package.json"),
        r#"{"name":"@takazudo/zfb","version":"0.0.0","exports":{"./runtime":"./runtime.js","./zudo-react":"./zudo-react.js","./zudo-react/client":"./zudo-react-client.js"}}"#,
    )
    .unwrap();
    std::fs::write(
        zfb_runtime.join("runtime.js"),
        "export function mountIslands() {}\n",
    )
    .unwrap();
    std::fs::write(
        zfb_runtime.join("zudo-react.js"),
        "export function h() {}\n",
    )
    .unwrap();
    std::fs::write(
        zfb_runtime.join("zudo-react-client.js"),
        "export function hydrate() {} export function mount() {}\n",
    )
    .unwrap();

    let vendor_lib = nm.join("vendor-lib");
    std::fs::create_dir_all(&vendor_lib).unwrap();
    std::fs::write(
        vendor_lib.join("package.json"),
        r#"{"name":"vendor-lib","version":"10.0.0","main":"index.js"}"#,
    )
    .unwrap();
    std::fs::write(
        vendor_lib.join("index.js"),
        "export function h() {}\nexport function hydrate() {}\nexport function render() {}\n",
    )
    .unwrap();
}

/// Issue #1708, Stage Escape Guards confirm pass — Guard (b) real-esbuild
/// proof. Guard (a) (`crates/zfb/src/commands/build.rs`, issue #1703) is a
/// scan-time pre-flight check one layer ABOVE this crate — it never runs
/// here, so no test-only bypass is needed. This test drives the bundler
/// directly (the "lower-level bundler invocation" issue #1708 calls for):
/// a component bare-imports a workspace-sibling package through a genuine
/// `node_modules` symlink (mirroring `link_workspace_package` in
/// `build.rs` and `pnpm_workspace_consumer_fixture_yields_workspace_package_islands`
/// above), REAL esbuild resolves it and produces a REAL metafile, and
/// Guard (b)'s `StageAuditPolicy` audit (issue #1705,
/// `zfb_build::metafile_deps::audit_metafile_stage_escape`) must reject it.
/// An (a)-only e2e proves nothing about (b) — both paths must be proven
/// independently, and this is the (b) half.
///
/// Observed shape (verified against the pinned esbuild binary): without
/// `--preserve-symlinks`, esbuild follows the symlink and records the
/// input as a `..`-climbing relative path out of `metafile_cwd` (e.g.
/// `../workspace/shared/index.js`), not a `node_modules/…` key — this is
/// `audit_metafile_stage_escape`'s documented "case 4" (no staged spelling
/// was ever produced), not "case 2" (a `node_modules`-shaped key). Both
/// cases are covered by unit tests in `zfb-build`; this test's job is only
/// to prove a REAL esbuild run lands in the audited set at all.
#[cfg(unix)]
#[test]
fn stage_escape_audit_rejects_workspace_package_symlink_escape() {
    let root = tempfile::tempdir().expect("tempdir");
    let app_dir = root.path().join("app");
    std::fs::create_dir_all(&app_dir).unwrap();
    // The synthesized shared-bundle entry imports `mountIslands` from
    // `@takazudo/zfb/runtime` and client helpers from
    // `@takazudo/zfb/zudo-react/client` — stage them the same way
    // `subprocess_bundler_against_real_binary` does.
    stage_minimal_node_modules(&app_dir);

    // A genuine pnpm-workspace-style sibling package living OUTSIDE
    // node_modules, symlinked into `app/node_modules/@acme/shared` — the
    // exact shape pnpm produces on disk.
    let sibling_pkg = root.path().join("workspace/shared");
    std::fs::create_dir_all(&sibling_pkg).unwrap();
    std::fs::write(
        sibling_pkg.join("package.json"),
        r#"{"name":"@acme/shared","main":"index.js"}"#,
    )
    .unwrap();
    std::fs::write(sibling_pkg.join("index.js"), "export const helper = 1;\n").unwrap();
    let scope_dir = app_dir.join("node_modules/@acme");
    std::fs::create_dir_all(&scope_dir).unwrap();
    std::os::unix::fs::symlink(&sibling_pkg, scope_dir.join("shared")).unwrap();

    // The component bare-imports the workspace sibling by package name —
    // exactly the escape Guard (a) exists to reject before staging ever
    // reaches esbuild.
    let component = app_dir.join("component.tsx");
    std::fs::write(
        &component,
        "import { helper } from '@acme/shared';\n\
         export const Counter = () => { console.log(helper); return null; };\n",
    )
    .unwrap();

    let policy = StageAuditPolicy {
        stage_roots: vec![app_dir.clone()],
        first_party_root: root.path().to_path_buf(),
    };
    let bundler = IslandsBundler::new(
        IslandsBundlerConfig::default()
            .with_working_dir(&app_dir)
            .with_stage_audit(policy),
    );
    let bundle_cfg = BundleConfig::production()
        .with_zudo_react_build(Some(TEST_BUILD_TOKEN.to_string()))
        .with_outdir(app_dir.join("dist"));

    let err = bundler
        .bundle(&[Island::new("Counter", component)], &bundle_cfg)
        .expect_err(
            "guard (b) must reject the real esbuild metafile once it resolved the bare \
             workspace-package import through the node_modules symlink to live sibling source",
        );
    let message = format!("{err:#}");
    assert!(
        message.contains("stage-escape audit"),
        "expected a stage-escape audit failure, got: {message}"
    );
    assert!(
        message.contains("workspace/shared/index.js"),
        "expected the escaped sibling package's resolved path in the error, got: {message}"
    );
}

/// Acceptance companion to `stage_escape_audit_rejects_workspace_package_symlink_escape`
/// above — the ACCEPT half of the stage-escape audit's env-gated coverage
/// (issue #1796, epic #1794). Where the rejection test proves guard (b)
/// still flags a genuine escape, this test proves the Wave-1 discriminator
/// fix (issue #1795 —
/// `zfb_build::metafile_deps::logical_path_names_staged_entry`) stopped
/// misclassifying a LEGITIMATE staged spelling as one.
///
/// Reproduces the real-world topology from the epic: on macOS `$TMPDIR` is
/// spelled `/var/folders/…` while `/var` is a symlink to `/private/var`, so
/// the process's `working_dir` spelling is one component SHALLOWER than
/// where the kernel resolves it — the esbuild subprocess's `os.Getwd()`
/// always returns the fully-resolved path, so its `..`-climbing metafile
/// keys are computed against the RESOLVED depth, not the spelling Rust
/// passed. Portable mirror of that (reproduces on Linux CI too, where
/// `/tmp` is not aliased): `alias -> physical/real`, the exact
/// depth-changing topology
/// `stage_escape_allows_staged_symlink_reached_through_symlink_aliased_cwd`
/// (`crates/zfb-build/src/metafile_deps.rs`) uses — a same-depth sibling
/// alias would NOT reproduce the bug. `working_dir` is set to the ALIAS
/// spelling; the island source is a SYMLINK inside the stage pointing at
/// live first-party source outside it (mirroring how
/// `materialise_islands_shadow` stages a real project-local island) — a
/// physically staged (non-symlink) file would resolve inside the stage
/// root trivially and never reach the discriminator this test proves.
#[cfg(unix)]
#[test]
fn stage_escape_audit_accepts_staged_symlink_through_symlink_aliased_working_dir() {
    let root = tempfile::tempdir().expect("tempdir");
    let base = root.path().canonicalize().expect("canonicalize tempdir");

    std::fs::create_dir_all(base.join("physical/real")).unwrap();
    std::os::unix::fs::symlink(base.join("physical/real"), base.join("alias")).unwrap();

    // working_dir + stage root, spelled through the alias — one component
    // SHALLOWER than its physical location. This depth mismatch is what
    // trips the bug once esbuild's subprocess resolves its own cwd.
    let app_dir = base.join("alias/app");
    std::fs::create_dir_all(&app_dir).unwrap();
    stage_minimal_node_modules(&app_dir);

    // Live first-party source, entirely OUTSIDE the stage.
    let first_party_root = base.join("workspace");
    let real_component = first_party_root.join("packages/shared/src/Counter.tsx");
    std::fs::create_dir_all(real_component.parent().unwrap()).unwrap();
    std::fs::write(
        &real_component,
        "export const Counter = () => { return null; };\n",
    )
    .unwrap();

    // Symlink-staged island source: a symlink INSIDE the stage root
    // pointing at the live first-party file — the shape
    // `materialise_islands_shadow` produces for a real project-local
    // island.
    let staged_component = app_dir.join("components/Counter.tsx");
    std::fs::create_dir_all(staged_component.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&real_component, &staged_component).unwrap();

    let policy = StageAuditPolicy {
        stage_roots: vec![app_dir.clone()],
        first_party_root: first_party_root.clone(),
    };
    let bundler = IslandsBundler::new(
        IslandsBundlerConfig::default()
            .with_working_dir(&app_dir)
            .with_stage_audit(policy),
    );
    // `with_preserve_symlinks(true)` is required — the default is `false`,
    // under which esbuild would canonicalise the staged symlink itself and
    // resolve straight to the live first-party file, never producing the
    // staged-spelling metafile shape this test exercises (see
    // `islands_shadow_preserve_symlinks_is_load_bearing` below for the
    // same load-bearing contract in the glob-shadow tests).
    let bundle_cfg = BundleConfig::production()
        .with_zudo_react_build(Some(TEST_BUILD_TOKEN.to_string()))
        .with_outdir(app_dir.join("dist"))
        .with_preserve_symlinks(true);

    let out = bundler
        .bundle(&[Island::new("Counter", staged_component)], &bundle_cfg)
        .expect(
            "a legitimately staged symlink reached through a symlink-aliased working_dir must \
             be ACCEPTED by the stage-escape audit (issue #1795's discriminator fix) — before \
             that fix this misclassified as a case-4 escape",
        );
    let js = String::from_utf8(out.bytes).expect("bundle is utf-8");
    assert!(
        js.contains("Counter"),
        "island component must survive into the bundle:\n{js}"
    );
}

/// Acceptance (#806): an island with a dynamic `import()` of a local module
/// must split — the bundler output contains the stable `islands.js` entry
/// PLUS at least one self-hashed chunk, and the dynamically-imported code
/// lives in the chunk, NOT in the entry. Determinism: an identical rebuild
/// produces the same chunk filename(s).
///
/// Also the real-backend proof for the entry-import guard (#4464): `bundle`
/// fails unless exactly one output in the real `meta.json` resolves to the
/// synthesized islands entry and no other output imports it, so a passing
/// run shows the native Rolldown metafile spelling classifies correctly.
#[test]
fn splitting_emits_chunk_for_dynamic_import() {
    let tmp = tempfile::tempdir().expect("tempdir");
    stage_minimal_node_modules(tmp.path());

    // The dynamically-imported local module carries a unique marker token
    // we can grep for to prove it landed in a chunk, not the entry.
    std::fs::write(
        tmp.path().join("heavy.js"),
        "export const HEAVY_MARKER = \"zfb_heavy_split_marker\";\n",
    )
    .expect("write heavy");

    // The island source dynamic-imports the heavy module. esbuild resolves
    // `./heavy.js` relative to the island file (same temp dir).
    let island_src = tmp.path().join("island.tsx");
    std::fs::write(
        &island_src,
        "export default function Island() {\n  \
         return import(\"./heavy.js\").then((m) => m.HEAVY_MARKER);\n}\n",
    )
    .expect("write island");

    let bundler = IslandsBundler::new(IslandsBundlerConfig::default().with_working_dir(tmp.path()));
    let cfg = BundleConfig::production()
        .with_zudo_react_build(Some(TEST_BUILD_TOKEN.to_string()))
        .with_outdir(tmp.path().join("dist"))
        .with_minify(false);

    let out = bundler
        .bundle(&[Island::new("Island", island_src)], &cfg)
        .expect("real esbuild splitting bundle");

    // Entry JS arrives in memory — the bundler does not write to disk.
    assert!(!out.asset_path.exists(), "bundler must not write to disk");
    let entry = String::from_utf8(out.bytes.clone()).expect("entry bytes are valid UTF-8");

    // At least one chunk emitted.
    assert!(
        !out.chunks.is_empty(),
        "dynamic import must produce >=1 chunk; entry was:\n{entry}"
    );
    for chunk in &out.chunks {
        assert!(
            chunk.filename.starts_with("islands-chunk-"),
            "chunk filename must be self-hashed islands-chunk-*: {}",
            chunk.filename
        );
        assert!(
            !chunk.filename.contains('/') && !chunk.filename.contains('\\'),
            "chunk filename must be flat: {}",
            chunk.filename
        );
    }

    // The dynamically-imported code must live in a CHUNK, not the entry.
    assert!(
        !entry.contains("zfb_heavy_split_marker"),
        "dynamically-imported code leaked into the entry:\n{entry}"
    );
    let in_chunk = out
        .chunks
        .iter()
        .any(|c| String::from_utf8_lossy(&c.bytes).contains("zfb_heavy_split_marker"));
    assert!(in_chunk, "dynamically-imported code not found in any chunk");

    // The entry references the chunk via a relative import esbuild baked in.
    assert!(
        entry.contains("./islands-chunk-"),
        "entry must reference the chunk by a relative import:\n{entry}"
    );

    // Determinism: an identical rebuild yields the same chunk filename(s).
    let tmp2 = tempfile::tempdir().expect("tempdir2");
    stage_minimal_node_modules(tmp2.path());
    std::fs::write(
        tmp2.path().join("heavy.js"),
        "export const HEAVY_MARKER = \"zfb_heavy_split_marker\";\n",
    )
    .unwrap();
    let island_src2 = tmp2.path().join("island.tsx");
    std::fs::write(
        &island_src2,
        "export default function Island() {\n  \
         return import(\"./heavy.js\").then((m) => m.HEAVY_MARKER);\n}\n",
    )
    .unwrap();
    let bundler2 =
        IslandsBundler::new(IslandsBundlerConfig::default().with_working_dir(tmp2.path()));
    let cfg2 = BundleConfig::production()
        .with_zudo_react_build(Some(TEST_BUILD_TOKEN.to_string()))
        .with_outdir(tmp2.path().join("dist"))
        .with_minify(false);
    let out2 = bundler2
        .bundle(&[Island::new("Island", island_src2)], &cfg2)
        .expect("real esbuild rebuild");

    let mut names1: Vec<&str> = out.chunks.iter().map(|c| c.filename.as_str()).collect();
    let mut names2: Vec<&str> = out2.chunks.iter().map(|c| c.filename.as_str()).collect();
    names1.sort_unstable();
    names2.sort_unstable();
    assert_eq!(
        names1, names2,
        "chunk filenames must be content-hash stable across identical rebuilds"
    );
}

/// Regression (#5193): Rolldown fixes the chunk set before the minifier
/// removes `if (ENABLED) import(...)` when `ENABLED = false` comes from
/// another module, so the panel chunk and the chunk it imports used to ship
/// with nothing referencing them. With the flag on, the same chunks ship and
/// every one is referenced. A chunk the dead panel shares with a live import
/// stays in both cases.
#[test]
fn production_asset_drops_chunks_of_dead_dynamic_import() {
    fn build(enabled: bool) -> zfb_islands::ProductionIslandsAsset {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        stage_minimal_node_modules(root);
        std::fs::write(
            root.join("flags.js"),
            format!("export const ENABLED = {enabled};\n"),
        )
        .unwrap();
        std::fs::write(
            root.join("shared.js"),
            "export const SHARED = \"zfb_shared_marker\";\n",
        )
        .unwrap();
        std::fs::write(
            root.join("deep.js"),
            "export const DEEP = \"zfb_deep_marker\";\n",
        )
        .unwrap();
        std::fs::write(
            root.join("panel.js"),
            "import { SHARED } from \"./shared.js\";\n\
             export function mount() {\n  \
               return import(\"./deep.js\").then((m) => [SHARED, m.DEEP, \"zfb_panel_marker\"]);\n}\n",
        )
        .unwrap();
        std::fs::write(
            root.join("live.js"),
            "import { SHARED } from \"./shared.js\";\n\
             export const LIVE = () => SHARED + \"zfb_live_marker\";\n",
        )
        .unwrap();
        let island_src = root.join("island.tsx");
        std::fs::write(
            &island_src,
            "import { ENABLED } from \"./flags.js\";\n\
             export default function Island() {\n  \
               if (ENABLED) {\n    import(\"./panel.js\").then((m) => m.mount());\n  }\n  \
               return import(\"./live.js\").then((m) => m.LIVE());\n}\n",
        )
        .unwrap();
        let bundler = IslandsBundler::new(IslandsBundlerConfig::default().with_working_dir(root));
        let cfg = BundleConfig::production()
            .with_zudo_react_build(Some(TEST_BUILD_TOKEN.to_string()))
            .with_outdir(root.join("dist"));
        zfb_islands::build_production_islands_asset(
            &bundler,
            &[Island::new("Island", island_src)],
            &cfg,
        )
        .expect("real splitting bundle")
        .expect("islands asset")
    }

    fn referenced(asset: &zfb_islands::ProductionIslandsAsset, filename: &str) -> bool {
        std::iter::once(&asset.bytes)
            .chain(asset.chunks.iter().map(|c| &c.bytes))
            .any(|code| String::from_utf8_lossy(code).contains(filename))
    }

    fn chunk_with(asset: &zfb_islands::ProductionIslandsAsset, marker: &str) -> Option<String> {
        asset
            .chunks
            .iter()
            .find(|c| String::from_utf8_lossy(&c.bytes).contains(marker))
            .map(|c| c.filename.clone())
    }

    let off = build(false);
    let on = build(true);

    for asset in [&off, &on] {
        for chunk in &asset.chunks {
            assert!(
                referenced(asset, &chunk.filename),
                "{} is shipped but no emitted code references it",
                chunk.filename
            );
        }
    }

    assert_eq!(chunk_with(&off, "zfb_panel_marker"), None);
    assert_eq!(chunk_with(&off, "zfb_deep_marker"), None);
    assert!(chunk_with(&off, "zfb_live_marker").is_some());
    assert!(
        chunk_with(&off, "zfb_shared_marker").is_some(),
        "the chunk shared with the live import must stay"
    );

    for marker in [
        "zfb_panel_marker",
        "zfb_deep_marker",
        "zfb_live_marker",
        "zfb_shared_marker",
    ] {
        assert!(
            chunk_with(&on, marker).is_some(),
            "flag on: {marker} must ship in a chunk"
        );
    }
    let off_names: std::collections::BTreeSet<_> =
        off.chunks.iter().map(|c| c.filename.clone()).collect();
    let on_names: std::collections::BTreeSet<_> =
        on.chunks.iter().map(|c| c.filename.clone()).collect();
    assert!(
        off_names.is_subset(&on_names),
        "{off_names:?} vs {on_names:?}"
    );
}

/// Regression (#5297): a `.wasm` resource that only the dead panel of #5193
/// imports is dropped with the panel's chunks, while a resource that a live
/// chunk also imports stays. With the flag on, both ship and are referenced.
#[test]
fn production_asset_drops_resources_of_dead_dynamic_import() {
    fn build(enabled: bool) -> zfb_islands::ProductionIslandsAsset {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        stage_minimal_node_modules(root);
        std::fs::write(
            root.join("flags.js"),
            format!("export const ENABLED = {enabled};\n"),
        )
        .unwrap();
        std::fs::write(
            root.join("panel-only.wasm"),
            [0_u8, 97, 115, 109, 1, 0, 0, 0],
        )
        .unwrap();
        std::fs::write(root.join("shared.wasm"), [0_u8, 97, 115, 109, 1, 0, 0, 1]).unwrap();
        std::fs::write(
            root.join("panel.js"),
            "import panelWasm from \"./panel-only.wasm?url\";\n\
             import sharedWasm from \"./shared.wasm?url\";\n\
             export function mount() {\n  return [panelWasm, sharedWasm, \"zfb_panel_marker\"];\n}\n",
        )
        .unwrap();
        std::fs::write(
            root.join("live.js"),
            "import sharedWasm from \"./shared.wasm?url\";\n\
             export const LIVE = () => sharedWasm + \"zfb_live_marker\";\n",
        )
        .unwrap();
        let island_src = root.join("island.tsx");
        std::fs::write(
            &island_src,
            "import { ENABLED } from \"./flags.js\";\n\
             export default function Island() {\n  \
               if (ENABLED) {\n    import(\"./panel.js\").then((m) => m.mount());\n  }\n  \
               return import(\"./live.js\").then((m) => m.LIVE());\n}\n",
        )
        .unwrap();
        let bundler = IslandsBundler::new(IslandsBundlerConfig::default().with_working_dir(root));
        let cfg = BundleConfig::production()
            .with_zudo_react_build(Some(TEST_BUILD_TOKEN.to_string()))
            .with_outdir(root.join("dist"));
        zfb_islands::build_production_islands_asset(
            &bundler,
            &[Island::new("Island", island_src)],
            &cfg,
        )
        .expect("real splitting bundle")
        .expect("islands asset")
    }

    fn referenced(asset: &zfb_islands::ProductionIslandsAsset, filename: &str) -> bool {
        std::iter::once(&asset.bytes)
            .chain(asset.chunks.iter().map(|c| &c.bytes))
            .any(|code| String::from_utf8_lossy(code).contains(filename))
    }

    fn resource_with(asset: &zfb_islands::ProductionIslandsAsset, last: u8) -> Option<String> {
        asset
            .resources
            .iter()
            .find(|r| r.filename.ends_with(".wasm") && r.bytes.last() == Some(&last))
            .map(|r| r.filename.clone())
    }

    let off = build(false);
    let on = build(true);

    for asset in [&off, &on] {
        for resource in &asset.resources {
            assert!(
                referenced(asset, &resource.filename),
                "{} is shipped but no emitted code references it",
                resource.filename
            );
        }
    }
    assert_eq!(
        resource_with(&off, 0),
        None,
        "the wasm only the dead panel imports must not ship"
    );
    assert!(
        resource_with(&off, 1).is_some(),
        "the wasm a live chunk also imports must ship"
    );
    assert!(resource_with(&on, 0).is_some(), "flag on: panel wasm ships");
    assert!(
        resource_with(&on, 1).is_some(),
        "flag on: shared wasm ships"
    );
}

/// Regression (#4367): a chunk holding a plugin virtual module keeps its
/// content-hashed name across identical rebuilds of one project. esbuild
/// hashes input paths into chunk names, and the virtual module used to be
/// materialized under a random temp-file name, so the chunk (and the entry's
/// import of it) was renamed on every build.
#[test]
fn virtual_module_chunk_name_is_stable_across_identical_rebuilds() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    stage_minimal_node_modules(root);
    std::fs::write(
        root.join("heavy.js"),
        "import { STUB_MARKER } from \"virtual:zdtp-loader\";\n\
         export const HEAVY = () => STUB_MARKER;\n",
    )
    .expect("write heavy");
    let island_src = root.join("island.tsx");
    std::fs::write(
        &island_src,
        "export default function Island() {\n  \
         return import(\"./heavy.js\").then((m) => m.HEAVY());\n}\n",
    )
    .expect("write island");

    let build = || {
        let bundler = IslandsBundler::new(
            IslandsBundlerConfig::default()
                .with_working_dir(root)
                .with_virtual_modules(vec![(
                    "virtual:zdtp-loader".to_string(),
                    "export const STUB_MARKER = \"zfb_virtual_stub_marker\";\n".to_string(),
                )]),
        );
        let cfg = BundleConfig::production()
            .with_zudo_react_build(Some(TEST_BUILD_TOKEN.to_string()))
            .with_outdir(root.join("dist"));
        bundler
            .bundle(&[Island::new("Island", island_src.clone())], &cfg)
            .expect("real esbuild splitting bundle")
    };
    let first = build();
    let second = build();

    let stub_chunk = first
        .chunks
        .iter()
        .find(|chunk| String::from_utf8_lossy(&chunk.bytes).contains("zfb_virtual_stub_marker"))
        .expect("the virtual module must land in a split chunk");
    let names = |out: &zfb_islands::BundleOutput| {
        let mut names: Vec<String> = out.chunks.iter().map(|c| c.filename.clone()).collect();
        names.sort_unstable();
        names
    };
    assert!(
        names(&second).contains(&stub_chunk.filename),
        "the chunk holding the virtual module was renamed across identical rebuilds: \
         {:?} then {:?}",
        names(&first),
        names(&second)
    );
    assert_eq!(names(&first), names(&second));
    assert_eq!(
        first.bytes, second.bytes,
        "the islands entry must stay byte-identical across identical rebuilds"
    );
}

/// Acceptance (#806): an islands set with NO dynamic imports must produce
/// exactly one output file — the entry, zero chunks — so non-splitting
/// projects carry zero new complexity.
#[test]
fn no_dynamic_import_yields_single_file() {
    let tmp = tempfile::tempdir().expect("tempdir");
    stage_minimal_node_modules(tmp.path());

    let island_src = tmp.path().join("island.tsx");
    std::fs::write(
        &island_src,
        "export default function Island() { return null; }\n",
    )
    .expect("write island");

    let bundler = IslandsBundler::new(IslandsBundlerConfig::default().with_working_dir(tmp.path()));
    let cfg = BundleConfig::production()
        .with_zudo_react_build(Some(TEST_BUILD_TOKEN.to_string()))
        .with_outdir(tmp.path().join("dist"))
        .with_minify(false);

    let out = bundler
        .bundle(&[Island::new("Island", island_src)], &cfg)
        .expect("real esbuild bundle");

    // Entry JS arrives in memory — the bundler does not write to disk.
    assert!(!out.asset_path.exists(), "bundler must not write to disk");
    assert!(!out.bytes.is_empty(), "entry bytes must be non-empty");
    assert!(
        out.chunks.is_empty(),
        "a zero-dynamic-import project must emit exactly the entry, no chunks: {:?}",
        out.chunks.iter().map(|c| &c.filename).collect::<Vec<_>>()
    );
    assert!(
        out.resources.is_empty(),
        "a Wasm-free island must not gain resource companions: {:?}",
        out.resources
            .iter()
            .map(|resource| &resource.filename)
            .collect::<Vec<_>>()
    );
}

/// Locked resource-contract integration: a synthetic marked glue module and
/// wasm import are emitted as distinct, metafile-backed file-loader resources
/// with their esbuild-owned names preserved in the entry. This deliberately
/// uses only generic files; it does not depend on the md-wasm package build.
#[test]
fn shared_bundle_discovers_marked_glue_and_wasm_resources() {
    let tmp = tempfile::tempdir().expect("tempdir");
    stage_minimal_node_modules(tmp.path());

    let glue = tmp.path().join("fixture-glue.zfb-resource.mjs");
    let wasm = tmp.path().join("fixture-payload.wasm");
    let island = tmp.path().join("resource-island.tsx");
    let glue_bytes = b"export const GLUE_RESOURCE_MARKER = 'glue';\n";
    let wasm_bytes = [0_u8, 97, 115, 109, 1, 0, 0, 0];
    std::fs::write(&glue, glue_bytes).expect("write marked glue");
    std::fs::write(&wasm, wasm_bytes).expect("write wasm");
    std::fs::write(
        &island,
        r#"
import glueHref from "./fixture-glue.zfb-resource.mjs?url";
import wasmHref from "./fixture-payload.wasm?url";

export default function ResourceIsland() {
  return glueHref + wasmHref;
}
"#,
    )
    .expect("write resource island");

    let bundler = IslandsBundler::new(IslandsBundlerConfig::default().with_working_dir(tmp.path()));
    let cfg = BundleConfig::production()
        .with_zudo_react_build(Some(TEST_BUILD_TOKEN.to_string()))
        .with_outdir(tmp.path().join("dist"))
        .with_minify(false);
    let out = bundler
        .bundle(&[Island::new("ResourceIsland", island)], &cfg)
        .expect("bundle synthetic resources");

    assert_eq!(out.resources.len(), 2, "resources: {:#?}", out.resources);
    let glue_resource = out
        .resources
        .iter()
        .find(|resource| resource.filename.ends_with(".mjs"))
        .expect("marked glue resource");
    let wasm_resource = out
        .resources
        .iter()
        .find(|resource| resource.filename.ends_with(".wasm"))
        .expect("wasm resource");
    for resource in &out.resources {
        assert!(
            resource.filename.starts_with("islands-resource-"),
            "resource must use the locked flat prefix: {}",
            resource.filename
        );
        assert!(
            !resource.filename.contains('/') && !resource.filename.contains('\\'),
            "resource name must be flat: {}",
            resource.filename
        );
    }
    assert_eq!(glue_resource.bytes, glue_bytes);
    assert_eq!(wasm_resource.bytes, wasm_bytes);

    let entry = String::from_utf8(out.bytes).expect("entry is UTF-8 JavaScript");
    assert!(
        entry.contains(&glue_resource.filename) && entry.contains(&wasm_resource.filename),
        "entry must retain both esbuild-generated resource references:\n{entry}"
    );
    assert!(
        entry.contains("./islands-resource-"),
        "resource URLs must stay relative to the entry:\n{entry}"
    );
}

// -----------------------------------------------------------------------------
// Client-script entries (#976) — real-esbuild integration
// -----------------------------------------------------------------------------

/// End-to-end for the client-script path against the real esbuild binary:
/// discover a staged `pages/search-widget.client.ts`, bundle it via
/// `build_production_client_scripts`, and assert the production asset
/// carries the stable URL/relative-path shape with every dynamic import
/// inlined (`--splitting=false` — no chunk shipping in v1).
#[test]
fn client_script_real_esbuild_bundles_discovered_entry() {
    use std::collections::BTreeMap;
    use zfb_islands::{
        build_production_client_scripts_with_workers, discover_client_scripts,
        module_worker_filename, ClientScriptWorkerEntry,
    };

    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();

    // A lazily-imported sibling module proves splitting=false: its body
    // must be INLINED into the single output (no chunk emitted).
    let pages = root.join("pages");
    std::fs::create_dir_all(&pages).expect("mkdir pages");
    std::fs::write(
        pages.join("lazy-part.ts"),
        "export const LAZY_MARKER = \"zfb_client_inline_marker\";\n",
    )
    .expect("write lazy module");
    std::fs::write(
        pages.join("search-widget.client.ts"),
        "const q: string = \"zfb_client_entry_marker\";\n\
         new Worker(new URL('./search.worker.ts', import.meta.url), { type: 'module' });\n\
         import(\"./lazy-part.ts\").then((m) => console.log(q, m.LAZY_MARKER));\n",
    )
    .expect("write client entry");
    let worker_path = pages.join("search.worker.ts");
    std::fs::write(
        &worker_path,
        "self.postMessage('zfb_client_worker_marker');\n",
    )
    .expect("write module worker");

    let (entries, collisions) = discover_client_scripts(root).expect("discovery");
    assert!(collisions.is_empty(), "no collisions: {collisions:?}");
    assert_eq!(entries.len(), 1, "exactly one entry: {entries:?}");
    assert_eq!(entries[0].entry_name, "search-widget");

    // The command-layer preprocessing pass applies this exact locked rewrite
    // before handing the staged sources to the islands crate.
    let entry_source = std::fs::read_to_string(&entries[0].source_path).unwrap();
    let rewrite =
        zfb_build::rewrite_module_worker_urls(&entry_source, &entries[0].source_path, root)
            .expect("rewrite worker URL");
    assert!(rewrite.expanded_source.contains(".js?v="));
    std::fs::write(&entries[0].source_path, rewrite.expanded_source).unwrap();
    let worker_filename = module_worker_filename(root, &worker_path).unwrap();
    let workers = BTreeMap::from([(
        "search-widget".to_string(),
        vec![ClientScriptWorkerEntry {
            filename: worker_filename.clone(),
            source_path: worker_path,
        }],
    )]);

    let bundler = IslandsBundler::new(IslandsBundlerConfig::default().with_working_dir(root));
    let cfg = BundleConfig::production()
        .with_outdir(root.join("dist"))
        .with_minify(false);

    let assets = build_production_client_scripts_with_workers(&bundler, &entries, &workers, &cfg)
        .expect("real esbuild bundle");
    assert_eq!(assets.len(), 1);
    let asset = &assets[0];

    assert_eq!(asset.entry_name, "search-widget");
    assert_eq!(asset.stable_url, "/assets/client/search-widget.js");
    assert_eq!(
        asset.relative_path,
        PathBuf::from("assets/client/search-widget.js")
    );

    let js = String::from_utf8(asset.bytes.clone()).expect("bundle is valid UTF-8");
    assert!(
        js.contains("zfb_client_entry_marker"),
        "entry body missing from bundle:\n{js}"
    );
    assert!(
        js.contains("zfb_client_inline_marker"),
        "dynamic import must be INLINED (splitting=false) — marker missing:\n{js}"
    );
    // TypeScript annotations must be stripped by esbuild's ts loader.
    assert!(
        !js.contains(": string"),
        "TS annotation survived bundling:\n{js}"
    );
    assert!(js.contains(&worker_filename), "worker URL missing:\n{js}");
    assert!(js.contains("?v="), "worker cache query missing:\n{js}");
    assert_eq!(asset.companions.len(), 1);
    assert_eq!(asset.companions[0].filename, worker_filename);
    assert!(
        String::from_utf8_lossy(&asset.companions[0].bytes).contains("zfb_client_worker_marker"),
        "worker bundle marker missing"
    );
}

/// The parent entry is entirely staged. Only the declared worker reaches a
/// first-party file outside the stage, so this catches missing per-worker audit.
#[test]
fn client_script_worker_stage_escape_audit_rejects_dependency() {
    use zfb_islands::ClientScriptWorkerEntry;

    let project = tempfile::tempdir().unwrap();
    let stage = project.path().join("stage");
    let pages = stage.join("pages");
    std::fs::create_dir_all(&pages).unwrap();
    let entry = pages.join("safe.client.ts");
    let worker = pages.join("escape.worker.ts");
    let escaped = project.path().join("outside.ts");
    std::fs::write(&entry, "console.log('staged entry');\n").unwrap();
    std::fs::write(
        &worker,
        "import { value } from '../../outside'; self.postMessage(value);\n",
    )
    .unwrap();
    std::fs::write(&escaped, "export const value = 'outside stage';\n").unwrap();
    let worker_filename = module_worker_filename(&stage, &worker).unwrap();
    let bundler = IslandsBundler::new(
        IslandsBundlerConfig::default()
            .with_working_dir(&stage)
            .with_stage_audit(StageAuditPolicy {
                stage_roots: vec![stage.clone()],
                first_party_root: project.path().to_path_buf(),
            }),
    );
    let error = bundler
        .bundle_client_script_file_with_workers(
            "safe",
            &entry,
            &[ClientScriptWorkerEntry {
                filename: worker_filename,
                source_path: worker.clone(),
            }],
            &BundleConfig::production()
                .with_outdir(stage.join("dist"))
                .with_minify(false),
        )
        .expect_err("declared worker dependency outside stage must be rejected");
    let message = format!("{error:#}");
    assert!(
        message.contains("stage-escape audit failed for client-script module worker"),
        "{message}"
    );
    assert!(message.contains("outside.ts"), "{message}");
    assert!(message.contains("escape.worker.ts"), "{message}");
}

/// Model the command-layer preprocessing stage: config files and rewritten
/// sources/helpers all live under the same shadow root. Both the client entry
/// and worker must discover that physical config and resolve aliases to the
/// shadow copies, never to untouched real-project files.
#[test]
fn client_script_shadow_jobs_resolve_project_tsconfig_aliases() {
    use zfb_islands::{module_worker_filename, ClientScriptWorkerEntry};

    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    std::fs::create_dir_all(root.join("pages")).unwrap();
    std::fs::create_dir_all(root.join("lib")).unwrap();
    std::fs::write(
        root.join("tsconfig.json"),
        r#"{
          "compilerOptions": {
            "baseUrl": ".",
            "paths": { "@client/*": ["lib/*"] }
          }
        }"#,
    )
    .unwrap();
    std::fs::write(
        root.join("lib/entry-helper.ts"),
        "export const entryMarker = 'ZFB_REAL_ENTRY_MUST_NOT_BUNDLE';\n",
    )
    .unwrap();
    std::fs::write(
        root.join("lib/worker-helper.ts"),
        "export const workerMarker = 'ZFB_REAL_WORKER_MUST_NOT_BUNDLE';\n",
    )
    .unwrap();

    let logical_worker = root.join("pages/shadow.worker.ts");
    let worker_filename = module_worker_filename(root, &logical_worker).unwrap();
    let shadow = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(shadow.path().join("pages")).unwrap();
    std::fs::create_dir_all(shadow.path().join("lib")).unwrap();
    std::fs::copy(
        root.join("tsconfig.json"),
        shadow.path().join("tsconfig.json"),
    )
    .unwrap();
    std::fs::write(
        shadow.path().join("lib/entry-helper.ts"),
        "export const entryMarker = 'ZFB_SHADOW_CLIENT_ENTRY_ALIAS';\n",
    )
    .unwrap();
    std::fs::write(
        shadow.path().join("lib/worker-helper.ts"),
        "export const workerMarker = 'ZFB_SHADOW_CLIENT_WORKER_ALIAS';\n",
    )
    .unwrap();
    let staged_entry = shadow.path().join("pages/shadow.client.ts");
    let staged_worker = shadow.path().join("pages/shadow.worker.ts");
    std::fs::write(
        &staged_entry,
        format!(
            "import {{ entryMarker }} from '@client/entry-helper';\n\
             console.log(entryMarker);\n\
             new Worker(new URL('./{worker_filename}?v=fixture', import.meta.url), \
             {{ type: 'module' }});\n"
        ),
    )
    .unwrap();
    std::fs::write(
        &staged_worker,
        "import { workerMarker } from '@client/worker-helper';\n\
         self.postMessage(workerMarker);\n",
    )
    .unwrap();

    let bundler = IslandsBundler::new(
        IslandsBundlerConfig::default().with_working_dir(shadow.path().to_path_buf()),
    );
    let config = BundleConfig::production()
        .with_outdir(root.join("dist"))
        .with_minify(false)
        .with_sourcemap(false);
    let output = bundler
        .bundle_client_script_file_with_workers(
            "shadow",
            &staged_entry,
            &[ClientScriptWorkerEntry {
                filename: worker_filename.clone(),
                source_path: staged_worker,
            }],
            &config,
        )
        .expect("shadow client entry + worker bundle with project tsconfig aliases");

    assert!(
        output.js.contains("ZFB_SHADOW_CLIENT_ENTRY_ALIAS"),
        "staged client entry did not resolve the project alias: {}",
        output.js
    );
    assert!(!output.js.contains("ZFB_REAL_ENTRY_MUST_NOT_BUNDLE"));
    assert!(output.js.contains(&worker_filename), "{}", output.js);
    assert_eq!(output.companions.len(), 1);
    assert_eq!(output.companions[0].filename, worker_filename);
    let worker_js = String::from_utf8_lossy(&output.companions[0].bytes);
    assert!(
        worker_js.contains("ZFB_SHADOW_CLIENT_WORKER_ALIAS"),
        "staged client worker did not resolve the project alias: {worker_js}"
    );
    assert!(!worker_js.contains("ZFB_REAL_WORKER_MUST_NOT_BUNDLE"));
}

// -----------------------------------------------------------------------------
// Terminal `?raw` preprocessing (#1499) — real-esbuild integration
// -----------------------------------------------------------------------------

#[test]
fn islands_shadow_raw_import_bundles_text() {
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    stage_minimal_node_modules(root);
    std::fs::create_dir_all(root.join("components")).unwrap();
    let importer = root.join("components/shader.tsx");
    std::fs::write(
        &importer,
        "\"use client\";\nimport shader from './demo.frag?raw';\n\
         export function Shader() { return shader; }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("components/demo.frag"),
        "ZFB_RAW_ISLAND_MARKER\nline-two\n",
    )
    .unwrap();

    let expansion = zfb_build::raw_import_expand::expand_raw_imports(
        &std::fs::read_to_string(&importer).unwrap(),
        &importer,
        root,
        &|_| false,
    )
    .unwrap();
    let shadow = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(shadow.path().join("components")).unwrap();
    shadow_link(
        &root.join("node_modules"),
        &shadow.path().join("node_modules"),
    );
    let shadow_importer = shadow.path().join("components/shader.tsx");
    std::fs::write(&shadow_importer, expansion.expanded_source).unwrap();
    for module in expansion.generated_modules {
        std::fs::write(
            shadow.path().join("components").join(module.filename),
            module.source,
        )
        .unwrap();
    }

    let bundler =
        IslandsBundler::new(IslandsBundlerConfig::default().with_working_dir(root.to_path_buf()));
    let config = BundleConfig::production()
        .with_zudo_react_build(Some(TEST_BUILD_TOKEN.to_string()))
        .with_outdir(root.join("dist"))
        .with_minify(false)
        .with_preserve_symlinks(true);
    let output = bundler
        .bundle(&[Island::new("Shader", shadow_importer)], &config)
        .expect("raw island bundle");
    let js = String::from_utf8(output.bytes).unwrap();
    assert!(!js.contains("?raw"), "{js}");
    assert!(js.contains("ZFB_RAW_ISLAND_MARKER"), "{js}");
    assert!(js.contains("line-two"), "{js}");
}

#[test]
fn islands_shadow_alias_raw_import_bundles_text() {
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    stage_minimal_node_modules(root);
    std::fs::create_dir_all(root.join("components")).unwrap();
    std::fs::create_dir_all(root.join("src/raw")).unwrap();
    std::fs::write(
        root.join("tsconfig.json"),
        r#"{
          "compilerOptions": {
            "baseUrl": ".",
            "paths": { "@/*": ["src/*"] }
          }
        }"#,
    )
    .unwrap();

    let importer = root.join("components/shader.tsx");
    let raw_target = root.join("src/raw/demo.txt");
    std::fs::write(
        &importer,
        "\"use client\";\nimport shader from '@/raw/demo.txt?raw';\n\
         export function Shader() { return shader; }\n",
    )
    .unwrap();
    std::fs::write(&raw_target, "ZFB_ALIAS_RAW_ISLAND_MARKER\nline-two\n").unwrap();

    let resolver = FsResolver::new().with_project_root(root);
    let (_islands, scan_meta) =
        zfb_islands::scan_islands_with_meta(std::slice::from_ref(&importer), &resolver).unwrap();
    assert_eq!(scan_meta.raw_import_edges_from_islands.len(), 1);
    assert_eq!(
        scan_meta.raw_import_edges_from_islands[0].importer,
        importer.clone()
    );
    assert_eq!(
        scan_meta.raw_import_edges_from_islands[0].target,
        raw_target
    );

    let expansion = zfb_build::raw_import_expand::expand_raw_imports(
        &std::fs::read_to_string(&importer).unwrap(),
        &importer,
        root,
        &|_| false,
    )
    .unwrap();
    let shadow = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(shadow.path().join("components")).unwrap();
    shadow_link(
        &root.join("node_modules"),
        &shadow.path().join("node_modules"),
    );
    let shadow_importer = shadow.path().join("components/shader.tsx");
    std::fs::write(&shadow_importer, expansion.expanded_source).unwrap();
    for module in expansion.generated_modules {
        std::fs::write(
            shadow.path().join("components").join(module.filename),
            module.source,
        )
        .unwrap();
    }

    let bundler =
        IslandsBundler::new(IslandsBundlerConfig::default().with_working_dir(root.to_path_buf()));
    let config = BundleConfig::production()
        .with_zudo_react_build(Some(TEST_BUILD_TOKEN.to_string()))
        .with_outdir(root.join("dist"))
        .with_minify(false)
        .with_preserve_symlinks(true);
    let output = bundler
        .bundle(&[Island::new("Shader", shadow_importer)], &config)
        .expect("aliased raw island bundle");
    let js = String::from_utf8(output.bytes).unwrap();
    assert!(!js.contains("?raw"), "{js}");
    assert!(js.contains("ZFB_ALIAS_RAW_ISLAND_MARKER"), "{js}");
    assert!(js.contains("line-two"), "{js}");
}

#[test]
fn client_script_raw_import_bundles_text() {
    use zfb_islands::{build_production_client_scripts, ClientScriptEntry};

    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    std::fs::create_dir_all(root.join("pages")).unwrap();
    let importer = root.join("pages/raw.client.ts");
    std::fs::write(
        &importer,
        "import text from './message.txt?raw';\nconsole.log(text);\n",
    )
    .unwrap();
    std::fs::write(
        root.join("pages/message.txt"),
        "ZFB_RAW_CLIENT_MARKER\nsecond-line\n",
    )
    .unwrap();
    let expansion = zfb_build::raw_import_expand::expand_raw_imports(
        &std::fs::read_to_string(&importer).unwrap(),
        &importer,
        root,
        &|_| false,
    )
    .unwrap();
    let stage = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(stage.path().join("pages")).unwrap();
    let staged_entry = stage.path().join("pages/raw.client.ts");
    std::fs::write(&staged_entry, expansion.expanded_source).unwrap();
    for module in expansion.generated_modules {
        std::fs::write(
            stage.path().join("pages").join(module.filename),
            module.source,
        )
        .unwrap();
    }

    let bundler = IslandsBundler::new(
        IslandsBundlerConfig::default().with_working_dir(stage.path().to_path_buf()),
    );
    let config = BundleConfig::production()
        .with_outdir(stage.path().join("dist"))
        .with_minify(false);
    let assets = build_production_client_scripts(
        &bundler,
        &[ClientScriptEntry {
            entry_name: "raw".into(),
            source_path: staged_entry,
        }],
        &config,
    )
    .expect("raw client script bundle");
    let js = String::from_utf8(assets[0].bytes.clone()).unwrap();
    assert!(!js.contains("?raw"), "{js}");
    assert!(js.contains("ZFB_RAW_CLIENT_MARKER"), "{js}");
    assert!(js.contains("second-line"), "{js}");
}

// -----------------------------------------------------------------------------
// Module-worker emission (#1501) — real-esbuild integration
// -----------------------------------------------------------------------------

#[test]
fn island_module_worker_emits_contract_companion_and_dev_layout() {
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    stage_minimal_node_modules(root);
    std::fs::create_dir_all(root.join("components")).unwrap();
    std::fs::create_dir_all(root.join("pages")).unwrap();
    std::fs::create_dir_all(root.join("lib")).unwrap();
    std::fs::write(
        root.join("tsconfig.json"),
        r#"{
          "compilerOptions": {
            "baseUrl": ".",
            "paths": { "@worker/*": ["lib/*"] }
          }
        }"#,
    )
    .unwrap();

    let island_path = root.join("components/Search.tsx");
    let worker_path = root.join("pages/search.worker.ts");
    let helper_path = root.join("lib/tokenize.ts");
    let island_source = "'use client';\n\
         export function Search() {\n\
           new Worker(new URL('../pages/search.worker.ts', import.meta.url), { type: 'module' });\n\
           return null;\n\
         }\n";
    std::fs::write(&island_path, island_source).unwrap();
    std::fs::write(
        &worker_path,
        "import { tokenize } from '@worker/tokenize';\n\
         self.postMessage('ZFB_MODULE_WORKER_ENTRY:' + tokenize('ready'));\n",
    )
    .unwrap();
    std::fs::write(
        &helper_path,
        "export const tokenize = (value: string) => 'ZFB_MODULE_WORKER_HELPER_ONE:' + value;\n",
    )
    .unwrap();

    // Mirror the command layer's preprocessing shadow, including the config,
    // alias target, and dependency tree that real staging places beside the
    // rewritten sources. This keeps config discovery and `paths` resolution
    // anchored in the shadow instead of falling back to untouched real files.
    let shadow = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(shadow.path().join("components")).unwrap();
    std::fs::create_dir_all(shadow.path().join("pages")).unwrap();
    std::fs::create_dir_all(shadow.path().join("lib")).unwrap();
    stage_minimal_node_modules(shadow.path());
    std::fs::copy(
        root.join("tsconfig.json"),
        shadow.path().join("tsconfig.json"),
    )
    .unwrap();
    let shadow_island = shadow.path().join("components/Search.tsx");
    let shadow_worker = shadow.path().join("pages/search.worker.ts");
    let shadow_helper = shadow.path().join("lib/tokenize.ts");
    std::fs::copy(&worker_path, &shadow_worker).unwrap();
    std::fs::copy(&helper_path, &shadow_helper).unwrap();

    let worker_filename = module_worker_filename(root, &worker_path).unwrap();
    let rewritten_specifier_prefix = format!("./{worker_filename}?v=");
    let first_rewrite =
        zfb_build::rewrite_module_worker_urls(island_source, &island_path, root).unwrap();
    assert_eq!(first_rewrite.worker_edges.len(), 1);
    assert!(
        first_rewrite
            .expanded_source
            .contains(&rewritten_specifier_prefix),
        "rewritten island source must use the stable worker URL plus graph hash: {}",
        first_rewrite.expanded_source
    );
    std::fs::write(&shadow_island, &first_rewrite.expanded_source).unwrap();

    let dev_assets_root = root.join(".zfb-build/dev-assets");
    let worker_entry = ModuleWorkerBundleEntry::new(root, &worker_path, &shadow_worker).unwrap();
    let bundler = IslandsBundler::new(
        IslandsBundlerConfig::default().with_working_dir(shadow.path().to_path_buf()),
    );
    let config = BundleConfig::dev()
        .with_zudo_react_build(Some(TEST_BUILD_TOKEN.to_string()))
        .with_outdir(&dev_assets_root)
        .with_sourcemap(false)
        .with_module_workers(vec![worker_entry]);
    let first_output = bundler
        .bundle(&[Island::new("Search", &shadow_island)], &config)
        .expect("first island + shadow module-worker bundle with project tsconfig alias");

    // Tick two: editing an alias-resolved helper outside components/src must
    // change both the worker bytes and the parent island's #1500 graph query.
    std::fs::write(
        &helper_path,
        "export const tokenize = (value: string) => 'ZFB_MODULE_WORKER_HELPER_TWO:' + value;\n",
    )
    .unwrap();
    std::fs::copy(&helper_path, &shadow_helper).unwrap();
    let second_rewrite =
        zfb_build::rewrite_module_worker_urls(island_source, &island_path, root).unwrap();
    assert_ne!(
        first_rewrite.expanded_source, second_rewrite.expanded_source,
        "worker dependency edit must update the parent URL ?v= graph query"
    );
    std::fs::write(&shadow_island, &second_rewrite.expanded_source).unwrap();
    let output = bundler
        .bundle(&[Island::new("Search", &shadow_island)], &config)
        .expect("second island + shadow module-worker bundle with project tsconfig alias");

    assert_eq!(
        output.asset_path,
        dev_assets_root.join("assets/islands.js"),
        "dev entry must target the isolated dev-assets root"
    );
    let entry_js = String::from_utf8(output.bytes.clone()).unwrap();
    assert!(
        entry_js.contains(&worker_filename) && entry_js.contains("?v="),
        "bundled islands entry lost the rewritten worker URL: {entry_js}"
    );
    assert!(output.chunks.is_empty(), "fixture has no dynamic import");
    assert_eq!(output.workers.len(), 1);
    assert_eq!(output.workers[0].filename, worker_filename);
    assert!(
        !output.workers[0].filename.contains('/') && !output.workers[0].filename.contains('\\'),
        "worker companion must stay flat"
    );
    let worker_js = String::from_utf8(output.workers[0].bytes.clone()).unwrap();
    assert!(worker_js.contains("ZFB_MODULE_WORKER_ENTRY"), "{worker_js}");
    assert!(
        worker_js.contains("ZFB_MODULE_WORKER_HELPER_TWO"),
        "splitting=false must resolve and inline the project tsconfig alias: {worker_js}"
    );
    assert_ne!(
        first_output.workers[0].bytes, output.workers[0].bytes,
        "worker dependency edit must update emitted companion bytes"
    );

    // Exercise the exact disk layout the dev refresh lifecycle consumes:
    // stable entry and stable worker companion flat beside one another under
    // `.zfb-build/dev-assets/assets/`.
    let assets_dir = output.asset_path.parent().unwrap();
    std::fs::create_dir_all(assets_dir).unwrap();
    std::fs::write(&output.asset_path, &output.bytes).unwrap();
    for worker in &output.workers {
        std::fs::write(assets_dir.join(&worker.filename), &worker.bytes).unwrap();
    }
    assert!(dev_assets_root.join("assets/islands.js").is_file());
    assert!(
        dev_assets_root
            .join("assets")
            .join(&output.workers[0].filename)
            .is_file(),
        "worker must be flat beside islands.js in dev-assets"
    );
}

#[test]
fn module_worker_define_only_change_updates_query_and_emitted_bytes() {
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    stage_minimal_node_modules(root);
    std::fs::create_dir_all(root.join("src")).unwrap();
    let island = root.join("src/Island.tsx");
    let worker = root.join("src/worker.ts");
    let island_source = "'use client'; export function Island() { new Worker(new URL('./worker.ts', import.meta.url), { type: 'module' }); return null; }";
    std::fs::write(&island, island_source).unwrap();
    std::fs::write(&worker, "self.postMessage(__WORKER_DEFINE__);").unwrap();

    let run = |define_value: &str| {
        let define = std::collections::BTreeMap::from([(
            "__WORKER_DEFINE__".to_string(),
            define_value.to_string(),
        )]);
        let context = zfb_build::ModuleWorkerBuildContext::new(
            false,
            &std::collections::BTreeMap::new(),
            &define,
        )
        .with_output_semantics(false, false);
        let rewrite = zfb_build::rewrite_module_worker_urls_with_context(
            island_source,
            &island,
            root,
            &context,
        )
        .unwrap();
        std::fs::write(&island, &rewrite.expanded_source).unwrap();
        let bundler = IslandsBundler::new(
            IslandsBundlerConfig::default().with_working_dir(root.to_path_buf()),
        );
        let worker_entry = ModuleWorkerBundleEntry::new(root, &worker, &worker).unwrap();
        let config = BundleConfig::dev()
            .with_zudo_react_build(Some(TEST_BUILD_TOKEN.to_string()))
            .with_outdir(root.join("dist"))
            .with_sourcemap(false)
            .with_define(define)
            .with_module_workers(vec![worker_entry]);
        let output = bundler
            .bundle(&[Island::new("Island", &island)], &config)
            .unwrap();
        (rewrite.expanded_source, output.workers[0].bytes.clone())
    };

    let first = run("1");
    let second = run("2");
    assert_ne!(first.0, second.0, "define-only edit must change ?v=");
    assert_ne!(
        first.1, second.1,
        "define-only edit must change emitted worker bytes"
    );
    assert!(String::from_utf8(second.1)
        .unwrap()
        .contains("postMessage(2)"));
}

#[test]
fn module_worker_package_config_switch_updates_query_and_emitted_bytes() {
    let project = tempfile::tempdir().unwrap();
    let workspace = project.path();
    let project_dir = workspace.join("project");
    let root = project_dir.as_path();
    stage_minimal_node_modules(root);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(workspace.join("config")).unwrap();
    let package = workspace.join("node_modules/@scope/worker-config");
    std::fs::create_dir_all(&package).unwrap();
    std::fs::write(
        package.join("assignment.json"),
        r#"{"compilerOptions":{"useDefineForClassFields":false}}"#,
    )
    .unwrap();
    std::fs::write(
        package.join("define.json"),
        r#"{"compilerOptions":{"useDefineForClassFields":true}}"#,
    )
    .unwrap();
    std::fs::write(
        workspace.join("config/neutral.json"),
        r#"{"compilerOptions":{"jsx":"automatic"}}"#,
    )
    .unwrap();
    std::fs::write(
        workspace.join("jsconfig.json"),
        r#"{"extends":["@scope/worker-config","./config/neutral.json"]}"#,
    )
    .unwrap();
    let island = root.join("src/Island.tsx");
    let worker = root.join("src/worker.ts");
    let island_source = "'use client'; export function Island() { new Worker(new URL('./worker.ts', import.meta.url), { type: 'module' }); return null; }";
    std::fs::write(&island, island_source).unwrap();
    std::fs::write(
        &worker,
        "class WorkerMessage { value = 'ZFB_CONFIG_CHAIN_WORKER'; } self.postMessage(new WorkerMessage().value);",
    )
    .unwrap();

    let run = |use_define_for_class_fields: bool| {
        let selected = if use_define_for_class_fields {
            "define.json"
        } else {
            "assignment.json"
        };
        std::fs::write(
            package.join("package.json"),
            format!(r#"{{"name":"@scope/worker-config","tsconfig":"{selected}"}}"#),
        )
        .unwrap();
        let context =
            zfb_build::ModuleWorkerBuildContext::default().with_output_semantics(false, false);
        let rewrite = zfb_build::rewrite_module_worker_urls_with_context(
            island_source,
            &island,
            root,
            &context,
        )
        .unwrap();
        std::fs::write(&island, &rewrite.expanded_source).unwrap();
        let bundler = IslandsBundler::new(
            IslandsBundlerConfig::default().with_working_dir(root.to_path_buf()),
        );
        let worker_entry = ModuleWorkerBundleEntry::new(root, &worker, &worker).unwrap();
        let config = BundleConfig::dev()
            .with_zudo_react_build(Some(TEST_BUILD_TOKEN.to_string()))
            .with_outdir(root.join("dist"))
            .with_sourcemap(false)
            .with_module_workers(vec![worker_entry]);
        let output = bundler
            .bundle(&[Island::new("Island", &island)], &config)
            .unwrap();
        (rewrite.expanded_source, output.workers[0].bytes.clone())
    };

    let assignment = run(false);
    let define = run(true);
    assert_ne!(
        assignment.0, define.0,
        "package.json-only config switch must change the worker ?v= query"
    );
    assert_ne!(
        assignment.1, define.1,
        "package.json-only config switch must change emitted worker bytes"
    );
    assert!(String::from_utf8(define.1)
        .unwrap()
        .contains("ZFB_CONFIG_CHAIN_WORKER"));
}

#[test]
fn module_worker_plugin_inputs_update_query_closure_and_emitted_bytes() {
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    stage_minimal_node_modules(root);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("lib")).unwrap();
    let island = root.join("src/Island.tsx");
    let worker = root.join("src/worker.ts");
    let alias_target = root.join("lib/alias.ts");
    let virtual_helper = root.join("virtual-helper.ts");
    let island_source = "'use client'; export function Island() { new Worker(new URL('./worker.ts', import.meta.url), { type: 'module' }); return null; }";
    std::fs::write(&island, island_source).unwrap();
    std::fs::write(
        &worker,
        "import { aliasValue } from 'worker:alias'; import { virtualValue } from 'virtual:worker'; self.postMessage(aliasValue + virtualValue);",
    )
    .unwrap();
    std::fs::write(&virtual_helper, "export const helper = 'H1';").unwrap();

    let run = |alias_value: &str, virtual_suffix: &str| {
        std::fs::write(
            &alias_target,
            format!("export const aliasValue = {alias_value:?};"),
        )
        .unwrap();
        let aliases = vec![(
            "worker:alias".to_string(),
            alias_target.to_string_lossy().into_owned(),
        )];
        let virtuals = vec![(
            "virtual:worker".to_string(),
            format!(
                "import {{ helper }} from './virtual-helper.ts'; export const virtualValue = helper + {virtual_suffix:?};"
            ),
        )];
        let context = zfb_build::ModuleWorkerBuildContext::default()
            .with_plugins(aliases.clone(), virtuals.clone())
            .with_output_semantics(false, false);
        let rewrite = zfb_build::rewrite_module_worker_urls_with_context(
            island_source,
            &island,
            root,
            &context,
        )
        .unwrap();
        std::fs::write(&island, &rewrite.expanded_source).unwrap();
        let bundler = IslandsBundler::new(
            IslandsBundlerConfig::default()
                .with_working_dir(root.to_path_buf())
                .with_alias_entries(aliases)
                .with_virtual_modules(virtuals),
        );
        let config = BundleConfig::dev()
            .with_zudo_react_build(Some(TEST_BUILD_TOKEN.to_string()))
            .with_outdir(root.join("dist"))
            .with_sourcemap(false)
            .with_module_workers(vec![
                ModuleWorkerBundleEntry::new(root, &worker, &worker).unwrap()
            ]);
        let output = bundler
            .bundle(&[Island::new("Island", &island)], &config)
            .unwrap();
        (
            rewrite.expanded_source,
            rewrite.dependencies,
            output.workers[0].bytes.clone(),
        )
    };

    let first = run("A1", "V1");
    assert!(first
        .1
        .iter()
        .any(|dependency| dependency.dependency == alias_target));
    assert!(first
        .1
        .iter()
        .any(|dependency| dependency.dependency == virtual_helper));
    let alias_changed = run("A2", "V1");
    assert_ne!(first.0, alias_changed.0);
    assert_ne!(first.2, alias_changed.2);
    let virtual_changed = run("A2", "V2");
    assert_ne!(alias_changed.0, virtual_changed.0);
    assert_ne!(alias_changed.2, virtual_changed.2);
    let emitted = String::from_utf8(virtual_changed.2).unwrap();
    assert!(emitted.contains("A2"), "{emitted}");
    assert!(emitted.contains("V2"), "{emitted}");
}

// -----------------------------------------------------------------------------
// CSS-import policy (#1395) — real-esbuild integration
//
// Pre-fix, an island importing a `.css` file failed the build: the islands
// esbuild arg set had no `--loader:.css=empty` policy (unlike the SSR
// bundler), so esbuild wrote a sibling CSS output file that
// `read_back_outdir`/`validate_chunk_filename` rejected as "esbuild emitted
// an unexpected output file". These tests pin the fix — plain `.css` and
// `.module.css` imports must both bundle successfully.
// -----------------------------------------------------------------------------

/// Acceptance (#1395): an island importing a plain `.css` file must bundle
/// without error under the `--loader:.css=empty` policy in
/// `build_esbuild_args_with_entry_name`.
#[test]
fn island_css_import_bundles_without_error() {
    let tmp = tempfile::tempdir().expect("tempdir");
    stage_minimal_node_modules(tmp.path());

    std::fs::write(
        tmp.path().join("styles.css"),
        ".zfb_css_import_marker { color: red; }\n",
    )
    .expect("write styles.css");

    let island_src = tmp.path().join("island.tsx");
    std::fs::write(
        &island_src,
        "import \"./styles.css\";\n\
         export default function Island() { return null; }\n",
    )
    .expect("write island");

    let bundler = IslandsBundler::new(IslandsBundlerConfig::default().with_working_dir(tmp.path()));
    let cfg = BundleConfig::production()
        .with_zudo_react_build(Some(TEST_BUILD_TOKEN.to_string()))
        .with_outdir(tmp.path().join("dist"))
        .with_minify(false);

    let out = bundler
        .bundle(&[Island::new("Island", island_src)], &cfg)
        .expect(
            "island importing a plain .css file must bundle successfully under \
             the --loader:.css=empty policy (issue #1395)",
        );

    // Bundler carries bytes in memory — no disk write.
    assert!(!out.asset_path.exists(), "bundler must not write to disk");
    assert!(!out.bytes.is_empty(), "entry bytes must be non-empty");
    assert!(
        out.chunks.is_empty(),
        "no dynamic import in this fixture — zero chunks expected: {:?}",
        out.chunks.iter().map(|c| &c.filename).collect::<Vec<_>>()
    );

    // `--loader:.css=empty` must have neutralised the CSS bytes — no raw
    // CSS text leaks into the JS entry.
    let entry = String::from_utf8(out.bytes).expect("entry bytes are valid UTF-8");
    assert!(
        !entry.contains("zfb_css_import_marker"),
        "raw CSS bytes leaked into the islands JS bundle:\n{entry}"
    );
}

/// Acceptance (#1395): an island importing a `.module.css` file must also
/// bundle without error. Client-side CSS-modules class maps are OUT of
/// scope for this bundle (see the `esbuild.rs` module doc's "CSS-import
/// policy" section, and #1404/#1406) — `--loader:.css=empty` also matches
/// `.module.css` (no more specific rule is registered for the islands
/// bundle), so the imported default resolves to an empty object rather
/// than a scoped class-name map. This test only pins "does not fail the
/// build"; it deliberately does not assert a class-name map.
#[test]
fn island_module_css_import_bundles_without_error() {
    let tmp = tempfile::tempdir().expect("tempdir");
    stage_minimal_node_modules(tmp.path());

    std::fs::write(
        tmp.path().join("x.module.css"),
        ".zfb_module_css_marker { color: blue; }\n",
    )
    .expect("write x.module.css");

    let island_src = tmp.path().join("island.tsx");
    std::fs::write(
        &island_src,
        "import styles from \"./x.module.css\";\n\
         export default function Island() { return styles; }\n",
    )
    .expect("write island");

    let bundler = IslandsBundler::new(IslandsBundlerConfig::default().with_working_dir(tmp.path()));
    let cfg = BundleConfig::production()
        .with_zudo_react_build(Some(TEST_BUILD_TOKEN.to_string()))
        .with_outdir(tmp.path().join("dist"))
        .with_minify(false);

    let out = bundler
        .bundle(&[Island::new("Island", island_src)], &cfg)
        .expect(
            "island importing a .module.css file must bundle successfully under \
             the --loader:.css=empty policy (issue #1395); a scoped class-name \
             map is out of scope, see #1404/#1406",
        );

    // Bundler carries bytes in memory — no disk write.
    assert!(!out.asset_path.exists(), "bundler must not write to disk");
    assert!(!out.bytes.is_empty(), "entry bytes must be non-empty");
    assert!(
        out.chunks.is_empty(),
        "no dynamic import in this fixture — zero chunks expected: {:?}",
        out.chunks.iter().map(|c| &c.filename).collect::<Vec<_>>()
    );

    let entry = String::from_utf8(out.bytes).expect("entry bytes are valid UTF-8");
    assert!(
        !entry.contains("zfb_module_css_marker"),
        "raw CSS bytes leaked into the islands JS bundle:\n{entry}"
    );
}

// -----------------------------------------------------------------------------
// Sub-task 3 — manifest emission (acceptance)
//
// The 2-island fixture under `fixtures/two-islands/` is the smallest realistic
// project we can scan: one page imports two distinct `"use client"` modules,
// each exporting a single component. The manifest must surface both with the
// resolved tsx paths.
// -----------------------------------------------------------------------------

fn fixture_root(name: &str) -> PathBuf {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    crate_dir.join("fixtures").join(name)
}

/// Regression for issue #122 / #117 — pnpm-workspace consumer shape.
///
/// Reproduces the bug where production builds of a pnpm-workspace
/// consumer ship `data-zfb-island` markers but no client runtime: the
/// scanner used to short-circuit on bare specifiers and `FsResolver`
/// returned `None` for them, so workspace packages whose source `.tsx`
/// carried `"use client"` never made it into the islands set.
///
/// The fixture lays out a consumer with:
///
/// - `pages/home.tsx` importing `@takazudo/zfb-blog-islands` by its
///   scoped bare name.
/// - `workspace/zfb-blog-islands/package.json` with a
///   `"source": "src/index.tsx"` field (the convention pnpm-workspace
///   TypeScript packages use for un-built sources).
/// - `workspace/zfb-blog-islands/src/index.tsx` carrying
///   `"use client"` and exporting two components.
/// - `node_modules/@takazudo/zfb-blog-islands` is set up by the test
///   as a symlink to the workspace package — the codex-review fix on
///   PR #125 narrowed the bare-specifier probe to symlink-shaped
///   `node_modules/<pkg>` entries (i.e. workspace packages), so this
///   regression test mirrors what pnpm produces on disk.
///
/// `scan_islands` against this fixture must yield two islands —
/// `Counter` and `ThemeToggle` — each pointing at the workspace
/// package's source file.
#[cfg(unix)]
#[test]
fn pnpm_workspace_consumer_fixture_yields_workspace_package_islands() {
    let root = fixture_root("pnpm-workspace-consumer");
    // Set up the workspace symlinks pnpm would maintain at install time.
    // We do this in the test (not as checked-in symlinks) because
    // checked-in symlinks travel poorly across OSes / git settings.
    let pkg = root.join("workspace/zfb-blog-islands");
    let scope_dir = root.join("node_modules/@takazudo");
    let pkg_link = scope_dir.join("zfb-blog-islands");
    std::fs::create_dir_all(&scope_dir).expect("create node_modules scope dir");
    // Leftover from a prior run? Remove and re-create.
    let _ = std::fs::remove_file(&pkg_link);
    let _ = std::fs::remove_dir_all(&pkg_link);
    std::os::unix::fs::symlink(&pkg, &pkg_link).expect("symlink workspace pkg into node_modules");

    // Issue #1703, Guard (a): the island's own source imports a SECOND
    // workspace sibling (`@takazudo/zfb-blog-shared`) by its bare package
    // name — set up its symlink the same way.
    let shared_pkg = root.join("workspace/zfb-blog-shared");
    let shared_link = scope_dir.join("zfb-blog-shared");
    let _ = std::fs::remove_file(&shared_link);
    let _ = std::fs::remove_dir_all(&shared_link);
    std::os::unix::fs::symlink(&shared_pkg, &shared_link)
        .expect("symlink shared workspace pkg into node_modules");

    let pages = vec![root.join("pages/home.tsx")];
    let resolver = FsResolver::new();
    let (islands, meta) = scan_islands_with_meta(&pages, &resolver).expect("scan");

    let names: Vec<String> = islands.iter().map(|i| i.component_name.clone()).collect();
    assert_eq!(
        names,
        vec!["Counter".to_string(), "ThemeToggle".to_string()],
        "expected exactly Counter + ThemeToggle from workspace package; got {islands:?}",
    );

    // Both islands must point at the same workspace-package source file
    // — proves the scanner walked node_modules and read package.json's
    // `source` field rather than picking up a stray copy somewhere else.
    let expected = pkg
        .join("src/index.tsx")
        .canonicalize()
        .expect("canonicalize workspace island source");
    for island in &islands {
        assert_eq!(island.source_path, expected, "got: {island:?}");
    }

    // Issue #1703, Guard (a): the island's own bare package-name import of
    // its workspace sibling must surface as a `WorkspacePackageImportEdge`
    // — the signal `materialise_islands_shadow_with_worker_context` /
    // `stage_client_script_preprocessing_with_worker_context` in
    // `crates/zfb/src/commands/build.rs` hard-error on once staging is
    // active for the closure.
    let expected_shared_dir = shared_pkg
        .canonicalize()
        .expect("canonicalize shared workspace package dir");
    assert_eq!(
        meta.workspace_package_edges_from_islands,
        vec![WorkspacePackageImportEdge {
            importer: expected,
            specifier: "@takazudo/zfb-blog-shared".to_string(),
            package_dir: expected_shared_dir,
        }],
        "got: {:?}",
        meta.workspace_package_edges_from_islands
    );
}

/// Issue #1731 / #2161: an `npm link` / `file:` dependency's
/// `node_modules/<pkg>` symlink points at a package living in a WHOLLY
/// SEPARATE directory tree — not inside the consuming project, and not a
/// pnpm-workspace sibling of it. That's structurally indistinguishable from
/// a genuine workspace sibling to `FsResolver::workspace_package_root`'s own
/// heuristic (a symlink whose canonical target carries no `node_modules`
/// segment — see `is_workspace_package`'s doc comment); the fix is to filter
/// by `first_party_root` at the scanner's edge-insertion sites instead.
///
/// Unscoped (`scan_islands_with_meta`, `first_party_root: None`) still
/// records the edge — a sanity check that this fixture genuinely trips the
/// workspace-package probe and isn't accidentally missing it some other
/// way. Scoped to the project's own root via
/// `scan_islands_with_meta_and_first_party_root`, the edge must be absent.
#[cfg(unix)]
#[test]
fn workspace_package_edge_outside_first_party_root_is_filtered_from_real_fs_scan() {
    let project_tmp = tempfile::tempdir().expect("tempdir");
    let project = project_tmp.path();
    std::fs::create_dir_all(project.join("pages")).unwrap();
    std::fs::create_dir_all(project.join("components")).unwrap();

    // A package living entirely outside the project — the shape `npm
    // link` / a `file:` dependency produces on disk.
    let external_tmp = tempfile::tempdir().expect("tempdir");
    let external_pkg = external_tmp.path().join("linked-pkg");
    std::fs::create_dir_all(&external_pkg).unwrap();
    std::fs::write(
        external_pkg.join("package.json"),
        r#"{"name":"@acme/linked","main":"index.js"}"#,
    )
    .unwrap();
    std::fs::write(external_pkg.join("index.js"), "export const helper = 1;\n").unwrap();
    let scope_dir = project.join("node_modules/@acme");
    std::fs::create_dir_all(&scope_dir).unwrap();
    std::os::unix::fs::symlink(&external_pkg, scope_dir.join("linked")).unwrap();

    std::fs::write(
        project.join("pages/home.tsx"),
        r#"import { Demo } from "../components/demo";
           export default function Home() { return <Demo/>; }"#,
    )
    .unwrap();
    std::fs::write(
        project.join("components/demo.tsx"),
        r#""use client";
           import { helper } from "@acme/linked";
           export function Demo() { return helper; }"#,
    )
    .unwrap();

    let pages = vec![project.join("pages/home.tsx")];
    let resolver = FsResolver::new();

    let (_islands, unscoped_meta) = scan_islands_with_meta(&pages, &resolver).expect("scan");
    assert_eq!(
        unscoped_meta.workspace_package_edges_from_islands.len(),
        1,
        "sanity check: the fixture must trip the workspace-package probe when unscoped \
         (first_party_root: None): {:?}",
        unscoped_meta.workspace_package_edges_from_islands
    );

    let (_islands, scoped_meta) =
        scan_islands_with_meta_and_first_party_root(&pages, &resolver, Some(project))
            .expect("scan");
    assert!(
        scoped_meta.workspace_package_edges_from_islands.is_empty(),
        "an npm-link/file: dependency outside first_party_root must not be recorded as a \
         workspace-package edge: {:?}",
        scoped_meta.workspace_package_edges_from_islands
    );
}

/// Positive-control companion to the test above: a genuine pnpm-workspace
/// sibling — physically INSIDE the workspace root that's passed as
/// `first_party_root` — must still produce its edge once scoping is active.
/// Proves the filter targets the first-party BOUNDARY, not "every
/// `node_modules` symlink".
#[cfg(unix)]
#[test]
fn workspace_package_edge_inside_first_party_root_is_kept_by_real_fs_scan() {
    let workspace_tmp = tempfile::tempdir().expect("tempdir");
    let workspace_root = workspace_tmp.path();
    let host = workspace_root.join("packages/host");
    let sibling = workspace_root.join("packages/shared");
    std::fs::create_dir_all(host.join("pages")).unwrap();
    std::fs::create_dir_all(host.join("components")).unwrap();
    std::fs::create_dir_all(&sibling).unwrap();
    std::fs::write(
        sibling.join("package.json"),
        r#"{"name":"@acme/shared","main":"index.js"}"#,
    )
    .unwrap();
    std::fs::write(sibling.join("index.js"), "export const helper = 1;\n").unwrap();

    let scope_dir = host.join("node_modules/@acme");
    std::fs::create_dir_all(&scope_dir).unwrap();
    std::os::unix::fs::symlink(&sibling, scope_dir.join("shared")).unwrap();

    std::fs::write(
        host.join("pages/home.tsx"),
        r#"import { Demo } from "../components/demo";
           export default function Home() { return <Demo/>; }"#,
    )
    .unwrap();
    std::fs::write(
        host.join("components/demo.tsx"),
        r#""use client";
           import { helper } from "@acme/shared";
           export function Demo() { return helper; }"#,
    )
    .unwrap();

    let pages = vec![host.join("pages/home.tsx")];
    let resolver = FsResolver::new();
    let (_islands, meta) =
        scan_islands_with_meta_and_first_party_root(&pages, &resolver, Some(workspace_root))
            .expect("scan");

    let expected_importer = host
        .join("components/demo.tsx")
        .canonicalize()
        .expect("canonicalize importer");
    let expected_package_dir = sibling
        .canonicalize()
        .expect("canonicalize sibling package dir");
    assert_eq!(
        meta.workspace_package_edges_from_islands,
        vec![WorkspacePackageImportEdge {
            importer: expected_importer,
            specifier: "@acme/shared".to_string(),
            package_dir: expected_package_dir,
        }],
        "got: {:?}",
        meta.workspace_package_edges_from_islands
    );
}

#[test]
fn two_islands_fixture_yields_two_entry_manifest() {
    let root = fixture_root("two-islands");
    let pages = vec![root.join("pages/home.tsx")];
    let resolver = FsResolver::new();
    let islands = scan_islands(&pages, &resolver).expect("scan");
    assert_eq!(islands.len(), 2, "got: {islands:?}");

    // FsResolver canonicalises (e.g. `/var` → `/private/var` on macOS).
    // Use the canonical form of the fixture root so `relative_to` can
    // strip the prefix cleanly on every host OS.
    let root = root.canonicalize().expect("canonicalize fixture root");

    // Build the manifest, rebased to the fixture root so paths are
    // portable across machines.
    let manifest = Manifest::from_islands(&islands).relative_to(&root);
    let counter = manifest.get("Counter").expect("Counter present");
    let theme = manifest.get("ThemeToggle").expect("ThemeToggle present");
    assert_eq!(
        counter,
        Path::new("components/counter.tsx"),
        "counter path must be relative to fixture root"
    );
    assert_eq!(
        theme,
        Path::new("components/theme-toggle.tsx"),
        "theme-toggle path must be relative to fixture root"
    );
    // No collisions for distinct component names.
    assert!(manifest.collisions().is_empty());

    // Spot-check the JSON wire format. (Use the canonical root as well.)
    let json = manifest_json(&islands, Some(root.as_path()));
    assert!(json.contains("\"Counter\""));
    assert!(json.contains("\"ThemeToggle\""));
    assert!(json.contains("\"components/counter.tsx\""));
    assert!(json.contains("\"components/theme-toggle.tsx\""));
    // Counter sorts before ThemeToggle alphabetically.
    let cpos = json.find("\"Counter\"").unwrap();
    let tpos = json.find("\"ThemeToggle\"").unwrap();
    assert!(cpos < tpos, "json keys must be sorted: {json}");
}

// ---------------------------------------------------------------------------
// Islands shadow: `import.meta.glob` in an island bundles + executes (#1404)
// ---------------------------------------------------------------------------
//
// These prove the ESBUILD half of the #1385 pt.1 fix (the shadow-tree
// materialisation half lives in `crates/zfb/src/commands/build.rs` and is
// unit-tested there without a binary). The test constructs the shadow tree
// by hand — exactly the shape `materialise_islands_shadow` produces: plain
// island files symlinked, the `import.meta.glob` data module written as a
// REAL expanded copy, `node_modules` symlinked whole — and drives the real
// bundler against it with `--preserve-symlinks`. This is the L3
// "execute-the-artifact" doctrine: string-equality proves the macro was
// removed, and running the bundle under node proves it evaluates (the #1385
// crash was `import.meta.glob` being `undefined` at module-init).

/// Link `from` into the shadow. Directories use a Unix symlink or a Windows
/// junction; files use a real symlink so `--preserve-symlinks` stays load-bearing.
fn shadow_link(from: &Path, to: &Path) {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(from, to).expect("symlink");
    }
    #[cfg(windows)]
    {
        if from.is_dir() {
            zfb_types::directory_link::create(from, to).unwrap_or_else(|e| {
                panic!("directory link {} -> {}: {e}", to.display(), from.display())
            });
        } else {
            std::os::windows::fs::symlink_file(from, to).unwrap_or_else(|e| {
                panic!("file symlink {} -> {}: {e}", to.display(), from.display())
            });
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        std::fs::copy(from, to).map(|_| ()).expect("copy fallback");
    }
}

/// Build a real project tree + a hand-materialised shadow of it under a fresh
/// tempdir, returning `(project_tempdir, shadow_tempdir, shadow_island_path)`.
/// The glob data module is written EXPANDED in the shadow (mirroring
/// `zfb_build::glob_expand::expand_import_meta_glob`'s output); the raw macro
/// stays only in the real project tree.
fn stage_glob_island_shadow() -> (tempfile::TempDir, tempfile::TempDir, PathBuf) {
    let proj = tempfile::tempdir().expect("proj tempdir");
    let proj_root = proj.path();
    stage_minimal_node_modules(proj_root);
    std::fs::create_dir_all(proj_root.join("components/widgets")).unwrap();
    // Island file (plain — no glob) importing the glob data module + a widget.
    std::fs::write(
        proj_root.join("components/gallery.tsx"),
        "\"use client\";\n\
         import { widgets } from \"./gallery-data\";\n\
         export function Gallery() { return Object.keys(widgets).length; }\n",
    )
    .unwrap();
    // REAL glob data module (raw macro — what the user wrote).
    std::fs::write(
        proj_root.join("components/gallery-data.tsx"),
        "export const widgets = import.meta.glob('./widgets/*.tsx', { eager: true });\n",
    )
    .unwrap();
    std::fs::write(
        proj_root.join("components/widgets/a.tsx"),
        "export const a = 1;\n",
    )
    .unwrap();
    std::fs::write(
        proj_root.join("components/widgets/b.tsx"),
        "export const b = 2;\n",
    )
    .unwrap();

    // Hand-materialised shadow.
    let shadow = tempfile::tempdir().expect("shadow tempdir");
    let shadow_root = shadow.path();
    std::fs::create_dir_all(shadow_root.join("components/widgets")).unwrap();
    shadow_link(
        &proj_root.join("node_modules"),
        &shadow_root.join("node_modules"),
    );
    shadow_link(
        &proj_root.join("components/gallery.tsx"),
        &shadow_root.join("components/gallery.tsx"),
    );
    shadow_link(
        &proj_root.join("components/widgets/a.tsx"),
        &shadow_root.join("components/widgets/a.tsx"),
    );
    shadow_link(
        &proj_root.join("components/widgets/b.tsx"),
        &shadow_root.join("components/widgets/b.tsx"),
    );
    // EXPANDED glob module as a REAL file (mirrors expand_import_meta_glob).
    std::fs::write(
        shadow_root.join("components/gallery-data.tsx"),
        "import * as __glob_0 from \"./widgets/a.tsx\";\n\
         import * as __glob_1 from \"./widgets/b.tsx\";\n\
         export const widgets = {\n\
         \x20 \"./widgets/a.tsx\": __glob_0,\n\
         \x20 \"./widgets/b.tsx\": __glob_1\n\
         };\n",
    )
    .unwrap();

    let shadow_island = shadow_root.join("components/gallery.tsx");
    (proj, shadow, shadow_island)
}

#[test]
fn islands_shadow_expands_glob_and_executes() {
    let (proj, _shadow, shadow_island) = stage_glob_island_shadow();
    let proj_root = proj.path();
    let out_dir = tempfile::tempdir().expect("outdir");

    let bundler = IslandsBundler::new(
        // working_dir = the REAL project root (entry temp file + entry's own
        // bare imports resolve against the real node_modules); the island's
        // source_path points into the shadow, so its transitive imports
        // resolve through the shadow under --preserve-symlinks.
        IslandsBundlerConfig::default().with_working_dir(proj_root.to_path_buf()),
    );
    let bundle_cfg = BundleConfig::production()
        .with_zudo_react_build(Some(TEST_BUILD_TOKEN.to_string()))
        .with_outdir(out_dir.path())
        .with_minify(false)
        .with_preserve_symlinks(true);
    let out = bundler
        .bundle(
            &[Island::new("Gallery", shadow_island.clone())],
            &bundle_cfg,
        )
        .expect("glob island must bundle via the shadow");
    let js = String::from_utf8(out.bytes).expect("bundle is utf-8");

    // The raw Vite macro must be GONE — the shadow's expanded copy won.
    assert!(
        !js.contains("import.meta.glob("),
        "bundle still contains the raw import.meta.glob macro:\n{js}"
    );
    assert!(
        js.contains("Gallery"),
        "island component must survive tree-shaking into the bundle:\n{js}"
    );

    // Execute-the-artifact: the bundle must EVALUATE without throwing. If the
    // macro had leaked (see the load-bearing test below), module-init would
    // throw `TypeError: import.meta.glob is not a function`.
    if node_available() {
        let script_dir = tempfile::tempdir().expect("script dir");
        let bundle_path = script_dir.path().join("bundle.mjs");
        std::fs::write(&bundle_path, js.as_bytes()).unwrap();
        let runner = script_dir.path().join("run.mjs");
        std::fs::write(
            &runner,
            "globalThis.document = { querySelectorAll: () => [], addEventListener: () => {} };\n\
             globalThis.window = globalThis;\n\
             await import(\"./bundle.mjs\");\n\
             console.log(\"ZFB_OK\");\n",
        )
        .unwrap();
        let output = std::process::Command::new("node")
            .arg(&runner)
            .output()
            .expect("spawn node");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stdout.contains("ZFB_OK"),
            "bundle failed to execute under node — glob likely unexpanded.\n\
             status={:?}\nstdout={stdout}\nstderr={stderr}",
            output.status
        );
    } else {
        eprintln!("[islands_shadow] node not on PATH; skipped the execute-the-artifact step.");
    }
}

#[test]
fn islands_shadow_preserve_symlinks_is_load_bearing() {
    // Same shadow, but bundled WITHOUT --preserve-symlinks: esbuild
    // canonicalises the symlinked island file back to the REAL project tree
    // and resolves `./gallery-data` to the RAW (un-expanded) module — so the
    // macro leaks back into the bundle. This pins WHY the flag is required.
    let (proj, _shadow, shadow_island) = stage_glob_island_shadow();
    let out_dir = tempfile::tempdir().expect("outdir");
    let bundler = IslandsBundler::new(
        IslandsBundlerConfig::default().with_working_dir(proj.path().to_path_buf()),
    );
    let bundle_cfg = BundleConfig::production()
        .with_zudo_react_build(Some(TEST_BUILD_TOKEN.to_string()))
        .with_outdir(out_dir.path())
        .with_minify(false)
        .with_preserve_symlinks(false);
    let out = bundler
        .bundle(&[Island::new("Gallery", shadow_island)], &bundle_cfg)
        .expect("bundle (no preserve-symlinks)");
    let js = String::from_utf8(out.bytes).expect("utf-8");
    assert!(
        js.contains("import.meta.glob("),
        "without --preserve-symlinks the raw macro MUST leak (proving the flag is \
         load-bearing); got a bundle without it:\n{js}"
    );
}

/// `true` when a `node` binary is on PATH (for the execute-the-artifact step).
fn node_available() -> bool {
    std::process::Command::new("node")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

// -----------------------------------------------------------------------------
// In-project entry temp-file hygiene (#1970, fixed in #1976) — real-esbuild
// -----------------------------------------------------------------------------

/// Acceptance test for issue #1970: after a successful shared bundle the
/// project root must carry no `.zfb-esbuild-entry-*.tsx`, including one
/// stranded by an earlier process killed mid-bundle.
///
/// The stranded file is aged past `ORPHANED_ENTRY_GRACE` because the sweep
/// deliberately spares recent entries — a concurrent `zfb dev` in the same
/// project root may still be feeding one to esbuild (that half of the contract
/// is pinned by the unit tests in `src/esbuild.rs`).
#[test]
fn working_dir_is_clean_after_multi_entry_bundle() {
    let project = tempfile::tempdir().expect("tempdir");
    let root = project.path();
    stage_minimal_node_modules(root);
    std::fs::create_dir_all(root.join("components")).unwrap();

    let alpha = root.join("components/Alpha.tsx");
    let beta = root.join("components/Beta.tsx");
    std::fs::write(&alpha, "export default function Alpha() { return null; }\n").unwrap();
    std::fs::write(&beta, "export default function Beta() { return null; }\n").unwrap();

    // A previous `zfb dev` / `zfb build` killed mid-bundle: its NamedTempFile
    // Drop never ran, so the entry is still sitting in the project root.
    let stranded = root.join(".zfb-esbuild-entry-plnMVZ.tsx");
    std::fs::write(&stranded, "// Generated by zfb-islands\n").unwrap();
    let aged = std::fs::OpenOptions::new()
        .write(true)
        .open(&stranded)
        .unwrap();
    aged.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(24 * 60 * 60))
        .unwrap();

    let out_dir = tempfile::tempdir().expect("outdir");
    let bundler =
        IslandsBundler::new(IslandsBundlerConfig::default().with_working_dir(root.to_path_buf()));
    let bundle_cfg = BundleConfig::production()
        .with_zudo_react_build(Some(TEST_BUILD_TOKEN.to_string()))
        .with_outdir(out_dir.path());
    let islands = [
        Island::new("Alpha", alpha.clone()),
        Island::new("Beta", beta.clone()),
    ];

    let shared = bundler
        .bundle(&islands, &bundle_cfg)
        .expect("shared bundle");
    assert!(!shared.bytes.is_empty());

    let leftovers: Vec<String> = std::fs::read_dir(root)
        .expect("read project root")
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".zfb-esbuild-entry-"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "a successful multi-entry bundle must leave no synthesized entry files \
         in the project root; found {leftovers:?}"
    );
}

/// Every `(prefix, suffix)` pair recognized by `zfb-islands`'
/// `sweep_orphaned_in_project_temp_files` (issue #2109, generalizing #1976's
/// entry-only sweep). Kept as a literal mirror of that crate's private
/// `IN_PROJECT_TEMP_CLASSES` table rather than an import, matching the
/// existing convention in this file (`working_dir_is_clean_after_multi_entry_bundle`
/// above already hardcodes the entry class's own prefix/suffix as literals for
/// the same reason: none of these constants are `pub`).
fn recognized_in_project_temp_classes() -> [(&'static str, &'static str); 4] {
    [
        (".zfb-esbuild-entry-", ".tsx"),
        (".zfb-islands-tsconfig-", ".json"),
        (".zfb-worker-tsconfig-", ".json"),
        (
            zfb_plugin_resolver::VIRTUAL_MODULE_TEMP_PREFIX,
            zfb_plugin_resolver::VIRTUAL_MODULE_TEMP_SUFFIX,
        ),
    ]
}

/// Strand a stale, unlocked file of one recognized temp-file class directly
/// in `root`, aged past the sweep's grace window — mirroring
/// `working_dir_is_clean_after_multi_entry_bundle`'s own stranding of
/// `.zfb-esbuild-entry-plnMVZ.tsx` above, generalized to any of the four
/// classes.
fn strand_stale_temp_file(root: &Path, name: &str, contents: &str) {
    let path = root.join(name);
    std::fs::write(&path, contents).unwrap();
    let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(24 * 60 * 60))
        .unwrap();
}

/// Collect every file in `root` whose name matches a recognized in-project
/// temp-file class, regardless of which class it is.
fn recognized_temp_leftovers(root: &Path) -> Vec<String> {
    let classes = recognized_in_project_temp_classes();
    std::fs::read_dir(root)
        .expect("read project root")
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| {
            classes
                .iter()
                .any(|(prefix, suffix)| name.starts_with(prefix) && name.ends_with(suffix))
        })
        .collect()
}

/// Issue #2111 (Temp Sweeper epic #2106, Wave 3 — the epic's final confirm
/// sub), Scenario A: a real-esbuild fixture that actually registers a
/// plugin alias, a virtual module, AND a module worker together — none of
/// which `working_dir_is_clean_after_multi_entry_bundle` above exercises,
/// so the three classes #2109 generalized the sweep to cover
/// (`.zfb-islands-tsconfig-*.json`, `.zfb-worker-tsconfig-*.json`,
/// `.zfb-virtual-*.mjs`) were never proven end-to-end against real esbuild
/// until now.
///
/// One `bundle()` call with `module_workers` set exercises all four classes
/// in a single subprocess pass: the shared islands entry allocates the
/// entry-tsconfig pair (`build_plugin_tsconfig("islands", ...)` ->
/// `.zfb-islands-tsconfig-*.json`) because `alias_entries`/`virtual_modules`
/// are non-empty, the module-worker job allocates its own
/// `.zfb-worker-tsconfig-*.json` via the same `build_job_resolver_inputs`
/// helper `bundle_client_script_file_with_workers` uses (see Scenario B
/// below), and the virtual module's source materializes to a
/// `.zfb-virtual-*.mjs` file via `zfb_plugin_resolver::build_resolver_inputs`.
#[test]
fn all_four_temp_classes_are_reaped_with_plugin_alias_virtual_module_and_worker() {
    let project = tempfile::tempdir().expect("tempdir");
    let root = project.path();
    stage_minimal_node_modules(root);
    std::fs::create_dir_all(root.join("components")).unwrap();
    std::fs::create_dir_all(root.join("lib")).unwrap();
    std::fs::create_dir_all(root.join("pages")).unwrap();

    let helper_path = root.join("lib/helper.ts");
    std::fs::write(
        &helper_path,
        "export const helperMarker = 'ZFB_ALIAS_HELPER_MARKER';\n",
    )
    .unwrap();

    let worker_path = root.join("pages/search.worker.ts");
    std::fs::write(
        &worker_path,
        "import { helperMarker } from '@alias/helper';\n\
         self.postMessage('ZFB_MODULE_WORKER_MARKER:' + helperMarker);\n",
    )
    .unwrap();

    let island_path = root.join("components/Alpha.tsx");
    std::fs::write(
        &island_path,
        "import { helperMarker } from '@alias/helper';\n\
         import { virtualMarker } from 'virtual:data';\n\
         export default function Alpha() {\n\
           new Worker(new URL('../pages/search.worker.ts', import.meta.url), \
           { type: 'module' });\n\
           return helperMarker + virtualMarker;\n\
         }\n",
    )
    .unwrap();

    // Pre-strand a stale, unlocked file of each of the four recognized
    // temp-file classes before the build runs (issue #1976's entry-class
    // fixture above, extended to the three classes #2109 generalized the
    // sweep to cover).
    strand_stale_temp_file(
        root,
        ".zfb-esbuild-entry-plnMVZ.tsx",
        "// Generated by zfb-islands\n",
    );
    strand_stale_temp_file(root, ".zfb-islands-tsconfig-stAle1.json", "{}");
    strand_stale_temp_file(root, ".zfb-worker-tsconfig-stAle2.json", "{}");
    strand_stale_temp_file(
        root,
        &format!(
            "{}stAle3{}",
            zfb_plugin_resolver::VIRTUAL_MODULE_TEMP_PREFIX,
            zfb_plugin_resolver::VIRTUAL_MODULE_TEMP_SUFFIX
        ),
        "export default {};\n",
    );

    let worker_entry = ModuleWorkerBundleEntry::new(root, &worker_path, &worker_path).unwrap();
    let out_dir = tempfile::tempdir().expect("outdir");
    let bundler = IslandsBundler::new(
        IslandsBundlerConfig::default()
            .with_working_dir(root.to_path_buf())
            .with_alias_entries(vec![(
                "@alias/helper".to_string(),
                helper_path.to_string_lossy().into_owned(),
            )])
            .with_virtual_modules(vec![(
                "virtual:data".to_string(),
                "export const virtualMarker = 'ZFB_VIRTUAL_MODULE_MARKER';\n".to_string(),
            )]),
    );
    let bundle_cfg = BundleConfig::production()
        .with_zudo_react_build(Some(TEST_BUILD_TOKEN.to_string()))
        .with_outdir(out_dir.path())
        .with_module_workers(vec![worker_entry]);
    let islands = [Island::new("Alpha", island_path.clone())];

    let output = bundler
        .bundle(&islands, &bundle_cfg)
        .expect("bundle with plugin alias, virtual module, and module worker");
    assert!(!output.bytes.is_empty());
    assert_eq!(output.workers.len(), 1);
    let worker_js = String::from_utf8_lossy(&output.workers[0].bytes);
    assert!(
        worker_js.contains("ZFB_ALIAS_HELPER_MARKER"),
        "module worker did not resolve the plugin alias: {worker_js}"
    );

    let leftovers = recognized_temp_leftovers(root);
    assert!(
        leftovers.is_empty(),
        "a successful bundle registering a plugin alias, virtual module, and module \
         worker must leave no recognized in-project temp-file class behind, and must \
         reap every pre-stranded stale file of each class; found {leftovers:?}"
    );
}

/// Issue #2111, Scenario B: a dedicated client-script-only proof. Extending
/// Scenario A's fixture is NOT sufficient to prove #2109's fix — Scenario-A-
/// style tests exercise `bundle()`, which already
/// called the sweep before this epic (only `bundle_client_script_file_with_workers`
/// was missing the call, per #2109's Part 4). This test makes that call the
/// FIRST operation — never preceded by `bundle()` —
/// so it directly proves the newly-wired call site reaps strays for a
/// project that never runs an islands build at all.
#[test]
fn client_script_only_project_reaps_all_four_stranded_temp_classes_before_any_islands_operation() {
    use zfb_islands::{module_worker_filename, ClientScriptWorkerEntry};

    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    stage_minimal_node_modules(root);
    std::fs::create_dir_all(root.join("pages")).unwrap();
    std::fs::create_dir_all(root.join("lib")).unwrap();

    let helper_path = root.join("lib/helper.ts");
    std::fs::write(
        &helper_path,
        "export const helperMarker = 'ZFB_CLIENT_ALIAS_HELPER';\n",
    )
    .unwrap();

    let worker_path = root.join("pages/client.worker.ts");
    std::fs::write(
        &worker_path,
        "import { helperMarker } from '@alias/helper';\n\
         self.postMessage('ZFB_CLIENT_WORKER_MARKER:' + helperMarker);\n",
    )
    .unwrap();

    let entry_path = root.join("pages/entry.client.ts");
    std::fs::write(
        &entry_path,
        "import { helperMarker } from '@alias/helper';\n\
         import { virtualMarker } from 'virtual:data';\n\
         console.log(helperMarker, virtualMarker);\n",
    )
    .unwrap();

    // Strand a stale, unlocked file of ALL FOUR recognized temp-file classes
    // before any build operation runs at all — including the islands-
    // tsconfig class, which this test never otherwise produces, proving the
    // sweep called by `bundle_client_script_file_with_workers` is generic
    // rather than scoped to the job type that happens to run.
    strand_stale_temp_file(
        root,
        ".zfb-esbuild-entry-plnMVZ.tsx",
        "// Generated by zfb-islands\n",
    );
    strand_stale_temp_file(root, ".zfb-islands-tsconfig-stAle1.json", "{}");
    strand_stale_temp_file(root, ".zfb-worker-tsconfig-stAle2.json", "{}");
    strand_stale_temp_file(
        root,
        &format!(
            "{}stAle3{}",
            zfb_plugin_resolver::VIRTUAL_MODULE_TEMP_PREFIX,
            zfb_plugin_resolver::VIRTUAL_MODULE_TEMP_SUFFIX
        ),
        "export default {};\n",
    );

    let worker_filename = module_worker_filename(root, &worker_path).unwrap();
    let out_dir = tempfile::tempdir().unwrap();
    let bundler = IslandsBundler::new(
        IslandsBundlerConfig::default()
            .with_working_dir(root.to_path_buf())
            .with_alias_entries(vec![(
                "@alias/helper".to_string(),
                helper_path.to_string_lossy().into_owned(),
            )])
            .with_virtual_modules(vec![(
                "virtual:data".to_string(),
                "export const virtualMarker = 'ZFB_CLIENT_VIRTUAL_MARKER';\n".to_string(),
            )]),
    );
    let config = BundleConfig::production().with_outdir(out_dir.path());

    // The FIRST operation in this test is a real client-script-only bundle
    // call — never `bundle()`, and no islands
    // operation precedes it anywhere in this test. This is the only direct
    // proof that the call site #2109 wired into
    // `bundle_client_script_file_with_workers` actually reaps strays for a
    // client-script-only project.
    let output = bundler
        .bundle_client_script_file_with_workers(
            "entry",
            &entry_path,
            &[ClientScriptWorkerEntry {
                filename: worker_filename.clone(),
                source_path: worker_path.clone(),
            }],
            &config,
        )
        .expect("client-script-only bundle with plugin alias, virtual module, and worker");

    assert!(
        output.js.contains("ZFB_CLIENT_ALIAS_HELPER"),
        "client entry did not resolve the plugin alias: {}",
        output.js
    );
    assert_eq!(output.companions.len(), 1);
    assert_eq!(output.companions[0].filename, worker_filename);
    let worker_js = String::from_utf8_lossy(&output.companions[0].bytes);
    assert!(
        worker_js.contains("ZFB_CLIENT_WORKER_MARKER"),
        "client worker did not resolve the plugin alias: {worker_js}"
    );

    let leftovers = recognized_temp_leftovers(root);
    assert!(
        leftovers.is_empty(),
        "a client-script-only bundle call must reap every pre-stranded stale temp \
         file of all four recognized classes as its first operation, before any \
         islands-path operation ever runs; found {leftovers:?}"
    );
}
