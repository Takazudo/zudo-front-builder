import type { EntryMeta, PathsContext, StaticPropsContext } from "@takazudo/zfb/content";

// Uses the same paths/prepare/Content contract as the basic-blog template.
export async function paths({ content }: PathsContext) {
  const posts = await content.list("posts");
  return posts.map((post) => ({
    params: { slug: post.id },
    props: { post },
  }));
}

export async function getStaticProps({ content, props }: StaticPropsContext) {
  const { post } = props as { post: EntryMeta };
  return { props: { prepared: await content.prepare(post.ref) } };
}

export default function PostPage({ post, prepared }) {
  return (
    <html lang="en">
      <head>
        <meta charset="utf-8" />
        <title>{post.data.title}</title>
      </head>
      <body>
        <article data-v8-fixture="post">
          <h1>{post.data.title}</h1>
          <prepared.Content />
        </article>
      </body>
    </html>
  );
}
