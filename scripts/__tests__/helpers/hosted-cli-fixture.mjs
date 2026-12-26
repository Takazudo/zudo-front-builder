// Offline fixtures for the hosted CLI identity (#5037): REAL archives (system
// `tar` / `zip`, the same tools and shapes release.yml uses), an in-memory
// GitHub transport (Release assets, Actions artifacts, runs, job logs) and an
// npm registry served over loopback HTTP. Nothing reaches GitHub or npm.
import { execFileSync } from "node:child_process";
import { crc32, gunzipSync, gzipSync } from "node:zlib";
import { createHash } from "node:crypto";
import {
  chmodSync,
  cpSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  HOSTED_TARGETS,
  archiveName,
  canonicalChecksum,
  checksumName,
} from "../../release/hosted-cli-contract.mjs";
import { tarArgs } from "../../win32-cli.mjs";

export const sha256 = (bytes) => createHash("sha256").update(bytes).digest("hex");
export const TARGETS = Object.keys(HOSTED_TARGETS);
export const REPO = "owner/zfb";

const roots = [];
export function scratch(prefix = "zfb-hosted-") {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  roots.push(dir);
  return dir;
}
export function cleanupScratch() {
  for (const dir of roots.splice(0)) rmSync(dir, { recursive: true, force: true });
}

/** Deterministic, distinguishable "binary" bytes for one build of one target. */
export function binaryBytes(build, target, size = 4096) {
  const seed = Buffer.from(`${build}:${target}:`);
  const out = Buffer.alloc(size);
  for (let i = 0; i < size; i++) out[i] = seed[i % seed.length] ^ ((i * 31) % 251);
  return out;
}

/** Uncompressed single-entry zip matching hosted-cli-contract's reader. */
function storeZip(name, data) {
  const nameBuf = Buffer.from(name, "latin1");
  const crc = crc32(data);
  const local = Buffer.alloc(30);
  local.writeUInt32LE(0x04034b50, 0);
  local.writeUInt16LE(20, 4);
  local.writeUInt32LE(crc, 14);
  local.writeUInt32LE(data.length, 18);
  local.writeUInt32LE(data.length, 22);
  local.writeUInt16LE(nameBuf.length, 26);
  const central = Buffer.alloc(46);
  central.writeUInt32LE(0x02014b50, 0);
  central.writeUInt16LE(20, 4);
  central.writeUInt16LE(20, 6);
  central.writeUInt32LE(crc, 16);
  central.writeUInt32LE(data.length, 20);
  central.writeUInt32LE(data.length, 24);
  central.writeUInt16LE(nameBuf.length, 28);
  const eocd = Buffer.alloc(22);
  eocd.writeUInt32LE(0x06054b50, 0);
  eocd.writeUInt16LE(1, 8);
  eocd.writeUInt16LE(1, 10);
  eocd.writeUInt32LE(46 + nameBuf.length, 12);
  eocd.writeUInt32LE(30 + nameBuf.length + data.length, 16);
  return Buffer.concat([local, nameBuf, data, central, nameBuf, eocd]);
}

/** A real archive, built exactly like release.yml's build job does. */
export function makeArchive(target, binary) {
  const spec = HOSTED_TARGETS[target];
  const dir = scratch("zfb-hosted-archive-");
  const bin = join(dir, "bin");
  mkdirSync(bin);
  writeFileSync(join(bin, spec.binary), binary);
  chmodSync(join(bin, spec.binary), 0o755);
  const out = join(dir, `archive.${spec.ext}`);
  if (spec.ext === "zip") {
    try {
      execFileSync("zip", ["-q", "-X", "-j", out, join(bin, spec.binary)]);
    } catch (error) {
      if (error.code !== "ENOENT") throw error;
      // Windows hosts often lack Info-ZIP; a store-method zip is enough for
      // the hosted-cli-contract reader (single entry, method 0 or 8).
      writeFileSync(out, storeZip(spec.binary, binary));
    }
  } else {
    execFileSync("tar", tarArgs(["-C", bin, "-czf", out, spec.binary]), {
      env: { ...process.env, COPYFILE_DISABLE: "1" },
    });
    // Windows filesystems have no Unix execute bit, so bsdtar/GNU tar record
    // 0666. The hosted-cli-contract reader requires the release.yml 0755 mode.
    if (process.platform === "win32") {
      writeFileSync(out, withUnixMode755(readFileSync(out)));
    }
  }
  return readFileSync(out);
}

/** Rewrite the single ustar member mode to 0755 and fix the header checksum. */
function withUnixMode755(gzBytes) {
  const tar = Buffer.from(gunzipSync(gzBytes));
  tar.write("0000755\0", 100, 8, "ascii");
  tar.fill(0x20, 148, 156);
  let sum = 0;
  for (let i = 0; i < 512; i++) sum += tar[i];
  tar.write(`${sum.toString(8).padStart(6, "0")}\0 `, 148, 8, "ascii");
  return gzipSync(tar);
}

/** One build of all three hosted targets: archive, checksum, binary and addon bytes. */
export function hostedBuild(version, build) {
  const out = {};
  for (const target of TARGETS) {
    const binary = binaryBytes(build, target);
    const archive = makeArchive(target, binary);
    out[target] = {
      binary,
      addon: Buffer.from(`css addon ${build} ${target}`),
      archive,
      checksum: canonicalChecksum(version, target, sha256(archive)),
    };
  }
  return out;
}

/** release.yml's fresh/ layout: archives/ (merged) and binaries/binary-<target>/. */
export function writeFresh(version, build) {
  const dir = scratch("zfb-hosted-fresh-");
  for (const target of TARGETS) {
    const spec = HOSTED_TARGETS[target];
    mkdirSync(join(dir, "archives"), { recursive: true });
    writeFileSync(join(dir, "archives", archiveName(version, target)), build[target].archive);
    writeFileSync(join(dir, "archives", checksumName(version, target)), build[target].checksum);
    const binDir = join(dir, "binaries", `binary-${target}`);
    mkdirSync(binDir, { recursive: true });
    writeFileSync(join(binDir, spec.binary), build[target].binary);
    writeFileSync(join(binDir, "zfb-css.node"), build[target].addon);
  }
  return dir;
}

/** The six hosted Release assets of one build, as { name: bytes }. */
export function releaseAssetsOf(version, build, targets = TARGETS) {
  const assets = {};
  for (const target of targets) {
    assets[archiveName(version, target)] = build[target].archive;
    assets[checksumName(version, target)] = build[target].checksum;
  }
  return assets;
}

/** A build job's log as the REST endpoint returns it (BOM, timestamps, ANSI command echo). */
export function buildJobLog(version, target, archive, checkout) {
  const name = archiveName(version, target);
  return [
    // actions/checkout's own command echo (Linux form; Windows quotes git.exe).
    ...(checkout
      ? [
          `2026-12-11T13:05:01.2669367Z [command]/usr/bin/git checkout --progress --force ${checkout}`,
        ]
      : []),
    '﻿2026-12-11T13:19:46.3361127Z ##[group]Run sha256sum "$ARCHIVE" | sed \'s|.*/||\' > "${ARCHIVE}.sha256"',
    '2026-12-11T13:19:46.3364260Z \u001b[36;1mecho "--- checksum file contents ---"\u001b[0m',
    "2026-12-11T13:19:46.7838605Z --- checksum file contents ---",
    `2026-12-11T13:19:46.7890444Z ${sha256(archive)}  ${name}`,
    "2026-12-11T13:19:46.8000000Z ##[endgroup]",
    "",
  ].join("\n");
}

/**
 * In-memory GitHub. state = {
 *   release: { name: bytes },           // hosted Release assets
 *   apiDigests: true | false,           // report Release asset digests
 *   digestOverride: { name: "sha256:…" },
 *   artifacts: [{ id, run, expired, dir }],  // hosted-cli-originals artifacts
 *   runs: { id: { path, head_sha, run_attempt, jobs: { attempt: [{id, name, conclusion, log}] } } },
 *   failLogs: bool,
 *   policyText: string | null,          // source policy blob (publish shell)
 * }
 * Returns { gh, calls, uploads }.
 */
export function fakeGitHub(state) {
  const calls = [];
  const uploads = [];
  const flag = (args, name) => args[args.indexOf(name) + 1];
  const gh = (args) => {
    calls.push(args);
    const [a0, a1] = args;
    if (a0 === "release" && a1 === "view") {
      return JSON.stringify({
        assets: Object.entries(state.release).map(([name, bytes]) => ({
          name,
          state: "uploaded",
          digest:
            state.digestOverride?.[name] ??
            (state.apiDigests === false ? null : `sha256:${sha256(bytes)}`),
        })),
      });
    }
    if (a0 === "release" && a1 === "download") {
      const name = flag(args, "--pattern");
      if (!(name in state.release))
        throw Object.assign(new Error(`no asset ${name}`), { stderr: "" });
      writeFileSync(join(flag(args, "--dir"), name), state.release[name]);
      return "";
    }
    if (a0 === "release" && a1 === "upload") {
      for (const path of args.slice(5)) {
        const name = path.split(/[/\\]/).at(-1);
        uploads.push(name);
        state.release[name] = readFileSync(path);
      }
      return "";
    }
    if (a0 === "run" && a1 === "download") {
      const artifact = state.artifacts.find((a) => String(a.run) === args[2]);
      cpSync(artifact.dir, flag(args, "--dir"), { recursive: true });
      return "";
    }
    if (a0 === "run" && a1 === "list") return "[]";
    if (a0 === "api") {
      const path = args.find((arg) => arg.startsWith("repos/"));
      if (path.includes("/contents/packages/zfb/package.json?ref=")) {
        const pkg = state.zfbPackage ?? {
          name: "@takazudo/zfb",
          publishConfig: { exports: { "./css": "./css.js" } },
        };
        return JSON.stringify({
          encoding: "base64",
          content: Buffer.from(JSON.stringify(pkg)).toString("base64"),
        });
      }
      if (path.includes("/actions/artifacts?name=hosted-cli-originals")) {
        return state.artifacts
          .map((a) =>
            JSON.stringify({
              id: a.id,
              expired: Boolean(a.expired),
              run: a.run,
              head_sha: state.runs[a.run]?.head_sha,
              head_branch: state.runs[a.run]?.head_branch,
            }),
          )
          .join("\n");
      }
      let m = /actions\/runs\/(\d+)$/.exec(path);
      if (m) {
        const run = state.runs[m[1]];
        const { path: wf, head_sha, head_branch, event, display_title } = run;
        return JSON.stringify({
          id: Number(m[1]),
          path: wf,
          head_sha,
          head_branch,
          event,
          display_title,
        });
      }
      m =
        /actions\/workflows\/release\.yml\/runs\?(?:head_sha=([0-9a-f]{40})|(event=workflow_dispatch&branch=main))/.exec(
          path,
        );
      if (m) {
        return Object.entries(state.runs)
          .filter(([, run]) =>
            m[1]
              ? run.head_sha === m[1]
              : run.event === "workflow_dispatch" && run.head_branch === "main",
          )
          .map(([id, run]) =>
            JSON.stringify({
              id: Number(id),
              run_attempt: run.run_attempt ?? 1,
              path: run.path,
              head_sha: run.head_sha,
              head_branch: run.head_branch,
              event: run.event,
              display_title: run.display_title,
            }),
          )
          .join("\n");
      }
      m = /actions\/runs\/(\d+)\/attempts\/(\d+)\/jobs/.exec(path);
      if (m) {
        return (state.runs[m[1]].jobs?.[m[2]] ?? [])
          .map(({ id, name, conclusion }) => JSON.stringify({ id, name, conclusion }))
          .join("\n");
      }
      m = /actions\/jobs\/(\d+)\/logs$/.exec(path);
      if (m) {
        if (state.failLogs)
          throw Object.assign(new Error("HTTP 410: logs expired"), { stderr: "HTTP 410" });
        for (const run of Object.values(state.runs)) {
          for (const jobs of Object.values(run.jobs ?? {})) {
            const job = jobs.find((j) => String(j.id) === m[1]);
            if (job) return job.log;
          }
        }
      }
      if (/actions\/runs\/\d+\/artifacts/.test(path)) return JSON.stringify({ artifacts: [] });
    }
    throw new Error(`fake gh: unexpected ${args.join(" ")}`);
  };
  return { gh, calls, uploads };
}

/** release.yml-style original run with successful build jobs whose logs print the archive digests. */
export function originalRun(
  version,
  sourceCommit,
  build,
  { id = "48784984779", attempts = 2, run = {}, checkout = sourceCommit } = {},
) {
  const jobs = {};
  for (let attempt = 1; attempt <= attempts; attempt++) {
    jobs[attempt] = TARGETS.map((target, index) => ({
      // A re-run copies the successful build jobs under new ids with the same log.
      id: Number(`${attempt}${index}${id.slice(-4)}`),
      name: `Build ${target}`,
      conclusion: "success",
      log: buildJobLog(version, target, build[target].archive, checkout),
    }));
    jobs[attempt].push({
      id: Number(`${attempt}9${id.slice(-4)}`),
      name: "publish",
      conclusion: "failure",
      log: "",
    });
  }
  return {
    [id]: {
      ...releaseRun(version, sourceCommit, run),
      run_attempt: attempts,
      jobs,
    },
  };
}

/** A run record bound to the release (event `release` at the source). */
export function releaseRun(version, sourceCommit, overrides = {}) {
  return {
    path: ".github/workflows/release.yml",
    head_sha: sourceCommit,
    head_branch: `v${version}`,
    event: "release",
    display_title: `Release v${version}`,
    ...overrides,
  };
}

/**
 * Fake npm registry. packages: { name: { version, gitHead, tarball: bytes } }.
 * Returns { request (in-process), start() → url, stop() }.
 */
export function fakeRegistry(packages) {
  const integrity = (bytes) => `sha512-${createHash("sha512").update(bytes).digest("base64")}`;
  let base = "http://registry.invalid";
  const respond = (url) => {
    const path = decodeURIComponent(new URL(url).pathname);
    const tarball = /^\/-\/tarballs\/(.+)$/.exec(path);
    if (tarball) {
      const entry = packages[tarball[1]];
      return entry
        ? { status: 200, body: entry.tarball }
        : { status: 404, body: Buffer.from("{}") };
    }
    const m = /^\/(@[^/]+\/[^/]+|[^/]+)\/([^/]+)$/.exec(path);
    const entry = m && packages[m[1]];
    if (!entry || entry.version !== m[2]) {
      return { status: 404, body: Buffer.from('{"error":"Not found"}') };
    }
    const record = {
      name: m[1],
      version: entry.version,
      gitHead: entry.gitHead,
      dist: { integrity: integrity(entry.tarball), tarball: `${base}/-/tarballs/${m[1]}` },
    };
    return { status: 200, body: Buffer.from(JSON.stringify(record)) };
  };
  let server = null;
  return {
    packages,
    request: async (url) => respond(url),
    async start() {
      server = createServer((req, res) => {
        const { status, body } = respond(`${base}${req.url}`);
        res.writeHead(status, { "content-type": "application/octet-stream" });
        res.end(body);
      });
      await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
      base = `http://127.0.0.1:${server.address().port}`;
      return base;
    },
    async stop() {
      if (server) await new Promise((resolve) => server.close(resolve));
    },
  };
}
