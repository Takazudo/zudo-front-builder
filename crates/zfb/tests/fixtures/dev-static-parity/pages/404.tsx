/**
 * Top-level error page — `pages/404.tsx` is written to `404.html` (not
 * `404/index.html`). Dev must serve it at `/404.html` from the first
 * request and pick up edits there, like the build output (issue #5108).
 */
export default function NotFoundPage() {
  return (
    <html lang="en">
      <head>
        <meta charset="utf-8" />
        <title>Not found</title>
      </head>
      <body>
        <h1>PARITY-404-PAGE-MARKER</h1>
      </body>
    </html>
  );
}
