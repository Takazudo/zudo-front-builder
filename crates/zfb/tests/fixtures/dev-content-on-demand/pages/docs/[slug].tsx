/**
 * Per-document route for the #4902 on-demand preparation e2e: `paths()`
 * lists metadata only and each request prepares exactly its own document.
 */
import type {
  EntryMeta,
  PathsContext,
  PreparedEntry,
  StaticPropsContext,
} from "@takazudo/zfb/content";
import { Banner } from "../../components/Banner";

type DocData = { title: string };

export async function paths({ content }: PathsContext) {
  const docs = await content.list<"docs", DocData>("docs");
  return docs.map((doc) => ({ params: { slug: doc.id }, props: { doc } }));
}

export async function getStaticProps({ content, props }: StaticPropsContext) {
  const { doc } = props as { doc: EntryMeta<DocData> };
  return { props: { prepared: await content.prepare<DocData>(doc.ref) } };
}

type Props = { doc: EntryMeta<DocData>; prepared: PreparedEntry<DocData> };

export default function DocPage({ doc, prepared }: Props) {
  return (
    <html lang="en">
      <head>
        <meta charset="utf-8" />
        <title>{doc.data.title}</title>
      </head>
      <body>
        <Banner />
        <h1>TITLE:{doc.data.title}</h1>
        <article>
          <prepared.Content />
        </article>
      </body>
    </html>
  );
}
