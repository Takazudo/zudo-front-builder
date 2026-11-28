// Sample TypeScript file exercising the content surface augmented by
// `emit_types_dts` (#4900). Referenced from the
// `dts_typechecks_against_sample_fixture` test in
// `crates/zfb-content/src/collection.rs`; `cargo test` asserts symbol
// presence only. To typecheck it, compile it together with the emitted
// `types.d.ts` (single-collection input `["blog"]`) and `@takazudo/zfb`.

import type { PathsContext } from "@takazudo/zfb-runtime/server";
import type { ContentView, EntryMeta } from "@takazudo/zfb/content";

// `list("blog")` is typed by the augmented `ContentCollections["blog"]`.
export async function titles(content: ContentView): Promise<unknown[]> {
  const posts: readonly EntryMeta<Record<string, unknown>>[] = await content.list("blog");
  return posts.map((entry) => entry.data["title"]);
}

// Metadata never carries a body; rendering is an explicit, async step.
export async function firstBody(content: ContentView) {
  const [first] = await content.list("blog");
  if (first === undefined) return undefined;
  const prepared = await content.prepare(first.ref);
  return prepared.Content;
}

export async function paths({ content }: PathsContext) {
  return (await content.list("blog")).map((entry) => ({ params: { slug: entry.id } }));
}
