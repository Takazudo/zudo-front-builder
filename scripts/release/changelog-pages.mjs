#!/usr/bin/env node
// Changelog pages for a release: the lane list, page creation and the release body.
//
//   node scripts/release/changelog-pages.mjs create <version> <lane>... [--date YYYY-MM-DD]
//   node scripts/release/changelog-pages.mjs notes <version>
//
// A lane gets a page only when its package changed in the release. `notes` still prints all five
// package headings, so the GitHub Release body names every lockstep package.

import { existsSync, readFileSync, realpathSync, writeFileSync } from "node:fs";
import { dirname, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { nextChangelogSidebarPosition } from "../next-changelog-sidebar-position.mjs";

export const CHANGELOG_LANES = [
  {
    lane: "zfb",
    heading: "@takazudo/zfb",
    owns: "the Rust engine and CLI, `@takazudo/zfb`, `@takazudo/zfb-slugify` and the native carrier packages",
  },
  {
    lane: "zfb-runtime",
    heading: "@takazudo/zfb-runtime",
    owns: "browser runtime behavior and API",
  },
  {
    lane: "zfb-adapter-cloudflare",
    heading: "@takazudo/zfb-adapter-cloudflare",
    owns: "Cloudflare adapter behavior and API",
  },
  {
    lane: "create-zfb",
    heading: "create-zfb",
    owns: "the generator CLI and the projects it generates",
  },
  {
    lane: "zfb-md-wasm",
    heading: "@takazudo/zfb-md-wasm",
    owns: "the MD/WASM package: entries, API, artifacts and package behavior",
  },
];

export const LANE_NAMES = CHANGELOG_LANES.map(({ lane }) => lane);
export const PLACEHOLDER = "TODO(release)";
export const UNCHANGED_BODY = "- No package-specific changes.";

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..");
const VERSION = /^\d+\.\d+\.\d+(?:-[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?$/;
const DATE = /^\d{4}-\d{2}-\d{2}$/;

export class ChangelogError extends Error {}

function assertVersion(version) {
  if (typeof version !== "string" || !VERSION.test(version)) {
    throw new ChangelogError(
      `invalid version ${JSON.stringify(version)}: expected semver without a leading v`,
    );
  }
}

export function pagePath(lane, version, root = REPO_ROOT) {
  return join(root, "docs", "src", "content", "docs", "changelog", lane, `v${version}.mdx`);
}

export function renderPage({ version, position, date }) {
  const pager = position === 1 ? "pagination_next: null\n" : "";
  return [
    "---",
    `title: 'v${version}'`,
    `sidebar_position: ${position}`,
    `${pager}---`,
    "",
    `# v${version}`,
    "",
    `Released: ${date}`,
    "",
    "## Features",
    "",
    `- ${PLACEHOLDER} description (hash)`,
    "",
  ].join("\n");
}

export function createPages({ version, lanes, date, root = REPO_ROOT }) {
  assertVersion(version);
  if (!DATE.test(date ?? "")) {
    throw new ChangelogError(`invalid date ${JSON.stringify(date)}: expected YYYY-MM-DD`);
  }
  if (!Array.isArray(lanes) || lanes.length === 0) {
    throw new ChangelogError(
      `name at least one changed lane (${LANE_NAMES.join(", ")}); unchanged lanes get no page`,
    );
  }
  const unknown = lanes.filter((lane) => !LANE_NAMES.includes(lane));
  if (unknown.length > 0) {
    throw new ChangelogError(
      `unknown lane ${unknown.join(", ")}; lanes are ${LANE_NAMES.join(", ")}`,
    );
  }
  if (new Set(lanes).size !== lanes.length) {
    throw new ChangelogError("a lane is named twice");
  }

  const ordered = LANE_NAMES.filter((lane) => lanes.includes(lane));
  const targets = ordered.map((lane) => ({ lane, path: pagePath(lane, version, root) }));
  const existing = targets.filter(({ path }) => existsSync(path));
  if (existing.length > 0) {
    throw new ChangelogError(
      `page already exists: ${existing.map(({ path }) => relative(root, path).replaceAll("\\", "/")).join(", ")}`,
    );
  }

  const pages = targets.map(({ lane, path }) => ({
    lane,
    path,
    text: renderPage({ version, position: nextChangelogSidebarPosition(path), date }),
  }));
  for (const { path, text } of pages) writeFileSync(path, text);
  return pages.map(({ lane, path }) => ({ lane, path }));
}

function pageBody(path, text) {
  const start = text.search(/^Released:/m);
  if (start < 0) throw new ChangelogError(`${path} has no 'Released:' line`);
  if (text.includes(PLACEHOLDER)) {
    throw new ChangelogError(`${path} still contains the ${PLACEHOLDER} placeholder`);
  }
  return text.slice(start).trimEnd();
}

export function releaseNotes({ version, root = REPO_ROOT }) {
  assertVersion(version);
  const sections = [];
  let pages = 0;
  for (const { lane, heading } of CHANGELOG_LANES) {
    const path = pagePath(lane, version, root);
    let body = UNCHANGED_BODY;
    if (existsSync(path)) {
      body = pageBody(relative(root, path).replaceAll("\\", "/"), readFileSync(path, "utf8"));
      pages += 1;
    }
    sections.push(`## ${heading}\n\n${body}`);
  }
  if (pages === 0) {
    throw new ChangelogError(`no changelog page exists for v${version}`);
  }
  return `${sections.join("\n\n")}\n`;
}

function parseArgs(argv) {
  const [command, version, ...rest] = argv;
  const lanes = [];
  let date = new Date().toISOString().slice(0, 10);
  for (let index = 0; index < rest.length; index += 1) {
    if (rest[index] === "--date") {
      date = rest[index + 1];
      index += 1;
    } else {
      lanes.push(rest[index]);
    }
  }
  return { command, version, lanes, date };
}

export function main(argv, { root = REPO_ROOT, stdout = process.stdout } = {}) {
  const { command, version, lanes, date } = parseArgs(argv);
  if (command === "create") {
    for (const { path } of createPages({ version, lanes, date, root })) {
      stdout.write(`${relative(root, path).replaceAll("\\", "/")}\n`);
    }
  } else if (command === "notes" && lanes.length === 0) {
    stdout.write(releaseNotes({ version, root }));
  } else {
    throw new ChangelogError(
      "usage: changelog-pages.mjs create <version> <lane>... [--date YYYY-MM-DD] | notes <version>",
    );
  }
}

const invokedPath = process.argv[1] && realpathSync(process.argv[1]);
if (invokedPath === realpathSync(fileURLToPath(import.meta.url))) {
  try {
    main(process.argv.slice(2));
  } catch (error) {
    console.error(`changelog-pages: ${error.message}`);
    process.exitCode = error instanceof ChangelogError ? 2 : 1;
  }
}
