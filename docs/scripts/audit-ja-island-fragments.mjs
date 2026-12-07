#!/usr/bin/env node
/**
 * JA Island terminology fragment audit.
 *
 * Source mode checks docs/src/content/docs-ja:
 * - heading ids come from the installed @takazudo/zudo-doc allocator
 * - a compatibility <a id> immediately before a renamed heading is recorded
 * - internal links use the new heading id, not that compatibility id
 * - heading ids and explicit anchors are unique on each page
 *
 * Dist mode also checks the built HTML for those pages, plus the JA routing,
 * islands, client-side-routing, and api/island pages: the old fragment is
 * present, the new fragment is on the heading, ids are unique, and TOC links
 * match the current heading ids.
 */

import { collectBuiltAnchors } from "./audit-wind-built-anchors.mjs";
import { createRequire } from "node:module";
import { existsSync, readFileSync, readdirSync, statSync } from "node:fs";
import { dirname, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { Config, Parser } from "html-validate";

const SCRIPT_DIR = dirname(fileURLToPath(import.meta.url));
const DOCS_ROOT = resolve(SCRIPT_DIR, "..");
const require = createRequire(join(DOCS_ROOT, "package.json"));
const { extractAllHeadingIds, extractHeadings } = require("@takazudo/zudo-doc/extract-headings");

const REQUIRED_ROUTES = [
  "ja/docs/build-with-zfb/pages-routes/routing/index.html",
  "ja/docs/build-with-zfb/components-interactivity/islands/index.html",
  "ja/docs/build-with-zfb/components-interactivity/client-side-routing/index.html",
  "ja/docs/api/island/index.html",
];

function openingFence(line) {
  const match = /^ {0,3}(`{3,}|~{3,})(.*)$/.exec(line);
  if (!match || (match[1]?.startsWith("`") && match[2]?.includes("`"))) return null;
  return match[1] ?? null;
}

function closesFence(line, opener) {
  const match = /^ {0,3}(`{3,}|~{3,})[ \t\r]*$/.exec(line);
  const run = match?.[1];
  return run !== undefined && run[0] === opener[0] && run.length >= opener.length;
}

export function stripFrontmatter(text) {
  if (!text.startsWith("---\n") && !text.startsWith("---\r\n")) return text;
  const match = /^---\r?\n[\s\S]*?\r?\n---\r?\n?/.exec(text);
  return match ? text.slice(match[0].length) : text;
}

function headingLines(body) {
  const lines = body.split("\n");
  const indexes = [];
  let fence = null;
  for (let index = 0; index < lines.length; index += 1) {
    const line = lines[index] ?? "";
    if (fence) {
      if (closesFence(line, fence)) fence = null;
      continue;
    }
    const opener = openingFence(line);
    if (opener) {
      fence = opener;
      continue;
    }
    if (/^ {0,3}#{2,6}[ \t]+.+$/.test(line)) indexes.push(index);
  }
  return { lines, indexes };
}

function explicitAnchors(lines) {
  const anchors = [];
  for (const line of lines) {
    const match = /^<a id="([^"]+)"><\/a>$/.exec(line.trim());
    if (match?.[1]) anchors.push(match[1]);
  }
  return anchors;
}

export function pageFragmentModel(markdown) {
  const body = stripFrontmatter(markdown);
  const ids = extractAllHeadingIds(body);
  const { lines, indexes } = headingLines(body);
  if (ids.length !== indexes.length) {
    return {
      ids,
      pairs: [],
      anchors: explicitAnchors(lines),
      mismatch: { headings: indexes.length, ids: ids.length },
    };
  }
  const pairs = [];
  indexes.forEach((lineIndex, ordinal) => {
    let cursor = lineIndex - 1;
    while (cursor >= 0 && (lines[cursor] ?? "").trim() === "") cursor -= 1;
    const previous = lines[cursor] ?? "";
    const match = /^<a id="([^"]+)"><\/a>$/.exec(previous.trim());
    const newId = ids[ordinal];
    if (!match?.[1] || !newId || match[1] === newId) return;
    pairs.push({ oldId: match[1], newId, line: lineIndex + 1 });
  });
  return { ids, pairs, anchors: explicitAnchors(lines), mismatch: null };
}

function duplicateValues(values) {
  const seen = new Set();
  const duplicates = new Set();
  for (const value of values) {
    if (seen.has(value)) duplicates.add(value);
    seen.add(value);
  }
  return [...duplicates].sort();
}

function walkMdx(dir, found = []) {
  for (const entry of readdirSync(dir)) {
    const filepath = join(dir, entry);
    if (statSync(filepath).isDirectory()) walkMdx(filepath, found);
    else if (entry.endsWith(".mdx")) found.push(filepath);
  }
  return found;
}

function decodeFragment(fragment) {
  try {
    return decodeURIComponent(fragment);
  } catch {
    return fragment;
  }
}

function splitUrl(raw) {
  const value = raw.trim();
  const hashAt = value.indexOf("#");
  if (hashAt === -1) return null;
  return {
    path: value.slice(0, hashAt),
    fragment: decodeFragment(value.slice(hashAt + 1)),
  };
}

function linksOutsideFences(markdown) {
  const lines = markdown.split("\n");
  const links = [];
  let fence = null;
  for (let index = 0; index < lines.length; index += 1) {
    const line = lines[index] ?? "";
    if (fence) {
      if (closesFence(line, fence)) fence = null;
      continue;
    }
    const opener = openingFence(line);
    if (opener) {
      fence = opener;
      continue;
    }
    for (const match of line.matchAll(/\]\(([^)\s]+)(?:\s+"[^"]*")?\)/g)) {
      if (match[1]) links.push({ raw: match[1], line: index + 1 });
    }
    for (const match of line.matchAll(/\bhref="([^"]+)"/g)) {
      if (match[1]) links.push({ raw: match[1], line: index + 1 });
    }
  }
  return links;
}

function mdxCandidates(docsJaDir, slug) {
  const clean = slug.replace(/\/+$/, "");
  if (clean === "") return [join(docsJaDir, "index.mdx")];
  return [join(docsJaDir, `${clean}.mdx`), join(docsJaDir, clean, "index.mdx")];
}

function resolveTarget(docsJaDir, fromFile, raw) {
  const split = splitUrl(raw);
  if (!split || split.fragment === "") return null;
  if (split.path === "") return { file: fromFile, fragment: split.fragment };
  if (split.path.startsWith("/ja/docs/") || split.path === "/ja/docs") {
    const slug = split.path.replace(/^\/ja\/docs\/?/, "");
    const file = mdxCandidates(docsJaDir, slug).find((candidate) => existsSync(candidate));
    return file ? { file, fragment: split.fragment } : null;
  }
  if (split.path.startsWith("/") || /^[a-z]+:/i.test(split.path)) return null;
  if (!split.path.endsWith(".mdx") && !split.path.endsWith(".md")) return null;
  const file = resolve(dirname(fromFile), split.path.split("#")[0] ?? split.path);
  if (!file.startsWith(`${docsJaDir}/`) && file !== docsJaDir) return null;
  return { file, fragment: split.fragment };
}

export function jaBuiltRoute(relFromDocsJa) {
  let slug = relFromDocsJa.replace(/\.mdx$/, "");
  if (slug === "index") return "ja/docs/index.html";
  if (slug.endsWith("/index")) slug = slug.slice(0, -"/index".length);
  return `ja/docs/${slug}/index.html`;
}

export function auditJaSources(docsJaDir) {
  const files = walkMdx(docsJaDir);
  const models = new Map();
  const findings = [];
  for (const file of files) {
    const markdown = readFileSync(file, "utf8");
    const model = pageFragmentModel(markdown);
    models.set(file, model);
    const rel = relative(docsJaDir, file);
    if (model.mismatch) {
      findings.push({
        type: "heading-count-mismatch",
        file: rel,
        detail: `fence scan ${model.mismatch.headings}, allocator ${model.mismatch.ids}`,
      });
    }
    const duplicates = duplicateValues([...model.ids, ...model.anchors]);
    if (duplicates.length > 0) {
      findings.push({
        type: "duplicate-source-id",
        file: rel,
        detail: duplicates.join(", "),
      });
    }
  }
  for (const file of files) {
    const markdown = readFileSync(file, "utf8");
    const rel = relative(docsJaDir, file);
    for (const link of linksOutsideFences(markdown)) {
      const target = resolveTarget(docsJaDir, file, link.raw);
      if (!target) continue;
      const model = models.get(target.file);
      if (!model) continue;
      const stale = model.pairs.find(
        (pair) => pair.oldId === target.fragment && /島|アイランド/.test(pair.oldId),
      );
      if (!stale) continue;
      findings.push({
        type: "stale-fragment",
        file: rel,
        detail: `${link.raw} still uses ${stale.oldId}; current id is ${stale.newId}`,
      });
    }
  }
  return { findings, models, files };
}

function attributeValue(element, name) {
  const attribute = element.getAttribute(name);
  if (typeof attribute === "string") return attribute;
  return attribute?.value ?? null;
}

function tocFragments(html) {
  const root = new Parser(Config.defaultConfig()).parseHtml(html);
  const fragments = [];
  for (const selector of ["[data-zd-toc]", "[data-zd-mobile-toc]"]) {
    for (const nav of root.querySelectorAll(selector)) {
      for (const anchor of nav.querySelectorAll("a")) {
        const href = attributeValue(anchor, "href");
        if (!href?.startsWith("#")) continue;
        fragments.push(decodeFragment(href.slice(1)));
      }
    }
  }
  return fragments;
}

function safeRouteFile(distDir, route) {
  if (
    route.startsWith("/") ||
    route.split("/").some((segment) => segment === ".." || segment === "")
  ) {
    throw new Error(`Invalid route path: ${route}`);
  }
  const filepath = resolve(distDir, route);
  const prefix = `${resolve(distDir)}/`;
  if (!filepath.startsWith(prefix)) throw new Error(`Route escaped dist: ${route}`);
  return filepath;
}

export function auditBuiltIslandPage(html, { pairs, tocSlugs }) {
  const findings = [];
  const { ids, headingIds } = collectBuiltAnchors(html);
  const duplicates = duplicateValues(ids);
  if (duplicates.length > 0) {
    findings.push({ type: "duplicate-built-id", detail: duplicates.join(", ") });
  }
  for (const pair of pairs) {
    if (!ids.includes(pair.oldId)) {
      findings.push({ type: "missing-compat-id", detail: pair.oldId });
    }
    if (!headingIds.includes(pair.newId)) {
      findings.push({ type: "missing-heading-id", detail: pair.newId });
    }
  }
  const builtToc = tocFragments(html);
  if (tocSlugs.length > 0 && builtToc.length === 0) {
    findings.push({ type: "missing-toc", detail: tocSlugs.join(", ") });
  }
  const expected = new Set(tocSlugs);
  const compat = new Set(pairs.map((pair) => pair.oldId));
  for (const fragment of builtToc) {
    if (compat.has(fragment)) {
      findings.push({ type: "toc-uses-compat-id", detail: fragment });
    }
    if (!expected.has(fragment)) {
      findings.push({ type: "toc-unexpected-fragment", detail: fragment });
    }
  }
  for (const slug of expected) {
    if (!builtToc.includes(slug)) {
      findings.push({ type: "toc-missing-fragment", detail: slug });
    }
  }
  return findings;
}

export function auditJaDist(distDir, docsJaDir, models) {
  const findings = [];
  const routes = new Map();
  for (const [file, model] of models) {
    const rel = relative(docsJaDir, file);
    const route = jaBuiltRoute(rel);
    if (model.pairs.length > 0 || REQUIRED_ROUTES.includes(route)) {
      routes.set(route, { rel, model, markdownFile: file });
    }
  }
  for (const route of REQUIRED_ROUTES) {
    if (!routes.has(route)) {
      findings.push({ type: "missing-required-page", file: route, detail: route });
    }
  }
  for (const [route, entry] of routes) {
    const filepath = safeRouteFile(distDir, route);
    if (!existsSync(filepath)) {
      findings.push({ type: "missing-route", file: entry.rel, detail: route });
      continue;
    }
    const html = readFileSync(filepath, "utf8");
    const markdown = readFileSync(entry.markdownFile, "utf8");
    const tocSlugs = extractHeadings(stripFrontmatter(markdown)).map((heading) => heading.slug);
    for (const finding of auditBuiltIslandPage(html, { pairs: entry.model.pairs, tocSlugs })) {
      findings.push({ ...finding, file: entry.rel, detail: `${route}: ${finding.detail}` });
    }
  }
  return findings;
}

function printFindings(findings) {
  for (const finding of findings) {
    console.error(`${finding.type}\t${finding.file}\t${finding.detail}`);
  }
}

function main() {
  const distArg = process.argv[2];
  const docsJaDir = join(DOCS_ROOT, "src/content/docs-ja");
  const source = auditJaSources(docsJaDir);
  const findings = [...source.findings];
  if (distArg) {
    findings.push(...auditJaDist(resolve(distArg), docsJaDir, source.models));
  }
  const pairCount = [...source.models.values()].reduce((sum, model) => sum + model.pairs.length, 0);
  if (findings.length > 0) {
    printFindings(findings);
    console.error(
      `ja island fragments: ${findings.length} finding(s), ${pairCount} compat pair(s)`,
    );
    process.exit(1);
  }
  console.log(
    `ja island fragments: ok (${source.files.length} pages, ${pairCount} compat pairs${distArg ? `, dist ${distArg}` : ""})`,
  );
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main();
}
