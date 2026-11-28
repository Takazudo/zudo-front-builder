import type {
  EntryMeta,
  PathsContext,
  PreparedEntry,
  StaticPropsContext,
} from "@takazudo/zfb/content";

type PostData = { title: string; date: string; tags?: string[] };

export async function paths({ content }: PathsContext) {
  const posts = await content.list<"posts", PostData>("posts");
  const byTag = new Map<string, EntryMeta<PostData>[]>();
  for (const post of posts) {
    for (const tag of post.data.tags ?? []) {
      const group = byTag.get(tag) ?? [];
      group.push(post);
      byTag.set(tag, group);
    }
  }
  return [...byTag].map(([tag, group]) => ({
    params: { tag },
    props: {
      tag,
      posts: [...group].sort((a, b) => b.data.date.localeCompare(a.data.date)),
    },
  }));
}

export async function getStaticProps({ content, props }: StaticPropsContext) {
  const { posts } = props as { posts: EntryMeta<PostData>[] };
  return {
    props: {
      prepared: await Promise.all(posts.map((post) => content.prepare<PostData>(post.ref))),
    },
  };
}

export default function TagPage({
  tag,
  prepared,
}: {
  tag: string;
  prepared: PreparedEntry<PostData>[];
}) {
  return (
    <html lang="en">
      <head>
        <meta charset="utf-8" />
        <title>{tag}</title>
      </head>
      <body>
        <h1>{tag}</h1>
        <ul>
          {prepared.map((post) => (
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
