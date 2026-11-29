import designRules from "../components/design-rules";
import type { EntryMeta, StaticPropsContext } from "@takazudo/zfb/content";

/**
 * Home page — lists every entry in the `posts` content collection.
 *
 * `ctx.content.list("posts")` returns each `.md` file's metadata (id and
 * parsed frontmatter) from the snapshot baked into the bundle at build
 * time. No post body is read or rendered here.
 */
type PostData = { title: string; date?: string };
type Post = EntryMeta<PostData>;

export async function getStaticProps({ content }: StaticPropsContext) {
  const posts = await content.list<"posts", PostData>("posts");
  // Sort newest first when dates are present; preserve id order otherwise.
  const sorted = [...posts].sort((a, b) => (b.data.date ?? "").localeCompare(a.data.date ?? ""));
  return { props: { posts: sorted } };
}

type Props = {
  posts: Post[];
};

export default function HomePage({ posts }: Props) {
  return (
    <html lang="en">
      <head>
        <meta charset="utf-8" />
        <meta name="viewport" content="width=device-width, initial-scale=1" />
        <title>node-free · zfb</title>
      </head>
      <body class="font-ui text-body bg-background text-ink">
        <h1 class="font-display text-heading font-strong">node-free</h1>
        <p>
          A minimal <code>zfb</code> site — no Node, no pnpm required. The <code>zfb</code> binary
          alone scaffolds, builds, and serves this page.
        </p>
        <p>
          <a
            href="#posts"
            class="inline-block bg-accent text-on-accent px-hsp-card py-vsp-stack rounded-panel font-strong"
          >
            Read the posts
          </a>
        </p>
        <h2 id="posts">Posts</h2>
        <ul class="grid gap-x-hsp-gutter gap-y-vsp-stack p-0 list-none">
          {posts.map((post) => (
            <li
              key={post.id}
              class="bg-surface border border-border rounded-panel px-hsp-card py-vsp-stack"
            >
              <a href={`/posts/${post.id}`} class="font-strong">
                {post.data.title}
              </a>
              {post.data.date ? (
                <>
                  {" — "}
                  <time datetime={post.data.date} class="text-caption text-muted">
                    {post.data.date}
                  </time>
                </>
              ) : null}
            </li>
          ))}
        </ul>
        <section class="max-w-reading">
          <h2>How this site is styled</h2>
          <ul class="grid gap-y-vsp-stack">
            {designRules.map((rule) => (
              <li key={rule}>{rule}</li>
            ))}
          </ul>
          <p>
            Edit <code>styles/design-system.css</code> for owned values and{" "}
            <code>zfb.config.json</code> for utility roles. <code>DESIGN-NOTES.md</code> explains
            the rules. Explore the{" "}
            <a href="https://zfb.takazudomodular.com/docs/playground/design-system/">
              Design system playground
            </a>{" "}
            for alternatives, then merge the chosen values yourself.
          </p>
        </section>
        <h2>Next steps</h2>
        <ul>
          <li>
            Edit <code>pages/index.tsx</code> to change this page.
          </li>
          <li>
            Add more posts by dropping <code>.md</code> files into <code>content/posts/</code>.
          </li>
          <li>
            Try the <a href="/about">About page</a> — a <code>.md</code> page entry that renders
            Markdown directly from <code>pages/about.md</code>.
          </li>
          <li>
            See the docs at{" "}
            <a href="https://github.com/Takazudo/zudo-front-builder">Takazudo/zudo-front-builder</a>
            .
          </li>
        </ul>
      </body>
    </html>
  );
}
