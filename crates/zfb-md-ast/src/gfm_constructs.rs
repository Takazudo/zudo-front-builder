//! Resolved GFM construct flags and the `markdown::Constructs` builders
//! every parse site funnels through.
//!
//! Lives here — the shared AST/contract crate — rather than in
//! `zfb-content`, because `zfb-md-extras` parses markdown too (the
//! transclude plugin re-parses each included file) and must be able to
//! name the resolved flag set without an upward dependency on
//! `zfb-content`. `zfb-content` re-exports everything in this module, so
//! consumer paths such as `zfb_content::ResolvedGfmConstructs` and
//! `zfb::config::ResolvedGfmConstructs` are unaffected.

/// Resolved per-construct GFM flags.
///
/// Output of `zfb::config::MarkdownConfig::resolve_constructs` (and the
/// matching `resolve_gfm_constructs` free function). Threaded into
/// every site that builds [`markdown::ParseOptions`] so the snapshot
/// walker, bundler, and dev loader stay in lockstep on the parser
/// constructs — divergence here is the land mine documented on
/// `zfb_content::content_bridge::build_snapshot_with_config` (snapshot ↔
/// bundler `content_hash` divergence → `<pre data-zfb-content-fallback>`).
///
/// Threading this 5-bool type rather than a bare `markdown::Constructs`
/// is deliberate: the `gfm_footnote_definition` ↔
/// `gfm_label_start_footnote` pairing is encoded once, in
/// [`constructs_for_pipeline`]. A caller handing a raw `Constructs`
/// around can set the definition flag without its label-start partner
/// and get footnote definitions that parse with references that never
/// resolve — silently, with no compile error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedGfmConstructs {
    /// GFM strikethrough (`~~text~~`).
    pub strikethrough: bool,
    /// GFM pipe-style tables.
    pub table: bool,
    /// GFM autolink literal (bare URLs).
    pub autolink_literal: bool,
    /// GFM task list items (`- [x]` / `- [ ]`).
    pub task_list_item: bool,
    /// GFM footnote definitions (`[^ref]: …`).
    pub footnote_definition: bool,
}

impl ResolvedGfmConstructs {
    /// Conservative default — strikethrough, table, and autolink
    /// literal on; task-list-item and footnote-definition off. See
    /// `zfb::config::ResolvedGfmConstructs::CONSERVATIVE` for the full
    /// rationale; both constants must stay in sync.
    pub const CONSERVATIVE: Self = Self {
        strikethrough: true,
        table: true,
        autolink_literal: true,
        task_list_item: false,
        footnote_definition: false,
    };

    /// Every GFM construct ON.
    pub const ALL_ON: Self = Self {
        strikethrough: true,
        table: true,
        autolink_literal: true,
        task_list_item: true,
        footnote_definition: true,
    };

    /// Every GFM construct OFF.
    pub const ALL_OFF: Self = Self {
        strikethrough: false,
        table: false,
        autolink_literal: false,
        task_list_item: false,
        footnote_definition: false,
    };
}

impl Default for ResolvedGfmConstructs {
    /// `Default` is the conservative default — the only `Default` that
    /// makes sense without further context.
    fn default() -> Self {
        Self::CONSERVATIVE
    }
}

/// Build `markdown::Constructs` for the HTML-serializer / collection
/// walker pipeline (`Pipeline::run`) from a resolved GFM flag set.
///
/// Math constructs are deliberately left at their `Constructs::mdx()`
/// default values here — i.e. OFF. This is not a no-op: with them on,
/// the HTML path renders `Math` / `InlineMath` into real
/// `<pre><code class="language-math …">` elements (see `mdast_to_hast`),
/// so enabling them here WOULD change serializer output. The JSX-emit
/// path turns `math_flow` / `math_text` on separately via
/// [`constructs_for_jsx_emit`], where the emitter has dedicated arms for
/// those nodes and the alternative — LaTeX leaking out as bare `{…}`
/// expression containers that esbuild rejects — is worse.
///
/// The two secondary parse sites (transclude, the collapsed-directive
/// re-parse) pick between the two builders per run from
/// `zfb_md_ast::SecondaryParseTarget`, so a transcluded or re-parsed
/// fragment matches whichever path its host document is compiling for
/// (zfb#2397).
#[must_use]
pub fn constructs_for_pipeline(resolved: ResolvedGfmConstructs) -> markdown::Constructs {
    markdown::Constructs {
        gfm_strikethrough: resolved.strikethrough,
        gfm_table: resolved.table,
        gfm_autolink_literal: resolved.autolink_literal,
        gfm_task_list_item: resolved.task_list_item,
        gfm_footnote_definition: resolved.footnote_definition,
        // `gfm_label_start_footnote` is the inline-side of footnotes
        // (`[^ref]` reference markers); markdown-rs treats it as a
        // pair with `gfm_footnote_definition`, so we mirror the flag.
        gfm_label_start_footnote: resolved.footnote_definition,
        ..markdown::Constructs::mdx()
    }
}

/// Same as [`constructs_for_pipeline`] but additionally turns on
/// `math_flow` + `math_text`. Used at the JSX emit site so `$$…$$`
/// and `$…$` parse into dedicated `Math` / `InlineMath` mdast nodes
/// (zfb#93).
#[must_use]
pub fn constructs_for_jsx_emit(resolved: ResolvedGfmConstructs) -> markdown::Constructs {
    markdown::Constructs {
        math_flow: true,
        math_text: true,
        ..constructs_for_pipeline(resolved)
    }
}

/// `constructs` with MDX syntax swapped for CommonMark's autolinks, raw
/// HTML and indented code: how a `.md` file is read under
/// `markdown.mdDialect: "markdown"` (R8). GFM and math are kept as given.
#[must_use]
pub fn constructs_for_plain_markdown(constructs: markdown::Constructs) -> markdown::Constructs {
    markdown::Constructs {
        autolink: true,
        code_indented: true,
        html_flow: true,
        html_text: true,
        mdx_esm: false,
        mdx_expression_flow: false,
        mdx_expression_text: false,
        mdx_jsx_flow: false,
        mdx_jsx_text: false,
        ..constructs
    }
}

/// Pick between the two builders above by emit path (zfb#2397).
///
/// The one place the target → builder mapping is written down. Both
/// secondary parse sites call this rather than matching themselves, for
/// the same reason [`ResolvedGfmConstructs`] exists rather than a bare
/// `markdown::Constructs`: a mapping duplicated per call site is a
/// mapping that can drift, silently, the next time a construct is
/// threaded through.
#[must_use]
pub fn constructs_for_target(
    resolved: ResolvedGfmConstructs,
    target: crate::SecondaryParseTarget,
) -> markdown::Constructs {
    match target {
        crate::SecondaryParseTarget::Html => constructs_for_pipeline(resolved),
        crate::SecondaryParseTarget::Jsx => constructs_for_jsx_emit(resolved),
    }
}
