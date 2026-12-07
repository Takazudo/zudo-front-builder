#!/usr/bin/env node
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import {
  ARCHITECTURE_GROUPS,
  BUILD_GROUPS,
  WIND_UTILITY_GROUPS,
  WIND_ENTRY_SLUGS,
  WIND_LEARN_SLUGS,
} from "../src/config/navigation-groups.mjs";

// zfb 2.20.2 drops MDX named imports; materialize only native component props.
// The surrounding authored content is retained, and membership stays in one source.
export const NAVIGATION_INDEX_MEMBERS = new Map([
  ["build-with-zfb/index", BUILD_GROUPS.map((group) => group.slug)],
  ...BUILD_GROUPS.map((group) => [group.slug, group.members]),
  ["architecture/index", ARCHITECTURE_GROUPS.map((group) => group.slug)],
  ...ARCHITECTURE_GROUPS.map((group) => [group.slug, group.members]),
  ["zudo-wind/index", WIND_ENTRY_SLUGS],
  ["zudo-wind/learn", WIND_LEARN_SLUGS],
  ...WIND_UTILITY_GROUPS.map((group) => [group.slug, group.members]),
]);

// Chapter landings with children are `<chapter>/index.mdx`. A landing that
// has no directory of its own (daily-workflow) stays `<slug>.mdx`. Exactly
// one of the two paths is the page.
export function navigationIndexFile(locale, slug) {
  const base = fileURLToPath(new URL(`../src/content/${locale}/${slug}`, import.meta.url));
  const flat = `${base}.mdx`;
  const nested = `${base}/index.mdx`;
  const flatExists = existsSync(flat);
  const nestedExists = existsSync(nested);
  if (flatExists === nestedExists) {
    throw new Error(
      flatExists
        ? `Both ${flat} and ${nested} exist`
        : `Missing navigation index: expected ${flat} or ${nested}`,
    );
  }
  return flatExists ? flat : nested;
}

export function materializeNavigationIndex(source, members, file = "native index") {
  if (
    (source.match(/<CategoryNav\b/g) ?? []).length !== 1 ||
    (source.match(/<CategoryNav categories=\{[^\n]+\} \/>/g) ?? []).length !== 1
  ) {
    throw new Error(`Expected exactly one native CategoryNav in ${file}`);
  }
  const next = source
    .replace(/^import \{[^\n]+\} from "[^"\n]*navigation-groups\.mjs";\n\n/gm, "")
    .replace(
      /<CategoryNav categories=\{[^\n]+\} \/>/,
      `<CategoryNav categories={${JSON.stringify(members)}} />`,
    );
  return next;
}

export function syncNavigationIndexes(check = false) {
  let stale = false;
  for (const locale of ["docs", "docs-ja"])
    for (const [slug, members] of NAVIGATION_INDEX_MEMBERS) {
      const file = navigationIndexFile(locale, slug);
      const source = readFileSync(file, "utf8");
      const next = materializeNavigationIndex(source, members, file);
      if (next === source) continue;
      if (check) {
        console.error(`Stale native index membership: ${file}`);
        stale = true;
      } else writeFileSync(file, next);
    }
  return !stale;
}
if (process.argv[1] === fileURLToPath(import.meta.url))
  process.exitCode = syncNavigationIndexes(process.argv.includes("--check")) ? 0 : 1;
