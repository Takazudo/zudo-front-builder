# Japanese documentation terminology

This is the canonical terminology policy for Japanese zfb docs. It is
tool-independent: human authors and AI agents follow it whether they are
editing by hand or using a translation skill. Do not copy this policy into a
skill, a prompt, or another guide. Point to this file instead.

The English source lives in `docs/src/content/docs/`. The Japanese source lives
in `docs/src/content/docs-ja/`.

## Principles

- Prefer the English spelling for technical terms, feature names, and API names.
- Avoid needless literal translations and katakana transliterations of those terms.
- Write natural Japanese sentences around the terms. The term is dropped into a
  normal sentence; the sentence is not a word-for-word gloss of the English.
- Established Japanese words are fine. Use ブラウザ, コンポーネント, ファイル,
  and ディレクトリ rather than forcing `browser`, `component`, `file`, or
  `directory`.
- Keep identifiers, capitalization, package names, CLI commands, code, paths,
  URLs, config keys, CSS selectors, and filenames exactly as they are.
- Do not mechanically replace every katakana word. Decide from the glossary and
  from whether the word is an established Japanese word or a technical term.
- Stay consistent with the English docs and the implementation.
- Put spaces around an alphabetic term where it meets Japanese letters:
  `Island の振る舞い`, `3 つの Island`. Do not insert a space before Japanese
  punctuation (`Island。`, `Island、`).
- The first time an unfamiliar term appears, explain it in the sentence. Do not
  repeat a parenthetical translation such as `Islands（島）`.

Counted and generic plurals do not take an English plural suffix: `3 つの Island`,
`すべての Island`. `Islands` is reserved for the feature name and for the
collective concept named as a feature.

## Glossary

Use these forms in Japanese prose.

| Term | Use for |
| --- | --- |
| `Island` | One interactive boundary, the `<Island>` concept in prose, and counted or generic plurals (`3 つの Island`, `すべての Island`, `Island を含まないページ`). |
| `Islands` | The feature name, or the collective concept named as a feature. The Islands page title is `Islands`. |
| `Islands Architecture` | The architecture name. |
| `Island の境界` | The boundary around one Island. |
| `Island target` | The client export an Island boundary activates. |
| `hydration` | The English word. Do not coin a new translation while editing unrelated prose. |
| `signal` | The English word. |
| `props` | The English word. |
| `frontmatter` | The English word. |
| `slug` | The English word. |
| `ClientRouter` | The component name, unchanged. |
| `View Transitions` | The feature name. |
| `Content Collections` | The feature name. |

`hydration`, `signal`, and the other rows above are the spellings to use when
writing or updating a sentence. A change whose only job is Island terminology
does not sweep those other words through existing pages.

## Rewrite examples

| Avoid | Write |
| --- | --- |
| 島の振る舞い | `Island の振る舞い` |
| 島とは何か | `Island とは` |
| 島ターゲット | `Island target` |
| アイランドコンポーネント | `Island コンポーネント` |
| 島のないページ | `Island を含まないページ` |
| 3 つの島 / すべての島 | `3 つの Island` / `すべての Island` |

Rewrite the sentence so it reads as Japanese. Do not substitute the noun and
leave a broken particle pattern behind.

## When 島 is allowed

`島` and `アイランド` are not the standard terms. They may remain only when:

- the word is a geographic metaphor, not the technical term;
- the words are inside a historical quotation that must stay verbatim;
- the word is inside an existing compatibility fragment id
  (`<a id="コンポーネントと島"></a>`). Do not rewrite `島` inside those ids.

A new heading does not keep `島` in its generated id. When a heading's
generated id changes, keep the old published fragment with an anchor placed
before the heading, using the same pattern as
`docs/src/content/docs-ja/build-with-zfb/index.mdx`:

```mdx
<a id="旧-fragment-id"></a>
## Island とは
```

Point internal links at the new generated id. Leave the compatibility id in
place so already published URLs still resolve.

## Bilingual content

- `docs/src/content/docs/` is English and routes at `/docs/…`.
  `docs/src/content/docs-ja/` is Japanese and routes at `/ja/docs/…`.
  Paired pages use the same filename and the same route under that prefix.
- Pages listed in `defaultLocaleOnlyPrefixes` stay English-only. A Japanese
  page that does not exist falls back to the English page. Do not invent a
  parallel Japanese page for an English-only prefix.
- Frontmatter keys stay in English (`title`, `description`, `sidebar_position`,
  `sidebar_label`, `category`, `tags`). Translate values, not keys.
- Link same-locale content with a relative `.mdx` path. For a target that is
  not in the locale collection, use a root-relative URL the base rewriter can
  prefix.
- Check rendered heading ids in the built HTML, or with the installed
  `@takazudo/zudo-doc` heading allocator. Do not invent a slug by hand.
  `zfb check` does not validate fragments. After a heading id changes, confirm
  that the new fragment resolves, the old compatibility fragment resolves, ids
  are unique on the page, and the table of contents points at the new id.
- Page paths and navigation membership stay stable when only terminology
  changes.
- Edit generated docs through their editorial source or generator, then
  regenerate. Do not hand-edit generator output.
