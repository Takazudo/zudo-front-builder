import type { JSX } from "@takazudo/zfb/zudo-react/jsx-runtime";

const metadata: JSX.IntrinsicElements["meta"] = { property: "og:title", itemprop: "name" };
const preload: JSX.IntrinsicElements["link"] = {
  hreflang: "en",
  as: "font",
  integrity: "sha256-x",
};
const script: JSX.IntrinsicElements["script"] = { async: true, defer: false, nonce: "x" };
const video: JSX.IntrinsicElements["video"] = { preload: "metadata", playsinline: true };
const download: JSX.IntrinsicElements["a"] = { download: true, spellcheck: false };
const enterKeyHintInput: JSX.IntrinsicElements["input"] = { enterkeyhint: "go" };
const enterKeyHintTextarea: JSX.IntrinsicElements["textarea"] = { enterkeyhint: "send" };
const enterKeyHintEditable: JSX.IntrinsicElements["div"] = {
  contenteditable: true,
  enterkeyhint: "done",
};
const ordered: JSX.IntrinsicElements["ol"] = { start: 3, reversed: true };
const svg: JSX.IntrinsicElements["svg"] = {
  xmlns: "http://www.w3.org/2000/svg",
  focusable: "false",
};
const use: JSX.IntrinsicElements["use"] = {
  href: "#shape",
  "xlink:href": "#shape",
  "fill-opacity": 0.5,
  "stroke-dasharray": "1 2",
  "text-anchor": "middle",
};
const tags = [
  <search />,
  <hgroup />,
  <menu />,
  <pattern />,
  <filter />,
  <marker />,
  <image />,
  <ruby>
    <rb>base</rb>
    <rt>reading</rt>
  </ruby>,
  <input enterkeyhint="enter" />,
  <input enterkeyhint="done" />,
  <input enterkeyhint="go" />,
  <input enterkeyhint="next" />,
  <input enterkeyhint="previous" />,
  <input enterkeyhint="search" />,
  <input enterkeyhint="send" />,
  <textarea enterkeyhint="send" />,
  <div contenteditable enterkeyhint="done" />,
];

export function StandardMarkupPage() {
  return (
    <html>
      <head>
        <meta property="og:title" content="Standard markup" />
        <link rel="preload" href="/assets/body.woff2" as="font" integrity="sha256-x" />
        <script src="/assets/site.js" defer nonce="page-nonce" />
      </head>
      <body>
        <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16">
          <use href="#shape" xlink:href="#shape" />
        </svg>
      </body>
    </html>
  );
}

void [
  metadata,
  preload,
  script,
  video,
  download,
  enterKeyHintInput,
  enterKeyHintTextarea,
  enterKeyHintEditable,
  ordered,
  svg,
  use,
  tags,
  StandardMarkupPage,
];

// @ts-expect-error true boolean attributes reject strings.
const badAsync: JSX.IntrinsicElements["script"] = { async: "true" };
// @ts-expect-error enumerated booleans reject numbers.
const badSpellcheck: JSX.IntrinsicElements["input"] = { spellcheck: 1 };
// @ts-expect-error string-only enterkeyhint rejects numbers.
const badEnterKeyHint: JSX.IntrinsicElements["input"] = { enterkeyhint: 1 };
// @ts-expect-error React camelCase enterKeyHint remains outside the HTML vocabulary.
const reactEnterKeyHint: JSX.IntrinsicElements["input"] = { enterKeyHint: "go" };
// @ts-expect-error arbitrary attribute names remain rejected.
const unknown: JSX.IntrinsicElements["meta"] = { unknownattribute: "x" };
// @ts-expect-error unknown standard element names remain outside the finite vocabulary.
const unknownTag = <madeuptag />;
void [badAsync, badSpellcheck, badEnterKeyHint, reactEnterKeyHint, unknown, unknownTag];

// #5201: names from the HTML Standard and icon SVG attributes, and listeners that return a value.
let clicks = 0;
export function Search() {
  return <input type="text" autocorrect="off" />;
}
const standardNames = [
  <input type="text" list="choices" dirname="q.dir" size={20} />,
  <input type="checkbox" switch />,
  <button formaction="/save" formmethod="post" command="show-modal" commandfor="d" />,
  <track kind="captions" srclang="en" default />,
  <img src="/m.png" alt="" usemap="#m" ismap />,
  <area shape="rect" coords="0,0,1,1" alt="" ping="/p" />,
  <col span={2} />,
  <th abbr="N" headers="n" />,
  <script nomodule blocking="render" />,
  <object data="/a.svg" />,
  <meter low={0.2} high={0.8} optimum={0.5} />,
  <div itemscope itemtype="https://schema.org/Person" itemid="p" itemref="r" />,
  <div writingsuggestions={false} headingoffset={1} headingreset />,
  <button on:click={() => clicks++}>Count</button>,
  <svg>
    <path clip-path="url(#c)" mask="url(#m)" stroke-miterlimit={4} stroke-opacity={0.5} />
    <text font-size={12} font-family="serif" dx={1} dy={1} />
    <radialGradient fx="50%" fy="50%" spreadMethod="pad" />
  </svg>,
];
// @ts-expect-error autocorrect is string-only: `false` would serialize as "false", read as "on".
const badAutocorrect = <input autocorrect={false} />;
// @ts-expect-error shadow-root attributes stay outside the vocabulary.
const shadowRoot: JSX.IntrinsicElements["template"] = { shadowrootmode: "open" };
void [standardNames, badAutocorrect, shadowRoot, clicks];
