import type { EntryMeta, StaticPropsContext } from "@takazudo/zfb/content";
import { getIndex } from "../src/article-index";

export async function getStaticProps({ content }: StaticPropsContext) {
  const { articles } = await getIndex(content);
  return { props: { articles } };
}

export default function HomePage({ articles }: { articles: EntryMeta<{ title: string }>[] }) {
  return (
    <html lang="en">
      <head>
        <meta charset="utf-8" />
        <title>memo helper home</title>
      </head>
      <body>
        <h1>MEMO-HOME</h1>
        <ul>
          {articles.map((article) => (
            <li key={article.id}>{article.data.title}</li>
          ))}
        </ul>
      </body>
    </html>
  );
}
