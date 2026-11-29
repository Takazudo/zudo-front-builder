import { htmlPage } from "@takazudo/zfb-runtime/server";

// #4914: htmlPage(string) follows the page's injectHeadAssets export.
export const prerender = false;
export const injectHeadAssets = false;

export default function ManualString() {
  return htmlPage(
    '<html><head><link rel="stylesheet" href="/assets/styles.css">' +
      '<link rel="stylesheet" href="/assets/unknown.css"></head><body>manual string</body></html>',
  );
}
