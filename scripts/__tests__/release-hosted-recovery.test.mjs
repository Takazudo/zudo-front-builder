// Offline replay of the v9.0.0 partial publish (#5037), end to end:
//
//   original run  — hosted archives on the Release; darwin-arm64, darwin-x64,
//                   linux-arm64-gnu, linux-x64-gnu present-verified on npm;
//                   win32 and the six workspace packages never published.
//   recovery run  — rebuilds the hosted targets with DIFFERENT bytes, then runs
//                   the real resolver → reconcile → carrier placement → pack
//                   (real `npm pack` for every carrier) → the real
//                   scripts/publish-npm-packages.sh, whose verify-release-tarballs
//                   and npm-package-state run for real against a loopback
//                   registry. GitHub and `npm publish` are fakes at the
//                   transport boundary; nothing leaves the machine.
//
// Both recovery modes: control = source (mac-local, honest provenance) and
// control ≠ source (recovery-no-provenance). The publish shell is an awaited
// child process while the fake registry answers in this process, so this suite
// runs in the scripts-subprocess project.
import { execFile, execFileSync } from "node:child_process";
import { gunzipSync, gzipSync } from "node:zlib";
import { bashPath, prependPath, spawnCli, writeWin32CmdShim } from "../win32-cli.mjs";
import {
  chmodSync,
  cpSync,
  existsSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  writeFileSync,
} from "node:fs";
import { join } from "node:path";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { HOSTED_TARGETS } from "../release/hosted-cli-contract.mjs";
import {
  placeCarriers,
  resolveIdentity,
  verifyRelease,
  writeIdentityDir,
} from "../release/hosted-cli-identity.mjs";
import { readNpmPayload } from "../release/npm-tarball-members.mjs";
import { PLATFORM, packRelease } from "../release/pack-release-tarballs.mjs";
import { reconcile } from "../release/reconcile-release-assets.mjs";
import { scriptsDir } from "./helpers/darwin-fixture.mjs";
import {
  REPO,
  TARGETS,
  cleanupScratch,
  fakeGitHub,
  fakeRegistry,
  hostedBuild,
  originalRun,
  releaseAssetsOf,
  scratch,
  sha256,
  writeFresh,
} from "./helpers/hosted-cli-fixture.mjs";
import {
  NAMES,
  commitFixture,
  fakePackRun,
  makeTree,
  verdictFor,
  wasmFiles,
} from "./helpers/release-tarballs-fixture.mjs";

const V = "9.0.0";
const TAG = "v9.0.0";
const DARWIN = ["packages/zfb-darwin-arm64", "packages/zfb-darwin-x64"];
const PRESENT = [
  "@takazudo/zfb-darwin-arm64",
  "@takazudo/zfb-darwin-x64",
  "@takazudo/zfb-linux-arm64-gnu",
  "@takazudo/zfb-linux-x64-gnu",
];
const ABSENT = [
  "@takazudo/zfb-win32-x64-msvc",
  "@takazudo/zfb-slugify",
  "@takazudo/zfb",
  "@takazudo/zfb-runtime",
  "@takazudo/zfb-adapter-cloudflare",
  "create-zfb",
  "@takazudo/zfb-md-wasm",
];
const WIN = "x86_64-pc-windows-msvc";
const LINUX_X64 = "x86_64-unknown-linux-gnu";

let ctx;

/** The source tree at its commit, with the hosted carriers' bytes of one build placed raw. */
function treeWith(source, build) {
  const root = join(scratch("zfb-replay-tree-"), "root");
  cpSync(source.root, root, { recursive: true });
  for (const dir of DARWIN) chmodSync(join(root, dir, "zfb"), 0o755);
  if (build) {
    for (const target of TARGETS) {
      const spec = HOSTED_TARGETS[target];
      writeFileSync(join(root, spec.dir, spec.binary), build[target].binary);
      if (spec.binary === "zfb") chmodSync(join(root, spec.dir, spec.binary), 0o755);
      writeFileSync(join(root, spec.dir, "zfb-css.node"), build[target].addon);
    }
  }
  return root;
}

/**
 * Real `npm pack` for every carrier; the existing pnpm-pack stand-in for
 * workspace packages. `real: false` (the fail-closed cases, whose subject is
 * the content check, not npm) uses the in-process stand-in for carriers too:
 * one npm start costs 1.5-5 s on a loaded 8 GB Mac.
 */
function packRun(root, { real = true } = {}) {
  const workspace = fakePackRun(root, { wasm: wasmFiles(V) }).run;
  return (command, args, { cwd }) => {
    if (command !== "npm" || !real) return workspace(command, args, { cwd });
    const result = spawnCli("npm", args, {
      cwd,
      encoding: "utf8",
      env: { ...process.env, npm_config_cache: ctx.npmCache, npm_config_update_notifier: "false" },
      stdio: ["ignore", "pipe", "pipe"],
    });
    if (result.error) throw result.error;
    if (result.status !== 0) {
      const error = new Error(`npm ${args.join(" ")} failed (${result.status})`);
      error.stdout = result.stdout;
      error.stderr = result.stderr;
      throw error;
    }
    // Windows npm pack records 0644: the filesystem has no Unix execute bit.
    // Restore the 0755 mode release.yml's Linux pack job writes into the tarball.
    if (process.platform === "win32") {
      const report = JSON.parse(result.stdout);
      const packed = Array.isArray(report) ? report[0] : Object.values(report)[0];
      const dest = args[args.indexOf("--pack-destination") + 1];
      const tarball = join(dest, packed.filename.split(/[/\\]/).at(-1));
      writeFileSync(tarball, rewritePackedZfbMode(readFileSync(tarball)));
    }
    return result.stdout;
  };
}

function rewritePackedZfbMode(gzBytes) {
  const tar = Buffer.from(gunzipSync(gzBytes));
  let offset = 0;
  while (offset + 512 <= tar.length) {
    const header = tar.subarray(offset, offset + 512);
    if (header.every((b) => b === 0)) break;
    const name = header.subarray(0, 100).toString("utf8").replace(/\0.*$/, "");
    const size = parseInt(header.subarray(124, 136).toString("utf8"), 8) || 0;
    if (name === "package/zfb") {
      tar.write("0000755\0", offset + 100, 8, "ascii");
      tar.fill(0x20, offset + 148, offset + 156);
      let sum = 0;
      for (let i = 0; i < 512; i++) sum += tar[offset + i];
      tar.write(`${sum.toString(8).padStart(6, "0")}\0 `, offset + 148, 8, "ascii");
    }
    offset += 512 + Math.ceil(size / 512) * 512;
  }
  return gzipSync(tar);
}

function pack(root, mode, hostedIdentity, { real = true } = {}) {
  const out = join(scratch("zfb-replay-pack-"), "tarballs");
  const manifest = packRelease({
    root,
    out,
    mode,
    sourceCommit: ctx.source,
    localBuilt: mode === "mac-local" ? DARWIN : [],
    verdict: verdictFor(),
    hostedIdentity,
    run: packRun(root, { real }),
    log: () => {},
  });
  return { out, manifest };
}

const payload = (out, manifest, name) =>
  readNpmPayload(readFileSync(join(out, manifest.packages.find((p) => p.name === name).file)));

/** Fake `npm` (publish/preflight only) and `gh` (source policy tree) for the publish shell. */
function publishBin() {
  const bin = scratch("zfb-replay-bin-");
  writeFileSync(
    join(bin, "npm"),
    `#!/bin/sh
case "$1" in
  --version) echo 12.2.1 ;;
  config) echo '; no config' ;;
  publish)
    printf '%s\\t%s\\tNPM_CONFIG_PROVENANCE=%s\\n' "$(basename "$2")" "$*" "\${NPM_CONFIG_PROVENANCE:-unset}" >>"$REPLAY_PUBLISH_LOG"
    cp "$2" "$REPLAY_PUBLISHED_DIR/" ;;
  *) echo "fake npm: unexpected $*" >&2; exit 97 ;;
esac
`,
  );
  writeFileSync(
    join(bin, "gh"),
    `#!/usr/bin/env node
const args = process.argv.slice(2);
const fs = require("node:fs");
const data = JSON.parse(fs.readFileSync(process.env.REPLAY_GH_DATA, "utf8"));
const path = args[1] ?? "";
if (args[0] === "api" && path.includes("/git/trees/")) { process.stdout.write(JSON.stringify(data.tree)); process.exit(0); }
if (args[0] === "api" && path.includes("/git/blobs/")) { process.stdout.write(JSON.stringify(data.blob)); process.exit(0); }
process.stderr.write("fake gh: unexpected " + JSON.stringify(args) + "\\n");
process.exit(97);
`,
  );
  chmodSync(join(bin, "npm"), 0o755);
  chmodSync(join(bin, "gh"), 0o755);
  writeWin32CmdShim(bin, "npm");
  writeWin32CmdShim(bin, "gh");
  return bin;
}

function publish(mode, out, identityPath, registryUrl) {
  const work = scratch("zfb-replay-publish-");
  const log = join(work, "publish.log");
  const published = join(work, "published");
  const expectations = join(work, "expectations.tsv");
  mkdirSync(published);
  writeFileSync(log, "");
  const env = Object.fromEntries(
    Object.entries(process.env).filter(
      ([key]) =>
        !/^(npm|pnpm)_config_/i.test(key) &&
        !/^(NODE_AUTH_TOKEN|NPM_TOKEN|GITHUB_REPOSITORY|ZFB_)/i.test(key),
    ),
  );
  Object.assign(env, {
    PATH: prependPath(ctx.bin),
    HOME: scratch("zfb-replay-home-"),
    ACTIONS_ID_TOKEN_REQUEST_URL: "https://oidc.invalid/token",
    ACTIONS_ID_TOKEN_REQUEST_TOKEN: "dummy",
    REPLAY_PUBLISH_LOG: bashPath(log),
    REPLAY_PUBLISHED_DIR: bashPath(published),
    REPLAY_GH_DATA: bashPath(ctx.ghData),
    ZFB_RELEASE_REPO: REPO,
    ZFB_PUBLISH_TARBALLS_DIR: out,
    ZFB_RELEASE_SOURCE_COMMIT: ctx.source,
    ZFB_RELEASE_VERSION: V,
    ZFB_DARWIN_ADMISSION_VERDICT: ctx.verdictPath,
    ZFB_HOSTED_CLI_IDENTITY: identityPath,
    ZFB_MD_WASM_BUILD_MANIFEST: ctx.wasmManifestPath,
    ZFB_ALLOW_PROVENANCE_DOWNGRADE: "1",
    ZFB_PROVENANCE_EXPECTATIONS_FILE: expectations,
    ZFB_NPM_REGISTRY: registryUrl,
    ZFB_NPM_STATE_ABSENT_READS: "1",
    ZFB_NPM_STATE_DELAY_MS: "0",
    PUBLISH_RECHECK_DELAY: "0",
    ZFB_NPM_OIDC_PREFLIGHT_NODE: process.execPath,
    ZFB_NPM_PACKAGE_STATE_NODE: process.execPath,
    ZFB_TARBALL_VERIFY_NODE: process.execPath,
    // The published-digest re-read needs a live registry download of the
    // fresh MD/WASM publish; its own suite covers it.
    ZFB_MD_WASM_VERIFY_NODE: "true",
  });
  if (mode === "mac-local") env.ZFB_LOCAL_BUILT_PACKAGES = DARWIN.join(" ");
  return new Promise((resolve) => {
    execFile(
      "bash",
      [join(scriptsDir, "publish-npm-packages.sh"), mode],
      // The publish job has no checkout; a scratch cwd also keeps the OIDC
      // preflight's .npmrc walk-up away from the developer's own config.
      { env, cwd: work, encoding: "utf8", maxBuffer: 64 * 1024 * 1024 },
      (error, stdout, stderr) => {
        const lines = readFileSync(log, "utf8").split("\n").filter(Boolean);
        resolve({
          status: error ? (typeof error.code === "number" ? error.code : -1) : 0,
          output: `${stdout}\n${stderr}`,
          publishes: lines.map((line) => line.split("\t")),
          published,
          expectations: existsSync(expectations)
            ? readFileSync(expectations, "utf8").split("\n").filter(Boolean)
            : [],
        });
      },
    );
  });
}

const nameOfFile = (manifest, file) => manifest.packages.find((p) => p.file === file)?.name;

beforeAll(async () => {
  const base = scratch("zfb-replay-");
  const root = makeTree(join(base, "src"), { version: V });
  const source = commitFixture(root, { sourceMetadata: true });
  ctx = { source, root, npmCache: scratch("zfb-replay-npm-cache-") };
  ctx.original = hostedBuild(V, "original");
  ctx.rebuilt = hostedBuild(V, "rebuilt");
  ctx.verdictPath = join(base, "verdict.json");
  writeFileSync(ctx.verdictPath, JSON.stringify(verdictFor()));
  ctx.wasmManifestPath = join(base, "shipped-artifacts.json");
  writeFileSync(ctx.wasmManifestPath, wasmFiles(V).manifest);
  const policy = execFileSync("git", ["show", `${source}:release/npm-publication-policy.json`], {
    cwd: root,
  });
  const tree = execFileSync("git", ["ls-tree", "-r", source], { cwd: root, encoding: "utf8" })
    .trim()
    .split("\n")
    .map((line) => {
      const [meta, path] = line.split("\t");
      const [mode, type, sha] = meta.split(" ");
      return { path, mode, type, sha };
    });
  ctx.ghData = join(base, "gh-data.json");
  writeFileSync(
    ctx.ghData,
    JSON.stringify({
      tree: { truncated: false, tree },
      blob: { encoding: "base64", content: policy.toString("base64") },
    }),
  );
  ctx.bin = publishBin();

  // The original run: everything packed from the ORIGINAL hosted bytes; only
  // the four carriers it published before Sigstore failed reach the registry.
  const originalPack = pack(treeWith(ctx, ctx.original), "mac-local", null);
  const registryPackages = {};
  for (const name of PRESENT) {
    const row = originalPack.manifest.packages.find((p) => p.name === name);
    registryPackages[name] = {
      version: V,
      gitHead: source,
      tarball: readFileSync(join(originalPack.out, row.file)),
    };
  }
  ctx.registry = fakeRegistry(registryPackages);
  ctx.registryUrl = await ctx.registry.start();
}, 60000);

afterAll(async () => {
  await ctx?.registry?.stop();
  cleanupScratch();
});

async function recover({ mode, registry = ctx.registry, real = true }) {
  const github = fakeGitHub({
    release: releaseAssetsOf(V, ctx.original),
    artifacts: [],
    runs: originalRun(V, ctx.source, ctx.original),
  });
  const { identity, files } = await resolveIdentity({
    version: V,
    sourceCommit: ctx.source,
    tag: TAG,
    repo: REPO,
    freshDir: writeFresh(V, ctx.rebuilt),
    hasCss: true,
    activePackages: TARGETS.map((target) => HOSTED_TARGETS[target].name),
    run: { id: "48885380823", attempt: 1 },
    gh: github.gh,
    registryOptions: {
      request: registry.request,
      registry: "http://registry.invalid",
      absentReads: 1,
      delayMs: 0,
    },
  });
  const out = scratch("zfb-replay-identity-");
  writeIdentityDir(out, identity, files);
  const reconciled = reconcile({
    tag: TAG,
    dir: join(out, "release"),
    repo: REPO,
    gh: github.gh,
    log: () => {},
  });
  const tree = treeWith(ctx, null);
  placeCarriers({ dir: out, packagesRoot: tree, css: true });
  const packed = pack(tree, mode, identity, { real });
  return { github, identity, identityPath: join(out, "identity.json"), reconciled, tree, packed };
}

describe.each([
  ["control = source", "mac-local"],
  ["control ≠ source", "recovery-no-provenance"],
])("v9.0.0 replay, %s (%s)", (_label, mode) => {
  let run;
  let published;
  beforeAll(async () => {
    run = await recover({ mode });
    published = await publish(mode, run.packed.out, run.identityPath, ctx.registryUrl);
  }, 60000);

  it("adopts the original hosted bytes and replaces no Release asset", () => {
    for (const target of TARGETS) {
      expect(run.identity.targets[target].archive.sha256).toBe(
        sha256(ctx.original[target].archive),
      );
    }
    expect(run.reconciled.ok).toBe(true);
    expect(run.reconciled.decisions.map((d) => d.action)).toEqual(Array(6).fill("skip"));
    expect(run.github.uploads).toEqual([]);
    expect(run.github.calls.flat()).not.toContain("--clobber");
    expect(
      verifyRelease({ identity: run.identity, tag: TAG, repo: REPO, gh: run.github.gh }),
    ).toEqual([]);
  });

  it("packs every hosted carrier from the original binaries (real npm pack, 0755 on Unix)", () => {
    const { out, manifest } = run.packed;
    for (const target of TARGETS) {
      const spec = HOSTED_TARGETS[target];
      const entry = payload(out, manifest, spec.name).get(spec.binary);
      expect([target, sha256(entry.data)]).toEqual([target, sha256(ctx.original[target].binary)]);
      if (spec.binary === "zfb") expect(entry.mode & 0o777).toBe(0o755);
    }
    // Never-published Windows carrier: original CLI, this run's CSS addon.
    expect(sha256(payload(out, manifest, HOSTED_TARGETS[WIN].name).get("zfb-css.node").data)).toBe(
      sha256(ctx.rebuilt[WIN].addon),
    );
    // Published Linux carrier: the registry's own addon.
    expect(
      sha256(payload(out, manifest, HOSTED_TARGETS[LINUX_X64].name).get("zfb-css.node").data),
    ).toBe(sha256(ctx.original[LINUX_X64].addon));
    for (const dir of Object.keys(PLATFORM))
      expect(manifest.packages.map((p) => p.dir)).toContain(dir);
  });

  it("publishes exactly the seven absent packages, once each, with the mode's provenance", () => {
    expect(published.status, published.output).toBe(0);
    const names = published.publishes.map(([file]) => nameOfFile(run.packed.manifest, file));
    expect(names).toEqual(ABSENT);
    for (const [, args, provenance] of published.publishes) {
      if (mode === "mac-local") {
        expect(args).toMatch(/--provenance$/);
        expect(provenance).toBe("NPM_CONFIG_PROVENANCE=unset");
      } else {
        expect(args).toMatch(/--provenance=false$/);
        expect(provenance).toBe("NPM_CONFIG_PROVENANCE=false");
      }
      expect(args).toContain("--tag release-pending");
    }
    const outcomes = Object.fromEntries(
      published.expectations.map((line) => [line.split("\t")[0], line.split("\t")[3]]),
    );
    for (const name of PRESENT) expect([name, outcomes[name]]).toEqual([name, "already-present"]);
    for (const name of ABSENT) expect([name, outcomes[name]]).toEqual([name, "publish-accepted"]);
  });

  it("the published Windows carrier holds the Release zip's zfb.exe", () => {
    const file = readdirSync(published.published).find((f) => f.includes("win32"));
    const files = readNpmPayload(readFileSync(join(published.published, file)));
    expect(sha256(files.get("zfb.exe").data)).toBe(run.identity.targets[WIN].binary.sha256);
    expect(sha256(files.get("zfb.exe").data)).toBe(sha256(ctx.original[WIN].binary));
  });
});

describe("v9.0.0 replay: mismatched inputs fail before any write", () => {
  it("pack refuses a rebuilt binary placed over the identity's", async () => {
    const run = await recover({ mode: "mac-local", real: false });
    const spec = HOSTED_TARGETS[WIN];
    writeFileSync(join(run.tree, spec.dir, spec.binary), ctx.rebuilt[WIN].binary);
    expect(() => pack(run.tree, "mac-local", run.identity, { real: false })).toThrow(
      /zfb\.exe sha256 .* != hosted identity/,
    );
  });

  it("publish re-verification refuses a tarball set whose Windows carrier holds rebuilt bytes", async () => {
    // A pack that skipped the identity check (an older control script or a bug).
    const run = await recover({ mode: "mac-local", real: false });
    const tree = treeWith(ctx, ctx.rebuilt);
    for (const target of TARGETS.filter((t) => t !== WIN)) {
      const spec = HOSTED_TARGETS[target];
      writeFileSync(join(tree, spec.dir, spec.binary), ctx.original[target].binary);
      writeFileSync(join(tree, spec.dir, "zfb-css.node"), ctx.original[target].addon);
    }
    const unchecked = pack(tree, "mac-local", null, { real: false });
    const result = await publish("mac-local", unchecked.out, run.identityPath, ctx.registryUrl);
    expect(result.status).not.toBe(0);
    expect(result.output).toMatch(/zfb\.exe sha256 .* != hosted identity/);
    expect(result.output).toContain("nothing was published");
    expect(result.publishes).toEqual([]);
  });

  it("publish refuses when a registry carrier no longer matches the identity", async () => {
    const run = await recover({ mode: "mac-local", real: false });
    const tampered = treeWith(ctx, ctx.rebuilt);
    const forged = pack(tampered, "mac-local", null, { real: false });
    const row = forged.manifest.packages.find((p) => p.name === HOSTED_TARGETS[LINUX_X64].name);
    const registry = fakeRegistry({
      ...ctx.registry.packages,
      [row.name]: {
        version: V,
        gitHead: ctx.source,
        tarball: readFileSync(join(forged.out, row.file)),
      },
    });
    const url = await registry.start();
    try {
      const result = await publish("mac-local", run.packed.out, run.identityPath, url);
      expect(result.status).not.toBe(0);
      expect(result.output).toMatch(
        /zfb-linux-x64-gnu@9\.0\.0 registry state is present-unverified/,
      );
      expect(result.publishes).toEqual([]);
    } finally {
      await registry.stop();
    }
  });
});

// Keep the fixture's package list honest: the replay covers every lockstep package.
it("replay covers the full eleven-package set", () => {
  expect([...PRESENT, ...ABSENT].sort()).toEqual(Object.values(NAMES).sort());
});
