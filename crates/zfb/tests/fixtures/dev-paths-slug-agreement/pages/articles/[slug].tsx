import type { EntryMeta, PathsContext, StaticPropsContext } from "@takazudo/zfb/content";
import { getArticles } from "../../src/article-index";

export async function paths({ content }: PathsContext) {
  return (await getArticles(content)).map((article) => ({
    params: { slug: article.id },
  }));
}

export async function getStaticProps({ content, params }: StaticPropsContext) {
  const article = (await getArticles(content)).find((entry) => entry.id === params.slug);
  return { props: { article } };
}

export default function ArticlePage({ article }: { article?: EntryMeta<{ title: string }> }) {
  const title = article ? article.data.title : "missing";
  return (
    <html lang="en">
      <head>
        <meta charset="utf-8" />
        <title>{title}</title>
      </head>
      <body>
        <h1>{title}</h1>
      </body>
    </html>
  );
}
