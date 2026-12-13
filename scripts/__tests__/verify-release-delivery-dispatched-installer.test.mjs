// Offline test (#5015): the original publisher run plus --finalize-run-id plus an
// installer smoke that release.yml's installer-smoke-dispatch job dispatched at
// the tag verifies, and the dispatched run's zfb-installer-bytes/v1 record binds
// the release source. It exercises the verifier unchanged; the fake world below
// is a copy of verify-release-delivery.test.mjs's harness (that file is
// deliberately left untouched by this topic).
import { createHash, generateKeyPairSync, sign as cryptoSign } from "node:crypto";
import { readFileSync } from "node:fs";
import { gzipSync } from "node:zlib";

import { describe, expect, it } from "vite-plus/test";

import { PUBLISHED_PACKAGES } from "../retire-next-dist-tag.mjs";
import {
  CI_BUILD_TARGETS,
  EXIT,
  FULCIO_OIDS,
  OWNER_MAC_CARRIERS,
  HOMEBREW_FORMULA_URL,
  PLATFORM_CARRIERS,
  PLATFORM_TARGETS,
  STATUS,
  createHttpClient,
  npmPurl,
  INSTALLER_BYTES_PROTOCOL,
  verifyReleaseDelivery,
} from "../verify-release-delivery.mjs";
import { MD_WASM_PATHS } from "../verify-zfb-md-wasm-published-digests.mjs";

const REPO = "Takazudo/zudo-front-builder";
const API = `https://api.github.com/repos/${REPO}`;
const REG = "https://registry.npmjs.org";
const VERSION = "5.2.2";
const TAG = `v${VERSION}`;
const COMMIT = "282551e6e59e535698bb2bcbbf15b967d672743d";
const RELEASE_RUN = 42176242188;
const INSTALLER_RUN = 42181081547;
const IDENTITY = `https://github.com/${REPO}/.github/workflows/release.yml@refs/tags/${TAG}`;

const sha256 = (bytes) => createHash("sha256").update(bytes).digest("hex");
const sha512hex = (bytes) => createHash("sha512").update(bytes).digest("hex");

// ── tiny tar.gz writer for package fixtures ─────────────────────────────────

function tarHeader(name, size, mode) {
  const header = Buffer.alloc(512);
  header.write(name, 0, 100, "utf8");
  header.write(`${mode.toString(8).padStart(7, "0")}\0`, 100, 8, "ascii");
  header.write("0000000\0", 108, 8, "ascii");
  header.write("0000000\0", 116, 8, "ascii");
  header.write(`${size.toString(8).padStart(11, "0")}\0`, 124, 12, "ascii");
  header.write("00000000000\0", 136, 12, "ascii");
  header.write("        ", 148, 8, "ascii");
  header.write("0", 156, 1, "ascii");
  header.write("ustar\0", 257, 6, "ascii");
  header.write("00", 263, 2, "ascii");
  let sum = 0;
  for (const byte of header) sum += byte;
  header.write(`${sum.toString(8).padStart(6, "0")}\0 `, 148, 8, "ascii");
  return header;
}

function tgz(files) {
  const parts = [];
  for (const [name, { data, mode = 0o644 }] of Object.entries(files)) {
    const bytes = Buffer.from(data);
    parts.push(tarHeader(`package/${name}`, bytes.length, mode), bytes);
    parts.push(Buffer.alloc((512 - (bytes.length % 512)) % 512));
  }
  parts.push(Buffer.alloc(1024));
  return gzipSync(Buffer.concat(parts));
}

function rawTgz(files) {
  const parts = [];
  for (const [name, { data, mode = 0o644 }] of Object.entries(files)) {
    const bytes = Buffer.from(data);
    parts.push(tarHeader(name, bytes.length, mode), bytes);
    parts.push(Buffer.alloc((512 - (bytes.length % 512)) % 512));
  }
  parts.push(Buffer.alloc(1024));
  return gzipSync(Buffer.concat(parts));
}

function integrityOf(bytes) {
  return `sha512-${createHash("sha512").update(bytes).digest("base64")}`;
}

// ── fake world ──────────────────────────────────────────────────────────────

function step(name, conclusion = "success") {
  return { name, status: "completed", conclusion };
}

function releaseJobs() {
  let id = 1000;
  const job = (name, steps, extra = {}) => ({
    id: id++,
    name,
    run_attempt: 1,
    status: "completed",
    conclusion: "success",
    html_url: `https://github.com/${REPO}/actions/runs/${RELEASE_RUN}/job/${id}`,
    steps,
    ...extra,
  });
  return [
    job("Resolve and verify release source", [
      step("Verify immutable source and published Release"),
    ]),
    job("Verify source commit required CI", [step("Verify required CI on the source commit")]),
    job("Provenance downgrade preflight", [step("Provenance downgrade preflight")]),
    job("Admit owner-Mac Darwin artifacts", [step("Download and admit the ten Darwin inputs")]),
    ...CI_BUILD_TARGETS.map(({ target, ext }) =>
      job(`Build ${target}`, [
        step("Create archive (Unix tar.gz)", ext === "zip" ? "skipped" : "success"),
        step("Create archive (Windows zip)", ext === "zip" ? "success" : "skipped"),
      ]),
    ),
    job("Build @takazudo/zfb-md-wasm npm package", [
      step("Re-assert final @takazudo/zfb-md-wasm dist"),
    ]),
    job("Resolve hosted CLI identity", [step("Resolve hosted CLI identity")]),
    job("Upload GitHub Release assets", [
      step("Verify hosted identity files and collect assets"),
      step("DRY RUN — skip GH Release upload", "skipped"),
      step("Guard — verified release tag required for real release upload"),
      step("Upload archives and checksums to GitHub Release"),
      step("Verify Release hosted assets equal the hosted identity"),
      step("Verify owner-uploaded Darwin assets are unchanged since admission"),
    ]),
    job("Pack npm tarballs", [
      step("Place hosted CLI identity binaries in platform packages"),
      step("Place admitted Darwin binaries in platform packages"),
      step("Pack npm tarballs"),
    ]),
    job("publish", [
      step("Verify publish context (verified release tag required)"),
      step("Verify Release hosted assets equal the hosted identity"),
      step("Publish to npm"),
      step("Publish to npm (recovery — no provenance)", "skipped"),
    ]),
    job("Upload MD/WASM digest asset", [
      step("Verify published @takazudo/zfb-md-wasm and upload digest asset"),
    ]),
    job("smoke-clean-room / Clean-room smoke (ubuntu-latest, dist_tag=latest)", [
      step("Run clean-room smoke (scaffold + build + assert)"),
    ]),
    job("notify", []),
  ];
}

function installerJobs() {
  return [
    {
      id: 5000,
      name: "Smoke released (install.sh)",
      run_attempt: 1,
      status: "completed",
      conclusion: "success",
      steps: [
        step("Build smoke image (released mode)"),
        step("Run smoke container (released mode)"),
      ],
    },
    {
      id: 5001,
      name: "Smoke amd64 (local mode)",
      run_attempt: 1,
      status: "completed",
      conclusion: "skipped",
      steps: [],
    },
  ];
}

const CLEAN_ROOM_LOG = [
  `2026-11-06T07:25:43.4958860Z Uses: ${REPO}/.github/workflows/reusable-smoke-clean-room.yml@refs/tags/${TAG} (${COMMIT})`,
  `2026-11-06T07:25:43.4962134Z   expected_version: ${VERSION}`,
  `2026-11-06T07:25:57.3184315Z Registry resolved create-zfb@latest -> ${VERSION}`,
  `2026-11-06T07:28:03.6753993Z + @takazudo/zfb ${VERSION}`,
  `2026-11-06T07:28:03.6754479Z + @takazudo/zfb-runtime ${VERSION}`,
  "2026-11-06T07:28:04.8721565Z [PASS] dist/index.html exists",
].join("\n");

const INSTALLER_LOG = [
  `﻿2026-11-06T07:28:22.2335882Z [command]/usr/bin/git -c protocol.version=2 fetch --no-tags --prune --no-recurse-submodules --depth=1 origin ${COMMIT}`,
  `2026-11-06T07:28:24.6062401Z   RELEASE_TAG: ${TAG}`,
  `2026-11-06T07:28:32.0583830Z #9 [4/7] RUN curl -o "$s" https://raw.githubusercontent.com/${REPO}/main/install.sh; ZFB_VERSION="${TAG}" sh "$s"`,
  `2026-11-06T07:28:32.3128938Z #9 0.255   tag:    ${TAG}`,
  `2026-11-06T07:28:32.3129156Z #9 0.255   semver: ${VERSION}`,
  `2026-11-06T07:28:32.3129559Z #9 0.255 Downloading zfb-${VERSION}-x86_64-unknown-linux-gnu.tar.gz...`,
  `2026-11-06T07:28:33.0768123Z #9 1.052 Downloading zfb-${VERSION}-x86_64-unknown-linux-gnu.tar.gz.sha256...`,
  "2026-11-06T07:28:33.4032657Z #9 1.496   checksum OK",
  `2026-11-06T07:28:34.0907977Z #9 2.183 Installed zfb ${VERSION} to /root/.local/bin/zfb`,
  "2026-11-06T07:28:43.0272196Z ==> All smoke assertions passed.",
].join("\n");

const LEGACY_DOCKERFILE =
  'FROM debian:bookworm-slim\nRUN curl -o "$s" https://raw.githubusercontent.com/Takazudo/zudo-front-builder/main/install.sh\n';
const INSTALL_SH = "#!/bin/sh\necho install zfb\n";

function buildPackages() {
  const wasmFiles = {};
  const artifacts = MD_WASM_PATHS.map(([entry, path], index) => {
    const data = Buffer.from(`wasm-${index}-bytes`);
    wasmFiles[path] = { data };
    return { entry, path, bytes: data.length, sha256: sha256(data) };
  });
  const manifestBytes = Buffer.from(
    `${JSON.stringify({ schemaVersion: 1, name: "@takazudo/zfb-md-wasm", version: VERSION, artifacts }, null, 2)}\n`,
  );
  const packages = {};
  for (const name of PUBLISHED_PACKAGES) {
    const carrier = PLATFORM_CARRIERS[name];
    const manifest = { name, version: VERSION };
    const files = {};
    if (carrier) {
      Object.assign(manifest, { os: [carrier.os], cpu: [carrier.cpu] });
      files[carrier.binary] = { data: `binary for ${name}`, mode: 0o755 };
      files["zfb-css.node"] = { data: "addon" };
    }
    if (name === "@takazudo/zfb-md-wasm") {
      Object.assign(files, wasmFiles);
      files["dist/shipped-artifacts.json"] = { data: manifestBytes };
    }
    files["package.json"] = { data: JSON.stringify(manifest) };
    // #4690: owner-Mac Darwin carriers are published with --provenance=false.
    packages[name] = OWNER_MAC_CARRIERS[name] ? { files, noAttestation: true } : { files };
  }
  return { packages, manifestBytes };
}

/** Build a complete, valid v5.2.2 world; `tweak(world)` mutates it per test. */
const NEW_RELEASE_WORKFLOW =
  "jobs:\n  build:\n    name: Build\n  hosted-identity:\n    name: Resolve hosted CLI identity\n";
const OLD_RELEASE_WORKFLOW =
  "jobs:\n  build:\n    name: Build\n  release-assets:\n    name: Upload\n";

function makeWorld(tweak = () => {}) {
  const { packages, manifestBytes } = buildPackages();
  const archives = {};
  const ownerMac = Object.fromEntries(
    Object.entries(OWNER_MAC_CARRIERS).map(([pkg, target]) => [target, pkg]),
  );
  for (const { target, ext } of PLATFORM_TARGETS) {
    const name = `zfb-${VERSION}-${target}.${ext}`;
    let bytes;
    if (ownerMac[target]) {
      // Owner-Mac archive: one root `zfb` equal to the published carrier's.
      bytes = rawTgz({ zfb: { data: `binary for ${ownerMac[target]}`, mode: 0o755 } });
      const addon = `zfb-css-${VERSION}-${target}.node`;
      archives[addon] = Buffer.from("addon");
      archives[`${addon}.sha256`] = Buffer.from(`${sha256(archives[addon])}  ${addon}\n`);
    } else {
      bytes =
        ext === "zip"
          ? Buffer.concat([Buffer.from([0x50, 0x4b, 0x03, 0x04]), Buffer.from(target)])
          : gzipSync(Buffer.from(target));
    }
    archives[name] = bytes;
    archives[`${name}.sha256`] = Buffer.from(
      `${sha256(bytes)}  ${name}${ext === "zip" ? "" : "\n"}`,
    );
  }
  archives[`zfb-md-wasm-${VERSION}-shipped-artifacts.json`] = manifestBytes;
  const world = {
    tagRef: { ref: `refs/tags/${TAG}`, object: { sha: COMMIT, type: "commit" } },
    tagObjects: {},
    release: {
      id: 436184322,
      tag_name: TAG,
      draft: false,
      prerelease: false,
      published_at: "2026-11-06T06:43:23Z",
      target_commitish: COMMIT,
    },
    latest: { tag_name: TAG, id: 436184322 },
    sourceVersion: VERSION,
    releaseRun: {
      id: RELEASE_RUN,
      path: ".github/workflows/release.yml",
      event: "release",
      head_branch: TAG,
      head_sha: COMMIT,
      run_attempt: 1,
      status: "completed",
      conclusion: "success",
      repository: { full_name: REPO, id: 1001, owner: { id: 2002 } },
      created_at: "2026-11-06T06:40:00Z",
      updated_at: "2026-11-06T07:28:10Z",
    },
    releaseJobs: releaseJobs(),
    attemptRuns: {},
    installerRun: {
      id: INSTALLER_RUN,
      path: ".github/workflows/node-free-smoke.yml",
      event: "workflow_run",
      head_branch: "main",
      head_sha: "1111111111111111111111111111111111111111",
      run_attempt: 1,
      status: "completed",
      conclusion: "success",
      repository: { full_name: REPO },
      created_at: "2026-11-06T07:28:20Z",
    },
    installerJobs: installerJobs(),
    logs: { [jobIdOf(releaseJobs(), "smoke-clean-room")]: CLEAN_ROOM_LOG, 5000: INSTALLER_LOG },
    workflowAt: {},
    sourceFiles: {
      "tests/smoke/node-free/Dockerfile": LEGACY_DOCKERFILE,
      "install.sh": INSTALL_SH,
    },
    archives,
    packages,
    attestationAttempt: () => 1,
    statementTweak: () => {},
    signerTweak: () => {},
    distTags: () => ({ latest: VERSION }),
    formula: null,
    overrides: new Map(),
    jobsPageSize: 100,
  };
  tweak(world);
  for (const [name, pkg] of Object.entries(world.packages)) {
    pkg.bytes ??= tgz(pkg.files);
    pkg.integrity ??= integrityOf(pkg.bytes);
  }
  world.formula ??= generatorFormula(world);
  return world;
}

const RELEASE_DOWNLOAD = `https://github.com/${REPO}/releases/download/${TAG}`;

function archiveSha(world, target) {
  const ext = target.includes("windows") ? "zip" : "tar.gz";
  return sha256(world.archives[`zfb-${VERSION}-${target}.${ext}`] ?? "");
}

/**
 * The exact text scripts/update-homebrew-formula.sh writes. `rows` overrides
 * the url/sha256 pair of a branch, keyed "macos/arm", "macos/intel",
 * "linux/arm" or "linux/intel".
 */
function generatorFormula(world, { version = VERSION, rows = {} } = {}) {
  const row = (key, target) => ({
    url: `${RELEASE_DOWNLOAD}/zfb-${VERSION}-${target}.tar.gz`,
    sha: archiveSha(world, target),
    ...rows[key],
  });
  const dm = row("macos/arm", "aarch64-apple-darwin");
  const di = row("macos/intel", "x86_64-apple-darwin");
  const lm = row("linux/arm", "aarch64-unknown-linux-gnu");
  const li = row("linux/intel", "x86_64-unknown-linux-gnu");
  return `class Zfb < Formula
  desc "Content-site engine on the web's Request/Response model, in one Rust binary"
  homepage "https://takazudomodular.com/pj/zudo-front-builder/"
  # Source: GitHub Releases from Takazudo/zudo-front-builder (not the npm registry).
  # Archive contract: zfb-{semver}-{target-triple}.tar.gz, one file at archive root.
  license "MIT"
  version "${version}"

  on_macos do
    on_arm do
      url "${dm.url}"
      sha256 "${dm.sha}"
    end

    on_intel do
      url "${di.url}"
      sha256 "${di.sha}"
    end
  end

  on_linux do
    on_arm do
      url "${lm.url}"
      sha256 "${lm.sha}"
    end

    on_intel do
      url "${li.url}"
      sha256 "${li.sha}"
    end
  end

  def install
    bin.install "zfb"
  end

  test do
    system bin/"zfb", "--version"
  end
end
`;
}

function jobIdOf(jobs, prefix) {
  return jobs.find((job) => job.name.startsWith(prefix)).id;
}

function json(body, status = 200, headers = {}) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json", ...headers },
  });
}

function assetList(world) {
  let id = 700;
  return Object.keys(world.archives).map((name) => ({
    id: id++,
    name,
    size: world.archives[name].length,
    state: "uploaded",
    digest: `sha256:${sha256(world.archives[name])}`,
    browser_download_url: `https://github.com/${REPO}/releases/download/${TAG}/${name}`,
  }));
}

function makeFetch(world) {
  const calls = [];
  const fetchImpl = async (url, init = {}) => {
    calls.push({ url, method: init.method ?? "GET", body: init.body });
    if (world.overrides.has(url)) return world.overrides.get(url)(url);
    const u = new URL(url);
    const path = `${u.origin}${u.pathname}`;
    if (path === `${API}/git/trees/${COMMIT}`)
      return json({
        truncated: false,
        tree: [{ path: "packages/zfb-slugify/package.json", type: "blob" }],
      });
    if (path === `${API}/git/ref/tags/${TAG}`) return json(world.tagRef);
    const tagObject = /\/git\/tags\/([0-9a-f]+)$/.exec(path);
    if (tagObject)
      return json(world.tagObjects[tagObject[1]] ?? {}, world.tagObjects[tagObject[1]] ? 200 : 404);
    if (path === `${API}/releases/tags/${TAG}`) {
      return world.release
        ? json({ ...world.release, assets: assetList(world) })
        : json({ message: "Not Found" }, 404);
    }
    if (path === `${API}/releases/latest`) return json(world.latest);
    if (path === `${API}/contents/packages/zfb/package.json`) {
      return json({
        content: Buffer.from(JSON.stringify({ version: world.sourceVersion })).toString("base64"),
      });
    }
    // release.yml at the run's commit (#5037): defines hosted-identity unless a
    // test pins an older revision for that ref.
    if (path === `${API}/contents/.github/workflows/release.yml`) {
      const ref = u.searchParams.get("ref");
      const text = ref in world.workflowAt ? world.workflowAt[ref] : NEW_RELEASE_WORKFLOW;
      if (text === null) return json({ message: "Not Found" }, 404);
      return json({
        type: "file",
        encoding: "base64",
        content: Buffer.from(text).toString("base64"),
      });
    }
    const contents = new RegExp(`^${API}/contents/(.+)$`).exec(path);
    if (contents) {
      const text = world.sourceFiles[contents[1]];
      if (u.searchParams.get("ref") !== COMMIT || text === undefined)
        return json({ message: "Not Found" }, 404);
      return json({
        type: "file",
        encoding: "base64",
        content: Buffer.from(text).toString("base64"),
      });
    }
    const attempt = new RegExp(`/actions/runs/${RELEASE_RUN}/attempts/(\\d+)$`).exec(path);
    if (attempt)
      return json(world.attemptRuns[attempt[1]] ?? { status: "completed", conclusion: "failure" });
    const run = /\/actions\/runs\/(\d+)$/.exec(path);
    if (run) {
      if (run[1] === String(RELEASE_RUN)) return json(world.releaseRun);
      if (world.finalizeRun && run[1] === String(world.finalizeRun.id))
        return json(world.finalizeRun);
      if (run[1] === String(INSTALLER_RUN)) return json(world.installerRun);
      return json({ message: "Not Found" }, 404);
    }
    const jobs = /\/actions\/runs\/(\d+)\/jobs$/.exec(path);
    if (jobs) {
      const all =
        jobs[1] === String(RELEASE_RUN)
          ? world.releaseJobs
          : world.finalizeRun && jobs[1] === String(world.finalizeRun.id)
            ? world.finalizeJobs
            : world.installerJobs;
      const page = Number(u.searchParams.get("page") ?? 1);
      const size = world.jobsPageSize;
      return json({
        total_count: world.jobsTotalOverride ?? all.length,
        jobs: all.slice((page - 1) * size, page * size),
      });
    }
    const log = /\/actions\/jobs\/(\d+)\/logs$/.exec(path);
    if (log) {
      const text = world.logs[log[1]];
      return text === undefined ? new Response("gone", { status: 410 }) : new Response(text);
    }
    const download = new RegExp(`/releases/download/${TAG}/(.+)$`).exec(path);
    if (download) {
      const bytes = world.archives[decodeURIComponent(download[1])];
      return bytes ? new Response(bytes) : new Response("missing", { status: 404 });
    }
    if (url === HOMEBREW_FORMULA_URL) return new Response(world.formula);
    if (url === `${REG}/-/npm/v1/keys`) return json({ keys: world.registryKeys ?? [] });
    const distTags = /^https:\/\/registry\.npmjs\.org\/-\/package\/(.+)\/dist-tags$/.exec(url);
    if (distTags) return json(world.distTags(decodeURIComponent(distTags[1])));
    const attestation = /\/-\/npm\/v1\/attestations\/(.+)@[^@]+$/.exec(url);
    if (attestation) {
      const name = decodeURIComponent(attestation[1]);
      return json({
        attestations: [
          { predicateType: "https://slsa.dev/provenance/v1", bundle: bundleFor(world, name) },
        ],
      });
    }
    const tarball = /^https:\/\/registry\.npmjs\.org\/.+\/-\/(.+)\.tgz$/.exec(url);
    if (tarball) {
      const pkg = Object.values(world.packages).find((candidate) => candidate.tarballUrl === url);
      return pkg
        ? new Response(pkg.servedBytes ?? pkg.bytes)
        : new Response("nope", { status: 404 });
    }
    const meta = /^https:\/\/registry\.npmjs\.org\/(.+)\/([^/]+)$/.exec(url);
    if (meta) {
      const name = decodeURIComponent(meta[1]);
      const pkg = world.packages[name];
      if (!pkg || pkg.unpublished) return json({ error: "not found" }, 404);
      pkg.tarballUrl = `${REG}/${name}/-/${name.split("/").at(-1)}-${VERSION}.tgz`;
      return json({
        name,
        version: meta[2],
        dist: {
          tarball: pkg.tarballUrl,
          integrity: pkg.integrity,
          signatures: pkg.signatures ?? [],
          ...(pkg.noAttestation
            ? {}
            : {
                attestations: {
                  url: `${REG}/-/npm/v1/attestations/${encodeURIComponent(name)}@${VERSION}`,
                  provenance: { predicateType: "https://slsa.dev/provenance/v1" },
                },
              }),
        },
      });
    }
    return new Response(`unexpected ${url}`, { status: 599 });
  };
  return { fetchImpl, calls };
}

function bundleFor(world, name) {
  const pkg = world.packages[name];
  const statement = {
    _type: "https://in-toto.io/Statement/v1",
    subject: [{ name: npmPurl(name, VERSION), digest: { sha512: sha512hex(pkg.bytes) } }],
    predicateType: "https://slsa.dev/provenance/v1",
    predicate: {
      buildDefinition: {
        buildType: "https://slsa-framework.github.io/github-actions-buildtypes/workflow/v1",
        externalParameters: {
          workflow: {
            ref: `refs/tags/${TAG}`,
            repository: `https://github.com/${REPO}`,
            path: ".github/workflows/release.yml",
          },
        },
        internalParameters: { github: { event_name: "release" } },
        resolvedDependencies: [
          { uri: `git+https://github.com/${REPO}@refs/tags/${TAG}`, digest: { gitCommit: COMMIT } },
        ],
      },
      runDetails: {
        metadata: {
          invocationId: `https://github.com/${REPO}/actions/runs/${RELEASE_RUN}/attempts/${world.attestationAttempt(name)}`,
        },
      },
    },
  };
  world.statementTweak(name, statement);
  return {
    mediaType: "application/vnd.dev.sigstore.bundle.v0.3+json",
    dsseEnvelope: {
      payloadType: "application/vnd.in-toto+json",
      payload: Buffer.from(JSON.stringify(statement)).toString("base64"),
      signatures: [],
    },
    zfbTestName: name,
    zfbInvocation: statement.predicate.runDetails.metadata.invocationId,
  };
}

function fakeVerifier(world) {
  const seen = [];
  const verifyBundle = async (bundle, policy) => {
    seen.push({ name: bundle.zfbTestName, policy });
    const signer = {
      subjectAlternativeName: IDENTITY,
      issuer: "https://token.actions.githubusercontent.com",
      oids: {
        [FULCIO_OIDS.issuer]: "https://token.actions.githubusercontent.com",
        [FULCIO_OIDS.buildSignerUri]: IDENTITY,
        [FULCIO_OIDS.buildSignerDigest]: COMMIT,
        [FULCIO_OIDS.runnerEnvironment]: "github-hosted",
        [FULCIO_OIDS.sourceRepositoryUri]: `https://github.com/${REPO}`,
        [FULCIO_OIDS.sourceRepositoryDigest]: COMMIT,
        [FULCIO_OIDS.sourceRepositoryRef]: `refs/tags/${TAG}`,
        [FULCIO_OIDS.sourceRepositoryIdentifier]: "1001",
        [FULCIO_OIDS.sourceRepositoryOwnerIdentifier]: "2002",
        [FULCIO_OIDS.buildTrigger]: "release",
        [FULCIO_OIDS.runInvocationUri]: bundle.zfbInvocation,
      },
    };
    const outcome = world.signerTweak(bundle.zfbTestName, signer);
    if (outcome instanceof Error) throw outcome;
    if (!new RegExp(policy.identityRegex).test(signer.subjectAlternativeName)) {
      throw Object.assign(new Error("certificate identity error"), {
        code: "UNTRUSTED_SIGNER_ERROR",
      });
    }
    return signer;
  };
  return { verifyBundle, seen };
}

// Registry ECDSA key + signatures, generated once per test run.
const REGISTRY_KEY = generateKeyPairSync("ec", { namedCurve: "P-256" });
const REGISTRY_KEYS = [
  {
    keyid: "SHA256:test",
    key: REGISTRY_KEY.publicKey.export({ format: "der", type: "spki" }).toString("base64"),
  },
];
function signPackages(world) {
  world.registryKeys ??= REGISTRY_KEYS;
  for (const [name, pkg] of Object.entries(world.packages)) {
    if (pkg.signatures) continue;
    const sig = cryptoSign(
      "sha256",
      Buffer.from(`${name}@${VERSION}:${pkg.integrity}`),
      REGISTRY_KEY.privateKey,
    );
    pkg.signatures = [{ keyid: "SHA256:test", sig: sig.toString("base64") }];
  }
}

async function run(tweak, options = {}, extra = {}) {
  const world = makeWorld(tweak);
  signPackages(world);
  extra.afterBuild?.(world);
  const { fetchImpl, calls } = makeFetch(world);
  const verifier = fakeVerifier(world);
  const http = createHttpClient({ fetchImpl, retries: extra.retries ?? 1, sleep: async () => {} });
  const report = await verifyReleaseDelivery(
    { version: VERSION, releaseRunId: RELEASE_RUN, installerRunId: INSTALLER_RUN, ...options },
    {
      http,
      verifyBundle: "verifyBundle" in extra ? extra.verifyBundle : verifier.verifyBundle,
      tufCachePath: "/nonexistent-test-tuf",
      control: { commit: "c0ffee", dirty: false, provenanceVerifier: "sigstore@test" },
      now: () => Date.parse("2026-11-06T10:00:00Z"),
    },
  );
  return { report, calls, world, verifier };
}

function check(report, section, id) {
  return report.sections[section].checks.find((candidate) => candidate.id === id);
}

// #4701: release.yml dispatched at the tag ref (control = source): the OIDC trigger is workflow_dispatch.
function tagDispatch(w) {
  w.releaseRun.event = "workflow_dispatch";
  w.statementTweak = (name, statement) => {
    statement.predicate.buildDefinition.internalParameters.github.event_name = "workflow_dispatch";
  };
  w.signerTweak = (name, signer) => {
    signer.oids[FULCIO_OIDS.buildTrigger] = "workflow_dispatch";
  };
}

const FINALIZER_RUN = 42182000000;
const CONTROL = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
function withFinalizer(w) {
  w.releaseRun.conclusion = "failure";
  const smoke = w.releaseJobs.find((j) => j.name.startsWith("smoke-clean-room / "));
  smoke.conclusion = "failure";
  smoke.steps[0].conclusion = "failure";
  w.finalizeRun = {
    ...w.releaseRun,
    id: FINALIZER_RUN,
    event: "workflow_dispatch",
    head_branch: "main",
    head_sha: CONTROL,
    conclusion: "success",
    display_title: `Release ${TAG} (finalize only)`,
  };
  w.finalizeJobs = releaseJobs().map((j) => ({ ...j, id: j.id + 10000 }));
  const active = [
    "Resolve and verify release source",
    "Verify source commit required CI",
    "Admit owner-Mac Darwin artifacts",
  ];
  for (const j of w.finalizeJobs)
    if (!active.includes(j.name) && !j.name.startsWith("smoke-clean-room / ")) {
      j.conclusion = "skipped";
      j.steps = [];
    }
  const preflight = w.finalizeJobs.find((j) => j.name === "Provenance downgrade preflight");
  preflight.conclusion = "success";
  preflight.steps = [step("Provenance downgrade preflight", "skipped")];
  // Actions skips this job before expanding its matrix.
  const build = w.finalizeJobs.find(
    (j) => j.name.startsWith("Build ") && !j.name.includes("npm package"),
  );
  w.finalizeJobs = w.finalizeJobs.filter(
    (j) => !j.name.startsWith("Build ") || j.name.includes("npm package"),
  );
  w.finalizeJobs.push({ ...build, name: "Build ${{ matrix.settings.target }}" });
  const makeJob = (id, name, names) => ({
    id,
    name,
    status: "completed",
    conclusion: "success",
    run_attempt: 1,
    steps: names.map((n) => step(n)),
  });
  w.finalizeJobs.push(
    makeJob(12000, "Finalize published release", [
      "Finalization gate (all packages present-verified, build assets complete)",
      "Verify npm provenance expectations",
      "Promote channel dist-tag (all packages verified)",
      "Sweep stale 'next' and 'release-pending' dist-tags",
    ]),
    makeJob(12001, "Finalize MD/WASM digest asset", [
      "Verify published @takazudo/zfb-md-wasm and upload digest asset",
    ]),
  );
  w.logs[w.finalizeJobs[0].id] =
    `Resolved source ref: ${TAG} (release ${TAG}) [finalize only]\nVerified source ${COMMIT} (tree ${CONTROL}) for ${TAG} | control ${CONTROL} | ${REPO}/.github/workflows/release.yml@refs/heads/main`;
  const finalSmoke = w.finalizeJobs.find((j) => j.name.startsWith("smoke-clean-room / "));
  w.logs[finalSmoke.id] =
    CLEAN_ROOM_LOG.replace(
      `reusable-smoke-clean-room.yml@refs/tags/${TAG} (${COMMIT})`,
      `reusable-smoke-clean-room.yml@refs/heads/main (${CONTROL})`,
    ) +
    `\nexpected_source: ${COMMIT}\nClean-room source: ${COMMIT}; version: ${VERSION}; active npm carriers: 5\n[PASS] dist/index.html contains expected content (basic-blog)\n[PASS] dist/index.html lists the seed post (Hello, zfb)`;
}

const BOUND_DOCKERFILE = readFileSync(
  new URL("../../tests/smoke/node-free/Dockerfile", import.meta.url),
  "utf8",
);
const OTHER_SOURCE = "cccccccccccccccccccccccccccccccccccccccc";
const installerRecord = (source = COMMIT, digest = sha256(INSTALL_SH)) =>
  `2026-11-06T07:28:32.2400000Z #9 0.240 ${INSTALLER_BYTES_PROTOCOL} source=${source} path=install.sh sha256=${digest}`;
const BOUND_RUN_ECHO =
  '2026-11-06T07:28:32.0583830Z #9 [4/7] RUN set -eu;     if [ "$ZFB_SMOKE_MODE" = "released" ]; then         install_script="$(mktemp)";         curl -fsSL -o "$install_script" "https://raw.githubusercontent.com/Takazudo/zudo-front-builder/${ZFB_INSTALL_SOURCE_SHA}/install.sh";         install_digest="$(sha256sum "$install_script" | cut -d \' \' -f 1)";         echo "zfb-installer-bytes/v1 source=${ZFB_INSTALL_SOURCE_SHA} path=install.sh sha256=${install_digest}";         ZFB_VERSION="$ZFB_VERSION" sh "$install_script";     fi';

function withBoundInstaller(w, records = [installerRecord()]) {
  w.sourceFiles["tests/smoke/node-free/Dockerfile"] = BOUND_DOCKERFILE;
  w.logs[5000] = INSTALLER_LOG.split("\n")
    .flatMap((line) => (line.includes("RUN curl") ? [BOUND_RUN_ECHO, ...records] : [line]))
    .join("\n");
}

// What `gh workflow run node-free-smoke.yml --ref refs/tags/<tag> -f release_tag=<tag>`
// produces: a workflow_dispatch run whose head branch is the tag, at the tag commit.
function withDispatchedInstaller(w, records = [installerRecord()]) {
  Object.assign(w.installerRun, {
    event: "workflow_dispatch",
    head_branch: TAG,
    head_sha: COMMIT,
  });
  withBoundInstaller(w, records);
}

describe("dispatched installer smoke (release.yml installer-smoke-dispatch, #5015)", () => {
  it("verifies the original publisher run, --finalize-run-id and a dispatched installer", async () => {
    const { report, calls } = await run(
      (w) => {
        withFinalizer(w);
        withDispatchedInstaller(w);
      },
      { finalizeRunId: FINALIZER_RUN },
    );
    expect(check(report, "consumption", "installer-run").status).toBe(STATUS.VERIFIED);
    expect(check(report, "consumption", "installer-bytes").status).toBe(STATUS.VERIFIED);
    expect(report.verdict).toBe(STATUS.VERIFIED);
    expect(report.exitCode).toBe(EXIT.verified);
    expect(calls.every((c) => c.method === "GET")).toBe(true);
  });

  it("verifies a coordinator tag-dispatched release.yml run with a dispatched installer", async () => {
    const { report } = await run((w) => {
      tagDispatch(w);
      withDispatchedInstaller(w);
    });
    expect(report.release.deliveryPath).toBe("tag-dispatch");
    expect(check(report, "consumption", "installer-bytes").status).toBe(STATUS.VERIFIED);
    expect(report.verdict).toBe(STATUS.VERIFIED);
  });

  it("binds the dispatched run's installer record to the release source", async () => {
    const { report } = await run(
      (w) => {
        withFinalizer(w);
        withDispatchedInstaller(w);
      },
      { finalizeRunId: FINALIZER_RUN },
    );
    const bytes = check(report, "consumption", "installer-bytes");
    expect(bytes.status).toBe(STATUS.VERIFIED);
    expect(bytes.evidence.actualSha256).toBe(sha256(INSTALL_SH));
    const evidence = check(report, "consumption", "installer-evidence").evidence;
    expect(evidence.installerBytes).toBe("bound");
    expect(evidence.installScriptRef).toBe(COMMIT);
  });

  it("fails a dispatched run whose record names another source", async () => {
    const { report } = await run(
      (w) => {
        withFinalizer(w);
        withDispatchedInstaller(w, [installerRecord(OTHER_SOURCE)]);
      },
      { finalizeRunId: FINALIZER_RUN },
    );
    expect(check(report, "consumption", "installer-bytes").status).toBe(STATUS.FAILED);
    expect(report.exitCode).toBe(EXIT.failed);
  });

  it("fails a dispatched run with no installer record", async () => {
    const { report } = await run(
      (w) => {
        withFinalizer(w);
        withDispatchedInstaller(w, []);
      },
      { finalizeRunId: FINALIZER_RUN },
    );
    expect(report.exitCode).toBe(EXIT.failed);
  });

  it("fails a dispatched run at another commit than the tag", async () => {
    const { report } = await run(
      (w) => {
        withFinalizer(w);
        withDispatchedInstaller(w);
        w.installerRun.head_sha = CONTROL;
      },
      { finalizeRunId: FINALIZER_RUN },
    );
    expect(check(report, "consumption", "installer-run").reason).toContain("not the tag commit");
    expect(report.exitCode).toBe(EXIT.failed);
  });
});
