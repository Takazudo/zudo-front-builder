/**
 * Non-HTML feed route (#1027, lazy E2E scenario c). Lists every post
 * title so a content edit affects this output. Feed-style routes have
 * no browser tab subscribed to SSE — under the lazy dev-render default
 * the request-time render is their ONLY refresh path, which is exactly
 * what the harness asserts.
 *
 * Filename convention: `feed.xml.tsx` → `/feed.xml` with
 * `application/xml` Content-Type (see docs concepts/non-html-pages).
 */
import type { StaticPropsContext } from "@takazudo/zfb/content";

type PostData = { title: string };

export async function getStaticProps({ content }: StaticPropsContext) {
  const posts = await content.list<"posts", PostData>("posts");
  const sorted = [...posts].sort((a, b) => a.id.localeCompare(b.id));
  return { props: { titles: sorted.map((post) => post.data.title) } };
}

type Props = {
  titles: string[];
};

export default function Feed({ titles }: Props): string {
  const items = titles.map((title) => `  <title>${title}</title>`).join("\n");
  return `<?xml version="1.0" encoding="UTF-8"?>\n<feed>\n${items}\n</feed>\n`;
}
