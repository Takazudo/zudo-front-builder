import type { PreparedEntry, StaticPropsContext } from "@takazudo/zfb/content";
import defaultComponents from "../mdx-components";
import { components as pageComponents } from "./_mdx-components";

export async function getStaticProps({ content }: StaticPropsContext) {
  const meta = await content.get("blog", "entry");
  return {
    props: { post: meta ? await content.prepare(meta.ref) : undefined },
  };
}

export default function HomePage({ post }: { post?: PreparedEntry }) {
  if (!post)
    return (
      <html>
        <body>Missing entry</body>
      </html>
    );
  return (
    <html lang="en">
      <head>
        <title>Default layout reproduction</title>
      </head>
      <body>
        <main>
          <post.Content components={{ ...defaultComponents, ...pageComponents }} />
        </main>
      </body>
    </html>
  );
}
