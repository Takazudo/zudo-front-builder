import type { PreparedEntry, StaticPropsContext } from "@takazudo/zfb/content";

type DocData = { title?: unknown };

export async function getStaticProps({ content }: StaticPropsContext) {
  const docs = await content.list<"docs", DocData>("docs");
  return {
    props: {
      docs: await Promise.all(docs.map((doc) => content.prepare<DocData>(doc.ref))),
    },
  };
}

export default function Index({ docs }: { docs: PreparedEntry<DocData>[] }) {
  return (
    <html>
      <body>
        {docs.map((entry) => (
          <p key={entry.meta.id}>
            {entry.meta.id}: {String(entry.meta.data.title)}
          </p>
        ))}
      </body>
    </html>
  );
}
