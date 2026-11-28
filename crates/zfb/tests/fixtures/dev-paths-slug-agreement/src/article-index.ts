import type { ContentView, EntryMeta } from "@takazudo/zfb/content";

type ArticleData = { title: string; slug: string };
type Article = EntryMeta<ArticleData>;

export async function getArticles(content: ContentView): Promise<Article[]> {
  const articles = [...(await content.list<"articles", ArticleData>("articles"))].sort((a, b) =>
    a.id.localeCompare(b.id),
  );
  for (const article of articles) {
    if (article.data.slug !== article.id) {
      throw new Error(`Article slug mismatch: ${article.id}`);
    }
  }
  return articles;
}
