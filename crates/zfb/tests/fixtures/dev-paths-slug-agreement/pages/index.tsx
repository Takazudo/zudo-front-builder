import type { EntryMeta, StaticPropsContext } from "@takazudo/zfb/content";
import { getArticles } from "../src/article-index";

export async function getStaticProps({ content }: StaticPropsContext) {
  return { props: { articles: await getArticles(content) } };
}

export default function HomePage({ articles }: { articles: EntryMeta<{ title: string }>[] }) {
  return (
    <html lang="en">
      <head>
        <meta charset="utf-8" />
        <title>slug agreement home</title>
      </head>
      <body>
        <h1>SLUG-HOME</h1>
        <ul>
          {articles.map((article) => (
            <li key={article.id}>{article.data.title}</li>
          ))}
        </ul>
      </body>
    </html>
  );
}
