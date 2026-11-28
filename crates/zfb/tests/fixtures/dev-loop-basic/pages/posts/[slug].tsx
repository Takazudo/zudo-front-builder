/**
 * Dynamic per-post page at `/posts/[slug]`, modeled on the node-free
 * template's `[slug].tsx`. Renders the post body via the
 * prepared `Content` contract so body markers from the markdown source
 * appear in the served HTML (#1018, scenarios 1-2).
 */
import { defaultComponents } from "@takazudo/zfb";
import type {
  EntryMeta,
  PathsContext,
  PreparedEntry,
  StaticPropsContext,
} from "@takazudo/zfb/content";
import { SharedNote } from "../../components/shared-note";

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
        <SharedNote />
        <article>
          <prepared.Content components={{ ...defaultComponents }} />
        </article>
      </body>
    </html>
  );
}
