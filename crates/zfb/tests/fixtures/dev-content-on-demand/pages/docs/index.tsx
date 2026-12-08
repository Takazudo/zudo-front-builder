/**
 * Listing page: reads collection metadata only, so it prepares no document.
 * The #4985 held-bundle scenarios check that a removed document leaves it
 * and a created one joins it.
 */
import type { StaticPropsContext } from "@takazudo/zfb/content";

type DocData = { title: string };

export async function getStaticProps({ content }: StaticPropsContext) {
  const docs = await content.list<"docs", DocData>("docs");
  return { props: { titles: docs.map((doc) => doc.data.title) } };
}

export default function DocsIndex({ titles }: { titles: string[] }) {
  return (
    <html lang="en">
      <head>
        <meta charset="utf-8" />
        <title>docs listing</title>
      </head>
      <body>
        <ul>
          {titles.map((title) => (
            <li>LIST:{title}</li>
          ))}
        </ul>
      </body>
    </html>
  );
}
