/**
 * Dynamic per-post page at `/posts/[slug]`.
 *
 * Driven by the `posts` content collection (see `zfb.config.json`).
 * `paths()` lists the collection's metadata to expand the `[slug]` segment
 * into one concrete route per entry; `getStaticProps` then prepares only
 * this route's post body.
 */
import { defaultComponents } from "@takazudo/zfb";
import type {
  EntryMeta,
  PathsContext,
  PreparedEntry,
  StaticPropsContext,
} from "@takazudo/zfb/content";

type PostData = { title: string; date?: string };

export async function paths({ content }: PathsContext) {
  const posts = await content.list<"posts", PostData>("posts");
  return posts.map((post) => ({
    params: { slug: post.id },
    props: { post },
  }));
}

export async function getStaticProps({ content, props }: StaticPropsContext) {
  const { post } = props as { post: EntryMeta<PostData> };
  return { props: { prepared: await content.prepare<PostData>(post.ref) } };
}

type Props = {
  post: EntryMeta<PostData>;
  prepared: PreparedEntry<PostData>;
};

export default function PostPage({ post, prepared }: Props) {
  return (
    <html lang="en">
      <head>
        <meta charset="utf-8" />
        <meta name="viewport" content="width=device-width, initial-scale=1" />
        <title>{post.data.title} · node-free · zfb</title>
      </head>
      <body class="font-ui text-body bg-background text-ink">
        <p>
          <a href="/">← Home</a>
        </p>
        <article class="bg-surface border border-border rounded-panel px-hsp-card py-vsp-stack max-w-reading">
          <h1 class="font-display text-heading font-strong">{post.data.title}</h1>
          {post.data.date ? (
            <p>
              <time datetime={post.data.date} class="text-caption text-muted">
                {post.data.date}
              </time>
            </p>
          ) : null}
          {/*
            Body rendering. `prepared.Content` is a synchronous component;
            `components={{ ...defaultComponents }}` applies the
            htmlOverrides convention (passthroughs for `<p>`, `<a>`,
            headings, lists, strong / em, etc.).
          */}
          <prepared.Content components={{ ...defaultComponents }} />
        </article>
      </body>
    </html>
  );
}
