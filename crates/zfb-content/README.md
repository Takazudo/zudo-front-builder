# zfb-content

Markdown/MDX pipeline, frontmatter parsing, syntect syntax highlighting, and content collections for the zfb framework.

## Architecture

The crate is organized around four concerns that compose into the full content pipeline:

### 1. Markdown/MDX pipeline (`pipeline`, `plugins`, `serializer`)

`pipeline` implements a two-phase AST pipeline:

1. Parse source → `markdown::mdast::Node` (mdast) using `markdown::to_mdast` with MDX-aware options.
2. Run `MdastVisitor`s over the mdast tree (mutation).
3. Transform mutated mdast → `HastNode` (a lightweight HTML AST defined in-crate, mirroring the unified `remark → rehype` split).
4. Run `HastVisitor`s over the hast tree (mutation).

`plugins` contains Rust ports of zudo-doc's md-plugins as `MdastVisitor` / `HastVisitor` implementations.

`serializer` turns a `HastNode` tree into an HTML fragment string (mirrors `hast-util-to-html`; intentionally minimal — no whitespace prettification, no DOCTYPE).

### 2. MDX → JSX emitter (`mdx_jsx_emit`)

Turns an MDX source string into a self-contained JSX module string. The output
mirrors the `@mdx-js/mdx` public contract: a default-exported
`MDXContent({components}) → JSX` function. By emitting JSX *source* (rather
than an ESTree), the output feeds through the existing SWC pipeline in
`crates/zfb-render`, keeping JSX → JS codegen in one place.

```rust,ignore
use std::path::Path;
use zfb_content::{
    compile_mdx_to_jsx_module, compile_mdx_to_jsx_module_cached,
    MdxModuleCache,
};

let compiled = compile_mdx_to_jsx_module(
    source,
    Path::new("content/docs/intro.mdx"),
)?;

let cache = MdxModuleCache::new();
let cached = compile_mdx_to_jsx_module_cached(
    source,
    Path::new("content/docs/intro.mdx"),
    Some(&cache),
    None,
)?;
```

`compile_mdx_to_jsx_module(input, file_path)` is intentionally the uncached
convenience wrapper. Opt into the compile cache through
`compile_mdx_to_jsx_module_cached(input, file_path, cache, pipeline)` or
`compile_mdx_to_jsx_module_cached_with_deps(...)` when callers need cache
hits and recorded external dependency paths.

### 3. Frontmatter extraction (`frontmatter`, `tsx_frontmatter`)

`frontmatter::extract` dispatches by extension:

- `.md` / `.mdx` → parse YAML delimited by `---` markers, convert to `serde_json::Value`.
- `.tsx` → statically extract `export const frontmatter = { /* literal-only */ }` via `tsx_frontmatter::extract`.

The public surface is JSON-only; `serde_yaml::Value` is an implementation detail.

Sibling literal exports `extension` and `contentType` in `.tsx` files are also
captured and used by the engine when computing output filenames and response types.

### 4. Content collections (`collection`, `content_bridge`, `content_index`, `schema`)

`collection` mirrors Astro-style content collections: a typed directory of
markdown/MDX/TSX entries walking to validated `Entry<T: Validate>` values.
`walk_collection` is the single source of truth for slug derivation,
`rel_path` computation, frontmatter parsing, and `module_specifier` generation
(`mdx://` or `tsx://` scheme).

`content_index` builds the metadata-only index pages read through the
content view (`ctx.content.list("docs")`, `ctx.content.get("docs", id)` from
`@takazudo/zfb/content`). Indexing parses frontmatter only; no body is
compiled. The generated entry embeds the index and hands it to the snapshot
provider:

```rust,ignore
use zfb_content::content_index::build_content_index;

let index = build_content_index(&configs)?;
// index.collections: BTreeMap<String, Vec<IndexEntry>> (id, data, format, path, digest)
// index.sources: raw text per (collection, id), read by ctx.content.readSource(ref)
let json = index.to_json()?;
```

`content_bridge` builds the compile-side snapshot the bundler uses to compile
each entry and key its prepared representation:

```rust,ignore
use zfb_content::{build_snapshot, CollectionConfig, ContentSnapshot};

let snapshot: ContentSnapshot = build_snapshot(&configs)?;
// snapshot.collections: BTreeMap<String, Vec<EntrySnapshot>>
```

Both are deterministic: collections are keyed in a `BTreeMap` (sorted by
collection name) and entries are sorted by id. Two calls with identical input
always produce byte-identical `serde_json` output, which the build cache and
the index revision rely on.

`schema` implements a minimal JSON-Schema subset used to (a) generate
`.zfb/types.d.ts` TypeScript declarations and (b) validate frontmatter at
`zfb check` time.

### Syntax highlighting (`syntect_highlight`, `hi_roles`)

Provides a `Highlighter` cache around syntect's `SyntaxSet` and `ThemeSet`.

**Inline mode (default).** `Highlighter::highlight` returns an HTML fragment
`<pre class="syntect-{theme-slug}"><code>…spans…</code></pre>` with each token
coloured by an inline `style="color:…"` (or, in dual-theme mode, the
`--shiki-light` / `--shiki-dark` custom properties). The per-`<pre>` class allows
CSS theming while syntect-coloured spans are preserved inside.

**Class mode (`codeHighlight.mode: "class"`).** Instead of inline colours, each
token is classified into one of a fixed 18-role semantic taxonomy (`hi_roles`:
the `HiRole` enum plus the syntect-scope→role classifier) and emitted as a
`<span>` carrying a role class — `{prefix}{suffix}` (default `hi-kw`, `hi-str`,
…) or a per-role `roleClasses` override. The `<pre>` element is classed
`{prefix}root` (default `hi-root`) and no inline colour is emitted; colours
resolve through the `--zfb-hi-*` CSS custom properties defined by the default
token stylesheet (`zfb-hi.css`, shipped by `zfb-css`), making highlight colours
re-themeable design tokens. The 18 roles and their class suffixes are frozen —
`hi_roles` is the authoritative source, and the config-side
`CODE_HIGHLIGHT_ROLES` list is asserted to stay in sync. See the docs site's
[Syntax Highlighting → Class mode](../../docs/src/content/docs/build-with-zfb/content-data/syntax-highlighting.mdx)
guide for the full role table and re-theming recipes.

## Key public types

| Type | Module | Role |
|---|---|---|
| `build_snapshot` | `content_bridge` | Build the JS-bridge snapshot |
| `ContentSnapshot` | `content_bridge` | `BTreeMap`-keyed collection map |
| `EntrySnapshot` | `content_bridge` | Serializable entry (slug, frontmatter, body, specifier) |
| `CollectionConfig` | `content_bridge` | Snapshot collection config: name, root, include/exclude filters, `id_strip_suffix` |
| `compile_mdx_to_jsx_module` | `mdx_jsx_emit` | Uncached MDX → JSX module convenience wrapper: `(input, file_path)` |
| `compile_mdx_to_jsx_module_cached` | `mdx_jsx_emit` | Cached MDX → JSX module wrapper with optional `MdxModuleCache` and `Pipeline` |
| `compile_mdx_to_jsx_module_cached_with_deps` | `mdx_jsx_emit` | Cached wrapper that also returns recorded external dependency paths |
| `CompiledMdx` | `mdx_jsx_emit` | Output of the MDX emitter |
| `MdxJsxOptions` | `mdx_jsx_emit` | Options for the JSX emitter |
| `MdxModuleCache` | `mdx_jsx_emit` | Compilation cache (reuse across files) |
| `MdxModuleSpecifier` | `mdx_jsx_emit` | `mdx://` URL scheme |
| `UnifiedFrontmatter` | `frontmatter` | Parsed frontmatter as JSON |
| `FrontmatterError` | `frontmatter` | Frontmatter parse failure |
| `TsxFrontmatter` | `tsx_frontmatter` | Static extraction result for `.tsx` files |
| `ExternalLinksPlugin` | `plugins` | Hast plugin: open external links in new tab |
| `TocConfig` | `plugins` | Table-of-contents plugin config |
| `PipelineSpec` | `pipeline_spec` | Full pipeline configuration (single knob list shared by snapshot + bundler walks) |
| `BridgeError` | `content_bridge` | Error type for snapshot building |
| `MarkdownFeaturesConfig` | re-export (zfb-md-extras) | Feature toggles for the markdown pipeline |
| `FeatureToggle` | re-export (zfb-md-extras) | Enable/disable individual features |
| `DirectiveSpec` | re-export (zfb-md-extras) | Custom directive configuration |

## Tests

```sh
cargo test -p zfb-content
```
