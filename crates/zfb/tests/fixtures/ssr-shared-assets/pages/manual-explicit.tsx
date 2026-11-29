import { clientScript } from "@takazudo/zfb";
import { IslandSlot } from "../components/island-slot";

// #4914: automatic tags are off, so this page links what it needs itself.
// Its stable references still resolve to the shipped hashed files.
export const prerender = false;
export const injectHeadAssets = false;

const GREETING_SCRIPT = clientScript("greeting");

export default function ManualExplicit() {
  return (
    <html lang="en">
      <head>
        <meta charset="utf-8" />
        <title>Manual explicit</title>
        <link rel="stylesheet" href="/assets/styles.css" />
        <script type="module" src="/assets/islands.js" />
        <script type="module" src={GREETING_SCRIPT} />
      </head>
      <body>
        <main>
          <h1 class="shared-marker">Manual explicit</h1>
          <p data-page="manual-explicit">explicit assets</p>
          <a data-unknown="" href="/assets/unknown.css">
            unknown
          </a>
        </main>
        <IslandSlot label="Manual explicit" />
      </body>
    </html>
  );
}
