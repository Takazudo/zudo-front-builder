// scripts/release/hosted-cli-identity.mjs + hosted-cli-contract.mjs (#5037).
// Real archives (system tar/zip) and real carrier tarballs; GitHub and the npm
// registry are in-memory transports. Covers the complete / partial / absent
// hosted asset sets and every fail-closed input class.
import { mkdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { afterEach, describe, expect, it, vi } from "vite-plus/test";
import {
  archiveName,
  canonicalChecksum,
  checksumName,
  hostedCarrierProblems,
  identityProblems,
  parseChecksum,
  readHostedArchive,
  readSingleEntryZip,
} from "../release/hosted-cli-contract.mjs";
import { main as finalizeMain } from "../release/finalize-gate.mjs";
import {
  IdentityRefused,
  digestsInLog,
  checkoutsInLog,
  finalizeIdentity,
  sourceExportsCss,
  placeCarriers,
  readIdentityDir,
  resolveIdentity,
  verifyRelease,
  writeIdentityDir,
} from "../release/hosted-cli-identity.mjs";
import * as npmPackageState from "../release/npm-package-state.mjs";
import { collectStates } from "../release/npm-package-state.mjs";
import { readNpmPayload } from "../release/npm-tarball-members.mjs";
import { expectedReleaseAssets } from "../release/release-assets-contract.mjs";
import { reconcile } from "../release/reconcile-release-assets.mjs";
import { makeTarGz } from "./helpers/darwin-fixture.mjs";
import {
  REPO,
  TARGETS,
  cleanupScratch,
  fakeGitHub,
  fakeRegistry,
  hostedBuild,
  makeArchive,
  originalRun,
  releaseAssetsOf,
  releaseRun,
  scratch,
  sha256,
  writeFresh,
} from "./helpers/hosted-cli-fixture.mjs";

const V = "9.0.0";
const TAG = "v9.0.0";
const SOURCE = "782d6542e701c6b4df1b721d1887cc2c3d058bf7";
const LINUX_X64 = "x86_64-unknown-linux-gnu";
const LINUX_ARM = "aarch64-unknown-linux-gnu";
const WIN = "x86_64-pc-windows-msvc";
const CARRIER = {
  [LINUX_X64]: "@takazudo/zfb-linux-x64-gnu",
  [LINUX_ARM]: "@takazudo/zfb-linux-arm64-gnu",
  [WIN]: "@takazudo/zfb-win32-x64-msvc",
};
const ALL_HOSTED = Object.values(CARRIER);
const BIN = { [LINUX_X64]: "zfb", [LINUX_ARM]: "zfb", [WIN]: "zfb.exe" };

afterEach(cleanupScratch);

const ORIGINAL = hostedBuild(V, "original");
const REBUILT = hostedBuild(V, "rebuilt");

function carrierTarball(target, build, { gitHead = SOURCE } = {}) {
  return makeTarGz([
    {
      name: "package/package.json",
      data: Buffer.from(JSON.stringify({ name: CARRIER[target], version: V, gitHead })),
      mode: 0o644,
    },
    { name: `package/${BIN[target]}`, data: build[target].binary, mode: 0o755 },
    { name: "package/zfb-css.node", data: build[target].addon, mode: 0o644 },
  ]);
}

/** Registry holding the given hosted carriers (target → build). */
function registryWith(published) {
  const packages = {};
  for (const [target, build] of Object.entries(published)) {
    packages[CARRIER[target]] = {
      version: V,
      gitHead: SOURCE,
      tarball: carrierTarball(target, build),
    };
  }
  return fakeRegistry(packages);
}

async function resolveWith({
  state,
  registry = registryWith({}),
  fresh = REBUILT,
  tag = TAG,
  hasCss = true,
  activePackages = ALL_HOSTED,
}) {
  const github = fakeGitHub({ artifacts: [], runs: {}, ...state });
  const run = () =>
    resolveIdentity({
      version: V,
      sourceCommit: SOURCE,
      tag,
      repo: REPO,
      freshDir: writeFresh(V, fresh),
      hasCss,
      activePackages,
      run: { id: "48885380823", attempt: 1 },
      gh: github.gh,
      registryOptions: {
        request: registry.request,
        registry: "http://registry.invalid",
        absentReads: 1,
        delayMs: 0,
      },
    });
  return { github, run };
}

async function refused(promise) {
  try {
    await promise;
  } catch (error) {
    expect(error).toBeInstanceOf(IdentityRefused);
    return error.problems.join("\n");
  }
  throw new Error("expected the resolver to refuse");
}

/** An originals artifact of an earlier release.yml run, written by the real writer. */
async function originalsArtifact(build, { runId = "48784984779", id = 7001, hasCss = true } = {}) {
  const { identity, files } = await resolveIdentity({
    version: V,
    sourceCommit: SOURCE,
    tag: null,
    repo: REPO,
    freshDir: writeFresh(V, build),
    hasCss,
    activePackages: ALL_HOSTED,
    run: { id: runId, attempt: 1 },
  });
  const dir = scratch("zfb-hosted-artifact-");
  writeIdentityDir(dir, identity, files);
  return { id, run: runId, expired: false, dir };
}

describe("hosted-cli-contract readers (real tar/zip bytes)", () => {
  it("reads the one root binary from release.yml-shaped archives", () => {
    for (const target of TARGETS) {
      expect(
        readHostedArchive(ORIGINAL[target].archive, target).equals(ORIGINAL[target].binary),
      ).toBe(true);
    }
  });

  it("writes .sha256 bytes exactly like the build job (newline on Unix, none on Windows)", () => {
    expect(canonicalChecksum(V, LINUX_X64, "a".repeat(64)).toString()).toBe(
      `${"a".repeat(64)}  zfb-9.0.0-x86_64-unknown-linux-gnu.tar.gz\n`,
    );
    expect(canonicalChecksum(V, WIN, "b".repeat(64)).toString()).toBe(
      `${"b".repeat(64)}  zfb-9.0.0-x86_64-pc-windows-msvc.zip`,
    );
    expect(() => parseChecksum("deadbeef  x", "x")).toThrow(/GNU/);
    expect(() => parseChecksum(`${"a".repeat(64)}  other.zip`, "x.zip")).toThrow(/names other.zip/);
  });

  it("rejects corrupt or non-contract archives", () => {
    const twoEntries = makeTarGz([
      { name: "zfb", data: Buffer.from("x"), mode: 0o755 },
      { name: "extra", data: Buffer.from("y"), mode: 0o644 },
    ]);
    expect(() => readHostedArchive(twoEntries, LINUX_X64)).toThrow(/exactly one root zfb/);
    const notExecutable = makeTarGz([{ name: "zfb", data: Buffer.from("x"), mode: 0o644 }]);
    expect(() => readHostedArchive(notExecutable, LINUX_X64)).toThrow(/mode 644/);
    const zip = ORIGINAL[WIN].archive;
    expect(() => readHostedArchive(zip.subarray(0, zip.length - 30), WIN)).toThrow(/zip/);
    const flipped = Buffer.from(zip);
    flipped[40] ^= 0xff;
    expect(() => readHostedArchive(flipped, WIN)).toThrow();
    expect(() => readSingleEntryZip(zip, "zfb")).toThrow(/expected zfb/);
    const gz = ORIGINAL[LINUX_X64].archive;
    expect(() => readHostedArchive(gz.subarray(0, gz.length / 2), LINUX_X64)).toThrow();
  });

  it("finds only `<sha256>  <archive>` lines in a build job log", () => {
    const log = [
      '﻿2026-12-11T13:19:46.1Z \u001b[36;1mecho "--- checksum file contents ---"\u001b[0m',
      `2026-12-11T13:19:46.2Z ${"c".repeat(64)}  zfb-9.0.0-x86_64-pc-windows-msvc.zip`,
      `2026-12-11T13:19:46.3Z ${"d".repeat(64)}  zfb-9.0.0-x86_64-unknown-linux-gnu.tar.gz`,
      `${"e".repeat(64)}  zfb-9.0.0-x86_64-pc-windows-msvc.zip`,
    ].join("\r\n");
    expect(digestsInLog(log, "zfb-9.0.0-x86_64-pc-windows-msvc.zip")).toEqual(["c".repeat(64)]);
  });
});

describe("absent hosted asset set (normal first publication)", () => {
  it("uses this run's build and never searches for originals", async () => {
    const { github, run } = await resolveWith({ state: { release: {} }, fresh: ORIGINAL });
    const { identity } = await run();
    for (const target of TARGETS) {
      const row = identity.targets[target];
      expect(row.state).toBe("first-publication");
      expect(row.archive.sha256).toBe(sha256(ORIGINAL[target].archive));
      expect(row.addon).toEqual({ sha256: sha256(ORIGINAL[target].addon), source: "this-run" });
      expect(row.evidence).toEqual([{ kind: "this-run" }]);
    }
    const apiPaths = github.calls
      .filter((c) => c[0] === "api")
      .flat()
      .join(" ");
    expect(apiPaths).not.toMatch(/artifacts\?name|workflows\/release\.yml\/runs/);
    expect(identityProblems(identity, { version: V, sourceCommit: SOURCE })).toEqual([]);
  });

  it("refuses a fresh archive whose binary is not the uploaded binary artifact", async () => {
    const mixed = { ...ORIGINAL, [WIN]: { ...ORIGINAL[WIN], binary: REBUILT[WIN].binary } };
    const { run } = await resolveWith({ state: { release: {} }, fresh: mixed });
    expect(await refused(run())).toMatch(
      /x86_64-pc-windows-msvc: this run's archive binary differs/,
    );
  });
});

describe("complete hosted asset set: the v9.0.0 incident (4 carriers present, rebuilt bytes)", () => {
  const incident = () => ({
    state: { release: releaseAssetsOf(V, ORIGINAL), runs: originalRun(V, SOURCE, ORIGINAL) },
    registry: registryWith({ [LINUX_X64]: ORIGINAL, [LINUX_ARM]: ORIGINAL }),
  });

  it("reuses the original Release bytes, never the rebuild", async () => {
    const { run } = await resolveWith(incident());
    const { identity, files } = await run();
    for (const target of TARGETS) {
      const row = identity.targets[target];
      expect([target, row.state, row.archive.source]).toEqual([
        target,
        "reuse-original",
        "release",
      ]);
      expect(row.archive.sha256).toBe(sha256(ORIGINAL[target].archive));
      expect(row.binary.sha256).toBe(sha256(ORIGINAL[target].binary));
      expect(row.archive.sha256).not.toBe(sha256(REBUILT[target].archive));
      expect(files[target].checksum.equals(ORIGINAL[target].checksum)).toBe(true);
    }
    // Linux: published carrier + log; Windows (never published): log only.
    const kinds = (t) => [...new Set(identity.targets[t].evidence.map((e) => e.kind))].sort();
    expect(kinds(LINUX_X64)).toEqual(["build-log", "registry-carrier"]);
    expect(kinds(WIN)).toEqual(["build-log"]);
    // Copied re-run jobs are distinct jobs with the same digest.
    expect(identity.targets[WIN].evidence).toHaveLength(2);
    expect(identity.targets[LINUX_X64].addon).toEqual({
      sha256: sha256(ORIGINAL[LINUX_X64].addon),
      source: "registry",
    });
    // The Windows addon was never published or recorded: this run's build.
    expect(identity.targets[WIN].addon).toEqual({
      sha256: sha256(REBUILT[WIN].addon),
      source: "this-run",
    });
  });

  it("reconciles with zero uploads and zero replacements", async () => {
    const { github, run } = await resolveWith(incident());
    const { identity, files } = await run();
    const out = scratch("zfb-hosted-out-");
    writeIdentityDir(out, identity, files);
    const result = reconcile({
      tag: TAG,
      dir: join(out, "release"),
      repo: REPO,
      gh: github.gh,
      log: () => {},
    });
    expect(result.ok).toBe(true);
    expect(result.decisions.map((d) => d.action)).toEqual(Array(6).fill("skip"));
    expect(github.uploads).toEqual([]);
    expect(verifyRelease({ identity, tag: TAG, repo: REPO, gh: github.gh })).toEqual([]);
  });

  it("the old path (rebuilt bytes) is what reconcile refuses", () => {
    const github = fakeGitHub({ release: releaseAssetsOf(V, ORIGINAL), artifacts: [], runs: {} });
    const dir = writeFresh(V, REBUILT);
    const result = reconcile({
      tag: TAG,
      dir: join(dir, "archives"),
      repo: REPO,
      gh: github.gh,
      log: () => {},
    });
    expect(result.ok).toBe(false);
    expect(result.problems).toHaveLength(6);
    expect(github.uploads).toEqual([]);
  });

  it("refuses when no independent evidence exists (only the Release pair)", async () => {
    const { run } = await resolveWith({
      state: {
        release: releaseAssetsOf(V, ORIGINAL),
        failLogs: true,
        runs: originalRun(V, SOURCE, ORIGINAL),
      },
    });
    const text = await refused(run());
    for (const target of TARGETS)
      expect(text).toContain(`${target}: Release ${archiveName(V, target)}`);
    expect(text).toMatch(/no independent evidence/);
  });

  it("refuses a log from a run of another source commit", async () => {
    const { run } = await resolveWith({
      state: {
        release: releaseAssetsOf(V, ORIGINAL),
        runs: originalRun(V, "f".repeat(40), ORIGINAL),
      },
    });
    expect(await refused(run())).toMatch(/no independent evidence/);
  });

  it("refuses a Release archive replaced by rebuilt bytes (with a matching .sha256)", async () => {
    const release = { ...releaseAssetsOf(V, ORIGINAL), ...releaseAssetsOf(V, REBUILT, [WIN]) };
    const { run } = await resolveWith({
      state: { release, runs: originalRun(V, SOURCE, ORIGINAL) },
    });
    const text = await refused(run());
    expect(text).toMatch(new RegExp(`${WIN}: Release .* no independent evidence`));
    expect(text).not.toContain(LINUX_X64);
  });

  it("refuses when a published carrier and the Release archive diverge", async () => {
    const { run } = await resolveWith({
      ...incident(),
      registry: registryWith({ [LINUX_X64]: REBUILT, [LINUX_ARM]: ORIGINAL }),
    });
    expect(await refused(run())).toMatch(/x86_64-unknown-linux-gnu: published .* have diverged/);
  });

  it("refuses a corrupt Release archive", async () => {
    const release = releaseAssetsOf(V, ORIGINAL);
    const name = archiveName(V, LINUX_ARM);
    release[name] = release[name].subarray(0, 100);
    const { run } = await resolveWith({
      state: { release, runs: originalRun(V, SOURCE, ORIGINAL) },
    });
    expect(await refused(run())).toMatch(/aarch64-unknown-linux-gnu: Release .* is corrupt/);
  });

  it("refuses a .sha256 that states a conflicting digest", async () => {
    const release = releaseAssetsOf(V, ORIGINAL);
    release[checksumName(V, WIN)] = canonicalChecksum(V, WIN, "0".repeat(64));
    const { run } = await resolveWith({
      state: { release, runs: originalRun(V, SOURCE, ORIGINAL) },
    });
    expect(await refused(run())).toMatch(/states a digest other than the Release archive's/);
  });

  it("refuses bytes that differ from the Release API digest", async () => {
    const name = archiveName(V, WIN);
    const { run } = await resolveWith({
      state: {
        release: releaseAssetsOf(V, ORIGINAL),
        runs: originalRun(V, SOURCE, ORIGINAL),
        digestOverride: { [name]: `sha256:${"1".repeat(64)}` },
      },
    });
    expect(await refused(run())).toMatch(/differs from the Release API digest/);
  });

  it("refuses when a hosted carrier is still processing or unreadable", async () => {
    const registry = registryWith({});
    const failing = {
      ...registry,
      request: async () => ({ status: 503, body: Buffer.from("down") }),
    };
    const { run } = await resolveWith({ ...incident(), registry: failing });
    expect(await refused(run())).toMatch(/is uncertain/);
  });
});

describe("partially present hosted asset sets", () => {
  it("reuses a lone Release archive, generates its checksum, builds the rest fresh", async () => {
    const release = { [archiveName(V, LINUX_X64)]: ORIGINAL[LINUX_X64].archive };
    const { github, run } = await resolveWith({
      state: { release, runs: originalRun(V, SOURCE, ORIGINAL) },
    });
    const { identity, files } = await run();
    expect(identity.targets[LINUX_X64]).toMatchObject({
      state: "reuse-original",
      checksum: { source: "generated" },
    });
    expect(files[LINUX_X64].checksum.equals(ORIGINAL[LINUX_X64].checksum)).toBe(true);
    expect(identity.targets[WIN].state).toBe("first-publication");
    const out = scratch("zfb-hosted-out-");
    writeIdentityDir(out, identity, files);
    const result = reconcile({
      tag: TAG,
      dir: join(out, "release"),
      repo: REPO,
      gh: github.gh,
      log: () => {},
    });
    expect(result.ok).toBe(true);
    expect(github.uploads.sort()).toEqual(
      [
        checksumName(V, LINUX_X64),
        archiveName(V, LINUX_ARM),
        checksumName(V, LINUX_ARM),
        archiveName(V, WIN),
        checksumName(V, WIN),
      ].sort(),
    );
  });

  it("refuses an orphan .sha256 without an originals artifact", async () => {
    const release = { [checksumName(V, WIN)]: ORIGINAL[WIN].checksum };
    const { run } = await resolveWith({ state: { release } });
    expect(await refused(run())).toMatch(/Release has .*\.sha256 but not .*no originals artifact/);
  });

  it("takes a missing archive from the originals artifact when the carrier is published", async () => {
    const artifact = await originalsArtifact(ORIGINAL);
    const { github, run } = await resolveWith({
      state: {
        release: {},
        artifacts: [artifact],
        runs: { [artifact.run]: releaseRun(V, SOURCE) },
      },
      registry: registryWith({ [LINUX_X64]: ORIGINAL }),
    });
    const { identity, files } = await run();
    expect(identity.targets[LINUX_X64]).toMatchObject({
      state: "reuse-original",
      archive: { source: "original-artifact", sha256: sha256(ORIGINAL[LINUX_X64].archive) },
      addon: { source: "registry" },
    });
    expect(identity.targets[WIN].state).toBe("first-publication");
    const out = scratch("zfb-hosted-out-");
    writeIdentityDir(out, identity, files);
    reconcile({ tag: TAG, dir: join(out, "release"), repo: REPO, gh: github.gh, log: () => {} });
    expect(github.uploads).toContain(archiveName(V, LINUX_X64));
  });

  it("uses the original run's CSS addon for a never-published carrier", async () => {
    const artifact = await originalsArtifact(ORIGINAL);
    const { run } = await resolveWith({
      state: {
        release: releaseAssetsOf(V, ORIGINAL),
        artifacts: [artifact],
        runs: { [artifact.run]: releaseRun(V, SOURCE) },
        failLogs: true,
      },
    });
    const { identity } = await run();
    expect(identity.targets[WIN].addon).toEqual({
      sha256: sha256(ORIGINAL[WIN].addon),
      source: "original-artifact",
    });
    expect(identity.targets[WIN].evidence.map((e) => e.kind)).toEqual(["original-artifact"]);
  });

  it("refuses a corrupt originals artifact", async () => {
    const artifact = await originalsArtifact(ORIGINAL);
    writeFileSync(join(artifact.dir, "release", archiveName(V, WIN)), REBUILT[WIN].archive);
    const { run } = await resolveWith({
      state: {
        release: releaseAssetsOf(V, ORIGINAL),
        artifacts: [artifact],
        runs: { [artifact.run]: releaseRun(V, SOURCE) },
      },
    });
    expect(await refused(run())).toMatch(/originals artifact 7001 .* is corrupt/);
  });

  it("ignores an artifact from a workflow other than release.yml", async () => {
    const artifact = await originalsArtifact(ORIGINAL);
    const { run } = await resolveWith({
      state: {
        release: releaseAssetsOf(V, ORIGINAL),
        artifacts: [artifact],
        runs: { [artifact.run]: releaseRun(V, SOURCE, { path: ".github/workflows/other.yml" }) },
        failLogs: true,
      },
    });
    expect(await refused(run())).toMatch(/no independent evidence/);
  });
});

describe("originals artifacts are evidence only from runs bound to this release", () => {
  const CONTROL = "c".repeat(40);
  const downloads = (github) => github.calls.filter((c) => c[0] === "run" && c[1] === "download");
  const garbage = (id, run) => {
    const dir = scratch("zfb-hosted-garbage-");
    writeFileSync(join(dir, "identity.json"), "{not json");
    return { id, run, expired: false, dir };
  };
  // Release pair present, logs gone: the artifact is the only possible evidence.
  async function withArtifact(artifact, runRecord) {
    const { github, run } = await resolveWith({
      state: {
        release: releaseAssetsOf(V, ORIGINAL),
        artifacts: [artifact],
        runs: { [artifact.run]: runRecord },
        failLogs: true,
      },
    });
    return { github, run };
  }

  it("ignores a forged artifact from a branch run at another commit, without downloading it", async () => {
    // The forger's edited release.yml copied the genuine bytes into its artifact.
    const forged = await originalsArtifact(ORIGINAL, { runId: "666" });
    const { github, run } = await withArtifact(
      forged,
      releaseRun(V, "e".repeat(40), { event: "workflow_dispatch", head_branch: "evil" }),
    );
    expect(await refused(run())).toMatch(/no independent evidence/);
    expect(downloads(github)).toEqual([]);
    expect(github.calls.some((c) => c.some((a) => String(a).endsWith("/runs/666")))).toBe(false);
  });

  it.each([
    ["a branch dispatch at the source commit", { event: "workflow_dispatch", head_branch: "evil" }],
    ["a push run", { event: "push" }],
    ["a dry run of this tag", { display_title: `Release ${TAG} (dry run)` }],
    [
      "another tag's main recovery",
      {
        event: "workflow_dispatch",
        head_branch: "main",
        head_sha: CONTROL,
        display_title: "Release v8.0.0",
      },
    ],
  ])("ignores %s", async (_label, overrides) => {
    const artifact = await originalsArtifact(ORIGINAL, { runId: "777" });
    const { github, run } = await withArtifact(artifact, releaseRun(V, SOURCE, overrides));
    expect(await refused(run())).toMatch(/no independent evidence/);
    expect(downloads(github)).toEqual([]);
  });

  it.each([
    ["the release event", {}],
    ["a tag dispatch", { event: "workflow_dispatch" }],
    ["a main recovery run", { event: "workflow_dispatch", head_branch: "main", head_sha: CONTROL }],
  ])("accepts an artifact from %s", async (_label, overrides) => {
    const artifact = await originalsArtifact(ORIGINAL, { runId: "888" });
    const { run } = await withArtifact(artifact, releaseRun(V, SOURCE, overrides));
    const { identity } = await run();
    expect(identity.targets[WIN].evidence).toEqual([
      { kind: "original-artifact", run_id: "888", artifact_id: "7001" },
    ]);
  });

  it("ignores an unreadable artifact from an unrelated run, refuses one from a bound run", async () => {
    const unrelated = garbage(9001, "901");
    const ok = await resolveWith({
      state: {
        release: {},
        artifacts: [unrelated],
        runs: { 901: releaseRun("8.0.0", "e".repeat(40)) },
      },
      registry: registryWith({ [LINUX_X64]: ORIGINAL }),
    });
    // Linux x64 has no archive anywhere, so it still refuses, but not over the garbage.
    const text = await refused(ok.run());
    expect(text).not.toMatch(/unreadable/);
    expect(ok.github.calls.some((c) => c.some((x) => String(x).endsWith("/runs/901")))).toBe(false);
    expect(ok.github.calls.some((c) => c[0] === "run" && c[1] === "download")).toBe(false);
    const bound = garbage(9002, "902");
    const bad = await withArtifact(bound, releaseRun(V, SOURCE));
    expect(await refused(bad.run())).toMatch(
      /originals artifact 9002 \(run 902\): unreadable identity\.json/,
    );
  });

  it("refuses a bound artifact that records another source commit", async () => {
    const other = await resolveIdentity({
      version: V,
      sourceCommit: "e".repeat(40),
      tag: null,
      repo: REPO,
      freshDir: writeFresh(V, ORIGINAL),
      hasCss: true,
      activePackages: ALL_HOSTED,
      run: { id: "889", attempt: 1 },
    });
    const dir = scratch("zfb-hosted-artifact-");
    writeIdentityDir(dir, other.identity, other.files);
    const { run } = await withArtifact(
      { id: 7002, run: "889", expired: false, dir },
      releaseRun(V, SOURCE, { event: "workflow_dispatch", head_branch: "main", head_sha: CONTROL }),
    );
    expect(await refused(run())).toMatch(/originals artifact 7002 .* is corrupt: .*source/);
  });
});

describe("build-job log evidence is bound to the release and to the source checkout", () => {
  const CONTROL = "c".repeat(40);
  const MAIN_RECOVERY = { event: "workflow_dispatch", head_branch: "main", head_sha: CONTROL };
  const kinds = (identity) =>
    TARGETS.map((t) => identity.targets[t].evidence.map((e) => e.kind).join("+"));
  const withRun = (runs) => resolveWith({ state: { release: releaseAssetsOf(V, ORIGINAL), runs } });

  it("counts a main recovery run whose build jobs checked out the source", async () => {
    const { run } = await withRun(
      originalRun(V, SOURCE, ORIGINAL, { id: "50001", attempts: 1, run: MAIN_RECOVERY }),
    );
    expect(kinds((await run()).identity)).toEqual(Array(3).fill("build-log"));
  });

  it("finds main recovery runs through the main-dispatch listing, not only by head_sha", async () => {
    const { github, run } = await withRun(
      originalRun(V, SOURCE, ORIGINAL, { id: "50002", attempts: 1, run: MAIN_RECOVERY }),
    );
    await run();
    const listings = github.calls
      .filter(
        (c) => c[0] === "api" && c.some((a) => String(a).includes("workflows/release.yml/runs")),
      )
      .map((c) => c.find((a) => String(a).startsWith("repos/")));
    expect(listings).toEqual([
      `repos/${REPO}/actions/workflows/release.yml/runs?head_sha=${SOURCE}&per_page=100`,
      `repos/${REPO}/actions/workflows/release.yml/runs?event=workflow_dispatch&branch=main&per_page=100`,
    ]);
  });

  it.each([
    ["a checkout of another commit", { checkout: "d".repeat(40) }],
    ["no checkout record", { checkout: null }],
  ])("ignores a main recovery log with %s", async (_label, options) => {
    const { run } = await withRun(
      originalRun(V, SOURCE, ORIGINAL, {
        id: "50003",
        attempts: 1,
        run: MAIN_RECOVERY,
        ...options,
      }),
    );
    expect(await refused(run())).toMatch(/no independent evidence/);
  });

  it.each([
    ["another tag's main recovery", { ...MAIN_RECOVERY, display_title: "Release v8.0.0" }],
    ["a dry run at the source", { display_title: `Release ${TAG} (dry run)` }],
    ["a branch dispatch at the source", { event: "workflow_dispatch", head_branch: "evil" }],
  ])("ignores build logs of %s", async (_label, runOverrides) => {
    const { run } = await withRun(
      originalRun(V, SOURCE, ORIGINAL, { id: "50004", attempts: 1, run: runOverrides }),
    );
    expect(await refused(run())).toMatch(/no independent evidence/);
  });

  it("parses every checkout line; only a bare SHA can prove the source", () => {
    const log = [
      `2026-12-11T22:04:53.2669367Z [command]"C:\\Program Files\\Git\\bin\\git.exe" checkout --progress --force ${SOURCE}`,
      `2026-12-11T13:05:01.1Z [command]/usr/bin/git checkout --progress --force ${CONTROL}`,
      `2026-12-11T13:05:02.1Z git checkout --progress --force ${"d".repeat(40)}`,
      "2026-12-11T13:05:03.1Z [command]/usr/bin/git checkout --progress --force -B main refs/remotes/origin/main",
      "2026-12-11T13:05:04.1Z [command]/usr/bin/git checkout --progress --force refs/tags/v9.0.0",
    ].join("\r\n");
    expect(checkoutsInLog(log)).toEqual([
      SOURCE,
      CONTROL,
      "d".repeat(40),
      "unproven:-B main refs/remotes/origin/main",
      "unproven:refs/tags/v9.0.0",
    ]);
  });

  it.each([
    ["a -B branch checkout", "-B main refs/remotes/origin/main"],
    ["a tag ref checkout", "refs/tags/v9.0.0"],
    ["the source SHA plus a branch", `${SOURCE} extra`],
  ])("a log that also has %s does not prove the source", async (_label, target) => {
    const runs = originalRun(V, SOURCE, ORIGINAL, { id: "50005", attempts: 1, run: MAIN_RECOVERY });
    for (const job of runs["50005"].jobs[1])
      job.log += `2026-12-11T13:20:00.1Z [command]/usr/bin/git checkout --progress --force ${target}\n`;
    const { run } = await withRun(runs);
    expect(await refused(run())).toMatch(/no independent evidence/);
  });
});

describe("a target the source policy suspends (v7.0.0 style)", () => {
  const ARM = CARRIER[LINUX_ARM];
  const ACTIVE_NO_ARM = ALL_HOSTED.filter((name) => name !== ARM);

  it("accepts a consistent Release pair without evidence, while active targets still need theirs", async () => {
    // Logs expired; linux x64 is published (its evidence); arm64 has only its pair.
    const registry = registryWith({ [LINUX_X64]: ORIGINAL });
    const asked = [];
    const { github, run } = await resolveWith({
      state: { release: releaseAssetsOf(V, ORIGINAL, [LINUX_X64, LINUX_ARM]), failLogs: true },
      registry: { ...registry, request: async (url) => (asked.push(url), registry.request(url)) },
      activePackages: ACTIVE_NO_ARM,
    });
    const { identity, files } = await run();
    expect(identity.targets[LINUX_ARM]).toMatchObject({
      carrier: "suspended",
      state: "not-published",
      addon: null,
      archive: { sha256: sha256(ORIGINAL[LINUX_ARM].archive), source: "release" },
      evidence: [{ kind: "release-pair" }],
    });
    expect(identity.targets[WIN].state).toBe("first-publication");
    expect(identityProblems(identity, { version: V, sourceCommit: SOURCE })).toEqual([]);
    // The suspended carrier is never asked about on npm.
    expect(asked.some((url) => url.includes("zfb-linux-arm64-gnu"))).toBe(false);
    expect(asked.some((url) => url.includes("zfb-linux-x64-gnu"))).toBe(true);
    const out = scratch("zfb-hosted-out-");
    writeIdentityDir(out, identity, files);
    const result = reconcile({
      tag: TAG,
      dir: join(out, "release"),
      repo: REPO,
      gh: github.gh,
      log: () => {},
    });
    expect(result.ok).toBe(true);
    expect(github.uploads.sort()).toEqual([archiveName(V, WIN), checksumName(V, WIN)].sort());
  });

  it("takes this run's build when the Release has no pair for it", async () => {
    const { run } = await resolveWith({
      state: { release: {} },
      fresh: REBUILT,
      activePackages: ACTIVE_NO_ARM,
    });
    const { identity } = await run();
    expect(identity.targets[LINUX_ARM]).toMatchObject({
      carrier: "suspended",
      state: "first-publication",
      archive: { sha256: sha256(REBUILT[LINUX_ARM].archive), source: "this-run" },
      addon: null,
    });
  });

  it("still refuses a corrupt or conflicting suspended pair", async () => {
    const release = releaseAssetsOf(V, ORIGINAL, [LINUX_ARM]);
    release[checksumName(V, LINUX_ARM)] = canonicalChecksum(V, LINUX_ARM, "0".repeat(64));
    const conflicting = await resolveWith({ state: { release }, activePackages: ACTIVE_NO_ARM });
    expect(await refused(conflicting.run())).toMatch(
      /aarch64-unknown-linux-gnu: Release .* states a digest other than/,
    );
    const orphan = await resolveWith({
      state: { release: { [checksumName(V, LINUX_ARM)]: ORIGINAL[LINUX_ARM].checksum } },
      activePackages: ACTIVE_NO_ARM,
    });
    expect(await refused(orphan.run())).toMatch(/does not state this run's archive/);
  });

  it("placement skips the suspended carrier (pack never includes it)", async () => {
    const { identity, files } = await resolveIdentity({
      version: V,
      sourceCommit: SOURCE,
      tag: null,
      repo: REPO,
      freshDir: writeFresh(V, ORIGINAL),
      hasCss: true,
      activePackages: ACTIVE_NO_ARM,
    });
    const dir = scratch("zfb-hosted-out-");
    writeIdentityDir(dir, identity, files);
    const root = scratch("zfb-hosted-tree-");
    for (const target of [LINUX_X64, WIN]) {
      const pkgDir = join(root, `packages/${CARRIER[target].replace("@takazudo/", "")}`);
      mkdirSync(pkgDir, { recursive: true });
      writeFileSync(join(pkgDir, "package.json"), "{}");
    }
    expect(placeCarriers({ dir, packagesRoot: root, css: true })).toContain(
      "packages/zfb-linux-arm64-gnu: suspended, not placed",
    );
  });

  it("requires the active set", async () => {
    await expect(
      resolveIdentity({
        version: V,
        sourceCommit: SOURCE,
        tag: null,
        repo: REPO,
        freshDir: writeFresh(V, ORIGINAL),
        hasCss: true,
      }),
    ).rejects.toThrow(/active package names/);
  });
});

describe("a source that exports ./css refuses a target without an addon", () => {
  it("first publication whose build artifact has no zfb-css.node refuses, uploading nothing", async () => {
    const fresh = writeFresh(V, ORIGINAL);
    rmSync(join(fresh, "binaries", `binary-${WIN}`, "zfb-css.node"));
    const github = fakeGitHub({ release: {}, artifacts: [], runs: {} });
    const text = await refused(
      resolveIdentity({
        version: V,
        sourceCommit: SOURCE,
        tag: TAG,
        repo: REPO,
        freshDir: fresh,
        hasCss: true,
        activePackages: ALL_HOSTED,
        gh: github.gh,
        registryOptions: {
          request: registryWith({}).request,
          registry: "http://registry.invalid",
          absentReads: 1,
          delayMs: 0,
        },
      }),
    );
    expect(text).toMatch(
      /x86_64-pc-windows-msvc: the source exports \.\/css but no CSS addon is available \(neither/,
    );
    expect(text).not.toMatch(/x86_64-unknown-linux-gnu/);
    expect(github.uploads).toEqual([]);
  });

  it("a published carrier without zfb-css.node refuses while the source exports ./css", async () => {
    const bare = makeTarGz([
      {
        name: "package/package.json",
        data: Buffer.from(
          JSON.stringify({ name: CARRIER[LINUX_X64], version: V, gitHead: SOURCE }),
        ),
        mode: 0o644,
      },
      { name: "package/zfb", data: ORIGINAL[LINUX_X64].binary, mode: 0o755 },
    ]);
    const registry = fakeRegistry({
      [CARRIER[LINUX_X64]]: { version: V, gitHead: SOURCE, tarball: bare },
    });
    const { github, run } = await resolveWith({
      state: { release: releaseAssetsOf(V, ORIGINAL), runs: originalRun(V, SOURCE, ORIGINAL) },
      registry,
    });
    expect(await refused(run())).toMatch(
      /x86_64-unknown-linux-gnu: the source exports \.\/css but no CSS addon is available \(published @takazudo\/zfb-linux-x64-gnu@9\.0\.0 has no zfb-css\.node\)/,
    );
    expect(github.uploads).toEqual([]);
  });

  it("the same carrier is fine for a source without the export", async () => {
    const bare = makeTarGz([
      {
        name: "package/package.json",
        data: Buffer.from(
          JSON.stringify({ name: CARRIER[LINUX_X64], version: V, gitHead: SOURCE }),
        ),
        mode: 0o644,
      },
      { name: "package/zfb", data: ORIGINAL[LINUX_X64].binary, mode: 0o755 },
    ]);
    const registry = fakeRegistry({
      [CARRIER[LINUX_X64]]: { version: V, gitHead: SOURCE, tarball: bare },
    });
    const { run } = await resolveWith({
      state: { release: releaseAssetsOf(V, ORIGINAL), runs: originalRun(V, SOURCE, ORIGINAL) },
      registry,
      hasCss: false,
    });
    expect((await run()).identity.targets[LINUX_X64].addon).toBeNull();
  });
});

describe("a source without the ./css export (older layout)", () => {
  it("sourceExportsCss reads the source's @takazudo/zfb publishConfig", () => {
    const yes = fakeGitHub({ release: {}, artifacts: [], runs: {} });
    expect(sourceExportsCss({ repo: REPO, sourceCommit: SOURCE, gh: yes.gh })).toBe(true);
    expect(yes.calls.at(-1)).toEqual([
      "api",
      `repos/${REPO}/contents/packages/zfb/package.json?ref=${SOURCE}`,
    ]);
    const no = fakeGitHub({
      release: {},
      artifacts: [],
      runs: {},
      zfbPackage: { name: "@takazudo/zfb" },
    });
    expect(sourceExportsCss({ repo: REPO, sourceCommit: SOURCE, gh: no.gh })).toBe(false);
  });

  it("records no addon even when the build, originals or carrier have one", async () => {
    const artifact = await originalsArtifact(ORIGINAL, { runId: "888" });
    const first = await resolveWith({ state: { release: {} }, fresh: ORIGINAL, hasCss: false });
    const reuse = await resolveWith({
      state: {
        release: releaseAssetsOf(V, ORIGINAL),
        artifacts: [artifact],
        runs: { ...originalRun(V, SOURCE, ORIGINAL), 888: releaseRun(V, SOURCE) },
      },
      registry: registryWith({ [LINUX_X64]: ORIGINAL }),
      hasCss: false,
    });
    for (const { identity } of [await first.run(), await reuse.run()]) {
      for (const target of TARGETS)
        expect([target, identity.targets[target].addon]).toEqual([target, null]);
    }
  });

  it("places and packs carriers without the addon, as the old workflow did", async () => {
    const { identity, files } = await resolveIdentity({
      version: V,
      sourceCommit: SOURCE,
      tag: null,
      repo: REPO,
      freshDir: writeFresh(V, ORIGINAL),
      hasCss: false,
      activePackages: ALL_HOSTED,
    });
    const dir = scratch("zfb-hosted-out-");
    writeIdentityDir(dir, identity, files);
    const root = scratch("zfb-hosted-tree-");
    for (const target of TARGETS) {
      const pkgDir = join(root, `packages/${CARRIER[target].replace("@takazudo/", "")}`);
      mkdirSync(pkgDir, { recursive: true });
      writeFileSync(
        join(pkgDir, "package.json"),
        JSON.stringify({ name: CARRIER[target], version: V }),
      );
    }
    placeCarriers({ dir, packagesRoot: root, css: false });
    expect(() => readFileSync(join(root, "packages/zfb-win32-x64-msvc/zfb-css.node"))).toThrow();
    // A packed carrier without the addon satisfies this identity...
    const bare = readNpmPayload(
      makeTarGz([
        { name: "package/package.json", data: Buffer.from("{}"), mode: 0o644 },
        { name: "package/zfb.exe", data: ORIGINAL[WIN].binary, mode: 0o644 },
      ]),
    );
    expect(hostedCarrierProblems(bare, identity, WIN)).toEqual([]);
    // ...and one that carries an addon the source does not export does not.
    expect(
      hostedCarrierProblems(readNpmPayload(carrierTarball(WIN, ORIGINAL)), identity, WIN),
    ).not.toEqual([]);
  });
});

describe("identity consumers", () => {
  async function identityDir({ hasCss = true } = {}) {
    const { identity, files } = await resolveIdentity({
      version: V,
      sourceCommit: SOURCE,
      tag: null,
      repo: REPO,
      freshDir: writeFresh(V, ORIGINAL),
      hasCss,
      activePackages: ALL_HOSTED,
    });
    const dir = scratch("zfb-hosted-out-");
    writeIdentityDir(dir, identity, files);
    return { dir, identity };
  }

  function packageTree() {
    const root = scratch("zfb-hosted-tree-");
    for (const target of TARGETS) {
      const dir = join(root, `packages/${CARRIER[target].replace("@takazudo/", "")}`);
      mkdirSync(dir, { recursive: true });
      writeFileSync(
        join(dir, "package.json"),
        JSON.stringify({ name: CARRIER[target], version: V }),
      );
    }
    return root;
  }

  it("places binaries extracted from the archive (0755 on Unix) and the addon", async () => {
    const { dir } = await identityDir();
    const root = packageTree();
    placeCarriers({ dir, packagesRoot: root, css: true });
    const linux = join(root, "packages/zfb-linux-x64-gnu/zfb");
    expect(readFileSync(linux).equals(ORIGINAL[LINUX_X64].binary)).toBe(true);
    // Windows does not store POSIX execute bits; chmod 0755 is a no-op there.
    if (process.platform !== "win32") expect(statSync(linux).mode & 0o777).toBe(0o755);
    expect(
      readFileSync(join(root, "packages/zfb-win32-x64-msvc/zfb.exe")).equals(ORIGINAL[WIN].binary),
    ).toBe(true);
    expect(
      readFileSync(join(root, "packages/zfb-win32-x64-msvc/zfb-css.node")).equals(
        ORIGINAL[WIN].addon,
      ),
    ).toBe(true);
  });

  it("refuses a tampered identity directory before placing anything", async () => {
    const { dir } = await identityDir();
    writeFileSync(join(dir, "release", archiveName(V, WIN)), makeArchive(WIN, REBUILT[WIN].binary));
    const root = packageTree();
    expect(() => placeCarriers({ dir, packagesRoot: root, css: true })).toThrow(
      /differs from the identity/,
    );
    expect(() => readFileSync(join(root, "packages/zfb-linux-x64-gnu/zfb"))).toThrow();
  });

  it("refuses an identity for another source commit", async () => {
    const { dir } = await identityDir();
    expect(() => readIdentityDir(dir, { version: V, sourceCommit: "f".repeat(40) })).toThrow(
      /source .* is not/,
    );
  });

  it("verify-release reports a Release asset that no longer matches", async () => {
    const { identity } = await identityDir();
    const github = fakeGitHub({ release: releaseAssetsOf(V, ORIGINAL), artifacts: [], runs: {} });
    expect(verifyRelease({ identity, tag: TAG, repo: REPO, gh: github.gh })).toEqual([]);
    const replaced = fakeGitHub({
      release: { ...releaseAssetsOf(V, ORIGINAL), ...releaseAssetsOf(V, REBUILT, [WIN]) },
      apiDigests: false,
      artifacts: [],
      runs: {},
    });
    const problems = verifyRelease({ identity, tag: TAG, repo: REPO, gh: replaced.gh });
    expect(problems).toHaveLength(2);
    expect(problems[0]).toMatch(/zfb-9.0.0-x86_64-pc-windows-msvc.zip: Release sha256/);
  });

  it("carrier digest check: matching, rebuilt binary, foreign addon", async () => {
    const { identity } = await identityDir();
    const files = (build) => readNpmPayload(carrierTarball(WIN, build));
    expect(hostedCarrierProblems(files(ORIGINAL), identity, WIN)).toEqual([]);
    expect(hostedCarrierProblems(files(REBUILT), identity, WIN).join("\n")).toMatch(
      /zfb\.exe sha256 .* != hosted identity/,
    );
  });

  it("npm-package-state: a published carrier that differs from the identity is present-unverified", async () => {
    const { identity } = await identityDir();
    const registry = registryWith({ [LINUX_X64]: REBUILT, [WIN]: ORIGINAL });
    const report = await collectStates({
      version: V,
      sourceCommit: SOURCE,
      hostedIdentity: identity,
      packages: [CARRIER[LINUX_X64], CARRIER[WIN]],
      request: registry.request,
      registry: "http://registry.invalid",
      absentReads: 1,
      delayMs: 0,
    });
    const [linux, win] = report.packages;
    expect(linux.state).toBe("present-unverified");
    expect(linux.detail).toMatch(/!= hosted identity/);
    expect(win).toMatchObject({ state: "present-verified", method: "gitHead+hosted-identity" });
  });
});

describe("finalization recheck (finalize_only, #5037)", () => {
  /** Registry results as collectStates({ keepFiles }) returns them. */
  function published(builds) {
    return TARGETS.map((target) => {
      const result = { name: CARRIER[target], state: "present-verified", method: "gitHead" };
      Object.defineProperty(result, "files", {
        value: readNpmPayload(carrierTarball(target, builds[target] ?? ORIGINAL)),
        enumerable: false,
      });
      return result;
    });
  }
  const finalize = (release, registry, activePackages = Object.values(CARRIER), hasCss = true) =>
    finalizeIdentity({
      hasCss,
      tag: TAG,
      repo: REPO,
      version: V,
      sourceCommit: SOURCE,
      registry,
      activePackages,
      gh: fakeGitHub({ release, artifacts: [], runs: {} }).gh,
    });
  const ARM = CARRIER[LINUX_ARM];
  const withoutArm = (registry) => registry.filter((p) => p.name !== ARM);
  const activeWithoutArm = Object.values(CARRIER).filter((name) => name !== ARM);

  it("a policy-suspended hosted target needs only its consistent Release pair", () => {
    const { identity, problems } = finalize(
      releaseAssetsOf(V, ORIGINAL),
      withoutArm(published({})),
      activeWithoutArm,
    );
    expect(problems).toBeUndefined();
    expect(identityProblems(identity, { version: V, sourceCommit: SOURCE })).toEqual([]);
    expect(identity.targets[LINUX_ARM]).toMatchObject({
      carrier: "suspended",
      addon: null,
      archive: { sha256: sha256(ORIGINAL[LINUX_ARM].archive), source: "release" },
      evidence: [{ kind: "release-pair" }],
    });
    expect(identity.targets[LINUX_X64].evidence).toEqual([
      expect.objectContaining({ kind: "registry-carrier" }),
    ]);
  });

  it("a policy-suspended target still refuses a missing or conflicting Release pair", () => {
    const conflicting = releaseAssetsOf(V, ORIGINAL);
    conflicting[checksumName(V, LINUX_ARM)] = canonicalChecksum(V, LINUX_ARM, "0".repeat(64));
    expect(
      finalize(conflicting, withoutArm(published({})), activeWithoutArm).problems.join("\n"),
    ).toMatch(/aarch64-unknown-linux-gnu: Release .* states a digest other than/);
    const missing = releaseAssetsOf(V, ORIGINAL);
    delete missing[archiveName(V, LINUX_ARM)];
    expect(
      finalize(missing, withoutArm(published({})), activeWithoutArm).problems.join("\n"),
    ).toMatch(/aarch64-unknown-linux-gnu: Release .*\.tar\.gz is missing/);
  });

  it("derives the identity from the Release archives confirmed by the carriers", () => {
    const { identity, problems } = finalize(releaseAssetsOf(V, ORIGINAL), published({}));
    expect(problems).toBeUndefined();
    expect(identityProblems(identity, { version: V, sourceCommit: SOURCE })).toEqual([]);
    for (const target of TARGETS) {
      expect(identity.targets[target]).toMatchObject({
        archive: { sha256: sha256(ORIGINAL[target].archive), source: "release" },
        binary: { sha256: sha256(ORIGINAL[target].binary) },
        addon: { sha256: sha256(ORIGINAL[target].addon), source: "registry" },
        evidence: [{ kind: "registry-carrier" }],
      });
    }
  });

  it("refuses a published carrier that differs from its Release archive", () => {
    const { problems } = finalize(releaseAssetsOf(V, ORIGINAL), published({ [WIN]: REBUILT }));
    expect(problems.join("\n")).toMatch(/x86_64-pc-windows-msvc: published .* have diverged/);
  });

  it("refuses a conflicting .sha256 and a missing archive without building", () => {
    const release = releaseAssetsOf(V, ORIGINAL);
    release[checksumName(V, LINUX_ARM)] = canonicalChecksum(V, LINUX_ARM, "0".repeat(64));
    delete release[archiveName(V, WIN)];
    const text = finalize(release, published({})).problems.join("\n");
    expect(text).toMatch(/aarch64-unknown-linux-gnu: Release .* states a digest other than/);
    expect(text).toMatch(
      /x86_64-pc-windows-msvc: Release has .*\.sha256 but not .*; no originals artifact/,
    );
  });

  it("refuses a hosted carrier that is not present-verified", () => {
    const registry = published({});
    registry[0] = { name: registry[0].name, state: "processing" };
    expect(finalize(releaseAssetsOf(V, ORIGINAL), registry).problems.join("\n")).toMatch(
      /is processing/,
    );
  });

  async function gate(builds, { suspendArm = false } = {}) {
    const dir = scratch("zfb-finalize-gate-");
    writeFileSync(join(dir, "admission.json"), JSON.stringify({ admitted: true }));
    // Every asset finalize-gate's inventory requires: hosted pairs plus Darwin inputs.
    const release = releaseAssetsOf(V, ORIGINAL);
    for (const name of expectedReleaseAssets(V).darwin) release[name] = Buffer.from(name);
    const github = fakeGitHub({ release, artifacts: [], runs: {} });
    const policy = JSON.stringify({ schema: "zfb-npm-publication-policy/v2", suspended: [ARM] });
    const tree = [{ path: "packages/zfb-slugify/package.json", type: "blob" }];
    if (suspendArm)
      tree.push({
        path: "release/npm-publication-policy.json",
        type: "blob",
        mode: "100644",
        sha: "p".repeat(40),
      });
    const gh = (args) => {
      if (args[0] === "api" && args.some((a) => a.includes("/git/trees/")))
        return JSON.stringify({ tree });
      if (args[0] === "api" && args.some((a) => a.includes("/git/blobs/")))
        return JSON.stringify({
          encoding: "base64",
          content: Buffer.from(policy).toString("base64"),
        });
      return github.gh(args);
    };
    const hosted = suspendArm ? withoutArm(published(builds)) : published(builds);
    const others = [
      "@takazudo/zfb-darwin-arm64",
      "@takazudo/zfb-darwin-x64",
      "@takazudo/zfb-slugify",
      "@takazudo/zfb",
      "@takazudo/zfb-runtime",
      "@takazudo/zfb-adapter-cloudflare",
      "create-zfb",
      "@takazudo/zfb-md-wasm",
    ].map((name) => ({ name, state: "present-verified", method: "gitHead", expected: "attested" }));
    const packages = [...hosted, ...others];
    const states = ["absent", "present-verified", "present-unverified", "processing", "uncertain"];
    const collect = vi.spyOn(npmPackageState, "collectStates").mockResolvedValue({
      packages,
      summary: Object.fromEntries(
        states.map((s) => [s, s === "present-verified" ? packages.map((p) => p.name) : []]),
      ),
    });
    let out = "";
    const write = process.stdout.write;
    process.stdout.write = (chunk) => ((out += chunk), true);
    try {
      const rc = await finalizeMain(
        [
          "--tag",
          TAG,
          "--source-commit",
          SOURCE,
          "--admission",
          join(dir, "admission.json"),
          "--expectations-out",
          join(dir, "expectations.tsv"),
          "--hosted-identity-out",
          join(dir, "identity.json"),
        ],
        { gh, env: {}, err: { write: () => {} } },
      );
      return { rc, out, dir, collectArgs: collect.mock.calls[0]?.[0], uploads: github.uploads };
    } finally {
      process.stdout.write = write;
      collect.mockRestore();
    }
  }

  it("finalize-gate clears and writes the identity when carriers equal the Release", async () => {
    const { rc, out, dir, collectArgs, uploads } = await gate({});
    expect(rc, out).toBe(0);
    expect(collectArgs.keepFiles).toBe(true);
    const identity = JSON.parse(readFileSync(join(dir, "identity.json"), "utf8"));
    expect(identity.targets[WIN].binary.sha256).toBe(sha256(ORIGINAL[WIN].binary));
    expect(uploads).toEqual([]);
  });

  it("finalize-gate blocks, writing nothing, when a carrier diverged from the Release", async () => {
    const { rc, out, dir } = await gate({ [LINUX_X64]: REBUILT });
    expect(rc).toBe(1);
    expect(out).toMatch(
      /::error::blocked: hosted CLI identity: x86_64-unknown-linux-gnu: published/,
    );
    expect(() => readFileSync(join(dir, "identity.json"))).toThrow();
    expect(() => readFileSync(join(dir, "expectations.tsv"))).toThrow();
  });

  it("finalize-gate clears a source whose policy suspends linux-arm64-gnu", async () => {
    const { rc, out, dir, collectArgs } = await gate({}, { suspendArm: true });
    expect(rc, out).toBe(0);
    expect(collectArgs.packages).not.toContain(ARM);
    expect(collectArgs.packages).toHaveLength(10);
    const identity = JSON.parse(readFileSync(join(dir, "identity.json"), "utf8"));
    expect(identity.targets[LINUX_ARM].carrier).toBe("suspended");
  });
});
