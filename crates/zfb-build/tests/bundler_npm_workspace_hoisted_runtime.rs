//! Issue #5182 — a nested npm-workspace host whose own `node_modules`
//! exists (often only `.bin`) must still resolve a hoisted
//! `@takazudo/zfb-runtime` from an ancestor install.
//!
//! The shadow links one `node_modules` directory. When that directory is
//! the project's partial install, the generated `entry.mjs` import of
//! `@takazudo/zfb-runtime/server` used to fail even though Node would walk
//! up to the workspace root. Local packages still win when the project's
//! own install contains them.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use zfb_build::{bundle, BundleMode, BundlerInput};

fn write(path: &Path, contents: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create fixture parent");
    }
    fs::write(path, contents).expect("write fixture file");
}

fn write_runtime_stub(node_modules: &Path, marker: &str) {
    let runtime = node_modules.join("@takazudo/zfb-runtime");
    write(
        &runtime.join("package.json"),
        r#"{"name":"@takazudo/zfb-runtime","type":"module","exports":{"./server":"./server.js"}}"#,
    );
    write(
        &runtime.join("server.js"),
        &format!(
            "export function createPageRouter() {{\n  return {{ fetch() {{ return '{marker}'; }} }};\n}}\n"
        ),
    );
    let render = node_modules.join("@takazudo/zfb");
    write(
        &render.join("package.json"),
        r#"{"name":"@takazudo/zfb","type":"module","exports":{"./zudo-react/server":"./server.js","./zudo-react/jsx-runtime":"./jsx-runtime.js","./content":"./content.js"}}"#,
    );
    write(
        &render.join("server.js"),
        "export function renderToString() { return 'OWNED_RENDER_STUB'; }\n",
    );
    write(
        &render.join("jsx-runtime.js"),
        "export function jsx() {} export function jsxs() {} export const Fragment = {};\n",
    );
    write(
        &render.join("content.js"),
        "export function createContentRuntime() { return {}; }\nexport function createSnapshotProvider() { return {}; }\n",
    );
}

fn write_site(project: &Path) {
    for dir in ["pages", "content", "components", "layouts"] {
        fs::create_dir_all(project.join(dir)).expect("create project directory");
    }
    write(
        &project.join("pages/index.tsx"),
        "export default function Page() { return <div>hi</div>; }\n",
    );
}

fn make_input(project: &Path, node_modules: PathBuf) -> BundlerInput {
    BundlerInput {
        main_fields: Vec::new(),
        extra_loader_args: Vec::new(),
        project_root: project.to_path_buf(),
        mdx_module_cache: None,
        authored_css_paths: Default::default(),
        pages_dir: PathBuf::from("pages"),
        injected_pages_root: None,
        injected_route_entrypoints: Vec::new(),
        content_dir: PathBuf::from("content"),
        components_dir: PathBuf::from("components"),
        layouts_dir: PathBuf::from("layouts"),
        zudo_react_island_names: Some(vec![]),
        zudo_react_build: None,
        define_vars: BTreeMap::new(),
        public_env_vars: HashMap::new(),
        tsconfig_paths: BTreeMap::new(),
        external: vec![],
        outdir: project.join("dist"),
        mode: BundleMode::Production,
        minify: false,
        mock_bundle_output: None,
        content_snapshot_json: None,
        content_index_json: None,
        runtime_content_collections: Default::default(),
        dev_host_content_collections: None,
        node_modules_dir: Some(node_modules),
        node_modules_preserve_symlinks: false,
        content_collections: vec![],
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
        css_module_class_maps: HashMap::new(),
        mdx_components_file: None,
        bundle_exclude: Vec::new(),
        base_prefix: None,
        dev_trailing_slash_dispatch: false,
        ssr_assets: None,
    }
}

fn bundle_body(project: &Path) -> String {
    fs::read_to_string(project.join("dist/bundle.mjs")).expect("bundle output")
}

#[test]
fn hoisted_runtime_resolves_when_project_node_modules_only_has_bin() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let workspace = tmp.path();
    let project = workspace.join("apps/site");
    write_site(&project);
    write_runtime_stub(&workspace.join("node_modules"), "HOISTED_RUNTIME_MARKER");
    fs::create_dir_all(project.join("node_modules/.bin")).unwrap();

    bundle(make_input(&project, project.join("node_modules")))
        .expect("hoisted @takazudo/zfb-runtime must resolve past a partial project install");
    let body = bundle_body(&project);
    assert!(
        body.contains("HOISTED_RUNTIME_MARKER"),
        "bundle must link the hoisted runtime; got:\n{body}"
    );
}

#[test]
fn hoisted_runtime_resolves_when_project_node_modules_is_empty() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let workspace = tmp.path();
    let project = workspace.join("apps/site");
    write_site(&project);
    write_runtime_stub(&workspace.join("node_modules"), "HOISTED_EMPTY_NM_MARKER");
    fs::create_dir_all(project.join("node_modules")).unwrap();

    bundle(make_input(&project, project.join("node_modules")))
        .expect("an empty project node_modules must still walk up to the hoisted runtime");
    let body = bundle_body(&project);
    assert!(body.contains("HOISTED_EMPTY_NM_MARKER"), "{body}");
}

#[test]
fn local_runtime_takes_precedence_over_hoisted_runtime() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let workspace = tmp.path();
    let project = workspace.join("apps/site");
    write_site(&project);
    write_runtime_stub(&workspace.join("node_modules"), "HOISTED_RUNTIME_MARKER");
    write_runtime_stub(&project.join("node_modules"), "LOCAL_RUNTIME_MARKER");

    bundle(make_input(&project, project.join("node_modules")))
        .expect("a local @takazudo/zfb-runtime install must still bundle");
    let body = bundle_body(&project);
    assert!(
        body.contains("LOCAL_RUNTIME_MARKER"),
        "local runtime must win over the hoisted copy; got:\n{body}"
    );
    assert!(
        !body.contains("HOISTED_RUNTIME_MARKER"),
        "hoisted runtime must not replace a local install; got:\n{body}"
    );
}

#[test]
fn sibling_local_package_and_hoisted_runtime_both_resolve() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let workspace = tmp.path();
    let project = workspace.join("apps/site");
    write_site(&project);
    write(
        &project.join("pages/index.tsx"),
        "import { localOnly } from \"local-only-dep\";\nexport default function Page() { return <div>{localOnly}</div>; }\n",
    );
    write_runtime_stub(&workspace.join("node_modules"), "HOISTED_WITH_SIBLING");
    fs::create_dir_all(project.join("node_modules/.bin")).unwrap();
    write(
        &project.join("node_modules/local-only-dep/package.json"),
        r#"{"name":"local-only-dep","type":"module","main":"index.js"}"#,
    );
    write(
        &project.join("node_modules/local-only-dep/index.js"),
        "export const localOnly = 'LOCAL_ONLY_DEP_MARKER';\n",
    );

    bundle(make_input(&project, project.join("node_modules")))
        .expect("local sibling packages and the hoisted runtime must both resolve");
    let body = bundle_body(&project);
    assert!(body.contains("LOCAL_ONLY_DEP_MARKER"), "{body}");
    assert!(body.contains("HOISTED_WITH_SIBLING"), "{body}");
}

#[test]
fn hoisted_runtime_stages_under_bundle_exclude_with_partial_project_install() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let workspace = tmp.path();
    let project = workspace.join("apps/site");
    write_site(&project);
    write(&project.join("src/unused.ts"), "export default 'unused';\n");
    write_runtime_stub(&workspace.join("node_modules"), "HOISTED_EXCLUDE_MARKER");
    fs::create_dir_all(project.join("node_modules/.bin")).unwrap();

    let mut input = make_input(&project, project.join("node_modules"));
    input.bundle_exclude = vec!["src/unused.ts".to_string()];
    bundle(input).expect(
        "bundle.exclude must still stage a hoisted runtime when the project install is partial",
    );
    let body = bundle_body(&project);
    assert!(body.contains("HOISTED_EXCLUDE_MARKER"), "{body}");
}
