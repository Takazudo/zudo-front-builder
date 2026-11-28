/**
 * Dynamic per-post page at `/posts/[slug]`, sourced from the `posts` MDX
 * content collection — the #2063 repro harness's prerendered entry route.
 * Modeled on `dev-out-of-root-basic/project/pages/posts/[slug].tsx`
 * (#1552): same per-entry `paths()` + prepared `Content` render contract, an
 * in-root collection here instead of an out-of-root one.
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
