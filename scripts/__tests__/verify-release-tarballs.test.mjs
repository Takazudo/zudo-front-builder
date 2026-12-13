// scripts/release/verify-release-tarballs.mjs — the publish job's independent
// re-inspection of the pack job's tarballs (#4690). Every attack below keeps
// manifest.json self-consistent (integrity recomputed), as a compromised pack
// job could; only the content checks against publish's own inputs catch it.
import { createHash } from "node:crypto";
import { readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { afterEach, describe, expect, it, vi } from "vite-plus/test";
import {
  HOSTED_IDENTITY_SCHEMA,
  HOSTED_TARGETS,
  archiveName,
  checksumName,
} from "../release/hosted-cli-contract.mjs";
import * as npmTarball from "../release/npm-tarball-members.mjs";
import { main, verifyTarballs } from "../release/verify-release-tarballs.mjs";
import { cleanupTmp, tmp } from "./helpers/darwin-fixture.mjs";
import {
  V,
  integrityOf,
  makeTarballSet,
  replaceTarball,
  verdictFor,
  wasmFiles,
} from "./helpers/release-tarballs-fixture.mjs";

import {
  SOURCE_METADATA_SCHEMA,
  policyFromSourceFiles,
} from "../release/npm-publication-policy.mjs";
const legacyPolicy = policyFromSourceFiles();
const sourceMetadataPolicy = policyFromSourceFiles({
  policyText: JSON.stringify({ schema: SOURCE_METADATA_SCHEMA, suspended: [] }),
});
afterEach(cleanupTmp);
const sets = [];
afterEach(() => {
  for (const set of sets.splice(0)) rmSync(set.base, { recursive: true, force: true });
});
const fresh = (sourceMetadata = false) => {
  const set = makeTarballSet({ base: tmp("zfb-verify-tgz-"), sourceMetadata });
  sets.push(set);
  return set;
};
const verify = (set, overrides = {}) =>
  verifyTarballs({
    policy: legacyPolicy,
    dir: set.out,
    version: V,
    verdict: verdictFor(),
    mdWasmManifest: wasmFiles().manifest,
    ...overrides,
  });
const pkgJson = (obj) => ({
  name: "package/package.json",
  data: Buffer.from(JSON.stringify(obj)),
  mode: 0o644,
});

describe("verify-release-tarballs", () => {
  it("rejects omission, duplicate, unknown, order and source policy mismatch even with self-consistent manifests", () => {
    const set = fresh();
    const path = join(set.out, "manifest.json");
    const rows = set.manifest.packages;
    for (const packages of [
      rows.slice(1),
      [...rows, rows[0]],
      rows.map((r, i) => (i ? r : { ...r, name: "unknown" })),
      [rows[1], rows[0], ...rows.slice(2)],
    ]) {
      writeFileSync(path, JSON.stringify({ ...set.manifest, packages }));
      expect(verify(set).join("\n")).toMatch(/source policy/);
    }
    writeFileSync(path, JSON.stringify(set.manifest));
    const policy = policyFromSourceFiles({
      policyText: JSON.stringify({
        schema: "zfb-npm-publication-policy/v1",
        suspended: ["@takazudo/zfb-linux-arm64-gnu"],
      }),
    });
    expect(verify(set, { policy }).join("\n")).toMatch(/source policy/);
    writeFileSync(
      path,
      JSON.stringify({
        ...set.manifest,
        packages: rows.filter((r) => !policy.suspended.includes(r.name)),
      }),
    );
    expect(verify(set, { policy })).toEqual([]);
    expect(verify(set, { policy: undefined })).toEqual([
      "immutable source publication policy is required",
    ]);
  });
  it("accepts an untouched pack output", () => {
    expect(verify(fresh())).toEqual([]);
  });

  it("rejects a legacy SDK structure before consulting its manifest", () => {
    const set = fresh();
    const inspect = vi.spyOn(npmTarball, "readNpmPayload").mockImplementationOnce(() => {
      throw new Error("npm tarball duplicate file destination: package/readme.txt");
    });
    try {
      expect(verify(set).join("\n")).toContain(
        "@takazudo/zfb: packed SDK content rejected: npm tarball duplicate file destination: package/readme.txt",
      );
    } finally {
      inspect.mockRestore();
    }
  });

  it("admits a v2 pack against SOURCE and rejects missing or altered metadata", () => {
    const set = fresh(true);
    const verifySource = (sourceCommit = set.sourceCommit) =>
      verify(set, { sourceCommit, policy: sourceMetadataPolicy });
    expect(verifySource()).toEqual([]);
    expect(verifySource("b".repeat(40)).join("\n")).toContain(
      `gitHead ${set.sourceCommit} differs from source ${"b".repeat(40)}`,
    );
    expect(verifySource("short").join("\n")).toContain("full 40-hex source commit");
    for (const gitHead of [undefined, "short", "b".repeat(40), ["b".repeat(40)]]) {
      replaceTarball(set.out, "create-zfb", [pkgJson({ name: "create-zfb", version: V, gitHead })]);
      expect(verifySource().join("\n")).toMatch(/^create-zfb: packed package.json gitHead/);
    }
    const valid = pkgJson({ name: "create-zfb", version: V, gitHead: set.sourceCommit });
    const wrong = pkgJson({ name: "create-zfb", version: V, gitHead: "b".repeat(40) });
    replaceTarball(set.out, "create-zfb", [valid, wrong]);
    expect(verifySource().join("\n")).toContain("duplicate file destination: package/package.json");
    replaceTarball(set.out, "create-zfb", [valid, { ...wrong, name: "another/package.json" }]);
    expect(verifySource().join("\n")).toContain("noncanonical npm tarball path");
  });

  it("admits legacy metadata only when immutable source policy permits it", () => {
    const set = fresh();
    const args = [
      "--source-commit",
      set.sourceCommit,
      "--dir",
      set.out,
      "--version",
      V,
      "--admission",
      set.verdictPath,
      "--md-wasm-manifest",
      set.buildManifestPath,
    ];
    const out = { write: () => {} };
    const resolvePolicy = (policy) => (sha) => {
      expect(sha).toBe(set.sourceCommit);
      return policy;
    };
    expect(main(args, { out, resolvePolicy: resolvePolicy(legacyPolicy) })).toBe(0);
    expect(main(args, { out, resolvePolicy: resolvePolicy(sourceMetadataPolicy) })).toBe(1);
  });

  it("rejects a tampered Darwin binary even with a self-consistent manifest", () => {
    const set = fresh();
    replaceTarball(set.out, "@takazudo/zfb-darwin-x64", [
      pkgJson({ name: "@takazudo/zfb-darwin-x64", version: V }),
      { name: "package/zfb", data: Buffer.from("evil binary"), mode: 0o755 },
      {
        name: "package/zfb-css.node",
        data: Buffer.from("css @takazudo/zfb-darwin-x64"),
        mode: 0o644,
      },
    ]);
    expect(verify(set).join("\n")).toMatch(
      /@takazudo\/zfb-darwin-x64: package\/zfb sha256 .* != admitted/,
    );
  });

  it("rejects a Darwin carrier relabeled as a Linux one to dodge the verdict", () => {
    const set = fresh();
    const manifestPath = join(set.out, "manifest.json");
    const manifest = JSON.parse(readFileSync(manifestPath, "utf8"));
    manifest.packages.find((p) => p.name === "@takazudo/zfb-darwin-x64").dir =
      "packages/zfb-linux-x64-gnu";
    writeFileSync(manifestPath, JSON.stringify(manifest));
    expect(verify(set).join("\n")).toContain("does not belong to this package");
  });

  // #5037: hosted carriers are re-checked against the hosted CLI identity.
  const identityFor = (set) => {
    const manifest = JSON.parse(readFileSync(join(set.out, "manifest.json"), "utf8"));
    const targets = {};
    for (const [target, spec] of Object.entries(HOSTED_TARGETS)) {
      const row = manifest.packages.find((p) => p.name === spec.name);
      const files = npmTarball.readNpmPayload(readFileSync(join(set.out, row.file)));
      const digest = (bytes) => createHash("sha256").update(bytes).digest("hex");
      targets[target] = {
        archive: { name: archiveName(V, target), sha256: "a".repeat(64) },
        checksum: { name: checksumName(V, target), sha256: "b".repeat(64) },
        binary: { name: spec.binary, sha256: digest(files.get(spec.binary).data) },
        addon: { sha256: digest(files.get("zfb-css.node").data) },
      };
    }
    return { schema: HOSTED_IDENTITY_SCHEMA, version: V, source_commit: set.sourceCommit, targets };
  };

  it("accepts hosted carriers that equal the hosted identity", () => {
    const set = fresh();
    expect(
      verify(set, { hostedIdentity: identityFor(set), sourceCommit: set.sourceCommit }),
    ).toEqual([]);
  });

  it("rejects a hosted carrier whose binary or addon is not the hosted identity's", () => {
    const set = fresh();
    const identity = identityFor(set);
    replaceTarball(set.out, "@takazudo/zfb-win32-x64-msvc", [
      pkgJson({ name: "@takazudo/zfb-win32-x64-msvc", version: V }),
      { name: "package/zfb.exe", data: Buffer.from("rebuilt binary"), mode: 0o644 },
      { name: "package/zfb-css.node", data: Buffer.from("rebuilt addon"), mode: 0o644 },
    ]);
    const text = verify(set, { hostedIdentity: identity, sourceCommit: set.sourceCommit }).join(
      "\n",
    );
    expect(text).toMatch(/zfb-win32-x64-msvc: package\/zfb\.exe sha256 .* != hosted identity/);
    expect(text).toMatch(/zfb-win32-x64-msvc: package\/zfb-css\.node sha256 .* != hosted identity/);
  });

  it("rejects a hosted identity for another source or version", () => {
    const set = fresh();
    const identity = { ...identityFor(set), source_commit: "f".repeat(40), version: "0.0.1" };
    const text = verify(set, { hostedIdentity: identity, sourceCommit: set.sourceCommit }).join(
      "\n",
    );
    expect(text).toContain("hosted identity is for 0.0.1, not");
    expect(text).toContain(`hosted identity source ${"f".repeat(40)} is not ${set.sourceCommit}`);
  });

  it("requires an admitted verdict for Darwin carriers", () => {
    expect(verify(fresh(), { verdict: null }).join("\n")).toContain("no admitted Darwin verdict");
  });

  it("rejects a packed name/version that differs from the manifest row or release version", () => {
    const set = fresh();
    replaceTarball(set.out, "create-zfb", [pkgJson({ name: "create-zfb", version: "9.9.9" })]);
    expect(verify(set).join("\n")).toContain("packed package.json is create-zfb@9.9.9");
    expect(verify(fresh(), { version: "6.1.1" }).join("\n")).toContain(
      "manifest version 6.1.0 is not 6.1.1",
    );
  });

  it("rejects a non-Windows carrier whose zfb is not 0755", () => {
    const set = fresh();
    replaceTarball(set.out, "@takazudo/zfb-linux-x64-gnu", [
      pkgJson({ name: "@takazudo/zfb-linux-x64-gnu", version: V }),
      { name: "package/zfb", data: Buffer.from("bin"), mode: 0o644 },
      { name: "package/zfb-css.node", data: Buffer.from("css"), mode: 0o644 },
    ]);
    expect(verify(set).join("\n")).toContain("binary zfb has mode 644");
  });

  it("rejects a carrier without zfb-css.node while @takazudo/zfb exports ./css", () => {
    const set = fresh();
    replaceTarball(set.out, "@takazudo/zfb-win32-x64-msvc", [
      pkgJson({ name: "@takazudo/zfb-win32-x64-msvc", version: V }),
      { name: "package/zfb.exe", data: Buffer.from("exe"), mode: 0o644 },
    ]);
    expect(verify(set).join("\n")).toContain(
      "@takazudo/zfb-win32-x64-msvc: zfb-css.node is missing",
    );
  });

  it("rejects a leftover workspace: specifier", () => {
    const set = fresh();
    replaceTarball(set.out, "@takazudo/zfb-runtime", [
      pkgJson({
        name: "@takazudo/zfb-runtime",
        version: V,
        dependencies: { "@takazudo/zfb": "workspace:^" },
      }),
    ]);
    expect(verify(set).join("\n")).toContain("dependencies.@takazudo/zfb is still workspace:^");
  });

  it("checks MD/WASM against its packed manifest and build-wasm-md's manifest", () => {
    expect(verify(fresh(), { mdWasmManifest: Buffer.from("{}") }).join("\n")).toContain(
      "differs from the build-wasm-md manifest",
    );
    expect(verify(fresh(), { mdWasmManifest: null }).join("\n")).toContain(
      "no build-wasm-md manifest",
    );
    expect(verify(fresh(), { mdWasmManifest: null, allowMissingMdWasmManifest: true })).toEqual([]);
  });

  it("rejects a tarball whose bytes no longer match the manifest integrity", () => {
    const set = fresh();
    const row = set.manifest.packages[0];
    writeFileSync(join(set.out, row.file), Buffer.from("tampered"));
    expect(verify(set).join("\n")).toContain("tarball sha512 differs from the manifest");
    expect(integrityOf(Buffer.from("tampered"))).not.toBe(row.integrity);
  });

  it("CLI exits 0 / 1 / 2", () => {
    const set = fresh();
    const sink = { write: () => {} };
    const args = [
      "--source-commit",
      "a".repeat(40),
      "--dir",
      set.out,
      "--version",
      V,
      "--admission",
      set.verdictPath,
      "--md-wasm-manifest",
      set.buildManifestPath,
    ];
    expect(main(args, { out: sink, err: sink, resolvePolicy: () => legacyPolicy })).toBe(0);
    expect(
      main(["--source-commit", "a".repeat(40), "--dir", set.out, "--version", V], {
        out: sink,
        err: sink,
        resolvePolicy: () => legacyPolicy,
      }),
    ).toBe(1);
    expect(
      main(["--dir", set.out], { out: sink, err: sink, resolvePolicy: () => legacyPolicy }),
    ).toBe(2);
  });
});
