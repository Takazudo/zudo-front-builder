// Catch-all route with decoded nested output (#5154).
export function paths() {
  return [{ params: { rest: ["ガイド", "a b"] } }, { params: { rest: ["plain", "page"] } }];
}

export default function DocsRest({ params }: { params: { rest: string[] } }) {
  return (
    <html lang="en">
      <head>
        <meta charset="utf-8" />
        <title>Docs</title>
      </head>
      <body>
        <h1>CROSS_MODE_DOCS_REST[{params.rest.join("|")}]</h1>
      </body>
    </html>
  );
}
