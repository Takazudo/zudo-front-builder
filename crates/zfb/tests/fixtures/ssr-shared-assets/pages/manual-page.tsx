import { htmlPage } from "@takazudo/zfb-runtime/server";

// #4914: htmlPage(JSX) follows the page's injectHeadAssets export.
export const prerender = false;
export const injectHeadAssets = false;

export default function ManualPage() {
  const headers = new Headers({ "X-Fixture": "manual-page" });
  headers.append("Set-Cookie", "first=1; Path=/");
  headers.append("Set-Cookie", "second=2; Path=/");
  return htmlPage(
    <html lang="en">
      <head>
        <title>Gone</title>
      </head>
      <body>
        <p data-page="manual-page">gone</p>
      </body>
    </html>,
    { status: 410, headers },
  );
}
