import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it } from "vite-plus/test";
import {
  EXPECTED_CF_VERSION,
  checkCloudflarePins,
  readLockImporterDependency,
} from "../../docs/scripts/check-cloudflare-pin.mjs";

const temporaryDirectories = [];

function writeFixture({
  root = EXPECTED_CF_VERSION,
  docs = root,
  rootLock = root,
  docsLock = docs,
} = {}) {
  const directory = mkdtempSync(join(tmpdir(), "zfb-cf-pin-"));
  temporaryDirectories.push(directory);
  mkdirSync(join(directory, "docs"));
  writeFileSync(join(directory, "package.json"), JSON.stringify({ devDependencies: { cf: root } }));
  writeFileSync(
    join(directory, "docs", "package.json"),
    JSON.stringify({ devDependencies: { cf: docs } }),
  );
  writeFileSync(
    join(directory, "pnpm-lock.yaml"),
    `lockfileVersion: '9.0'\n\nimporters:\n\n  .:\n    devDependencies:\n      cf:\n        specifier: ${rootLock}\n        version: ${rootLock}\n\n  docs:\n    devDependencies:\n      cf:\n        specifier: ${docsLock}\n        version: ${docsLock}\n`,
  );
  return directory;
}

afterEach(() => {
  for (const directory of temporaryDirectories.splice(0)) {
    rmSync(directory, { recursive: true, force: true });
  }
});

describe("check-cloudflare-pin", () => {
  it("accepts matching exact root/docs manifest and lockfile pins", () => {
    expect(checkCloudflarePins(writeFixture())).toEqual([]);
  });

  it("accepts the exact cf version in a peer-resolved lock entry", () => {
    const fixture = writeFixture();
    const path = join(fixture, "pnpm-lock.yaml");
    const lock = readFileSync(path, "utf8").replaceAll(
      `version: ${EXPECTED_CF_VERSION}`,
      `version: ${EXPECTED_CF_VERSION}(@types/node@22.19.17)`,
    );
    writeFileSync(path, lock);
    expect(checkCloudflarePins(fixture)).toEqual([]);
  });

  it("reports manifest and lock importer drift independently", () => {
    const errors = checkCloudflarePins(
      writeFixture({ root: "^1.1.0", docs: "4.84.0", rootLock: "1.0.0", docsLock: "1.0.1" }),
    );

    expect(errors).toHaveLength(6);
    expect(errors).toContain('package.json has "^1.1.0", expected "1.1.0"');
    expect(errors).toContain('docs/package.json has "4.84.0", expected "1.1.0"');
    expect(errors).toContain('pnpm-lock.yaml importer . cf specifier is "1.0.0", expected "1.1.0"');
    expect(errors).toContain(
      'pnpm-lock.yaml importer docs cf version is "1.0.1", expected "1.1.0"',
    );
  });

  it("reads importers from the dependency document after a pnpm 12 env-lockfile document", () => {
    const lock =
      `---\nlockfileVersion: '9.0'\n\nimporters:\n\n  .:\n    configDependencies: {}\n    packageManagerDependencies:\n      pnpm:\n        specifier: 12.8.2\n        version: 12.8.2\n\n---\n` +
      `lockfileVersion: '9.0'\n\nimporters:\n\n  .:\n    devDependencies:\n      cf:\n        specifier: ${EXPECTED_CF_VERSION}\n        version: ${EXPECTED_CF_VERSION}\n`;

    expect(readLockImporterDependency(lock, ".", "cf")).toEqual({
      specifier: EXPECTED_CF_VERSION,
      version: EXPECTED_CF_VERSION,
    });
  });

  it("reads quoted lockfile scalar values", () => {
    const lock = `importers:\n\n  .:\n    devDependencies:\n      cf:\n        specifier: '${EXPECTED_CF_VERSION}'\n        version: \"${EXPECTED_CF_VERSION}\"\n`;

    expect(readLockImporterDependency(lock, ".", "cf")).toEqual({
      specifier: EXPECTED_CF_VERSION,
      version: EXPECTED_CF_VERSION,
    });
  });
});
