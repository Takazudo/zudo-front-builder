//! Shared `Config` → [`BundlerInput`] assembly for `zfb build` and `zfb dev`.
//!
//! Both commands build a [`BundlerInput`] from roughly the same ~25 fields
//! drawn from the project [`Config`].  The only genuine per-command
//! differences are documented as parameters or variants here; everything else
//! is byte-identical between the two paths.
//!
//! ## Explicit dev/build differences
//!
//! | Field / aspect | `zfb build` | `zfb dev` |
//! |---|---|---|
//! | `bundle_mode` | [`BundleMode::Production`] | [`BundleMode::Development`] |
//! | CSS Modules failure | hard error (propagated via `?`) | soft warn + empty map |
//!
//! The `bundle_mode` parameter is supplied by the caller.  The CSS-Modules
//! failure policy is selected via [`CssModuleFailMode`].

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

use anyhow::{Context, Result};
use zfb_build::bundler::{BundleMode, BundlerInput};

use crate::config::Config;

/// The single Config → [`zfb_content::PipelineSpec`] assembly (zfb#917).
///
/// Every markdown-pipeline knob the bundler AND the snapshot walker see is
/// resolved from the project [`Config`] here — this is the one place the
/// `zfb.config.ts` surface maps onto the shared pipeline knob set, so the
/// two consumers structurally cannot disagree on a knob's value. Both
/// `assemble_bundler_input` (below) and the snapshot path
/// (`build_content_snapshot_json` in `commands/build.rs`) call this.
///
/// The struct literal is intentionally exhaustive (no `..Default`):
/// adding a field to `PipelineSpec` fails compilation HERE until the
/// author decides how the new knob resolves from `Config` — the
/// command-layer half of the drift guard whose pipeline-construction
/// half lives in `PipelineSpec::build_pipeline`.
///
/// `resolve_source_map` is the one knob NOT resolved here (left `None`):
/// it is derivation-owned per surface. The snapshot path fills it via
/// `build_resolve_source_map_for_snapshot`; the bundler derives it inside
/// `zfb_build::bundler::bundle` from `BundlerInput::resolve_markdown_links`
/// (which needs the bundler's path resolver and carries the
/// `on_broken_links` build policy). Both derivations share
/// `resolve_links_routes_from_config` + `build_docs_source_map`, so the
/// resulting `path → URL` maps are identical — required for snapshot ↔
/// bundler `content_hash` parity (zfb#188).
pub(crate) fn pipeline_spec_from_config(
    project_root: &Path,
    config: &Config,
) -> zfb_content::PipelineSpec {
    zfb_content::PipelineSpec {
        // `codeHighlight.theme` — named syntect theme for fenced code
        // blocks instead of the default `base16-ocean.dark`.
        // Mutually exclusive with the dual pair below; validation in
        // config.rs guarantees at most one mode is set.
        code_highlight_theme: config.code_highlight.as_ref().and_then(|c| c.theme.clone()),
        // `codeHighlight.themesDir` — resolved to an absolute path HERE so
        // both surfaces load the same `.tmTheme` files. Applies to both
        // single-theme and dual-theme mode.
        code_highlight_themes_dir: config
            .code_highlight
            .as_ref()
            .and_then(|c| c.themes_dir.as_ref())
            .map(|td| project_root.join(td)),
        // `codeHighlight.themeLight` / `codeHighlight.themeDark` — the
        // dual-theme pair that emits CSS custom properties (`--shiki-light`
        // / `--shiki-dark`) instead of inline `color:`. Active iff BOTH
        // are Some. Mutually exclusive with `code_highlight_theme`.
        code_highlight_theme_light: config
            .code_highlight
            .as_ref()
            .and_then(|c| c.theme_light.clone()),
        code_highlight_theme_dark: config
            .code_highlight
            .as_ref()
            .and_then(|c| c.theme_dark.clone()),
        // `codeHighlight.mode` (Highlight Tokens epic, zfb#1528) — absent
        // `codeHighlight` mirrors the field's own default (inline).
        code_highlight_mode: match config.code_highlight.as_ref().map(|c| c.mode) {
            Some(crate::config::CodeHighlightMode::Class) => zfb_content::CodeHighlightMode::Class,
            Some(crate::config::CodeHighlightMode::Inline) | None => {
                zfb_content::CodeHighlightMode::Inline
            }
        },
        // `codeHighlight.classPrefix` — only meaningful in class mode.
        // Absent `codeHighlight` falls back to the same default
        // `CodeHighlightConfig::class_prefix` resolves to via serde.
        code_highlight_class_prefix: config
            .code_highlight
            .as_ref()
            .map(|c| c.class_prefix.clone())
            .unwrap_or_else(crate::config::default_class_prefix),
        // `codeHighlight.roleClasses` — role -> class attr value overrides;
        // only meaningful in class mode. Absent -> empty map (every role
        // uses `{classPrefix}{role}`).
        code_highlight_role_classes: config
            .code_highlight
            .as_ref()
            .and_then(|c| c.role_classes.clone())
            .unwrap_or_default(),
        // Opt-in `stripMdExt` flag (zfb#127 / #129).
        strip_md_ext: config.strip_md_ext,
        // Derivation-owned — see the doc comment above.
        resolve_source_map: None,
        gfm_constructs: crate::config::resolve_gfm_constructs(config.markdown.as_ref()),
        toc: config.markdown.as_ref().and_then(|m| m.toc.clone()),
        // `markdown.externalLinks`; the `site` origin (top-level
        // `config.site`, #254) lets `ExternalLinksPlugin` classify
        // same-origin absolute URLs as internal.
        external_links: config
            .markdown
            .as_ref()
            .and_then(|m| m.external_links.clone())
            .map(|el| (el.into_content_config(), config.site.clone())),
        cjk_friendly: crate::config::resolve_cjk_friendly(config.markdown.as_ref()),
        hard_breaks: crate::config::resolve_hard_breaks(config.markdown.as_ref()),
        // `markdown.mdDialect` (R8): `.md` read as plain Markdown.
        md_as_markdown: crate::config::resolve_md_as_markdown(config.markdown.as_ref()),
        // `markdown.features` (#586) — opt-in feature plugins (mermaid, …).
        features: config.markdown.as_ref().and_then(|m| m.features.clone()),
        // Arm build-context roots iff a filesystem-dependent feature is enabled
        // (transclude / imageDimensions / linkValidation).  Gating rationale:
        // (a) unarmed projects keep byte-identical fingerprints; (b) roots and
        // the #942 ReadRecorder then always co-occur — arming without a recorder
        // stores an empty DependencyManifest and stale-cache hazards follow
        // (zfb#952).
        build_context_roots: {
            let has_fs_feature = config
                .markdown
                .as_ref()
                .and_then(|m| m.features.as_ref())
                .map(|f| {
                    f.transclude.is_some()
                        || f.image_dimensions.is_some()
                        || f.link_validation.is_some()
                })
                .unwrap_or(false);
            has_fs_feature.then(|| {
                let public_dir =
                    crate::commands::resolve::resolve_under_root(project_root, &config.public_dir);
                (project_root.to_path_buf(), public_dir)
            })
        },
    }
}

/// How to handle a CSS-Modules class-map computation failure.
///
/// `zfb build` propagates the error (the user must fix the CSS before the
/// build proceeds).  `zfb dev` degrades gracefully — dev mode warns and
/// continues with an empty map so the dev server still boots even when the
/// project's CSS is temporarily broken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CssModuleFailMode {
    /// Return the error immediately (`?`). Used by `zfb build`.
    HardFail,
    /// Log a warning and return an empty map. Used by `zfb dev`.
    #[cfg_attr(not(feature = "direct-v8"), allow(dead_code))]
    WarnAndEmpty,
}

/// Assembled [`BundlerInput`] plus the optional resource handle that must
/// stay alive as long as the bundler is running.
///
/// * `node_modules_handle` — non-`None` when the embedded `@takazudo`
///   packages are used from either an owned extraction or the shared cache
///   (cargo-install scenario with no project-side `node_modules/`).
///
/// The handle must be kept in scope until the [`BundlerInput`] has been
/// consumed by [`zfb_build::bundler::bundle`].  Dropping it early
/// deallocates the temp dir while the bundler is still reading from it.
pub(crate) struct AssembledBundlerInput {
    pub(crate) bundler_input: BundlerInput,
    /// Keeps the owned extraction or shared-cache read lock alive for bundling.
    pub(crate) _node_modules_handle: NodeModulesHandle,
}

/// What keeps `BundlerInput::node_modules_dir` alive while bundling: the
/// embedded-package lease and, for a project install without the zfb runtime,
/// the merged view built over it (see [`merged_node_modules_view`]).
#[derive(Default)]
pub(crate) struct NodeModulesHandle {
    _lease: Option<crate::render_pipeline::embedded_node_modules_cache::EmbeddedNodeModulesLease>,
    _merged_view: Option<Arc<tempfile::TempDir>>,
}

/// #4750: `zfb dev` (Development) with `trailingSlash: true` routes an eligible
/// `/route/` URL to its slashless SSR route. `zfb build` never does.
fn dev_trailing_slash_dispatch_for_bundle(bundle_mode: BundleMode, config: &Config) -> bool {
    matches!(bundle_mode, BundleMode::Development) && config.trailing_slash
}

/// Assemble a fully-configured [`BundlerInput`] from the project [`Config`].
///
/// All ~25 fields are set here from the shared configuration; the two
/// per-command differences are supplied as parameters:
///
/// * `bundle_mode` — [`BundleMode::Production`] for `zfb build`,
///   [`BundleMode::Development`] for `zfb dev`.
/// * `css_fail_mode` — [`CssModuleFailMode::HardFail`] for `zfb build`,
///   [`CssModuleFailMode::WarnAndEmpty`] for `zfb dev`.
///
/// The caller supplies the pre-fetched plugin lists
/// (`plugin_alias_entries`, `plugin_virtual_modules`) from the plugin
/// lifecycle setup step ([`super::plugins::run_plugin_setup`]).
///
#[allow(clippy::too_many_arguments)]
// 11 params: #3341 added bundle_outdir, #1193 added build_pages_root, #1230 added injected_pages_root, #3021 added injected_route_entrypoints; a struct would obscure the caller-keeps-alive contract documented above
#[cfg_attr(not(feature = "direct-v8"), allow(dead_code))]
pub(crate) fn assemble_bundler_input(
    project_root: &Path,
    bundle_outdir: &Path,
    config: &Config,
    bundle_mode: BundleMode,
    css_fail_mode: CssModuleFailMode,
    content_snapshot_json: Option<String>,
    plugin_alias_entries: Vec<(String, String)>,
    plugin_virtual_modules: Vec<(String, String)>,
    build_pages_root: Option<&Path>,
    injected_pages_root: Option<&Path>,
    injected_route_entrypoints: Vec<PathBuf>,
) -> Result<AssembledBundlerInput> {
    // #5269: `zfb dev` shares the tick's scan with its islands rebundle.
    let own_scan = crate::commands::build::IslandsScanSlot::new();
    assemble_bundler_input_with_islands_scan(
        project_root,
        bundle_outdir,
        config,
        bundle_mode,
        css_fail_mode,
        content_snapshot_json,
        plugin_alias_entries,
        plugin_virtual_modules,
        build_pages_root,
        injected_pages_root,
        injected_route_entrypoints,
        match bundle_mode {
            BundleMode::Development => &crate::commands::build::DEV_ISLANDS_SCAN,
            _ => &own_scan,
        },
    )
}

/// [`assemble_bundler_input`], sharing the islands scan through
/// `islands_scan` with the readers after it (#5269).
#[allow(clippy::too_many_arguments)]
pub(crate) fn assemble_bundler_input_with_islands_scan(
    project_root: &Path,
    bundle_outdir: &Path,
    config: &Config,
    bundle_mode: BundleMode,
    css_fail_mode: CssModuleFailMode,
    content_snapshot_json: Option<String>,
    plugin_alias_entries: Vec<(String, String)>,
    plugin_virtual_modules: Vec<(String, String)>,
    // #1193 — the primary pages root the bundler should walk. `Some(root)`
    // points the bundle at that root (the package-owned-routes overlay when
    // build routes are present, or `project_root/pages` when not; passing the
    // absolute `project_root/pages` is byte-identical to the default relative
    // `"pages"`). `None` keeps the default: conventional `zfb dev` passes
    // `None` because package-owned BUILD routes are a build-time concern. This
    // is a REPLACEMENT seam (it overrides `pages_dir`); the build overlay it
    // points at already contains a copy of the user pages. #1518 true
    // zero-pages dev intentionally supplies a private empty primary root here
    // alongside its additive injected root below.
    build_pages_root: Option<&Path>,
    // S2 (#1230) — an ADDITIVE second pages root for the dev server's
    // package-owned **injected** routes (B1 multi-root). Unlike
    // `build_pages_root`, this does NOT override `pages_dir`: the bundler
    // walks the primary root (real user pages, or #1518's private empty root)
    // AND this root into the same shadow tree, so conventional user pages stay
    // in the bundle (HMR intact) while the injected
    // entrypoints + their `virtual:` imports are added. It holds ONLY the
    // synthesized injected modules — no user-page copy (the conventional dev
    // scan + watcher keep the real `pages/`). `None` (build, and dev with no
    // injected routes) is byte-identical to today. #1518 intentionally passes
    // both roots: `build_pages_root` is the private empty primary root and
    // this remains the additive injected-only root. Other paths preserve the
    // existing single-root behavior.
    injected_pages_root: Option<&Path>,
    // Issue #3004/#3021 (epic #3019) — absolute source paths of every
    // MATERIALIZED (post-precedence survivor) injected route's project-local
    // entrypoint. The bundler stages each one under `project_root` as an
    // exact file together with its relative-import closure
    // (`BundlerInput::injected_route_entrypoints`), so a hidden or
    // gitignored entrypoint directory (e.g. `.example-package/routes-src/`)
    // gets the same staged spelling `.zudo-doc/routes-src` already gets from
    // `KNOWN_FIRST_PARTY_STAGING_DIRS`. Both `zfb build`
    // (`package_route_entrypoints`, #1191 review) and `zfb dev`
    // (`resolution.materialized`) pass the SAME survivor-filtered list their
    // overlay/staging resolution already computed — a user-shadowed or
    // package-vs-package-dropped route is never materialised and never
    // imported, so staging its entrypoint would be pure overhead. Empty (no
    // surviving injected routes) is byte-identical to a bundle that never
    // knew this field.
    injected_route_entrypoints: Vec<PathBuf>,
    islands_scan: &crate::commands::build::IslandsScanSlot,
) -> Result<AssembledBundlerInput> {
    let mut bundler_input = BundlerInput::for_project(
        project_root.to_path_buf(),
        bundle_mode,
        bundle_outdir.to_path_buf(),
        content_snapshot_json,
    );

    // The shared build/dev assembler records the canonical authored CSS set:
    // the conventional entry plus its resolved `@import` closure. The SSR
    // bundler subtracts this set from esbuild's plain-CSS metafile inputs so a
    // stylesheet already shipped by the CSS engine is not reported as
    // dropped. Resolution of JS/TS imports remains exclusively esbuild's job.
    bundler_input.authored_css_paths = canonical_authored_css_paths(project_root);

    // #1193 — override the default `pages_dir` ("pages", joined against
    // project_root by the bundler's resolver) with the explicit build
    // pages root so the bundle's per-page imports include package-owned
    // routes. The resolver passes absolute paths through unchanged, so an
    // overlay temp dir works and `project_root/pages` stays byte-identical.
    if let Some(root) = build_pages_root {
        bundler_input.pages_dir = root.to_path_buf();
    }

    // S2 (#1230) — additive injected-route root for `zfb dev`. The bundler
    // walks this root into the SAME shadow `pages/` tree as the primary
    // `pages_dir` (real user pages, or #1518's private empty root), so the dev
    // bundle contains conventional user pages when present plus the synthesized
    // injected modules (B1 multi-root). `None` for `zfb build` and for dev
    // with no injected routes — byte-identical to today.
    bundler_input.injected_pages_root = injected_pages_root.map(|p| p.to_path_buf());

    // Issue #3004/#3021 — thread the registered injected routes' absolute
    // entrypoints so the bundler stages each as an exact file (plus its
    // relative-import closure) under `project_root`, even when it lives in a
    // hidden or gitignored directory the generic shadow walker would skip.
    bundler_input.injected_route_entrypoints = injected_route_entrypoints;

    // Discover the Next-style root `mdx-components.tsx` convention (#616):
    // a project-wide element→component override map applied to every
    // `<Content>`. Gated on the file existing so a project without it gets
    // byte-for-byte identical output. The bundler copies it into the shadow
    // root and emits the `globalThis.__zfb.mdxComponents` installer.
    bundler_input.mdx_components_file =
        crate::commands::build::discover_mdx_components_file(project_root);

    // Inject project-side resolution context so esbuild can find user
    // dependencies + path aliases. Without these the shadow tempdir has no
    // `node_modules` to walk into and no tsconfig `paths` to honour, so
    // anything beyond a self-contained page module fails to resolve.
    //
    // When the project has no node_modules at all (cargo-install scenario),
    // fall back to the binary-embedded @takazudo packages so esbuild can
    // still resolve `@takazudo/zfb` and `@takazudo/zfb-runtime`. The
    // `_node_modules_handle` keeps either the tempdir or the cache's shared
    // read lock alive through every bundle pass that uses the returned paths.
    let mut _node_modules_handle = NodeModulesHandle::default();
    if let Some(nm) = crate::commands::build::detect_project_node_modules(project_root) {
        // Keep the project's own install as the primary root so a local
        // package still wins. The bundler then searches ancestor
        // `node_modules` directories for packages this install does not
        // contain, matching Node's upward walk (#5182).
        bundler_input.node_modules_dir = Some(nm.clone());
        // R13: a node-free project that gains an unrelated `node_modules`
        // (`npm i dayjs`) has no `@takazudo/zfb-runtime` to resolve. Fill in
        // the embedded packages it lacks; an install that has the runtime is
        // left exactly as it was.
        if !runtime_installed_for(project_root, &nm) {
            match merged_node_modules_view_for(project_root, &nm) {
                Ok(view) => {
                    bundler_input.node_modules_dir = Some(view.path().join("node_modules"));
                    _node_modules_handle = NodeModulesHandle {
                        _lease: None,
                        _merged_view: Some(view),
                    };
                }
                Err(e) => crate::output::warn(format!(
                    "{} has no @takazudo/zfb-runtime and the embedded copy could not be \
                     added ({e:#}); install it with your package manager \
                     (for example `npm i @takazudo/zfb`)",
                    nm.display()
                )),
            }
        }
    } else {
        match crate::render_pipeline::embedded_node_modules_for_project(project_root) {
            Ok(lease) => {
                bundler_input.node_modules_dir = Some(lease.node_modules().to_path_buf());
                // Vendored / cargo-install mode: the project has no
                // `node_modules`, so the bundler supplied the embedded tree.
                // esbuild must STAY at the shadow path during
                // resolution — see the `--preserve-symlinks` block in
                // `run_esbuild` and `BundlerInput::node_modules_preserve_symlinks`
                // for the full rationale (issues #443 / #450).
                bundler_input.node_modules_preserve_symlinks = true;
                _node_modules_handle = NodeModulesHandle {
                    _lease: Some(lease),
                    _merged_view: None,
                };
            }
            Err(e) => {
                // Non-fatal: log a warning and continue without injecting a
                // node_modules_dir.  The build will likely fail later if the
                // project also has no ancestor node_modules, but that failure
                // produces a more useful esbuild error than aborting here.
                crate::output::warn(format!(
                    "could not extract embedded @takazudo packages ({e}); \
                     falling back to node_modules walk"
                ));
            }
        }
    }

    bundler_input.tsconfig_paths = crate::commands::build::read_tsconfig_paths(project_root);

    // Per-collection content materialisation feeds the MDX content bridge
    // (#506) — without this every doc page would render as raw markdown text
    // in a `<pre data-zfb-content-fallback>` block because
    // `globalThis.__zfb.content.get(specifier)` would return `undefined`.
    bundler_input.content_collections = config
        .collections
        .iter()
        .map(|c| zfb_build::ContentCollectionSpec {
            name: c.name.clone(),
            root: c.path.clone(),
            include: c.include.clone(),
            exclude: c.exclude.clone(),
            id_strip_suffix: c.id_strip_suffix.clone(),
        })
        .collect();

    // CSS Modules — compute the scoped class-name maps and hand them to the
    // bundler so `import styles from "./x.module.css"` resolves to the scoped
    // class strings at bundle time.
    //
    // Error handling differs by mode:
    // - HardFail (build): propagate the error; a broken `.module.css` must be
    //   fixed before `zfb build` proceeds.
    // - WarnAndEmpty (dev): log a warning and continue with an empty map so
    //   the dev server still boots even when CSS is temporarily broken.
    // Virtual-module claim sources a+c (issue #1775): build the same
    // `ModuleWorkerBuildContext` used by native browser jobs for this project's
    // plugin registrations and discover the file set behind any registered
    // virtual module, so a sibling `.module.css` reached ONLY through a
    // virtual module (no direct alias) still lands in the class map. Folded
    // into the same fallible chain as the class-map computation below so a
    // discovery failure is handled by the identical `css_fail_mode` policy.
    let css_worker_build_context = crate::commands::build::module_worker_build_context(
        matches!(bundle_mode, BundleMode::Production),
        config.bundle.as_ref(),
        &plugin_alias_entries,
        &plugin_virtual_modules,
    );
    bundler_input.css_module_class_maps =
        match crate::commands::build::discover_css_plugin_virtual_files(
            project_root,
            &css_worker_build_context,
        )
        .and_then(|discovered_graph_files| {
            crate::commands::build::compute_css_module_class_maps(
                project_root,
                &plugin_alias_entries,
                &discovered_graph_files,
            )
        }) {
            Ok(maps) => maps,
            Err(e) => match css_fail_mode {
                CssModuleFailMode::HardFail => {
                    return Err(e).context("CSS Modules class-map computation failed");
                }
                CssModuleFailMode::WarnAndEmpty => {
                    crate::output::warn(format!(
                        "CSS Modules class-map computation failed ({e}); \
                         `.module.css` imports will resolve to empty maps in dev"
                    ));
                    std::collections::HashMap::new()
                }
            },
        };

    // The shared markdown-pipeline knob set (zfb#917) — the SAME
    // `PipelineSpec` shape the snapshot path builds via this helper, so
    // the bundler's MDX pipelines and the snapshot walker's pipelines
    // agree on every knob and produce byte-identical `content_hash`
    // values. (`resolve_source_map` stays `None` here; `bundle()` derives
    // it from `resolve_markdown_links` below.)
    bundler_input.pipeline_spec = pipeline_spec_from_config(project_root, config);

    // Thread the opt-in `resolveMarkdownLinks` config into the bundler so
    // the hoisted MDX pre-compile pipeline appends `ResolveLinksPlugin`.
    // Without this wiring the bundler's MDX pipeline only ran
    // `StripMdExtensionPlugin`, and author-written relative `.mdx` links were
    // emitted as relative href values that broke at the file→directory
    // transformation in dist HTML (sub #234 / zudolab/zudo-doc#1577). The
    // shared helper `resolve_links_routes_from_config` builds the same
    // per-route map the snapshot path uses so content_hash stays
    // deterministic. This stays a separate bundler-side input (not a
    // `PipelineSpec` knob) — see the shape-decision note on
    // `BundlerInput::resolve_markdown_links`.
    if let Some(routes) =
        crate::commands::build::resolve_links_routes_from_config(project_root, config)
    {
        let on_broken_links = match config
            .resolve_markdown_links
            .as_ref()
            .map(|r| r.on_broken_links)
            .unwrap_or_default()
        {
            crate::config::OnBrokenLinks::Warn => zfb_build::bundler::OnBrokenLinks::Warn,
            crate::config::OnBrokenLinks::Error => zfb_build::bundler::OnBrokenLinks::Error,
            crate::config::OnBrokenLinks::Ignore => zfb_build::bundler::OnBrokenLinks::Ignore,
        };
        bundler_input.resolve_markdown_links = Some(zfb_build::bundler::ResolveMarkdownLinksSpec {
            routes: routes
                .into_iter()
                .map(|r| zfb_build::bundler::ResolveMarkdownLinksRoute {
                    docs_dir: r.dir,
                    route_prefix: r.route_prefix,
                })
                .collect(),
            on_broken_links,
        });
    }

    // Thread the optional `site` canonical-origin URL from `zfb.config.ts`
    // so the bundler emits `globalThis.__zfb.site` in `entry.mjs` for
    // layout-side canonical tag, OG URL, and sitemap construction (sub #254).
    bundler_input.site = config.site.clone();

    // Thread `prefetch.disabled` so the bundler emits
    // `globalThis.__zfb.prefetchDisabled = true` in `entry.mjs` when the
    // user sets `prefetch: { disabled: true }` in `zfb.config.ts` (sub #277).
    bundler_input.prefetch_disabled = config
        .prefetch
        .as_ref()
        .and_then(|p| p.disabled)
        .unwrap_or(false);

    // #4750 — native `zfb dev` with `trailingSlash: true` lets an eligible
    // `/route/` URL select its slashless SSR route. Development bundles only;
    // `zfb build` and production Workers keep strict routing.
    bundler_input.dev_trailing_slash_dispatch =
        dev_trailing_slash_dispatch_for_bundle(bundle_mode, config);

    // Epic #2421 — arm the render-region sentinel markers.
    bundler_input.emit_render_artifacts = emit_render_artifacts_for_bundle(bundle_mode, config);

    // #978 — thread `base_prefix` so the bundler emits
    // `globalThis.__zfb.base = "<prefix>"` in `entry.mjs` when the project
    // has at least one `*.client.*` entry. The emission is gated on
    // discovery so zero-script builds remain byte-for-byte identical.
    //
    // Production vs dev differ in how they normalise an absolute-URL `base`
    // (e.g. `https://cdn.example.com/`):
    //   - prod: `asset_url_base_prefix` keeps the full origin prefix
    //     (`"https://cdn.example.com"`) because the rewrite keys embed
    //     the full URL.
    //   - dev: `dev_mount_prefix` collapses absolute-URL bases to `None`
    //     (the dev server cannot serve a CDN origin), which we map to `""`
    //     so `clientScript(name)` still returns the bare stable URL.
    //
    // Collisions (duplicate entry names across roots) are surfaced later
    // by `build_default_client_scripts_payloads`; we silently ignore them
    // here — discovery is just a presence check.
    {
        use zfb_islands::discover_client_scripts;
        let has_client_scripts = discover_client_scripts(project_root)
            .map(|(entries, _)| !entries.is_empty())
            .unwrap_or(false);
        if has_client_scripts {
            bundler_input.base_prefix = Some(match bundle_mode {
                BundleMode::Production => {
                    crate::config::asset_url_base_prefix(config.base.as_deref())
                }
                BundleMode::Development => {
                    zfb_types::dev_mount_prefix(config.base.as_deref()).unwrap_or_default()
                }
            });
        }
    }

    // #664 / #672 — thread `bundle.exclude` so the bundler keeps the listed
    // project-relative globs out of the esbuild graph (both the shadow-tree
    // copy and the #665 import.meta.glob expansion).  Empty → skip nothing.
    bundler_input.bundle_exclude = crate::config::resolve_bundle_exclude(config.bundle.as_ref());

    // #676 — thread `bundle.mainFields` / `bundle.external` so hosts can make
    // the `--platform=neutral` page/SSR pass resolve (or externalize)
    // CJS-main-only deps (e.g. `msw` -> `path-to-regexp@6`).  main_fields
    // applies to the owned runtime when set; external is appended to the
    // bundler's required imports. Empty → byte-identical.
    bundler_input.main_fields = crate::config::resolve_bundle_main_fields(config.bundle.as_ref());
    bundler_input
        .external
        .extend(crate::config::resolve_bundle_external(
            config.bundle.as_ref(),
        ));

    // #1498 — append validated inline loaders after the SSR bundler's
    // reserved loader flags. `BTreeMap` iteration keeps argv deterministic.
    bundler_input.extra_loader_args = crate::config::resolve_bundle_loaders(config.bundle.as_ref())
        .into_iter()
        .map(|(extension, loader)| format!("--loader:{extension}={loader}"))
        .collect();

    // #1498 — operator-authored raw esbuild expressions. This is distinct
    // from `public_env_vars`: values are not JSON-encoded and keys are not
    // filtered by `PUBLIC_`. Config validation reserves the mode-owned keys.
    bundler_input.define_vars = crate::config::resolve_bundle_define(config.bundle.as_ref());

    // #268 — thread plugin-registered aliases and virtual modules into the
    // main bundler's esbuild invocation so page / layout / shared SSR-only
    // modules can consume them.  Both build and dev derive these from the same
    // setup_registries so both paths produce identical alias resolution.
    bundler_input.plugin_alias_entries = plugin_alias_entries;
    bundler_input.plugin_virtual_modules = plugin_virtual_modules;
    let islands_mode = if matches!(bundle_mode, BundleMode::Production) {
        zfb_islands::BundleMode::Production
    } else {
        zfb_islands::BundleMode::Development
    };
    let islands_plugin_config = crate::commands::build::IslandsPluginConfig {
        alias_entries: bundler_input.plugin_alias_entries.clone(),
        virtual_modules: bundler_input.plugin_virtual_modules.clone(),
    };
    {
        // The preflight, the build token below and the emission share one
        // scan through `islands_scan` (#5269), so the entries come from the
        // same function as theirs.
        let entries = crate::commands::build::islands_scan_entries(
            &project_root.join("pages"),
            &bundler_input.injected_route_entrypoints,
            config.bundle.as_ref(),
            islands_mode,
        );
        let seed = crate::commands::build::IslandsScanSeed::new(
            project_root,
            entries,
            &bundler_input.injected_route_entrypoints,
            &islands_plugin_config,
            config.bundle.as_ref(),
            islands_mode,
        );
        if matches!(bundle_mode, BundleMode::Development) {
            zfb_build::bundler::forget_changed_file_errors();
        }
        let (scanned, skipped, _) =
            crate::commands::build::run_islands_scan(&seed, Some(islands_scan));
        let scanned = if matches!(bundle_mode, BundleMode::Development) {
            // #5315: a module that does not parse is reported once; the
            // bundle names it again only as reported above.
            crate::commands::build::dev_islands_scan_outcome(
                project_root,
                config.bundle.as_ref(),
                scanned,
                &skipped,
            )
        } else {
            scanned.map_err(anyhow::Error::new)
        }
        .context("owned island scanner preflight failed")?;
        bundler_input.zudo_react_island_names = Some(validated_island_names(&scanned.islands)?);
    }

    bundler_input.zudo_react_build =
        Some(crate::commands::build::derive_default_islands_build_token(
            project_root,
            &bundler_input.injected_route_entrypoints,
            bundle_outdir,
            config.bundle.as_ref(),
            islands_mode,
            &islands_plugin_config,
            islands_scan,
        )?);

    Ok(AssembledBundlerInput {
        bundler_input,
        _node_modules_handle,
    })
}

/// R13: the merged view for a browser (islands) bundle. Its entry imports
/// `@takazudo/zfb/runtime` and a client router imports
/// `@takazudo/zfb-runtime`, so the view is needed unless both are installed.
/// Returns `None`, after a warning when building it failed, when no view is
/// needed or none could be built.
pub(crate) fn sdk_node_modules_view(
    project_root: &Path,
    project: &Path,
) -> Option<Arc<tempfile::TempDir>> {
    if package_installed_for(project_root, project, "@takazudo/zfb")
        && package_installed_for(project_root, project, "@takazudo/zfb-runtime")
    {
        return None;
    }
    match merged_node_modules_view_for(project_root, project) {
        Ok(view) => Some(view),
        Err(e) => {
            crate::output::warn(format!(
                "{} lacks the zfb packages and the embedded copies could not be added \
                 ({e:#}); install them with your package manager \
                 (for example `npm i @takazudo/zfb @takazudo/zfb-runtime`)",
                project.display()
            ));
            None
        }
    }
}

/// Whether `@takazudo/zfb-runtime` is installed where the bundler looks.
fn runtime_installed_for(project_root: &Path, install: &Path) -> bool {
    package_installed_for(project_root, install, "@takazudo/zfb-runtime")
}

/// Whether `package` is installed where the bundlers look: the project's own
/// `node_modules`, the install that was found for it (a workspace root's when
/// the project has none), an ancestor install, or a `NODE_PATH` directory.
fn package_installed_for(project_root: &Path, install: &Path, package: &str) -> bool {
    let node_path = std::env::var_os("NODE_PATH").unwrap_or_default();
    package_installed_in(project_root, install, package, &node_path)
}

fn package_installed_in(
    project_root: &Path,
    install: &Path,
    package: &str,
    node_path: &std::ffi::OsStr,
) -> bool {
    [project_root.join("node_modules"), install.to_path_buf()]
        .into_iter()
        .chain(zfb_types::ancestor_node_modules_dirs(project_root))
        .chain(std::env::split_paths(node_path))
        .filter(|dir| !dir.as_os_str().is_empty())
        .any(|dir| dir.join(package).join("package.json").is_file())
}

/// Keeps merged node_modules views alive for one `zfb dev` session so every
/// re-bundle reuses the same view while the install's package list is
/// unchanged: the files keep their paths and timestamps, and no embedded-cache
/// lease or tempdir churn is paid per save. Dropping the returned guard (dev
/// exit) removes the cached views. Without an active guard (`zfb build`), each
/// assembly builds its own view.
pub(crate) struct DevNodeModulesViews {
    cached: Mutex<Option<CachedView>>,
}

struct CachedView {
    project: PathBuf,
    packages: Vec<std::ffi::OsString>,
    view: Arc<tempfile::TempDir>,
}

static ACTIVE_DEV_VIEWS: Mutex<Weak<DevNodeModulesViews>> = Mutex::new(Weak::new());

impl DevNodeModulesViews {
    #[cfg_attr(not(feature = "direct-v8"), allow(dead_code))]
    pub(crate) fn activate() -> Arc<Self> {
        let views = Arc::new(Self {
            cached: Mutex::new(None),
        });
        *ACTIVE_DEV_VIEWS.lock().unwrap_or_else(|e| e.into_inner()) = Arc::downgrade(&views);
        views
    }
}

fn merged_node_modules_view_for(
    project_root: &Path,
    project: &Path,
) -> Result<Arc<tempfile::TempDir>> {
    let build = || -> Result<Arc<tempfile::TempDir>> {
        let lease = crate::render_pipeline::embedded_node_modules_for_project(project_root)?;
        // The view holds copies of the embedded packages, so the lease is
        // only needed while they are copied.
        Ok(Arc::new(merged_node_modules_view(
            project,
            lease.node_modules(),
        )?))
    };
    let active = ACTIVE_DEV_VIEWS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .upgrade();
    let Some(views) = active else {
        return build();
    };
    let packages = installed_package_names(project)?;
    let mut cached = views.cached.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(hit) = cached
        .as_ref()
        .filter(|c| c.project == project && c.packages == packages)
    {
        return Ok(Arc::clone(&hit.view));
    }
    let view = build()?;
    *cached = Some(CachedView {
        project: project.to_path_buf(),
        packages,
        view: Arc::clone(&view),
    });
    Ok(view)
}

/// The package directories of an install, scoped ones as `@scope/name`: what
/// decides the shape of a merged view. Package contents are reached through
/// links, so they need no tracking.
fn installed_package_names(project: &Path) -> Result<Vec<std::ffi::OsString>> {
    let mut names = Vec::new();
    for entry in
        std::fs::read_dir(project).with_context(|| format!("reading {}", project.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('@') {
            for scoped in std::fs::read_dir(&path)? {
                let scoped = scoped?;
                if scoped.path().is_dir() {
                    names.push(Path::new(&name).join(scoped.file_name()).into_os_string());
                }
            }
        } else {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

/// Build `<tempdir>/node_modules`: a link to every package directory of the
/// project's install, then a copy of each embedded package the install lacks.
/// Scope directories (`@takazudo/`) present in both are real directories whose
/// entries are merged the same way. Project packages are linked, never copied,
/// so they resolve to their real paths and keep one identity. Embedded packages
/// are copied so that their real paths are inside the view: a bare import from
/// them (the runtime's `@takazudo/zfb/zudo-react`) then walks up into this
/// view and reaches the project's package, not the embedded copy, even when
/// the bundler resolves real paths (tsconfig `paths`). Loose files at the
/// install root (lockfile metadata) are not needed for resolution and are left
/// out. The view is removed when the returned `TempDir` drops; `zfb dev`
/// rebuilds it when a package is added or removed ([`DevNodeModulesViews`]).
fn merged_node_modules_view(project: &Path, embedded: &Path) -> Result<tempfile::TempDir> {
    let view = tempfile::Builder::new()
        .prefix("zfb-node-modules-view-")
        .tempdir()
        .context("creating the merged node_modules view")?;
    let root = view.path().join("node_modules");
    std::fs::create_dir(&root)?;
    merge_entries(project, &root, Source::Project)?;
    merge_entries(embedded, &root, Source::Embedded)?;
    Ok(view)
}

#[derive(Clone, Copy, PartialEq)]
enum Source {
    Project,
    Embedded,
}

fn merge_entries(source: &Path, dest: &Path, from: Source) -> Result<()> {
    for entry in
        std::fs::read_dir(source).with_context(|| format!("reading {}", source.display()))?
    {
        let entry = entry?;
        let name = entry.file_name();
        let target = entry.path();
        if !target.is_dir() {
            continue;
        }
        let link = dest.join(&name);
        let is_scope = name.to_string_lossy().starts_with('@');
        if is_scope {
            if !link.exists() {
                std::fs::create_dir(&link)?;
            }
            if link.is_dir() && !std::fs::symlink_metadata(&link)?.file_type().is_symlink() {
                merge_entries(&target, &link, from)?;
            }
            continue;
        }
        if std::fs::symlink_metadata(&link).is_ok() {
            // Already provided by the project install: the project wins.
            debug_assert!(
                from == Source::Embedded,
                "duplicate entry {}",
                link.display()
            );
            continue;
        }
        match from {
            Source::Project => zfb_types::directory_link::create(&target, &link)
                .with_context(|| format!("linking {} -> {}", link.display(), target.display()))?,
            Source::Embedded => copy_tree(&target, &link)?,
        }
    }
    Ok(())
}

fn copy_tree(source: &Path, dest: &Path) -> Result<()> {
    std::fs::create_dir(dest).with_context(|| format!("creating {}", dest.display()))?;
    for entry in
        std::fs::read_dir(source).with_context(|| format!("reading {}", source.display()))?
    {
        let entry = entry?;
        let to = dest.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &to)?;
        } else {
            std::fs::copy(entry.path(), &to)
                .with_context(|| format!("copying {}", entry.path().display()))?;
        }
    }
    Ok(())
}

/// Validate the full target list before reducing it to SSR's name-only set.
fn validated_island_names(islands: &[zfb_islands::Island]) -> Result<Vec<String>> {
    let manifest = zfb_islands::Manifest::from_islands(islands);
    if let Some(collision) = manifest.collisions().first() {
        anyhow::bail!(
            "ambiguous owned island marker {:?}: {} export {:?} and {} export {:?}",
            collision.name,
            collision.kept_path.display(),
            collision.kept_export,
            collision.dropped_path.display(),
            collision.dropped_export,
        );
    }
    let names: std::collections::BTreeSet<_> = islands
        .iter()
        .map(|island| island.marker_name.clone())
        .collect();
    Ok(names.into_iter().collect())
}

fn canonical_authored_css_paths(project_root: &Path) -> std::collections::BTreeSet<PathBuf> {
    let mut paths = std::collections::BTreeSet::new();
    if let Some(entry) = crate::commands::build::resolve_input_global_css(project_root) {
        if let Ok(canonical_entry) = std::fs::canonicalize(&entry) {
            paths.insert(canonical_entry);
        }
        paths.extend(zfb_css::resolve_css_imports(&entry, project_root));
    }
    paths
}

/// Decide whether this bundle arms the render-region sentinel markers
/// (epic #2421).
///
/// `zfb_build::bundle()` is shared by `zfb build` and `zfb dev`, so the
/// contract's "never dev" half is enforced here — the one place that knows
/// which command is running. The `Production` gate makes a dev tick
/// incapable of emitting markers however the project is configured, which
/// is what keeps the dev-served HTML free of sentinels nothing ever strips.
///
/// `config.emit_render_artifacts` carries the CLI-resolved effective value:
/// `commands::build` writes `resolve_emit_render_artifacts`'s result back
/// into the config before assembling this input.
fn emit_render_artifacts_for_bundle(bundle_mode: BundleMode, config: &Config) -> bool {
    matches!(bundle_mode, BundleMode::Production) && config.emit_render_artifacts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssr_names_reject_collision_before_name_projection() {
        let islands = vec![
            zfb_islands::Island::with_marker_name("A", "/components/duo.tsx", "Same"),
            zfb_islands::Island::with_marker_name("B", "/components/duo.tsx", "Same"),
        ];
        let error = validated_island_names(&islands).unwrap_err();
        assert!(error.to_string().contains("ambiguous owned island marker"));
    }

    #[test]
    fn ssr_names_equal_validated_registry_markers() {
        let islands = vec![
            zfb_islands::Island::with_marker_name("default", "/components/a.tsx", "A"),
            zfb_islands::Island::with_marker_name("B", "/components/b.tsx", "B"),
        ];
        assert_eq!(validated_island_names(&islands).unwrap(), ["A", "B"]);
    }

    #[test]
    fn injected_worker_only_ssr_preflight_rejects_marker_collision_before_projection() {
        let project = tempfile::tempdir().expect("worker-only SSR fixture");
        let root = project.path();
        let routes = root.join(".zudo-doc/routes");
        let components = root.join("components");
        std::fs::create_dir_all(&routes).expect("create injected route directory");
        std::fs::create_dir_all(&components).expect("create component directory");

        std::fs::write(
            components.join("first.tsx"),
            "\"use client\"; export function WorkerOnlyTwin() { return null; }\n",
        )
        .expect("write first colliding target");
        std::fs::write(
            components.join("second.tsx"),
            "\"use client\"; export function WorkerOnlyTwin() { return null; }\n",
        )
        .expect("write second colliding target");
        let injected_entry = routes.join("worker-only.tsx");
        std::fs::write(
            &injected_entry,
            "import { Island } from \"@takazudo/zfb\";\n\
             import { WorkerOnlyTwin as First } from \"../../components/first\";\n\
             import { WorkerOnlyTwin as Second } from \"../../components/second\";\n\
             export default function WorkerOnlyRoute() { return <><Island><First /></Island><Island><Second /></Island></>; }\n",
        )
        .expect("write injected worker-only route");

        // There is deliberately no pages/ route: this injected route is the
        // sole SSR entry, as in a worker-only route set. Preflight must validate
        // its full target identities before projecting marker names into the
        // worker bundler input.
        let result = assemble_bundler_input(
            root,
            &root.join(".zfb-build"),
            &Config::default(),
            BundleMode::Production,
            CssModuleFailMode::HardFail,
            None,
            Vec::new(),
            Vec::new(),
            None,
            None,
            vec![injected_entry],
        );
        let error = match result {
            Ok(_) => panic!("worker-only SSR preparation accepted duplicate marker identities"),
            Err(error) => error,
        };

        let diagnostic = format!("{error:#}");
        assert!(
            diagnostic.contains("ambiguous owned island marker"),
            "{diagnostic}"
        );
        assert!(diagnostic.contains("WorkerOnlyTwin"), "{diagnostic}");
        assert!(diagnostic.contains("components/first.tsx"), "{diagnostic}");
        assert!(diagnostic.contains("components/second.tsx"), "{diagnostic}");
    }

    /// #5327: zfb 10.1.0 failed `zfb dev`'s bundle on one page with a syntax
    /// error, at the owned-island preflight before the bundler ran, so every
    /// route answered 404. Through the real dev bundle entry (no V8): the
    /// bundle succeeds, the broken page is an error module, the other pages
    /// and their islands are kept. `zfb build` still fails on it.
    #[test]
    fn a_dev_bundle_keeps_the_other_pages_when_one_has_a_syntax_error() {
        let _live = zfb_build::bundler::lock_live_dev_errors_for_tests();
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = &tmp.path().canonicalize().unwrap();
        let pages = root.join("pages");
        let components = root.join("components");
        std::fs::create_dir_all(&pages).unwrap();
        std::fs::create_dir_all(&components).unwrap();
        std::fs::write(
            components.join("probe.tsx"),
            "\"use client\";\nexport function Probe() { return <button>probe</button>; }\n",
        )
        .unwrap();
        std::fs::write(
            pages.join("index.tsx"),
            "import { Island } from \"@takazudo/zfb\";\n\
             import { Probe } from \"../components/probe\";\n\
             export default function Home() { return <html><body><Island when=\"load\"><Probe /></Island></body></html>; }\n",
        )
        .unwrap();
        std::fs::write(
            pages.join("broken.tsx"),
            "export default function Broken() {\n  return <main>;\n}\n",
        )
        .unwrap();
        let assemble = |mode| {
            assemble_bundler_input(
                root,
                &root.join(".zfb-build"),
                &Config::default(),
                mode,
                CssModuleFailMode::WarnAndEmpty,
                None,
                Vec::new(),
                Vec::new(),
                None,
                None,
                Vec::new(),
            )
            .and_then(|assembled| {
                let names = assembled.bundler_input.zudo_react_island_names.clone();
                zfb_build::bundler::bundle(assembled.bundler_input).map(|out| (out, names))
            })
        };

        let (output, names) = assemble(BundleMode::Development).expect("dev bundle");
        assert_eq!(names.map(|n| n.len()), Some(1), "the other page's island");
        let bundle = std::fs::read_to_string(&output.bundle_path).unwrap();
        assert!(
            bundle.contains("syntax error in pages/broken.tsx:3:1"),
            "the broken page is an error module"
        );
        let mut routes: Vec<_> = output
            .manifest
            .routes
            .iter()
            .map(|r| r.route.as_str())
            .collect();
        routes.sort();
        assert_eq!(routes, ["/", "/broken"]);

        let error = assemble(BundleMode::Production).expect_err("zfb build fails as before");
        assert!(format!("{error:#}").contains("broken.tsx"), "{error:#}");

        // The dev islands bundle keeps the other page's island too.
        let islands = |mode, policy| {
            crate::commands::build::prepare_default_islands_payload(
                root,
                &pages,
                &[],
                &root.join(".zfb-build/dev-assets"),
                None,
                mode,
                &crate::commands::build::IslandsPluginConfig::default(),
                policy,
                None,
                false,
            )
            .expect("islands payload")
            .0
        };
        let dev = islands(
            zfb_islands::BundleMode::Development,
            crate::commands::build::IslandsGlobPolicy::WarnAndSkip,
        );
        assert!(dev.is_some(), "dev keeps the islands bundle");
        let build = islands(
            zfb_islands::BundleMode::Production,
            crate::commands::build::IslandsGlobPolicy::HardError,
        );
        assert!(
            build.is_none(),
            "zfb build: ZB015 and no islands, as before"
        );
    }

    /// #5350: a syntax error in a component one page imports failed the
    /// whole dev bundle, so every page answered with that error. Through the
    /// real dev bundle entry (no V8): the bundle succeeds, the component is a
    /// stub with its export names that throws its error with the position
    /// when used, and `zfb build` still fails on it.
    #[test]
    fn a_dev_bundle_keeps_the_other_pages_when_an_imported_component_is_broken() {
        let _live = zfb_build::bundler::lock_live_dev_errors_for_tests();
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = &tmp.path().canonicalize().unwrap();
        let pages = root.join("pages");
        let components = root.join("components");
        std::fs::create_dir_all(&pages).unwrap();
        std::fs::create_dir_all(&components).unwrap();
        std::fs::write(
            components.join("card.tsx"),
            "export function Card() {\n  return <div>;\n}\nexport default Card;\n",
        )
        .unwrap();
        std::fs::write(
            pages.join("a.tsx"),
            "import Card, { Card as Named } from \"../components/card\";\n\
             export default function A() { return <html><body><Card /><Named /></body></html>; }\n",
        )
        .unwrap();
        // A CSS module is loaded as JavaScript once materialised; its CSS is
        // not a script with a syntax error.
        std::fs::write(components.join("b.module.css"), ".b { color: red; }\n").unwrap();
        std::fs::write(
            pages.join("b.tsx"),
            "import styles from \"../components/b.module.css\";\n\
             export default function B() { return <html><body class={styles.b}>b</body></html>; }\n",
        )
        .unwrap();
        let unused = components.join("unused.tsx");
        std::fs::write(&unused, "export const Unused = () => <p>;\n").unwrap();
        let assemble = |mode| {
            assemble_bundler_input(
                root,
                &root.join(".zfb-build"),
                &Config::default(),
                mode,
                CssModuleFailMode::WarnAndEmpty,
                None,
                Vec::new(),
                Vec::new(),
                None,
                None,
                Vec::new(),
            )
            .and_then(|assembled| zfb_build::bundler::bundle(assembled.bundler_input))
        };

        let output = assemble(BundleMode::Development).expect("dev bundle");
        let bundle = std::fs::read_to_string(&output.bundle_path).unwrap();
        assert!(
            bundle.contains("syntax error in components/card.tsx:3:1"),
            "the component is a stub that throws its error"
        );
        let stubbed_css: Vec<_> = walkdir::WalkDir::new(root.join(".zfb-build"))
            .into_iter()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name() == "b.module.css")
            .filter(|entry| {
                std::fs::read_to_string(entry.path()).is_ok_and(|text| text.contains("zfbStub"))
            })
            .map(|entry| entry.path().to_path_buf())
            .collect();
        assert!(
            stubbed_css.is_empty(),
            "a CSS module is not a stub: {stubbed_css:?}"
        );
        let mut routes: Vec<_> = output
            .manifest
            .routes
            .iter()
            .map(|r| r.route.as_str())
            .collect();
        routes.sort();
        assert_eq!(routes, ["/a", "/b"]);
        assert!(
            !zfb_build::bundler::syntax_error_reported(&unused),
            "a broken file no page imports stays quiet"
        );

        let error = assemble(BundleMode::Production).expect_err("zfb build fails as before");
        assert!(format!("{error:#}").contains("card.tsx"), "{error:#}");
    }

    /// #5315: one syntax error in a module a page imports was printed by the
    /// islands scanner (ZB015, dropping every island) and again by the dev
    /// bundle. Through the real dev entries (no V8): the islands payload
    /// keeps the other islands and reports the module once; the dev bundle
    /// then names it only as reported above. `zfb build` keeps the full
    /// failure.
    #[test]
    fn a_dev_syntax_error_in_an_imported_module_is_reported_once() {
        let _live = zfb_build::bundler::lock_live_dev_errors_for_tests();
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = &tmp.path().canonicalize().unwrap();
        let pages = root.join("pages");
        let components = root.join("components");
        std::fs::create_dir_all(&pages).unwrap();
        std::fs::create_dir_all(&components).unwrap();
        std::fs::write(
            components.join("probe.tsx"),
            "\"use client\";\nexport function Probe() { return <button>probe</button>; }\n",
        )
        .unwrap();
        std::fs::write(components.join("helper.ts"), "export const label = ;\n").unwrap();
        std::fs::write(
            pages.join("index.tsx"),
            "import { Island } from \"@takazudo/zfb\";\n\
             import { Probe } from \"../components/probe\";\n\
             export default function Home() { return <html><body><Island when=\"load\"><Probe /></Island></body></html>; }\n",
        )
        .unwrap();
        std::fs::write(
            pages.join("uses.tsx"),
            "import { label } from \"../components/helper\";\n\
             export default function Uses() { return <html><body>{label}</body></html>; }\n",
        )
        .unwrap();
        let helper = components.join("helper.ts");
        let islands = |mode, policy| {
            crate::commands::build::prepare_default_islands_payload(
                root,
                &pages,
                &[],
                &root.join(".zfb-build/dev-assets"),
                None,
                mode,
                &crate::commands::build::IslandsPluginConfig::default(),
                policy,
                None,
                false,
            )
            .expect("islands payload")
        };
        // Each save below is its own dev tick, and the orchestrator starts a
        // tick epoch before it prepares; without that, the dev islands scan
        // of an earlier save would be reused (#5269).
        let assemble = |mode| {
            zfb_build::begin_tick_epoch();
            assemble_bundler_input(
                root,
                &root.join(".zfb-build"),
                &Config::default(),
                mode,
                CssModuleFailMode::WarnAndEmpty,
                None,
                Vec::new(),
                Vec::new(),
                None,
                None,
                Vec::new(),
            )
            .and_then(|assembled| zfb_build::bundler::bundle(assembled.bundler_input))
        };

        let build = islands(
            zfb_islands::BundleMode::Production,
            crate::commands::build::IslandsGlobPolicy::HardError,
        );
        assert!(
            build.0.is_none(),
            "zfb build: ZB015 and no islands, as before"
        );
        assert!(!zfb_build::bundler::syntax_error_reported(&helper));
        let error = assemble(BundleMode::Production).expect_err("zfb build fails as before");
        let error = format!("{error:#}");
        assert!(error.contains("helper.ts"), "{error}");
        assert!(!error.contains("reported above"), "{error}");
        assert!(!zfb_build::bundler::syntax_error_reported(&helper));

        let (payload, names, _) = islands(
            zfb_islands::BundleMode::Development,
            crate::commands::build::IslandsGlobPolicy::WarnAndSkip,
        );
        assert!(payload.is_some(), "dev keeps the other islands");
        assert_eq!(names.len(), 1, "{names:?}");
        assert!(
            zfb_build::bundler::syntax_error_reported(&helper),
            "the islands scan reported the helper"
        );
        // #5350: the helper stands in for a stub that throws when used, so
        // the dev bundle succeeds and only the page using it fails.
        let helper_stub = |output: &zfb_build::bundler::BundlerOutput| {
            std::fs::read_to_string(&output.bundle_path)
                .unwrap()
                .contains("syntax error in components/helper.ts:1:")
        };
        let output = assemble(BundleMode::Development).expect("dev bundle with a stub");
        assert!(helper_stub(&output), "the helper is a throwing stub");

        // A new change to the file is reported again.
        std::fs::write(&helper, "export const label = ;;\n").unwrap();
        assert!(!zfb_build::bundler::syntax_error_reported(&helper));
        let output = assemble(BundleMode::Development).expect("still a stub");
        assert!(helper_stub(&output));
        assert!(
            zfb_build::bundler::syntax_error_reported(&helper),
            "the preflight reported the changed helper"
        );

        // Fixed, then the same break saved again (undo, redo): printed again.
        std::fs::write(&helper, "export const label = 'ok';\n").unwrap();
        let output = assemble(BundleMode::Development).expect("fixed");
        assert!(!helper_stub(&output), "the fixed helper is bundled");
        std::fs::write(&helper, "export const label = ;;\n").unwrap();
        assert!(!zfb_build::bundler::syntax_error_reported(&helper));
        let output = assemble(BundleMode::Development).expect("broken again");
        assert!(helper_stub(&output));
        assert!(zfb_build::bundler::syntax_error_reported(&helper));
    }

    /// #5315: a `.ts` module with an angle-bracket type assertion parses for
    /// the SSR bundle but not for the islands scanner (which reads TSX). In
    /// `zfb dev` that module alone is left out with ZB015: the other islands
    /// stay, the bundle succeeds, and it is not taken for a syntax error.
    #[test]
    fn a_module_only_the_islands_scanner_cannot_parse_is_left_out_alone() {
        let _live = zfb_build::bundler::lock_live_dev_errors_for_tests();
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = &tmp.path().canonicalize().unwrap();
        let pages = root.join("pages");
        let components = root.join("components");
        std::fs::create_dir_all(&pages).unwrap();
        std::fs::create_dir_all(&components).unwrap();
        std::fs::write(
            components.join("probe.tsx"),
            "\"use client\";\nexport function Probe() { return <button>probe</button>; }\n",
        )
        .unwrap();
        std::fs::write(
            components.join("cast.ts"),
            "const raw: unknown = 'cast';\nexport const label = <string>raw;\n",
        )
        .unwrap();
        std::fs::write(
            pages.join("index.tsx"),
            "import { Island } from \"@takazudo/zfb\";\n\
             import { Probe } from \"../components/probe\";\n\
             import { label } from \"../components/cast\";\n\
             export default function Home() { return <html><body>{label}<Island when=\"load\"><Probe /></Island></body></html>; }\n",
        )
        .unwrap();
        let cast = components.join("cast.ts");

        let (payload, names, _) = crate::commands::build::prepare_default_islands_payload(
            root,
            &pages,
            &[],
            &root.join(".zfb-build/dev-assets"),
            None,
            zfb_islands::BundleMode::Development,
            &crate::commands::build::IslandsPluginConfig::default(),
            crate::commands::build::IslandsGlobPolicy::WarnAndSkip,
            None,
            false,
        )
        .expect("islands payload");
        assert!(payload.is_some(), "the other islands stay");
        assert_eq!(names.len(), 1, "{names:?}");
        assert!(!zfb_build::bundler::syntax_error_reported(&cast));

        let assembled = assemble_bundler_input(
            root,
            &root.join(".zfb-build"),
            &Config::default(),
            BundleMode::Development,
            CssModuleFailMode::WarnAndEmpty,
            None,
            Vec::new(),
            Vec::new(),
            None,
            None,
            Vec::new(),
        )
        .expect("dev bundle input");
        assert_eq!(
            assembled
                .bundler_input
                .zudo_react_island_names
                .as_ref()
                .map(|n| n.len()),
            Some(1)
        );
        zfb_build::bundler::bundle(assembled.bundler_input).expect("the SSR bundle parses it");
    }

    /// #5315: a syntax error only the SSR bundle's parser rejects (SWC
    /// recovers from an unclosed block at the end of the file) failed both
    /// the dev islands bundle and the SSR bundle, each printing the whole
    /// diagnostic. In `zfb dev` whichever runs second names it only as
    /// reported above; `zfb build` keeps the full failure.
    #[test]
    fn a_dev_syntax_error_in_an_island_is_printed_by_one_bundle() {
        let _live = zfb_build::bundler::lock_live_dev_errors_for_tests();
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = &tmp.path().canonicalize().unwrap();
        let pages = root.join("pages");
        let components = root.join("components");
        std::fs::create_dir_all(&pages).unwrap();
        std::fs::create_dir_all(&components).unwrap();
        let probe = components.join("probe.tsx");
        std::fs::write(
            &probe,
            "\"use client\";\nexport function Probe() { return <button>probe</button>;\n",
        )
        .unwrap();
        std::fs::write(
            pages.join("index.tsx"),
            "import { Island } from \"@takazudo/zfb\";\n\
             import { Probe } from \"../components/probe\";\n\
             export default function Home() { return <html><body><Island when=\"load\"><Probe /></Island></body></html>; }\n",
        )
        .unwrap();
        let islands = |mode, policy| {
            crate::commands::build::prepare_default_islands_payload(
                root,
                &pages,
                &[],
                &root.join(".zfb-build/dev-assets"),
                None,
                mode,
                &crate::commands::build::IslandsPluginConfig::default(),
                policy,
                None,
                false,
            )
            .map(|_| ())
            .map_err(|error| format!("{error:#}"))
        };
        let bundle = |mode| {
            assemble_bundler_input(
                root,
                &root.join(".zfb-build"),
                &Config::default(),
                mode,
                CssModuleFailMode::WarnAndEmpty,
                None,
                Vec::new(),
                Vec::new(),
                None,
                None,
                Vec::new(),
            )
            .and_then(|assembled| zfb_build::bundler::bundle(assembled.bundler_input))
            .map(|_| ())
            .map_err(|error| format!("{error:#}"))
        };

        for error in [
            islands(
                zfb_islands::BundleMode::Production,
                crate::commands::build::IslandsGlobPolicy::HardError,
            )
            .expect_err("zfb build fails"),
            bundle(BundleMode::Production).expect_err("zfb build fails"),
        ] {
            assert!(error.contains("PARSE_ERROR"), "{error}");
        }
        assert!(!zfb_build::bundler::syntax_error_reported(&probe));

        let first = islands(
            zfb_islands::BundleMode::Development,
            crate::commands::build::IslandsGlobPolicy::WarnAndSkip,
        )
        .expect_err("the island cannot bundle");
        assert!(
            first.contains("PARSE_ERROR"),
            "the first failure is whole: {first}"
        );
        let second = bundle(BundleMode::Development).expect_err("the page cannot bundle");
        assert!(
            second.contains("syntax error in components/probe.tsx (reported above)")
                && !second.contains("PARSE_ERROR"),
            "{second}"
        );
    }

    /// #5315: an island with a syntax error both parsers reject is reported
    /// once by the dev islands scan; the scans and the bundle then name it
    /// only as reported above, never as an unexported binding.
    #[test]
    fn a_dev_island_with_a_syntax_error_is_reported_once() {
        let _live = zfb_build::bundler::lock_live_dev_errors_for_tests();
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = &tmp.path().canonicalize().unwrap();
        let pages = root.join("pages");
        let components = root.join("components");
        std::fs::create_dir_all(&pages).unwrap();
        std::fs::create_dir_all(&components).unwrap();
        let probe = components.join("probe.tsx");
        std::fs::write(
            &probe,
            "\"use client\";\nexport function Probe() { return <button>probe; }\n",
        )
        .unwrap();
        std::fs::write(
            pages.join("index.tsx"),
            "import { Island } from \"@takazudo/zfb\";\n\
             import { Probe } from \"../components/probe\";\n\
             export default function Home() { return <html><body><Island when=\"load\"><Probe /></Island></body></html>; }\n",
        )
        .unwrap();
        let islands = crate::commands::build::prepare_default_islands_payload(
            root,
            &pages,
            &[],
            &root.join(".zfb-build/dev-assets"),
            None,
            zfb_islands::BundleMode::Development,
            &crate::commands::build::IslandsPluginConfig::default(),
            crate::commands::build::IslandsGlobPolicy::WarnAndSkip,
            None,
            false,
        )
        .expect("the dev islands payload reports it and goes on");
        assert!(islands.0.is_none(), "no islands while the island is broken");
        assert!(zfb_build::bundler::syntax_error_reported(&probe));
        let error = assemble_bundler_input(
            root,
            &root.join(".zfb-build"),
            &Config::default(),
            BundleMode::Development,
            CssModuleFailMode::WarnAndEmpty,
            None,
            Vec::new(),
            Vec::new(),
            None,
            None,
            Vec::new(),
        )
        .and_then(|assembled| zfb_build::bundler::bundle(assembled.bundler_input))
        .map(|_| ())
        .expect_err("the page cannot bundle");
        let error = format!("{error:#}");
        assert!(
            error.contains("syntax error in components/probe.tsx (reported above)")
                && !error.contains("not exported"),
            "{error}"
        );
    }

    fn config_with(emit_render_artifacts: bool) -> Config {
        Config {
            emit_render_artifacts,
            ..Config::default()
        }
    }

    #[test]
    fn trailing_slash_dispatch_is_dev_only_and_follows_the_config() {
        let slash = Config {
            trailing_slash: true,
            ..Config::default()
        };
        assert!(dev_trailing_slash_dispatch_for_bundle(
            BundleMode::Development,
            &slash
        ));
        assert!(!dev_trailing_slash_dispatch_for_bundle(
            BundleMode::Production,
            &slash
        ));
        assert!(!dev_trailing_slash_dispatch_for_bundle(
            BundleMode::Development,
            &Config::default()
        ));
    }

    #[test]
    fn build_arms_render_artifacts_only_when_the_config_flag_is_on() {
        assert!(emit_render_artifacts_for_bundle(
            BundleMode::Production,
            &config_with(true)
        ));
        assert!(!emit_render_artifacts_for_bundle(
            BundleMode::Production,
            &config_with(false)
        ));
    }

    #[test]
    fn dev_never_arms_render_artifacts_even_with_the_config_flag_on() {
        // The dev-leak guard: `zfb dev` shares `bundle()` with `zfb build`,
        // and a project may legitimately carry `emitRenderArtifacts: true`
        // in `zfb.config.ts` while running the dev server. No marker may
        // reach a dev-served page — nothing strips them there.
        assert!(!emit_render_artifacts_for_bundle(
            BundleMode::Development,
            &config_with(true)
        ));
        assert!(!emit_render_artifacts_for_bundle(
            BundleMode::Development,
            &config_with(false)
        ));
    }

    #[test]
    fn authored_css_paths_include_entry_and_transitive_import_closure() {
        let project = tempfile::tempdir().unwrap();
        let styles = project.path().join("styles");
        std::fs::create_dir_all(&styles).unwrap();
        std::fs::write(
            styles.join("global.css"),
            "@import \"./vendor.css\";\nbody {}\n",
        )
        .unwrap();
        std::fs::write(
            styles.join("vendor.css"),
            "@import \"./tokens.css\";\n.vendor {}\n",
        )
        .unwrap();
        std::fs::write(styles.join("tokens.css"), ":root {}\n").unwrap();

        let paths = canonical_authored_css_paths(project.path());
        let expected: std::collections::BTreeSet<PathBuf> =
            ["global.css", "vendor.css", "tokens.css"]
                .into_iter()
                .map(|name| std::fs::canonicalize(styles.join(name)).unwrap())
                .collect();
        assert_eq!(paths, expected);
    }
}

#[cfg(test)]
mod islands_scan_tests {
    use super::*;
    use crate::commands::build::{
        build_default_islands_payload_with_bundle_options, derive_default_islands_build_token,
        run_islands_scan, IslandsGlobPolicy, IslandsPluginConfig, IslandsScanSeed, IslandsScanSlot,
    };

    /// A page with one island that imports `virtual:message`.
    fn write_project(root: &Path) {
        std::fs::create_dir_all(root.join("pages")).unwrap();
        std::fs::create_dir_all(root.join("components")).unwrap();
        std::fs::write(
            root.join("components/counter.tsx"),
            "\"use client\";\n\
             import { message } from \"virtual:message\";\n\
             export function Counter() { return <button>{message}</button>; }\n",
        )
        .unwrap();
        std::fs::write(
            root.join("pages/index.tsx"),
            "import { Island } from \"@takazudo/zfb\";\n\
             import { Counter } from \"../components/counter\";\n\
             export default function Home() { return <html><body><Island when=\"load\"><Counter /></Island></body></html>; }\n",
        )
        .unwrap();
    }

    fn plugin_config(message: &str) -> IslandsPluginConfig {
        IslandsPluginConfig {
            alias_entries: Vec::new(),
            virtual_modules: vec![(
                "virtual:message".to_string(),
                format!("export const message = {message:?};\n"),
            )],
        }
    }

    fn emit(root: &Path, config: &IslandsPluginConfig, slot: Option<&IslandsScanSlot>) -> Vec<u8> {
        let (payload, names) = build_default_islands_payload_with_bundle_options(
            root,
            &root.join("pages"),
            &[],
            &root.join("dist"),
            None,
            zfb_islands::BundleMode::Production,
            config,
            IslandsGlobPolicy::HardError,
            None,
            slot,
        )
        .expect("islands payload");
        assert_eq!(names.len(), 1, "{names:?}");
        payload.expect("payload").bytes
    }

    fn seed(
        root: &Path,
        config: &IslandsPluginConfig,
        mode: zfb_islands::BundleMode,
    ) -> IslandsScanSeed {
        IslandsScanSeed::new(
            root,
            crate::commands::build::islands_scan_entries(&root.join("pages"), &[], None, mode),
            &[],
            config,
            None,
            mode,
        )
    }

    /// #5269: `zfb build` scans once for the preflight, the build token and
    /// the emission, and the emitted islands bundle is byte-for-byte the one
    /// an emission with its own scan produces.
    #[test]
    fn the_preflight_token_and_emission_share_one_scan_5269() {
        let tmp = tempfile::tempdir().unwrap();
        let root = &tmp.path().canonicalize().unwrap();
        write_project(root);
        let config = plugin_config("shared");
        let slot = IslandsScanSlot::default();

        let assembled = assemble_bundler_input_with_islands_scan(
            root,
            &root.join(".zfb-build"),
            &Config::default(),
            BundleMode::Production,
            CssModuleFailMode::HardFail,
            None,
            config.alias_entries.clone(),
            config.virtual_modules.clone(),
            None,
            None,
            Vec::new(),
            &slot,
        )
        .expect("bundle input");
        assert_eq!(
            assembled.bundler_input.zudo_react_island_names,
            Some(vec!["Counter".to_string()])
        );
        assert_eq!(slot.scans(), 1, "the preflight and the token share a scan");

        let shared = emit(root, &config, Some(&slot));
        assert_eq!(slot.scans(), 1, "the emission reuses the scan");
        assert_eq!(shared, emit(root, &config, None));
        assert!(String::from_utf8_lossy(&shared).contains("shared"));
    }

    /// #5269: a plugin that changes a virtual module between two readers
    /// (as a hook may between the token and the emission) makes the second
    /// reader scan again, and its output carries the new source.
    #[test]
    fn a_changed_virtual_module_scans_again_5269() {
        let tmp = tempfile::tempdir().unwrap();
        let root = &tmp.path().canonicalize().unwrap();
        write_project(root);
        let slot = IslandsScanSlot::default();
        let first = plugin_config("first-message");
        derive_default_islands_build_token(
            root,
            &[],
            &root.join("dist"),
            None,
            zfb_islands::BundleMode::Production,
            &first,
            &slot,
        )
        .expect("token");
        assert_eq!(slot.scans(), 1);

        let second = plugin_config("second-message");
        let bytes = emit(root, &second, Some(&slot));
        assert_eq!(slot.scans(), 2, "a changed virtual module scans again");
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("second-message"), "{text}");
        assert!(!text.contains("first-message"), "{text}");
    }

    /// #5269: every input of the scan is part of the key; one different
    /// field scans again.
    #[test]
    fn an_islands_scan_is_reused_only_for_equal_inputs_5269() {
        let tmp = tempfile::tempdir().unwrap();
        let root = &tmp.path().canonicalize().unwrap();
        write_project(root);
        let slot = IslandsScanSlot::default();
        let config = plugin_config("a");
        let production = seed(root, &config, zfb_islands::BundleMode::Production);

        let (first, _, _) = run_islands_scan(&production, Some(&slot));
        let (again, _, _) = run_islands_scan(&production, Some(&slot));
        assert!(std::sync::Arc::ptr_eq(&first.unwrap(), &again.unwrap()));
        assert_eq!(slot.scans(), 1);

        let mut aliased = config.clone();
        aliased.alias_entries.push((
            "@alias".to_string(),
            root.join("components").display().to_string(),
        ));
        for (step, changed) in [
            (
                "virtual module",
                seed(
                    root,
                    &plugin_config("b"),
                    zfb_islands::BundleMode::Production,
                ),
            ),
            (
                "alias",
                seed(root, &aliased, zfb_islands::BundleMode::Production),
            ),
            (
                "mode",
                seed(root, &config, zfb_islands::BundleMode::Development),
            ),
            (
                "bundle config",
                IslandsScanSeed::new(
                    root,
                    crate::commands::build::islands_scan_entries(
                        &root.join("pages"),
                        &[],
                        None,
                        zfb_islands::BundleMode::Production,
                    ),
                    &[],
                    &config,
                    Some(&crate::config::BundleConfig {
                        exclude: Some(vec!["fixtures/**".to_string()]),
                        ..Default::default()
                    }),
                    zfb_islands::BundleMode::Production,
                ),
            ),
        ] {
            let before = slot.scans();
            run_islands_scan(&changed, Some(&slot)).0.expect(step);
            assert_eq!(slot.scans(), before + 1, "{step} must scan again");
            run_islands_scan(&production, Some(&slot)).0.expect(step);
            assert_eq!(
                slot.scans(),
                before + 2,
                "back to the first inputs scans again"
            );
        }

        std::fs::write(
            root.join("pages/about.tsx"),
            "export default function About() { return <p>about</p>; }\n",
        )
        .unwrap();
        let more_pages = seed(root, &config, zfb_islands::BundleMode::Production);
        assert_ne!(more_pages, production);
        let before = slot.scans();
        run_islands_scan(&more_pages, Some(&slot))
            .0
            .expect("added page");
        assert_eq!(slot.scans(), before + 1, "an added page scans again");

        slot.clear();
        run_islands_scan(&more_pages, Some(&slot))
            .0
            .expect("cleared");
        assert_eq!(slot.scans(), before + 2, "a cleared slot scans again");
    }

    /// Run `step` until no tick started during it, so a tick another test
    /// starts does not count as a miss here, and check its result from that
    /// run.
    fn within_one_tick<T>(mut step: impl FnMut() -> T, check: impl FnOnce(T)) {
        for _ in 0..50 {
            let epoch = zfb_build::tick_epoch();
            let result = step();
            if zfb_build::tick_epoch() == epoch {
                return check(result);
            }
        }
        panic!("ticks kept starting");
    }

    /// #5269: in `zfb dev` the tick's islands rebundle reuses the scan of the
    /// SSR bundle preflight, and the next tick scans again.
    #[test]
    fn a_dev_tick_rebundle_reuses_the_preflight_scan_only_in_that_tick_5269() {
        let tmp = tempfile::tempdir().unwrap();
        let root = &tmp.path().canonicalize().unwrap();
        write_project(root);
        let config = plugin_config("dev");
        let slot = IslandsScanSlot::per_tick();
        let rebundle = |slot: &IslandsScanSlot| {
            crate::commands::build::prepare_default_islands_payload_with_scan(
                root,
                &root.join("pages"),
                &[],
                &root.join(".zfb-build/dev-assets"),
                None,
                zfb_islands::BundleMode::Development,
                &config,
                IslandsGlobPolicy::WarnAndSkip,
                None,
                false,
                Some(slot),
            )
            .expect("dev islands payload")
        };

        within_one_tick(
            || {
                // A retry must not reuse the scan of the interrupted run.
                slot.clear();
                let before = slot.scans();
                assemble_bundler_input_with_islands_scan(
                    root,
                    &root.join(".zfb-build"),
                    &Config::default(),
                    BundleMode::Development,
                    CssModuleFailMode::WarnAndEmpty,
                    None,
                    config.alias_entries.clone(),
                    config.virtual_modules.clone(),
                    None,
                    None,
                    Vec::new(),
                    &slot,
                )
                .expect("dev bundle input");
                let (payload, _, token) = rebundle(&slot);
                (payload.is_some() && token.is_some(), slot.scans() - before)
            },
            |(published, scans)| {
                assert!(published);
                assert_eq!(scans, 1, "one scan for the whole tick");
            },
        );

        let before = slot.scans();
        zfb_build::begin_tick_epoch();
        rebundle(&slot);
        assert_eq!(slot.scans(), before + 1, "the next tick scans again");
    }

    /// #5269: a failed scan is never reused.
    #[test]
    fn a_failed_islands_scan_is_not_reused_5269() {
        let tmp = tempfile::tempdir().unwrap();
        let root = &tmp.path().canonicalize().unwrap();
        write_project(root);
        std::fs::write(
            root.join("components/counter.tsx"),
            "\"use client\";\n\
             import text from \"./missing.txt?raw\";\n\
             export function Counter() { return <button>{text}</button>; }\n",
        )
        .unwrap();
        let slot = IslandsScanSlot::default();
        let seed = seed(
            root,
            &plugin_config("a"),
            zfb_islands::BundleMode::Production,
        );
        assert!(run_islands_scan(&seed, Some(&slot)).0.is_err());
        assert!(run_islands_scan(&seed, Some(&slot)).0.is_err());
        assert_eq!(slot.scans(), 2, "a failed scan is not kept");

        std::fs::write(root.join("components/missing.txt"), "found").unwrap();
        run_islands_scan(&seed, Some(&slot)).0.expect("fixed");
        run_islands_scan(&seed, Some(&slot)).0.expect("reused");
        assert_eq!(slot.scans(), 3);
    }
}

#[cfg(test)]
mod merged_view_tests {
    use super::*;
    use std::fs;

    fn package(root: &Path, name: &str, marker: &str) {
        let dir = root.join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("package.json"), format!("{{\"name\":\"{name}\"}}")).unwrap();
        fs::write(dir.join("marker"), marker).unwrap();
    }

    fn marker(view: &Path, name: &str) -> String {
        fs::read_to_string(view.join(name).join("marker")).unwrap()
    }

    #[test]
    fn project_packages_win_and_scopes_merge() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("project/node_modules");
        let embedded = tmp.path().join("embedded/node_modules");
        package(&project, "dayjs", "project");
        package(&project, "hono", "project");
        package(&project, "@takazudo/zfb-slugify", "project");
        fs::write(project.join(".package-lock.json"), "{}").unwrap();
        package(&embedded, "hono", "embedded");
        package(&embedded, "@takazudo/zfb-runtime", "embedded");
        package(&embedded, "@takazudo/zfb-slugify", "embedded");

        let view = merged_node_modules_view(&project, &embedded).unwrap();
        let root = view.path().join("node_modules");
        assert_eq!(marker(&root, "dayjs"), "project");
        assert_eq!(marker(&root, "hono"), "project");
        assert_eq!(marker(&root, "@takazudo/zfb-slugify"), "project");
        assert_eq!(marker(&root, "@takazudo/zfb-runtime"), "embedded");
        // A project package keeps its real path: one identity.
        assert_eq!(
            fs::canonicalize(root.join("dayjs")).unwrap(),
            fs::canonicalize(project.join("dayjs")).unwrap()
        );
        assert!(!root.join(".package-lock.json").exists());
        // An embedded package is a real directory inside the view, so its
        // bare imports walk up into the view and reach the project's packages.
        let runtime = fs::canonicalize(root.join("@takazudo/zfb-runtime")).unwrap();
        assert!(
            runtime.starts_with(fs::canonicalize(&root).unwrap()),
            "{}",
            runtime.display()
        );

        let path = view.path().to_path_buf();
        drop(view);
        assert!(!path.exists(), "the view is removed with its handle");
        assert!(
            project.join("dayjs/marker").exists(),
            "links only, never the targets"
        );
    }

    #[test]
    fn runtime_detection_checks_the_project_and_its_ancestors() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("ws/site");
        fs::create_dir_all(project.join("node_modules/dayjs")).unwrap();
        assert!(!runtime_installed_for(
            &project,
            &project.join("node_modules")
        ));
        package(
            &tmp.path().join("ws/node_modules"),
            "@takazudo/zfb-runtime",
            "x",
        );
        assert!(runtime_installed_for(
            &project,
            &project.join("node_modules")
        ));
    }

    #[test]
    fn a_workspace_root_install_counts_when_the_project_has_none() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("ws/apps/site");
        fs::create_dir_all(&project).unwrap();
        let root_install = tmp.path().join("ws/node_modules");
        package(&root_install, "@takazudo/zfb", "x");
        package(&root_install, "@takazudo/zfb-runtime", "x");
        assert!(sdk_node_modules_view(&project, &root_install).is_none());
        assert!(package_installed_in(
            &project,
            &root_install,
            "@takazudo/zfb-runtime",
            std::ffi::OsStr::new("")
        ));
    }

    #[test]
    fn node_path_directories_count_as_installs() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("site");
        let install = project.join("node_modules");
        package(&install, "dayjs", "x");
        let shared = tmp.path().join("shared/node_modules");
        package(&shared, "@takazudo/zfb-runtime", "x");
        let node_path = std::env::join_paths([tmp.path().join("missing"), shared.clone()]).unwrap();
        assert!(!package_installed_in(
            &project,
            &install,
            "@takazudo/zfb-runtime",
            std::ffi::OsStr::new("")
        ));
        assert!(package_installed_in(
            &project,
            &install,
            "@takazudo/zfb-runtime",
            &node_path
        ));
    }
}
