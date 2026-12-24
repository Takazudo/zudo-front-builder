# @takazudo/zfb-md-wasm

A WebAssembly build of [zfb](https://zfb.zudolab.dev/)'s Markdown and MDX pipeline, for
converting content in the browser. The main use is **CMS live preview**: turn MDX into a runnable
ES module, or Markdown into HTML, on every keystroke, with the same output that zfb produces at
build time.

That parity is why the package exists. [`@mdx-js/mdx`](https://mdxjs.com/) is a different
pipeline, so a preview built on it would not match the built site. This package compiles the same
Rust pipeline that zfb uses.

Node.js 20 or newer can also load the package, but the browser is the target. A server that can run
programs should call the `zfb` binary instead.

- Documentation: [Browser Markdown preview](https://zfb.zudolab.dev/docs/build-with-zfb/components-interactivity/browser-markdown-preview/)
  and the [API reference](https://zfb.zudolab.dev/docs/api/md-wasm/)
- Source: <https://github.com/Takazudo/zudo-front-builder>

## Install

```sh
pnpm add @takazudo/zfb-md-wasm
```

## Choose an entry

Each entry loads its own Wasm file, so import the smallest one that has the function you need.

| Entry | Functions | Notes |
| --- | --- | --- |
| `@takazudo/zfb-md-wasm` | `compile`, `renderHtml`, `parseToAst`, `highlightCode`, `toMdastRoot` | The complete API and the largest download. Only this entry has `compile`. |
| `@takazudo/zfb-md-wasm/render` | `renderHtml` | Markdown or MDX to an HTML string. |
| `@takazudo/zfb-md-wasm/parse` | `parseToAst`, `toMdastRoot` | Markdown or MDX to an mdast tree. Also runs in Cloudflare Workers. |
| `@takazudo/zfb-md-wasm/highlight` | `highlightCode` | Syntax-highlighted HTML for one code block. Also runs in Cloudflare Workers. |

Every entry also exports `init()` (optional; loads the Wasm ahead of the first call) and
`version()`. Importing two entries loads two independent Wasm instances.

## Examples

```ts
import { compile } from "@takazudo/zfb-md-wasm";

const { code, frontmatter, diagnostics } = await compile(
  "---\ntitle: Hello\n---\n\n# Welcome\n\n<Callout>Sum is {1 + 2}</Callout>\n",
  { filename: "post.mdx" },
);
// code: ES-module source with an MDXContent default export, or null on failure
// frontmatter: { title: "Hello" }
```

`compile()` returns module source; it does not run it. Your code evaluates the module and supplies
the JSX runtime and components. Frontmatter comes back in the result, not as a variable inside the
module.

To keep the Wasm out of the first page load, import the entry when the user asks for a preview:

```ts
button.addEventListener("click", async () => {
  const { renderHtml } = await import("@takazudo/zfb-md-wasm/render");
  const { html } = await renderHtml(editor.value, { filename: "preview.md" });
  preview.innerHTML = html ?? "";
});
```

`renderHtml()` reads `.md` as CommonMark and `.mdx` as MDX; the `dialect` option overrides the
file name. Your server must send `.mjs` files as `application/javascript` and `.wasm` files as
`application/wasm`. Bundlers such as Vite and zfb's own bundler pick up the Wasm files without
configuration; do not copy them by hand.

Results carry a `diagnostics` array for content and option errors. A failure to load the Wasm or
an invalid argument rejects the Promise instead.

## Limits

- **`renderHtml()` is not a sanitizer.** Raw HTML in the source stays in the output. Treat it as
  untrusted.
- **No file system.** `transclude`, image dimensions and link validation do nothing in this build,
  and links between files cannot be resolved, because there is only one document.
- **Configuration is JSON.** Resolve your `zfb.config.ts` to plain values and pass them as the
  `pipeline` option.
- **Highlighting uses a different regex engine.** The native binary uses Oniguruma, which cannot
  compile to Wasm; this package uses `fancy-regex`. Output is identical on zfb's test corpus, but a
  grammar can differ in rare cases.
- **Every bundled grammar is included.** There is no option to ship fewer languages.

## License

MIT
