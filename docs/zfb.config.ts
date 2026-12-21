import { defineConfig } from "zfb/config";
import { zudoDoc } from "@takazudo/zudo-doc/config";
import { buildDocsSchema } from "./src/config/docs-schema";

export default defineConfig(
  zudoDoc({
    // ── Identity / URLs ────────────────────────────────────────────────
    siteName: "zfb",
    siteDescription:
      "One toolchain for pages, content, interactivity and styles. A frontend engine that leaves your application's architecture to you.",
    siteUrl: "https://zfb.zudolab.dev",
    // Browser CI also builds this supported setting at a non-root prefix.
    base: "/",
    githubUrl: "https://github.com/Takazudo/zudo-front-builder",
    // zudoDoc() shallow-merges: a supplied nested object REPLACES the package
    // default wholesale, so all five keys are required even though only
    // ogImage + twitterCard differ from it.
    metaTags: {
      description: true,
      keywords: false,
      ogImage: "/img/social-card.png",
      ogSiteName: true,
      twitterCard: "summary_large_image",
    },
    // v4 introduced `logo` (default "auto" = a generated mark seeded by
    // siteName). v3 had no such field and rendered public/img/logo.svg as the
    // home hero mask by convention; naming the asset explicitly reproduces
    // today's rendering. Neither v4 default is neutral.
    logo: "/img/logo.svg",
    // C01 Twin Joint compact mark beside the live "zfb" header name; the
    // standard master is logo.svg above. Sources: docs/brand/README.md.
    headerBrand: { icon: "/img/brand/zfb-symbol-small.svg" },
    home: {
      wide: true,
      introMarkdown: `zfb is a frontend build engine. One CLI creates a project, runs the dev server, checks content and types, builds, and previews. Write pages in TSX, MDX, Markdown or HTML, then add [zudo-react](/docs/zudo-react/) interactivity and [zudo-wind](/docs/zudo-wind/) styles where a page needs them. For a first project, start with [AI-assisted setup](/docs/getting-started/installation/).

It grew out of projects that had to render a page the moment its content changed, without a whole-site build or a stack of separate tools. So zfb unifies the toolchain and stops there. You use the engine inside your application instead of building your application inside a framework.

| zfb takes on | Your application decides |
| --- | --- |
| Compiling and bundling TSX, MDX, Markdown and CSS | Navigation, layouts, i18n, search and theming |
| File-based routes, content collections and the dev server | Where data comes from and how it is cached |
| Rendering HTML at build time or per request | Which pages are static, and what runs on your server |
| Islands, hydration and utility CSS generation | The abstractions built on top, by hand or with an AI agent |

## One toolchain, one CLI

Building, bundling, the dev server, content processing, islands, CSS generation, checks and preview come from the same CLI. The standalone binary runs most of that without Node.js. Full TypeScript checking, JavaScript plugins and the Cloudflare adapter still need Node. [Installation](/docs/getting-started/installation/) lists what each path covers.

## An engine, not an application framework

zfb has conventions of its own: routes come from files, content lives in collections, and one pipeline builds everything. It does not decide your navigation, data layer, caching or server design. Those belong to your application, or to a framework built on the engine, as zudo-doc is for this site. Read [Engine vs Framework](/docs/architecture/engine-vs-framework/) for where the line sits and [Choosing zfb](/docs/architecture/choosing-zfb/) for when another tool fits better.

## Static and dynamic, freely composed

Static generation and request-time rendering are choices per page, not modes for the whole site. Prerender everything, render selected routes per request on Cloudflare Workers, render an HTML fragment with zudo-react from your own server code, or run the dev server as a local content server inside another program. The built application is a handler that takes a web-standard \`Request\` and returns a \`Response\`. On Workers, Cloudflare bindings stay reachable from page code. Cache policy and server architecture remain yours. See [Three ways to run zfb](/docs/architecture/three-ways-to-run-zfb/) and [Server rendering](/docs/zudo-react/server-rendering/).

## Small primitives, and recipes for the rest

Many high-level APIs exist to save people from writing code. When an AI agent writes much of an application, that saving matters less, and a small documented surface is easier for an agent or a person to read in full. zfb keeps its primitives few and shares patterns as [recipes](/docs/recipes/): worked code you copy into your project and adapt, where it stays readable and debuggable. Libraries still earn their place when one fix should reach every user. [Design Philosophy](/docs/architecture/design-philosophy/) explains the trade-off.`,
      sections: [
        {
          type: "doc-cards",
          description:
            "New to zfb? These pages take you from installing it to understanding how it is designed.",
          docs: [
            "getting-started/installation",
            "getting-started/introduction",
            "architecture/choosing-zfb",
            "architecture/architecture-overview",
            "architecture/design-philosophy",
            "recipes",
          ],
          locales: {
            ja: {
              description:
                "はじめての方へ。インストールから設計の考え方まで、順に読み進められるページです。",
            },
          },
        },
        { type: "site-tree" },
      ],
    },

    // ── Content / i18n ─────────────────────────────────────────────────
    locales: {
      ja: {
        label: "JA",
        dir: "src/content/docs-ja",
        description:
          "ページ、コンテンツ、インタラクティブな UI、スタイルを 1 つのツールチェーンで。アプリケーションの設計は自由なままのフロントエンドエンジンです。",
        introMarkdown: `zfb はフロントエンドのビルドエンジンです。プロジェクトの作成、開発サーバー、コンテンツと型のチェック、ビルド、プレビューを 1 つの CLI で行います。ページは TSX、MDX、Markdown、HTML で書き、必要なところに [zudo-react](/ja/docs/zudo-react/) のインタラクティブな UI と [zudo-wind](/ja/docs/zudo-wind/) のスタイルを加えます。最初のプロジェクトは [AI エージェントを使ったセットアップ](/ja/docs/getting-started/installation/)から始めましょう。

zfb は、コンテンツが変わったページをその場でレンダリングしたいプロジェクトから生まれました。サイト全体のビルドや、いくつものツールの組み合わせを前提にしたくなかったためです。そのため zfb が統合するのはツールチェーンまでです。フレームワークの中にアプリケーションを作るのではなく、アプリケーションの中でエンジンを使います。

| zfb が引き受けること | アプリケーションが決めること |
| --- | --- |
| TSX、MDX、Markdown、CSS のコンパイルとバンドル | ナビゲーション、レイアウト、i18n、検索、テーマ |
| ファイルベースのルート、コンテンツコレクション、開発サーバー | データの取得元とキャッシュの方法 |
| ビルド時またはリクエストごとの HTML レンダリング | どのページを静的にし、サーバーで何を動かすか |
| アイランド、ハイドレーション、ユーティリティ CSS の生成 | その上に作る抽象化。人が書いても、AI エージェントと書いても |

## ツールチェーンを 1 つに

ビルド、バンドル、開発サーバー、コンテンツ処理、アイランド、CSS 生成、チェック、プレビューを同じ CLI が提供します。スタンドアロンバイナリなら、その大部分を Node.js なしで実行できます。完全な TypeScript チェック、JavaScript プラグイン、Cloudflare アダプターには Node が必要です。それぞれの範囲は[インストール](/ja/docs/getting-started/installation/)にまとめています。

## アプリケーションフレームワークではなく、エンジン

zfb にも独自の規約はあります。ルートはファイルから決まり、コンテンツはコレクションに置き、1 つのパイプラインがすべてをビルドします。一方、ナビゲーション、データの扱い、キャッシュ、サーバーの設計は zfb が決めません。それらはアプリケーション、またはエンジンの上に作るフレームワークの役割です。このサイトでは zudo-doc がそのフレームワークです。境界については[エンジンとフレームワーク](/ja/docs/architecture/engine-vs-framework/)、ほかのツールが向いている場合については [zfb を選ぶ](/ja/docs/architecture/choosing-zfb/)を参照してください。

## 静的と動的を自由に組み合わせる

静的生成とリクエスト時のレンダリングは、サイト全体のモードではなくページごとの選択です。すべてをプリレンダリングする、一部のルートだけを Cloudflare Workers でリクエストごとにレンダリングする、自分のサーバーコードから zudo-react で HTML の断片をレンダリングする、開発サーバーを別のプログラムの中でローカルコンテンツサーバーとして動かす、といった使い方ができます。ビルドされたアプリケーションは、Web 標準の \`Request\` を受け取って \`Response\` を返すハンドラーです。Workers では、Cloudflare のバインディングをページのコードからそのまま使えます。キャッシュの方針とサーバーの設計はアプリケーション側に残ります。詳しくは [zfb を動かす 3 つの方法](/ja/docs/architecture/three-ways-to-run-zfb/)と[サーバーレンダリング](/ja/docs/zudo-react/server-rendering/)を参照してください。

## 小さなプリミティブと、レシピ

高水準 API の多くは、人が書くコードを減らすためにあります。アプリケーションの多くを AI エージェントが書くようになると、その利点は小さくなります。そして、小さく、文書化された API なら、エージェントも人も全体を読み通しやすくなります。zfb はプリミティブを少なく保ち、パターンは[レシピ](/ja/docs/recipes/)として共有します。レシピは自分のプロジェクトにコピーして調整するコードなので、読みやすく、デバッグしやすいままです。1 か所の修正を全員に届けたい場合には、ライブラリにも引き続き価値があります。このトレードオフは[設計哲学](/ja/docs/architecture/design-philosophy/)で説明しています。`,
      },
    },
    cjkFriendly: true,
    defaultLocaleOnlyPrefixes: ["/docs/changelog/", "/docs/claude/"],

    // ── Generation ─────────────────────────────────────────────────────
    sitemap: true,
    llmsTxt: true,
    docSources: [{ id: "claude", preset: "claude-code", root: ".claude" }],

    // ── Doc-page features ──────────────────────────────────────────────
    docMetainfo: true,
    docHistory: true,
    sidebarResizer: true,
    sidebarToggle: true,
    tocToggle: true,
    imageEnlarge: true,
    dynamicPageTransition: true,
    // Host-authored MDX components enter the package-owned chrome through
    // this bindings module. The route stubs also import it statically so zfb's
    // island scanner can discover its client components.
    chromeBindingsModule: "./src/chrome-bindings.tsx",

    // ── Chrome ─────────────────────────────────────────────────────────
    footer: {
      links: [
        {
          title: "Docs",
          items: [{ label: "Getting Started", href: "/docs/getting-started" }],
        },
      ],
      copyright: `Copyright © ${new Date().getFullYear()} <a href="https://x.com/Takazudo">Takazudo</a>. Built with <a href="https://takazudomodular.com/pj/zudo-doc">zudo-doc</a>.`,
    },
    siteTreeNavSecondary: [
      "architecture",
      "markdown-features",
      "playground",
      "changelog",
      "claude",
    ],
    translations: {
      en: { "nav.recipesExamples": "Recipes & examples" },
      ja: { "nav.recipesExamples": "レシピと実例" },
    },
    // The 56-page "Utility reference" group otherwise dominates the home tree.
    siteTreeNavInitiallyCollapsed: ["zudo-wind/utilities"],
    headerNav: [
      { label: "Getting Started", path: "/docs/getting-started", categoryMatch: "getting-started" },
      { label: "Build with zfb", path: "/docs/build-with-zfb", categoryMatch: "build-with-zfb" },
      {
        label: "zudo-wind",
        path: "/docs/zudo-wind",
        categoryMatch: "zudo-wind",
        children: [
          { label: "Index", path: "/docs/zudo-wind" },
          { label: "Learn", path: "/docs/zudo-wind/learn" },
          { label: "Utility reference", path: "/docs/zudo-wind/utilities" },
          { label: "Tailwind compatibility", path: "/docs/zudo-wind/compatibility" },
        ],
      },
      { label: "zudo-react", path: "/docs/zudo-react", categoryMatch: "zudo-react" },
      { label: "Reference", path: "/docs/api", categoryMatch: "api" },
      {
        label: "Recipes & examples",
        labelKey: "nav.recipesExamples",
        path: "/docs/recipes",
        categoryMatch: "recipes",
      },
      { label: "Architecture", path: "/docs/architecture", categoryMatch: "architecture" },
      {
        label: "Markdown Features",
        path: "/docs/markdown-features",
        categoryMatch: "markdown-features",
      },
      {
        label: "Playground",
        path: "/docs/playground",
        categoryMatch: "playground",
        children: [
          { label: "Index", path: "/docs/playground" },
          { label: "Design system", path: "/docs/playground/design-system" },
          { label: "Wind", path: "/docs/playground/wind" },
          { label: "renderHtml", path: "/docs/playground/render" },
          { label: "compile", path: "/docs/playground/compile" },
          { label: "parseToAst", path: "/docs/playground/parse" },
          { label: "highlightCode", path: "/docs/playground/highlight" },
        ],
      },
      {
        label: "Changelog",
        path: "/docs/changelog",
        categoryMatch: "changelog",
        children: [
          { label: "zfb", path: "/docs/changelog/zfb" },
          { label: "zfb-runtime", path: "/docs/changelog/zfb-runtime" },
          {
            label: "zfb-adapter-cloudflare",
            path: "/docs/changelog/zfb-adapter-cloudflare",
          },
          { label: "create-zfb", path: "/docs/changelog/create-zfb" },
          { label: "zfb-md-wasm", path: "/docs/changelog/zfb-md-wasm" },
        ],
      },
      { label: "Claude", path: "/docs/claude", categoryMatch: "claude" },
    ],
    headerRightItems: [
      { type: "component", component: "github-link" },
      { type: "component", component: "theme-toggle" },
      { type: "component", component: "search" },
      { type: "component", component: "language-switcher" },
    ],

    // ── Escape hatch — the only one that still earns its keep ───────────
    // Keeps the `tier: "Core" | "Opt-in"` frontmatter enum validated. The
    // package default schema is otherwise a superset of ours and passthrough()s
    // unknown keys.
    buildDocsSchema,

    // ── Shell fields ───────────────────────────────────────────────────
    adapter: "@takazudo/zfb-adapter-cloudflare",
    // Deep-merged over the package's Wind defaults (sm/lg/xl breakpoints).
    wind: {
      // The playground layouts keep their former 768px two-column step.
      breakpoints: { md: { minWidthPx: 768 } },
      sources: {
        exclude: [
          // Preview samples compile against their own embedded Wind configs.
          "src/content/docs/zudo-wind/**",
          "src/content/docs-ja/zudo-wind/**",
          "src/content/docs/playground/wind.mdx",
          "src/content/docs-ja/playground/wind.mdx",
          // Generated starter code for the visitor's own design system.
          "src/components/playground/design-workshop/model.js",
        ],
      },
      // Design-workshop CSS owns these names, which overlap utility roots.
      authoredClasses: { "text-button": true, "start-view": true, "start-lower": true },
    },
  }),
);
