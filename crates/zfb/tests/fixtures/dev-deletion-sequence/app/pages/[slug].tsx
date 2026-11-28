import type { PathsContext, PreparedEntry, StaticPropsContext } from "@takazudo/zfb/content";

type DocData = { title?: unknown };

export async function paths({ content }: PathsContext) {
  const docs = await content.list<"docs", DocData>("docs");
  return docs.map((doc) => ({
    params: { slug: doc.id },
    props: { slug: doc.id },
  }));
}

export async function getStaticProps({ content, props }: StaticPropsContext) {
  const { slug } = props as { slug: string };
  const doc = await content.get<"docs", DocData>("docs", slug);
  return {
    props: { entry: doc ? await content.prepare<DocData>(doc.ref) : undefined },
  };
}

export default function Page({ entry }: { entry?: PreparedEntry<DocData> }) {
  return (
    <html>
      <body>{entry ? String(entry.meta.data.title) : "Not found"}</body>
    </html>
  );
}
