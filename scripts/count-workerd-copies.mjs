#!/usr/bin/env node
// Count the workerd and vite versions that pnpm installed into a project (#5200).
// Usage: node scripts/count-workerd-copies.mjs <project-dir> [--github-output <file>]
//
// While the installed @takazudo/zfb-adapter-cloudflare still exact-pins
// @cloudflare/vite-plugin (10.1.0 and earlier always brings a second workerd), the count is
// only reported. Once the installed adapter declares a caret range, more than one workerd
// copy fails, because the caret ranges exist to let pnpm deduplicate it.

import { appendFileSync, existsSync, readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

// pnpm virtual-store directory names: `<name>@<version>[_<peer suffix>]`, scope `/` as `+`.
export function installedVersions(entries, name) {
  const prefix = `${name.replace("/", "+")}@`;
  const versions = new Set();
  for (const entry of entries) {
    if (!entry.startsWith(prefix)) continue;
    const version = entry.slice(prefix.length).split("_")[0];
    if (/^\d/.test(version)) versions.add(version);
  }
  return [...versions].sort();
}

export function verdict({ workerd, vite, adapterRange }) {
  const enforced = typeof adapterRange === "string" && adapterRange.startsWith("^");
  const duplicated = workerd.length > 1;
  return {
    enforced,
    ok: !(enforced && duplicated),
    summary:
      `workerd copies: ${workerd.length} (${workerd.join(", ") || "none"}); ` +
      `vite copies: ${vite.length} (${vite.join(", ") || "none"}); ` +
      `adapter @cloudflare/vite-plugin range: ${adapterRange ?? "unknown"} ` +
      `(${enforced ? "enforced" : "report only"})`,
  };
}

function main(argv) {
  const [dir, ...rest] = argv;
  if (!dir)
    throw new Error("usage: count-workerd-copies.mjs <project-dir> [--github-output <file>]");
  let output = "";
  for (let index = 0; index < rest.length; index += 1) {
    if (rest[index] === "--github-output") output = rest[++index] ?? "";
    else throw new Error(`unknown argument: ${rest[index]}`);
  }
  const store = join(dir, "node_modules", ".pnpm");
  if (!existsSync(store)) throw new Error(`no pnpm virtual store at ${store}`);
  const entries = readdirSync(store);
  const adapterPkg = join(
    dir,
    "node_modules",
    "@takazudo",
    "zfb-adapter-cloudflare",
    "package.json",
  );
  const adapterRange = existsSync(adapterPkg)
    ? JSON.parse(readFileSync(adapterPkg, "utf8")).dependencies?.["@cloudflare/vite-plugin"]
    : undefined;
  const workerd = installedVersions(entries, "workerd");
  const vite = [
    ...installedVersions(entries, "vite"),
    ...installedVersions(entries, "@voidzero-dev/vite-plus-core"),
  ];
  const result = verdict({ workerd, vite, adapterRange });
  console.log(result.summary);
  if (output) appendFileSync(output, `workerd=${workerd.length}\nvite=${vite.length}\n`);
  if (!result.enforced && workerd.length > 1) console.log(`::warning::${result.summary}`);
  if (!result.ok) console.log(`::error::${result.summary}`);
  return result.ok ? 0 : 1;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  try {
    process.exit(main(process.argv.slice(2)));
  } catch (error) {
    console.error(`count-workerd-copies: ${error.message}`);
    process.exit(2);
  }
}
