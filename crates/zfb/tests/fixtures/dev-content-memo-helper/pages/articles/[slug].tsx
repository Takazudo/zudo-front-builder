import type { EntryMeta, PathsContext, StaticPropsContext } from "@takazudo/zfb/content";
import { getIndex } from "../../src/article-index";

export async function paths({ content }: PathsContext) {
  return (await getIndex(content)).articles.map((e) => ({
    params: { slug: e.id },
  }));
}

export async function getStaticProps({ content, params }: StaticPropsContext) {
  return {
    props: { article: (await getIndex(content)).byId.get(params.slug) },
  };
}

export default function ArticlePage({ article }: { article?: EntryMeta<{ title: string }> }) {
  return (
    <html lang="en">
      <head>
        <meta charset="utf-8" />
        <title>{article ? article.data.title : "missing"}</title>
      </head>
      <body>
        <h1>{article ? article.data.title : "missing"}</h1>
      </body>
    </html>
  );
}
