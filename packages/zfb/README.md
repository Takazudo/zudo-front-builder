# @takazudo/zfb

> A content-site engine built on the web's Request/Response model. Write pages in TSX and MDX once, then prerender them to static HTML, serve them on Cloudflare Workers, or run the engine as a local content server inside your own app. Ships as one Rust binary.

This package installs the `zfb` CLI (a prebuilt binary for your platform, through optional
dependencies) and the SDK that pages import: islands, content views, pagination, config,
plugins, frontmatter, slugs, the zudo-react JSX runtime and in-process CSS compilation.

- Documentation: <https://zfb.zudolab.dev/>
- Source: <https://github.com/Takazudo/zudo-front-builder>

## Install

Requires Node.js 24 or newer.

```sh
npm install @takazudo/zfb
# or: pnpm add @takazudo/zfb
```

Install with optional dependencies enabled, so the package manager can add the binary for your
platform (`@takazudo/zfb-linux-x64-gnu`, `@takazudo/zfb-linux-arm64-gnu`,
`@takazudo/zfb-darwin-arm64`, `@takazudo/zfb-darwin-x64` or `@takazudo/zfb-win32-x64-msvc`).
To start a new project, use `npm create zfb@latest`.

## Islands

```tsx
import { Island } from "@takazudo/zfb";
import Counter from "../components/counter"; // a "use client" component

export default function Page() {
  return (
    <Island when="visible">
      <Counter count={1} />
    </Island>
  );
}
```

| `when`      | Hydrates                                         |
| ----------- | ------------------------------------------------ |
| `"load"`    | right after the page loads (default)             |
| `"idle"`    | in the next idle callback                        |
| `"visible"` | when the island first scrolls into view          |
| `"media"`   | when the `media` query first matches             |

The island's child receives its props again in the browser, so they must be plain JSON values:
no functions, `undefined`, symbols, cycles or children. `ssrFallback` renders a placeholder instead of the component on the server, and
`persist` keeps an island alive across client-side navigation. See
[Islands](https://zfb.zudolab.dev/docs/build-with-zfb/components-interactivity/islands/) and
[`<Island>`](https://zfb.zudolab.dev/docs/api/island/).

## Entry points

| Import | What it provides |
| --- | --- |
| `@takazudo/zfb` | `Island`, `defaultComponents`, `mergeMdxComponents`, `clientScript`, `slugify`, `definePlugin` |
| `@takazudo/zfb/content` | content view types, `ContentError`, `parseFrontmatter` and an in-memory content runtime for tests ([Content view](https://zfb.zudolab.dev/docs/api/get-collection/)) |
| `@takazudo/zfb/paginate` | `paginate()` ([reference](https://zfb.zudolab.dev/docs/api/paginate/)) |
| `@takazudo/zfb/config` | `defineConfig()` for `zfb.config.ts` ([reference](https://zfb.zudolab.dev/docs/api/define-config/)) |
| `@takazudo/zfb/plugins` | `definePlugin()` ([reference](https://zfb.zudolab.dev/docs/api/define-plugin/)) |
| `@takazudo/zfb/frontmatter` | `parseFrontmatter()` |
| `@takazudo/zfb/slugify` | heading-id slugs that match the build; `@takazudo/zfb-slugify` is a lighter direct import |
| `@takazudo/zfb/zudo-react` | the JSX runtime: signals, `Show`, `For` and more; set `jsxImportSource` to this path |
| `@takazudo/zfb/runtime` | the browser islands runtime, used by generated code and the client router |
| `@takazudo/zfb/css` | `compileCss()` (below) |

Inside a zfb project, page code can also import the SDK as the bare specifier `"zfb"`.

## Compile CSS in Node.js

```ts
import { compileCss } from "@takazudo/zfb/css";

const { css, diagnostics, warnings } = await compileCss({
  input: "styles/main.css",
  sources: ["components/**/*.tsx"],
  noAutoSource: true,
});
```

This entry compiles in-process with the native platform package, accepts already-evaluated CSS
configuration and never discovers config files. See the
[CSS API reference](https://zfb.zudolab.dev/docs/api/compile-css/).

## License

MIT
