// `@takazudo/zfb/content` — explicit content views, providers and the
// default content component overrides.
//
// Content is read through the `ContentView` the page router passes to
// `paths(ctx)`, `getStaticProps(ctx)` and `default(props, ctx)`. See
// `content-view.ts` for the contract (#4900).

export { parseFrontmatter } from "./frontmatter.js";
export type { ParsedFrontmatter } from "./frontmatter.js";

export {
  ContentError,
  contentRegionId,
  createContentRuntime,
  createHostRuntimeProvider,
  createMemoryProvider,
  createSnapshotProvider,
  mergeMdxComponents,
  renderStaticDocument,
} from "./content-view.js";
export type {
  ContentElement,
  ContentErrorCode,
  ContentFormat,
  ContentGeneration,
  ContentHeading,
  ContentLifetime,
  ContentObservation,
  ContentProps,
  ContentProvider,
  ContentRecord,
  ContentRepresentation,
  ContentRuntime,
  ContentRuntimeOptions,
  ContentSourceInfo,
  ContentView,
  ContentCollections,
  CollectionData,
  PageContext,
  PathsContext,
  StaticPropsContext,
  EntryMeta,
  EntryRef,
  HostProviderOptions,
  MdxComponents,
  MemoryEntry,
  MemoryProvider,
  MemoryProviderOptions,
  PreparedDocument,
  PreparedEntry,
  RawSource,
  SnapshotModule,
  SnapshotProviderCounters,
  SnapshotProviderInput,
  StaticDocument,
  StaticNode,
} from "./content-view.js";

export {
  ContentBlockquote,
  ContentCode,
  ContentH2,
  ContentH3,
  ContentH4,
  ContentLink,
  ContentOl,
  ContentParagraph,
  ContentStrong,
  ContentTable,
  ContentUl,
  defaultComponents,
} from "./content-components.js";
export type { ContentComponentElement, ContentComponentProps } from "./content-components.js";
