import type { ContentView, EntryMeta } from "@takazudo/zfb/content";

type ArticleData = { title: string };
type Article = EntryMeta<ArticleData>;
type ArticleIndex = {
  revision: string;
  articles: Article[];
  byId: Map<string, Article>;
};

let cached: ArticleIndex | undefined;

// Lists on every call so each request's view observes the read; only the
// derived index is memoized, keyed on the view revision.
export async function getIndex(content: ContentView): Promise<ArticleIndex> {
  const listed = await content.list<"articles", ArticleData>("articles");
  if (cached?.revision === content.revision) return cached;
  const articles = [...listed].sort((a, b) => a.id.localeCompare(b.id));
  cached = {
    revision: content.revision,
    articles,
    byId: new Map(articles.map((article) => [article.id, article])),
  };
  return cached;
}
