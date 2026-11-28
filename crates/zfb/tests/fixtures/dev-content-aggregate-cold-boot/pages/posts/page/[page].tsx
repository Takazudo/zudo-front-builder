import type {
  EntryMeta,
  PathsContext,
  PreparedEntry,
  StaticPropsContext,
} from "@takazudo/zfb/content";

type PostData = { title: string; date: string };

type Page = {
  data: EntryMeta<PostData>[];
};

export async function paths({ content }: PathsContext) {
  const { paginate } = await import("@takazudo/zfb/paginate");
  const posts = await content.list<"posts", PostData>("posts");
  return paginate(
    [...posts].sort((a, b) => b.data.date.localeCompare(a.data.date)),
    {
      pageSize: 1,
      param: "page",
    },
  );
}

export async function getStaticProps({ content, props }: StaticPropsContext) {
  const { page } = props as { page: Page };
  return {
    props: {
      prepared: await Promise.all(page.data.map((post) => content.prepare<PostData>(post.ref))),
    },
  };
}

export default function PaginatedPosts({ prepared }: { prepared: PreparedEntry<PostData>[] }) {
  return (
    <html lang="en">
      <head>
        <meta charset="utf-8" />
        <title>Paginated posts</title>
      </head>
      <body>
        <h1>Paginated posts</h1>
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
