# basic-blog

A zfb starter: a content collection, static routes, one client island, and
zudo-wind. Everything in here is meant to be read and edited — there is no
hidden layer.

## Quickstart

Run the package scripts with the package manager that created the project
(`npm run dev`, `pnpm dev`, `yarn dev` or `bun run dev`):

```sh
npm run dev        # dev server with live reload
npm run build      # static build into dist/
npm run preview    # serve the built output
npm run typecheck  # TypeScript + content-schema validation
```

Each script runs the matching `zfb` command (`zfb dev`, `zfb build`,
`zfb preview`, `zfb check`), so a `zfb` binary on your PATH works too.

## Own the design

The starter begins with the Everyday design: purpose-based colour, independent
horizontal and vertical spacing, type roles, a 60ch reading measure and one
corner rule. Edit `styles/design-system.css` for values, `design-tokens.json`
for utility roles, and the local dark overrides in `styles/global.css`.
`zfb.config.ts` merges the design with the Markdown showcase palette;
`components/design-rules.ts` supplies the home page explanations; update it and
`DESIGN-NOTES.md` when changing values. The notes explain when to use each role.
Read the existing
`content/blog/styling-with-zudo-wind.md` article on the built site.

Try alternatives in the [Design system playground](https://zfb.zudolab.dev/docs/playground/design-system/)
and merge the exported Wind token maps deliberately. The initializer does not
yet select a design seed.

## Structure

```
.
├── zfb.config.ts        # wind tokens, framework, collections + schema, markdown
├── mdx-components.tsx   # component map applied to every rendered entry
├── tsconfig.json        # one path alias: ~/* → project root
├── pages/
│   ├── index.tsx        # home — site intro + post list
│   ├── about.tsx        # a static route (no collection, no paths())
│   ├── 404.tsx          # emits a flat dist/404.html
│   └── blog/
│       └── [slug].tsx   # one page per collection entry, via paths()
├── layouts/
│   └── default.tsx      # <head>, header, footer, theme bootstrap script
├── components/
│   ├── callout.tsx      # Note / Tip / Important / Warning / Caution
│   ├── theme-toggle.tsx # the only "use client" island
│   └── zfb-shim.d.ts    # types for the bare `zfb` import family
├── content/
│   └── blog/            # the `blog` collection (.md and .mdx)
├── lib/
│   └── types.ts         # frontmatter + entry types shared by routes
├── design-tokens.json   # semantic Wind roles merged by zfb.config.ts
├── components/design-rules.ts    # current rules displayed on the home page
├── DESIGN-NOTES.md      # short usage rules
└── styles/
    ├── design-system.css # project-owned Everyday values
    └── global.css       # imports values, local dark treatment, .prose styles
```

The `zfb` import family is an alias for `@takazudo/zfb` in zfb's bundlers.
`components/zfb-shim.d.ts` maps its public entry points to the installed
package's types for editors, `pnpm typecheck`, and `zfb check`. Keep this file
when adding imports such as `zfb` or `zfb/zudo-react`.

## Markdown features

zfb's markdown pipeline has a core layer that is always on, and a set of
opt-in features enabled per project. The
[markdown features index](https://zfb.zudolab.dev/docs/markdown-features)
is the full map; `content/blog/markdown-showcase.md` renders a live example
of every row marked **on** below.

### On in this starter

| Feature | Config key | Docs |
| --- | --- | --- |
| Heading anchor links | always on | [heading-links](https://zfb.zudolab.dev/docs/markdown-features/heading-links) |
| Syntax highlighting | always on | [syntax-highlighting](https://zfb.zudolab.dev/docs/build-with-zfb/content-data/syntax-highlighting) |
| Code block title | always on | [code-title](https://zfb.zudolab.dev/docs/markdown-features/code-title) |
| CJK-friendly emphasis | always on | [cjk-friendly](https://zfb.zudolab.dev/docs/markdown-features/cjk-friendly) |
| Tables, strikethrough | `markdown.gfm` (default) | [gfm](https://zfb.zudolab.dev/docs/markdown-features/gfm) |
| Task lists, footnotes | `markdown.gfm` (opted in) | [gfm](https://zfb.zudolab.dev/docs/markdown-features/gfm) |
| GitHub alerts | `markdown.features.githubAlerts` | [github-alerts](https://zfb.zudolab.dev/docs/markdown-features/github-alerts) |
| Code enrichment | `markdown.features.codeEnrichment` | [code-enrichment](https://zfb.zudolab.dev/docs/markdown-features/code-enrichment) |
| Heading-marker TOC | `markdown.features.headingMarkerToc` | [heading-marker-toc](https://zfb.zudolab.dev/docs/markdown-features/heading-marker-toc) |

### Available, not enabled here

Add any of these to `zfb.config.ts` to turn it on or configure it.

| Feature | Config key | Docs |
| --- | --- | --- |
| Code tabs | `markdown.features.codeTabs` | [code-tabs](https://zfb.zudolab.dev/docs/markdown-features/code-tabs) |
| Mermaid diagrams | `markdown.features.mermaid` | [mermaid](https://zfb.zudolab.dev/docs/markdown-features/mermaid) |
| Ruby annotation | `markdown.features.ruby` | [ruby](https://zfb.zudolab.dev/docs/markdown-features/ruby) |
| Reading time | `markdown.features.readingTime` | [reading-time](https://zfb.zudolab.dev/docs/markdown-features/reading-time) |
| Image dimensions | `markdown.features.imageDimensions` | [image-dimensions](https://zfb.zudolab.dev/docs/markdown-features/image-dimensions) |
| Link validation | `markdown.features.linkValidation` | [link-validation](https://zfb.zudolab.dev/docs/markdown-features/link-validation) |
| Transclusion | `markdown.features.transclude` | [transclude](https://zfb.zudolab.dev/docs/markdown-features/transclude) |
| TOC export | `markdown.features.tocExport` | [toc-export](https://zfb.zudolab.dev/docs/markdown-features/toc-export) |
| Custom directives | `markdown.features.directives` | [directives](https://zfb.zudolab.dev/docs/markdown-features/directives) |
| Heading ID strategy | `markdown.features.headingIds` | [heading-links](https://zfb.zudolab.dev/docs/markdown-features/heading-links) |
| External link attributes | `markdown.externalLinks` | [external-links](https://zfb.zudolab.dev/docs/markdown-features/external-links) |
| Hard line breaks | `markdown.hardBreaks` | [hard-breaks](https://zfb.zudolab.dev/docs/markdown-features/hard-breaks) |
| Strip `.md` from links | `stripMdExt` | [strip-md-ext](https://zfb.zudolab.dev/docs/markdown-features/strip-md-ext) |
| Resolve markdown links | `resolveMarkdownLinks` | [resolve-links](https://zfb.zudolab.dev/docs/markdown-features/resolve-links) |

## Next steps

- **Paginate the post list** — `paginate()` turns a collection into one route
  per page: [paginate reference](https://zfb.zudolab.dev/docs/api/paginate).
- **Add tag pages** — posts already carry `tags` in their frontmatter; a
  `pages/tags/[tag].tsx` route can group them:
  [routing](https://zfb.zudolab.dev/docs/build-with-zfb/pages-routes/routing/).
- **Add another island** — mark a component `"use client"` and wrap it in
  `<Island>`: [islands](https://zfb.zudolab.dev/docs/build-with-zfb/components-interactivity/islands/).
- **Override markdown elements globally** — extend `mdx-components.tsx`:
  [mdx components](https://zfb.zudolab.dev/docs/build-with-zfb/components-interactivity/mdx-components/).
- **Deploy** — `dist/` is a plain folder of static files, so any static host
  will serve it: [deployment](https://zfb.zudolab.dev/docs/build-with-zfb/deployment/).
