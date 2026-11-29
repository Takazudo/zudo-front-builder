// #4914: a request-time page whose head is complete on its own. The build's
// stylesheet and islands entry are not added.
export const prerender = false;
export const injectHeadAssets = false;

const INLINE_CSS = ".shared-marker { color: rgb(98, 76, 54); }";

export default function Manual() {
  return (
    <html lang="en">
      <head>
        <meta charset="utf-8" />
        <title>Manual head</title>
        <style rawHtml={INLINE_CSS} />
      </head>
      <body>
        <main>
          <h1 class="shared-marker">Manual head</h1>
          <p data-page="manual">inline styles only</p>
        </main>
      </body>
    </html>
  );
}
