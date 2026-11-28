import { defaultComponents } from "@takazudo/zfb";
import type { PathsContext, StaticPropsContext } from "@takazudo/zfb/content";

import DefaultLayout from "~/layouts/default";
import type { BlogEntry, BlogFrontmatter, PreparedPost } from "~/lib/types";

/**
 * Per-post route. `paths()` reads only metadata — one cheap list of the
 * `blog` collection — to expand the dynamic `[slug]` segment into one
 * concrete route per post.
 */
export async function paths({ content }: PathsContext) {
  const posts = await content.list<"blog", BlogFrontmatter>("blog");
  return posts.map((post) => ({
    params: { slug: post.id },
    props: { post },
  }));
}

/**
 * The page-data step. It runs for this one route only, so only this post's
 * body is prepared.
 */
export async function getStaticProps({ content, props }: StaticPropsContext) {
  const { post } = props as { post: BlogEntry };
  const prepared: PreparedPost = await content.prepare<BlogFrontmatter>(post.ref);
  return { props: { prepared } };
}

type Props = {
  post: BlogEntry;
  prepared: PreparedPost;
};

export default function BlogPostPage({ post, prepared }: Props) {
  const tags = post.data.tags ?? [];
  return (
    <DefaultLayout title={post.data.title} description={post.data.description}>
      <article>
        <header class="border-b border-border pb-vsp-stack">
          <h1 class="text-section font-display font-strong tracking-tight text-ink">
            {post.data.title}
          </h1>
          <div class="mt-3 flex flex-wrap items-center gap-x-3 gap-y-2 text-xs text-muted">
            <time datetime={post.data.date} class="tabular-nums">
              {post.data.date}
            </time>
            {tags.map((tag) => (
              <span key={tag} class="rounded-full bg-neutral-100 px-2 py-0.5 dark:bg-neutral-900">
                #{tag}
              </span>
            ))}
          </div>
        </header>
        {/*
          Body rendering. `prepared.Content` is a synchronous component.
          Rendering it as `<prepared.Content components={...} />` passes
          element overrides down into the compiled markdown:

          - `defaultComponents` from `zfb` is the htmlOverrides convention
            (passthroughs for `<p>`, `<a>`, headings, lists, …).
          - The five alert components (`Note`, `Tip`, …) are NOT passed here.
            They come from the project-root `mdx-components.tsx`, which zfb
            merges in for every entry — so any post can use `> [!NOTE]`
            without each route wiring it up.
        */}
        <div class="prose mt-vsp-stack">
          <prepared.Content components={{ ...defaultComponents }} />
        </div>
      </article>
      <p class="mt-vsp-section text-sm">
        <a href="/#posts" class="text-accent hover:underline">
          ← All posts
        </a>
      </p>
    </DefaultLayout>
  );
}
