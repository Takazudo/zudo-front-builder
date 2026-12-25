//! `zfb-build` — the dev-loop orchestrator for the zudo-front-builder
//! framework.
//!
//! Wires together the four moving parts of the dev pipeline:
//!
//! 1. [`zfb_watcher`] for filesystem change events.
//! 2. [`zfb_graph`] for "given this file changed, which pages need to be
//!    re-rendered?" queries.
//! 3. The page renderer (Epic 3 — `zfb-render` / `zfb-content` /
//!    `zfb-router`).
//! 4. The CSS pipeline (Epic 4 — `zfb-css`) and the islands bundler
//!    (Epic 5 — `zfb-islands`).
//!
//! The orchestrator invokes rendering, CSS, and islands through pluggable
//! callbacks ([`PageRenderer`], [`CssRunner`], [`IslandsRunner`]). Tests can
//! substitute fakes without compiling CSS or bundling JavaScript. This is a
//! callback boundary, not a dependency boundary: the crate depends on
//! `zfb-render`, `zfb-content`, and the native `zfb-bundler` directly.
//!
//! The [`AssetPipeline`] trait has both [`DevAssetPipeline`] and
//! [`ProductionAssetPipeline`] implementations. The command layer wires
//! concrete page, CSS, and islands callbacks into each build context.
//!
//! ## Granularity policy
//!
//! See [`policy`] for the full rules and rationale. In short:
//!
//! - Edits to the registered "global" set (e.g. `zfb.config.ts`) → full
//!   rebuild (every page, CSS, islands).
//! - Edits to a `content/**` source → only the consumer pages re-render.
//! - Edits to a `styles/**` file → CSS pipeline rerun, no page re-render.
//! - Edits to a `"use client"` component → islands re-bundle, no CSS
//!   rerun unless its CSS also changed.
//! - Edits to a layout/component used by N pages → those N pages
//!   re-render (looked up via the dependency graph).
//!
//! ## Atomic dist write
//!
//! Every file the pipeline emits is written to `<final>.tmp-<rand>` in the
//! same directory and then `rename`d into place. `rename` is atomic on the
//! same filesystem, so a reader (the dev preview server, a fs notify
//! consumer, …) never observes a half-written file. The pipeline ships
//! [`atomic_write`] for crates that need the same guarantee.

// Closed stdout/stderr pipes must not panic (R16).
#[cfg_attr(not(test), macro_use(eprintln))]
extern crate zfb_types;

pub mod adapter;
pub mod atomic;
pub mod bundler;
pub mod content_provenance;
/// Bounded ETXTBSY spawn retries for the adapter subprocess (#2378, #2380).
/// Only [`crate::etxtbsy::spawn_with_etxtbsy_retry_blocking`] is exported;
/// the budget constants, the classification predicate and the backoff stay
/// crate-internal.
pub mod etxtbsy;
pub mod glob_expand;
pub mod head_inject;
pub mod jsx_pragma;
pub mod link_base_rewrite;
pub mod metafile_deps;
pub mod module_worker;
pub mod orchestrator;
pub mod page_pass;
pub mod pipeline;
pub mod plan;
pub mod plugin_bundler;
pub mod plugin_refresh;
pub mod plugin_registries;
pub mod plugin_runner;
pub mod plugin_watch_dirs;
pub mod policy;
pub mod raw_import_expand;
// Re-exported so zfb-islands formats SWC parse errors without its own zfb-content edge (#4427).
pub use zfb_content::swc_parse_error;
pub mod renderer;
pub mod static_document;

pub use adapter::{
    ensure_no_ssr_without_adapter, find_program_on_path, node_program, pnpm_program,
    resolve_package_bin, run_adapter_bundle, run_adapter_bundle_with, AdapterBundleInput,
    AdapterBundleOutput, AdapterChoice, AdapterRunner, DefaultAdapterRunner, SsrRouteRef,
};
pub use atomic::{
    atomic_write, atomic_write_rebuildable, atomic_write_string, validate_output_path,
};
pub use bundler::{
    bundle, bundle_with_session, BundleManifest, BundleMode, BundlerInput, BundlerOutput,
    ContentCollectionSpec, NodeModulesStagingStats, OnBrokenLinks, ResolveMarkdownLinksRoute,
    ResolveMarkdownLinksSpec, RouteEntry, ShadowSession, SiblingMirrorPlan,
};
pub use content_provenance::{
    ContentCollectionId, ContentCollectionMembership, ContentEdgeGroup, ContentProvenance,
    ContentProvenanceError, TrackedContentRead,
};
pub use head_inject::{
    css_link_tag, inject_prod_head_assets, island_module_script_tag, needs_html5_doctype,
    ProdHeadAssets, HTML5_DOCTYPE_PREFIX,
};
pub use metafile_deps::{
    declared_first_party_package_for_source, route_module_deps, AcceptedPackage, RouteEntryRef,
    RouteModuleDeps,
};
pub use module_worker::{
    discover_module_preprocessing_with_context,
    discover_registered_virtual_preprocessing_with_context,
    remap_virtual_module_project_imports_to_shadow,
    remap_virtual_module_workspace_sibling_imports_to_shadow, rewrite_module_worker_urls,
    rewrite_module_worker_urls_with_context, shadow_mirror_prunes_path,
    ModulePreprocessingDiscovery, ModuleWorkerBuildContext, ModuleWorkerDependency,
    ModuleWorkerEdge, ModuleWorkerRawImportEdge, ModuleWorkerRewrite,
};
pub use orchestrator::{begin_tick_epoch, tick_epoch};
pub use orchestrator::{
    relative_to_project, BuildOrchestrator, DiscoveryChanges, DiscoveryHook, DiscoveryOutcome,
    ExternalInvalidationHook, OrchestratorConfig, PreTickRefreshFuture, PreTickRefreshHook,
    TickFailureHook, TickReport, TickReportHook,
};
pub use pipeline::{
    apply_prod_asset_pipeline, normalize_finalized_assets, synthesize_page_id_from_output,
    validate_companion_file_set, AssetEmitter, AssetEmitterPayload, AssetKind, AssetPipeline,
    BuildContext, BuildMode, BuildOutcome, ClientScriptsRunner, CssPassRequest, CssRunner,
    DevAssetPipeline, DevBuildContext, DynamicInjectedProbe, EmittedAsset, FailedTickCarry,
    FinalizedAsset, IslandsBundleInfo, IslandsRunner, PageRenderer, PreparedRefresh,
    ProdAssetEmitterInputs, ProdBuildContext, ProdRenderedFile, ProductionAssetPipeline,
    ProductionEmitters, RefreshOutcome, RelDistPath, RenderedPage, RendererPreparer,
    RendererReloader, SsrPublishProbe, StaleProbe,
};
pub use plan::{ContentNarrowing, CssChangeSet, PageSelection, RebuildPlan};
pub use plugin_bundler::{
    bundle_plugin_entry, needs_bundling, plugin_compile_request, StagedPluginBundle,
    PLUGIN_BUNDLE_TEMP_PREFIX, PLUGIN_BUNDLE_TEMP_SUFFIX,
};
pub use plugin_refresh::{
    PluginRefreshOutcome, PluginRefreshState, PluginVirtualModuleStore, PluginWatchOwnership,
};
pub use plugin_registries::{
    run_preview_setup, AliasEntry, AliasMap, ClientEntry, ClientEntryList, InjectedRoute,
    InjectedRouteList, SetupCommand, SetupRegistries, SetupRegistryError, VirtualLoaderId,
    VirtualModuleEntry, VirtualModuleRegistry, WatchDirectory,
};
pub use plugin_runner::{
    annotate_with_plugin_error, extract_plugin_error, resolve_hook_timeout, BuildHookContext,
    DevRegisterContext, DevRegistration, DevRequest, DevResponse, PluginError, PluginHookTiming,
    PluginHost, PluginSpec, PostBuildParamValue, PostBuildRouteEntry, PostBuildRouteManifest,
    SetupHookContext,
};
pub use plugin_watch_dirs::{compile_watch_directory_globs, PluginWatchDirectories};
pub use policy::{
    classify_change, classify_change_with_content_roots, ssr_read_start, GranularityPolicy,
    KnownContentEntries, KnownPageSources, PathClass, RawImportInvalidation,
    CLIENT_PREPROCESS_DIR_PREFIX, ISLANDS_SHADOW_DIR_PREFIX, PACKAGE_ROOT_TRAVERSED_DIR_NAMES,
};
pub use renderer::{
    reload, render_all, render_one, shutdown, start, Backend, EmbeddedV8Host,
    EmbeddedV8HostFactory, HttpResponseLike, RendererError, RendererInput, RendererOutput,
    RendererStartInput, RendererState, RouteUniverseEntry, SsrManifest, SsrRouteEntry,
};
