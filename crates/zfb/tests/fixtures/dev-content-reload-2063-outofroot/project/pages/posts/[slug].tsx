/**
 * Dynamic per-post page at `/posts/[slug]`, sourced from the `posts`
 * collection whose configured root lives OUTSIDE this project
 * (`../shared-content/posts`, `allowOutsideRoot: true` in
 * zfb.config.json — mirrors `dev-out-of-root-basic`, #1552). This is
 * cell (c1) of issue #2094's variant matrix: an ORDINARY out-of-root
 * collection with NO `external_invalidation` narrowing hook (the #1038
 * baseline) — the healthy-characterization control paired with the
 * zero-pages injected-route cell in `dev-content-reload-2063-injected/`.
 */
import type {
  EntryMeta,
  PathsContext,
  PreparedEntry,
  StaticPropsContext,
} from "@takazudo/zfb/content";

type PostData = { title: string };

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
        <title>{post.data.title}</title>
      </head>
      <body>
        <h1>{post.data.title}</h1>
        <article>
          <prepared.Content components={{}} />
        </article>
      </body>
    </html>
  );
}
