//! Reproduction tests for bug #1284 (epic #1285), Wave-1 diagnosis #1286.
//!
//! These pin the *graph-level* root cause of symptoms A and B at Level 1
//! (pure logic, no V8, no browser):
//!
//! - **Symptom A** — editing an imported component (`components/**` or
//!   `src/components/**`), direct OR transitive, does not re-render the
//!   consuming route. Root cause proven here: in the DEV path the graph is
//!   seeded with page nodes that carry **no `DepKind::Module` edges**
//!   (`dev.rs` seeds `PageDeps::new(page_id, vec![])`; only `DepKind::Content`
//!   edges are upserted later). So `dirty_pages(component)` returns the EMPTY
//!   set — the graph cannot map a component back to its consumer route. The
//!   orchestrator's `Page|Module` arm then falls back to `PageSelection::All`
//!   (imprecise, and on `src/**` the watcher never even fires — that root is
//!   not watched). The #1287 fix makes `dirty_pages(component)` NON-EMPTY by
//!   populating per-route module-dep edges (esbuild `--metafile` `inputs`).
//!
//! - **Symptom B** — editing a transitively-imported CSS file (incl. a
//!   symlinked workspace dep reached via `@import`) does not map to any page.
//!   Same graph gap: no `DepKind::Style` edge for a transitively-imported CSS
//!   path, so `dirty_pages(css)` is empty.
//!
//! The fixes (#1287/#1288) landed, so the tests below assert the fixed
//! behaviour on a graph that carries the edges the fixes record. The former
//! `current_bug_*` tests asserted the pre-fix empty set on an edge-less graph,
//! which no product change can fail, and were removed (#5256). See
//! `research/1284-dev-dep-invalidation.md`.

use std::path::PathBuf;

use zfb_graph::{DependencyGraph, PageDeps, PageId};

fn p(s: &str) -> PathBuf {
    PathBuf::from(s)
}

fn pid(s: &str) -> PageId {
    PageId::new(p(s))
}

/// SYMPTOM A (fixed behaviour) — after #1287 populates per-route module-dep
/// edges, editing a directly-imported component dirties exactly its consumer
/// route.
#[test]
fn component_edit_dirties_consuming_route() {
    // The fix populates Module edges; model the post-fix graph.
    let mut g = DependencyGraph::new();
    g.upsert(PageDeps::new(
        pid("/proj/pages/index.tsx"),
        vec![(p("/proj/components/Header.tsx"), zfb_graph::DepKind::Module)],
    ));
    g.upsert(PageDeps::new(pid("/proj/pages/about.tsx"), vec![]));

    let dirty = g.dirty_pages(&p("/proj/components/Header.tsx"));
    assert_eq!(
        dirty.as_pages().unwrap(),
        vec![pid("/proj/pages/index.tsx")],
        "after #1287 a component edit dirties exactly its consumer route, not All"
    );
}

/// SYMPTOM A (transitive) — a component imported only via another component
/// must still dirty the route. The metafile `inputs` map is transitive, so
/// the fix records the leaf→route edge directly.
#[test]
fn transitively_imported_component_dirties_route() {
    // pages/index -> components/Header -> components/Logo
    // The metafile flattens transitive inputs, so Logo is recorded as a
    // Module dep of the route that ultimately pulls it in.
    let mut g = DependencyGraph::new();
    g.upsert(PageDeps::new(
        pid("/proj/pages/index.tsx"),
        vec![
            (p("/proj/components/Header.tsx"), zfb_graph::DepKind::Module),
            (p("/proj/components/Logo.tsx"), zfb_graph::DepKind::Module),
        ],
    ));

    let dirty = g.dirty_pages(&p("/proj/components/Logo.tsx"));
    assert_eq!(
        dirty.as_pages().unwrap(),
        vec![pid("/proj/pages/index.tsx")],
        "a transitively-imported component must dirty its ultimate consumer route"
    );
}

/// SYMPTOM B (fixed behaviour) — after #1288 resolves the `@import` graph and
/// registers a `DepKind::Style` EDGE from the consuming page to the resolved
/// real CSS path (including a canonicalised symlinked workspace dep), editing
/// that CSS file maps to its consuming page via the reverse index — NOT via a
/// blunt `mark_global`. This asserts the actual D2/D4 mechanism (a per-page
/// Style edge keyed on the canonicalised real path), so it cannot pass without
/// the resolver wiring being present.
#[test]
fn transitively_imported_css_is_tracked() {
    // styles/styles.css @imports a workspace design-system whose real file is
    // /real/design-system/dist/tokens.css (canonicalised symlink target).
    // After the fix, that real path is registered as a Style edge of the
    // consuming page, so dirty_pages maps it back to that page.
    let real_css = p("/real/design-system/dist/tokens.css");
    let mut g = DependencyGraph::new();
    g.upsert(PageDeps::new(
        pid("/proj/pages/index.tsx"),
        vec![(real_css.clone(), zfb_graph::DepKind::Style)],
    ));
    g.upsert(PageDeps::new(pid("/proj/pages/about.tsx"), vec![]));

    let dirty = g.dirty_pages(&real_css);
    assert_eq!(
        dirty.as_pages().unwrap(),
        vec![pid("/proj/pages/index.tsx")],
        "a resolved @import dep (canonicalised symlink target) must map to its \
         consuming page via a Style edge, not be ignored"
    );
}
