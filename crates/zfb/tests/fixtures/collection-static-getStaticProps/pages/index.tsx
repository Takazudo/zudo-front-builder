import type { EntryMeta, StaticPropsContext } from "@takazudo/zfb/content";

type PostData = { title: string };

export async function getStaticProps({ content }: StaticPropsContext) {
  const posts = await content.list<"posts", PostData>("posts");
  return { props: { posts, count: posts.length } };
}

type Props = {
  posts: readonly EntryMeta<PostData>[];
  count: number;
};

export default function HomePage({ posts, count }: Props) {
  return (
    <html lang="en">
      <head>
        <title>collection-static-getStaticProps fixture</title>
      </head>
      <body>
        <h1>Posts</h1>
        {/* Render the count so the test can assert on a concrete number */}
        <p data-testid="count">post-count:{count}</p>
        <ul>
          {posts.map((p) => (
            <li key={p.id}>{p.data.title}</li>
          ))}
        </ul>
      </body>
    </html>
  );
}
