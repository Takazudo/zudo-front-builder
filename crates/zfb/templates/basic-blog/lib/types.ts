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
 * Render the prepared body with `<prepared.Content />`. It picks up the
 * project-root `mdx-components.tsx`, including the alert components.
 * Pass only page-specific overrides, e.g. `components={{ h2: PostHeading }}`.
 */
export type PreparedPost = PreparedEntry<BlogFrontmatter>;
