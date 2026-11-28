import type { PreparedEntry, StaticPropsContext } from "@takazudo/zfb/content";

type PostData = { title: string; date: string };

export async function getStaticProps({ content }: StaticPropsContext) {
  const posts = await content.list<"posts", PostData>("posts");
  const sorted = [...posts].sort((a, b) => b.data.date.localeCompare(a.data.date));
  return {
    props: {
      posts: await Promise.all(sorted.map((post) => content.prepare<PostData>(post.ref))),
    },
  };
}

export default function PostIndex({ posts }: { posts: PreparedEntry<PostData>[] }) {
  return (
    <html lang="en">
      <head>
        <meta charset="utf-8" />
        <title>Post index</title>
      </head>
      <body>
        <h1>Post index</h1>
        <ul>
          {posts.map((post) => (
            <li key={post.meta.id}>
              <h2>{post.meta.data.title}</h2>
              <post.Content components={{}} />
            </li>
          ))}
        </ul>
      </body>
    </html>
  );
}
