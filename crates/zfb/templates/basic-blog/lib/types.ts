/**
 * Shared types for the basic-blog example.
 *
 * `BlogEntry` is the metadata `ctx.content.list("blog")` returns for one
 * post; `PreparedPost` is what `ctx.content.prepare(entry.ref)` returns when
 * a page needs the rendered body. Keep `BlogFrontmatter` in step with the
 * collection's `schema` in `zfb.config.ts` — the schema is what `zfb check`
 * validates post frontmatter against, this type is what the routes see.
 */
import type { EntryMeta, PreparedEntry } from "@takazudo/zfb/content";

export type BlogFrontmatter = {
  title: string;
  date: string;
  description?: string;
  tags?: string[];
};

/** One post's metadata: `ref`, `id`, `data` (frontmatter), `path`, `digest`. */
export type BlogEntry = EntryMeta<BlogFrontmatter>;

/**
 * One prepared post. `Content` renders the body synchronously; pass
 * `components` to override specific tags (or to provide custom JSX
 * components used inside MDX, e.g. `<Note>`):
 *
 * ```tsx
 * import { defaultComponents } from "@takazudo/zfb";
 *
 * <prepared.Content components={{ ...defaultComponents }} />
 * ```
 *
 * Overrides that should apply to every entry belong in the project-root
 * `mdx-components.tsx` instead of every call site.
 */
export type PreparedPost = PreparedEntry<BlogFrontmatter>;
