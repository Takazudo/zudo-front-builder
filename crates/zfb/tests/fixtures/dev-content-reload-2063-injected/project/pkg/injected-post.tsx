/**
 * Dynamic INJECTED per-post page at `/injected-posts/[slug]`, sourced
 * from the out-of-root `posts` collection (`../shared-content/posts`).
 * This is issue #2094's matrix cell (a)+(c)-combo repro: the ONLY route
 * that ever consumes this collection is this plugin-injected dynamic
 * route — the project has no `pages/` directory at all, so
 * `routes_by_source` never carries an entry for it. Per epic #2092's
 * world-fact #2, a dynamic injected route is re-staled via
 * `restale_dynamic_injected` (`crates/zfb/src/commands/dev.rs`)
 * WITHOUT ever pushing to the tick's SSE-visible `tick_stale` channel —
 * so a content edit here is predicted to re-render server-side (fresh
 * bytes on the next request) while emitting ZERO `page` SSE events,
 * because the dev session's whole known-page universe is empty and
 * `outcome_to_events`'s gate never fires.
 */
import type {
  EntryMeta,
  PathsContext,
  PreparedEntry,
  StaticPropsContext,
} from "@takazudo/zfb/content";

type PostData = { title: string };

export async function paths({ content }: PathsContext) {
  const posts = await content.list<"posts", PostData>("posts");
  return posts.map((post) => ({ params: { slug: post.id }, props: { post } }));
}

export async function getStaticProps({ content, props }: StaticPropsContext) {
  const { post } = props as { post: EntryMeta<PostData> };
  return { props: { prepared: await content.prepare<PostData>(post.ref) } };
}

type Props = {
  post: EntryMeta<PostData>;
  prepared: PreparedEntry<PostData>;
};

export default function InjectedPostPage({ post, prepared }: Props) {
  return (
    <html lang="en">
      <head>
        <meta charset="utf-8" />
        <title>{post.data.title}</title>
      </head>
      <body>
        <h1>{post.data.title}</h1>
        <article>
          <prepared.Content components={{}} />
        </article>
      </body>
    </html>
  );
}
