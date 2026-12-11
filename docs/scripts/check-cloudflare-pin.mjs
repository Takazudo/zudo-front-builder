#!/usr/bin/env node
// Keeps every committed Cloudflare CLI pin used by CI on one trusted literal.
// Run via `pnpm check:cf-pin` or in CI to catch manifest/lockfile drift.
import { readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

export const EXPECTED_CF_VERSION = "1.1.0";

function unquoteYamlScalar(value) {
  const trimmed = value.trim();
  if (
    (trimmed.startsWith("'") && trimmed.endsWith("'")) ||
    (trimmed.startsWith('"') && trimmed.endsWith('"'))
  ) {
    return trimmed.slice(1, -1);
  }
  return trimmed;
}

function childBlock(lines, start, end, indent, name) {
  const marker = `${" ".repeat(indent)}${name}:`;
  const blockStart = lines.findIndex(
    (line, index) => index >= start && index < end && line === marker,
  );
  if (blockStart === -1) return undefined;

  let blockEnd = end;
  for (let index = blockStart + 1; index < end; index += 1) {
    const line = lines[index];
    if (line.trim() === "") continue;
    const lineIndent = line.length - line.trimStart().length;
    if (lineIndent <= indent) {
      blockEnd = index;
      break;
    }
  }
  return { start: blockStart + 1, end: blockEnd };
}

export function readLockImporterDependency(lockText, importer, dependency) {
  const lines = lockText.split(/\r?\n/);
  // pnpm 12 prepends an env-lockfile document (its own `.` importer holding
  // packageManagerDependencies); the dependency graph is the last document.
  const mainDocumentStart = lines.lastIndexOf("---") + 1;
  const importerBlock = childBlock(lines, mainDocumentStart, lines.length, 2, importer);
  if (!importerBlock) return undefined;
  const devDependencies = childBlock(
    lines,
    importerBlock.start,
    importerBlock.end,
    4,
    "devDependencies",
  );
  if (!devDependencies) return undefined;
  const dependencyBlock = childBlock(
    lines,
    devDependencies.start,
    devDependencies.end,
    6,
    dependency,
  );
  if (!dependencyBlock) return undefined;

  const result = {};
  for (let index = dependencyBlock.start; index < dependencyBlock.end; index += 1) {
    const match = lines[index].match(/^ {8}(specifier|version):\s*(.+)$/);
    if (match) result[match[1]] = unquoteYamlScalar(match[2]);
  }
  return result;
}

export function checkCloudflarePins(rootDir) {
  const rootPackage = JSON.parse(readFileSync(join(rootDir, "package.json"), "utf8"));
  const docsPackage = JSON.parse(readFileSync(join(rootDir, "docs", "package.json"), "utf8"));
  const lockText = readFileSync(join(rootDir, "pnpm-lock.yaml"), "utf8");
  const errors = [];

  const manifests = [
    ["package.json", rootPackage.devDependencies?.cf],
    ["docs/package.json", docsPackage.devDependencies?.cf],
  ];
  for (const [label, actual] of manifests) {
    if (actual !== EXPECTED_CF_VERSION) {
      errors.push(`${label} has \"${actual}\", expected \"${EXPECTED_CF_VERSION}\"`);
    }
  }

  for (const importer of [".", "docs"]) {
    const actual = readLockImporterDependency(lockText, importer, "cf");
    for (const field of ["specifier", "version"]) {
      // pnpm appends the resolved peer context to a package version.
      const pinnedValue = field === "version" ? actual?.version?.split("(")[0] : actual?.specifier;
      if (pinnedValue !== EXPECTED_CF_VERSION) {
        errors.push(
          `pnpm-lock.yaml importer ${importer} cf ${field} is \"${actual?.[field]}\", ` +
            `expected \"${EXPECTED_CF_VERSION}\"`,
        );
      }
    }
  }

  return errors;
}

const scriptPath = fileURLToPath(import.meta.url);
if (process.argv[1] && resolve(process.argv[1]) === scriptPath) {
  const rootDir = resolve(dirname(scriptPath), "..", "..");
  const errors = checkCloudflarePins(rootDir);
  if (errors.length > 0) {
    console.error(
      `cf pin mismatch:\n- ${errors.join("\n- ")}\n` +
        `Update the exact root/docs manifest pins, both lockfile importers, and the literal ` +
        `EXPECTED_CF_VERSION together. Showcase CI executes the root lockfile-installed binary; ` +
        `never construct a package specifier from editable manifest data beside Cloudflare secrets.`,
    );
    process.exit(1);
  }

  console.log(`cf pins OK: root/docs manifests and lock importers use ${EXPECTED_CF_VERSION}`);
}
