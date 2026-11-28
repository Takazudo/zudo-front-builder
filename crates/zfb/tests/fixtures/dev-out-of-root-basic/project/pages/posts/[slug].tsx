/**
 * Dynamic per-post page at `/posts/[slug]`, sourced entirely from the
 * `posts` collection whose configured root lives OUTSIDE this project
 * (`../shared-content/posts`, `allowOutsideRoot: true` in zfb.config.json).
 * Modeled on dev-loop-basic's `[slug].tsx` so the render contract under
 * test (per-entry eager re-render, prepared `Content` body) is identical to
 * the proven in-root harness — only the collection's root location differs.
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
