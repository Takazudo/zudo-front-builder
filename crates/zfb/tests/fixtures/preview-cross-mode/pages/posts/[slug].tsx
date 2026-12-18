// Dynamic route whose paths() values need percent-encoding (#5154): each URL
// segment is decoded exactly once for its directory name in dist.
export function paths() {
  return [
    { params: { slug: "東京" } },
    { params: { slug: "a b" } },
    { params: { slug: "%41" } },
    { params: { slug: "x+y" } },
    { params: { slug: "a,b" } },
  ];
}

export default function BlogSlug({ params }: { params: { slug: string } }) {
  return (
    <html lang="en">
      <head>
        <meta charset="utf-8" />
        <title>Blog</title>
      </head>
      <body>
        <h1>CROSS_MODE_BLOG_SLUG[{params.slug}]</h1>
      </body>
    </html>
  );
}
