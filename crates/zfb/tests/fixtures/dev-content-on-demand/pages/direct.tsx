/**
 * Imports a content entry as a module, so its compiled body is baked into
 * the SSR bundle: an edit to it must rebundle (#4902).
 */
import Direct from "../content/docs/d.md";

export default function DirectPage() {
  return (
    <html lang="en">
      <head>
        <meta charset="utf-8" />
        <title>direct import</title>
      </head>
      <body>
        <article>
          <Direct />
        </article>
      </body>
    </html>
  );
}
