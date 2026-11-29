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

export default function PostPage({
  post,
  prepared,
}: {
  post: EntryMeta<PostData>;
  prepared: PreparedEntry<PostData>;
}) {
  return (
    <html lang="en">
      <head>
        <meta charset="utf-8" />
        <title>{post.data.title}</title>
      </head>
      <body>
        <article>
          <prepared.Content components={{}} />
        </article>
      </body>
    </html>
  );
}
