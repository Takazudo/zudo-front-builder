/**
 * Home page — lists every entry in the `posts` collection by its
 * frontmatter title, so the dev E2E harness can assert frontmatter
 * fan-out (#1018, scenario 3: editing a post's title must reach this
 * listing without a dev-server restart).
 */
import type { EntryMeta, StaticPropsContext } from "@takazudo/zfb/content";
import { SharedNote } from "../components/shared-note";

type PostData = { title: string };

export async function getStaticProps({ content }: StaticPropsContext) {
  const posts = await content.list<"posts", PostData>("posts");
  const sorted = [...posts].sort((a, b) => a.id.localeCompare(b.id));
  return { props: { posts: sorted } };
}

type Props = {
  posts: EntryMeta<PostData>[];
};

export default function HomePage({ posts }: Props) {
  return (
    <html lang="en">
      <head>
        <meta charset="utf-8" />
        <title>dev-loop-basic fixture</title>
      </head>
      <body>
        <h1>dev-loop-basic</h1>
        <SharedNote />
        <ul>
          {posts.map((post) => (
            <li key={post.id}>
              <a href={`/posts/${post.id}`}>{post.data.title}</a>
            </li>
          ))}
        </ul>
      </body>
    </html>
  );
}
