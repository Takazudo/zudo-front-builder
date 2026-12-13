#!/usr/bin/env node
// hosted-cli-identity.mjs — one authoritative identity for the three hosted
// CLI targets of a release (#5037).
//
// Hosted builds are not byte-reproducible. Once a release.yml run has put its
// archives on the Release (and possibly published some carriers), a rebuild
// must not replace them: the Release archives and the npm carriers would hold
// different `zfb` bytes. This helper decides, per hosted target, which bytes
// ARE the release, and every later step uses only that decision.
//
//   resolve       --version V --source-commit SHA --fresh DIR --out DIR
//                 [--tag vX.Y.Z] [--run-id ID] [--run-attempt N] [--repo owner/name]
//   verify-dir    --dir DIR [--version V --source-commit SHA]
//   place         --dir DIR --packages-root DIR [--css]
//   verify-release --identity FILE --tag vX.Y.Z [--repo owner/name]
//
// resolve, per target (read-only; no Release or registry write ever happens):
//   Release archive present → reuse those exact bytes. They are accepted only
//     with independent evidence that release.yml built them from this source:
//       - a `hosted-cli-originals` artifact of an earlier release.yml run whose
//         identity names this source and these archive bytes, or
//       - the archive's sha256 printed by a successful `Build <target>` job of a
//         release.yml run whose head is this source (its own immutable log), or
//       - an already published carrier, bound to the source commit, whose
//         `zfb`/`zfb.exe` equals the archive's binary.
//     The Release archive and its .sha256 alone never suffice.
//   Release archive missing, carrier published → the originals artifact whose
//     binary equals the carrier's supplies the archive; otherwise fail.
//   Nothing on the Release or the registry → this run's fresh build (normal
//     first publication).
//   CSS addon: the published carrier's, else the originals artifact's, else
//     (only for a carrier that was never published) this run's fresh build.
// Ambiguous, corrupt, conflicting or unverified input fails before any write,
// naming the target and the reason.
//
// Writes DIR/identity.json (zfb-hosted-cli-identity/v1), DIR/release/<the six
// archive/.sha256 files> and DIR/addons/<target>/zfb-css.node. release.yml
// uploads DIR as the `hosted-cli-originals` artifact (the evidence a later
// recovery reads) and identity.json as `hosted-cli-identity`.
//
// Exit 0 ok, 1 refused (problems printed as ::error::), 2 usage or read error.
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { execGh, isMain, parseJsonLines, repoFromEnv } from "./gh.mjs";
import {
  HOSTED_IDENTITY_SCHEMA,
  HOSTED_TARGETS,
  archiveName,
  canonicalChecksum,
  checksumName,
  identityProblems,
  parseChecksum,
  readHostedArchive,
  sha256,
} from "./hosted-cli-contract.mjs";
import { collectStates } from "./npm-package-state.mjs";
import { loadReceipts } from "./publish-receipts.mjs";
import { listReleaseAssets } from "./reconcile-release-assets.mjs";
import { policyForRelease } from "./source-publication-policy.mjs";

export const ORIGINALS_ARTIFACT = "hosted-cli-originals";
export const RELEASE_WORKFLOW_PATH = ".github/workflows/release.yml";
const TARGETS = Object.keys(HOSTED_TARGETS);

export class IdentityRefused extends Error {
  constructor(problems) {
    super(problems.join("\n"));
    this.problems = problems;
  }
}

const freshTemp = (prefix) => mkdtempSync(join(tmpdir(), prefix));

// ── output directory (also the shape of an originals artifact) ─────────────

/** Read DIR and re-verify every file against DIR/identity.json; throws on any mismatch. */
export function readIdentityDir(dir, { version, sourceCommit } = {}) {
  const path = join(dir, "identity.json");
  if (!existsSync(path)) throw new IdentityRefused([`${path} is missing`]);
  let identity;
  try {
    identity = JSON.parse(readFileSync(path, "utf8"));
  } catch (error) {
    throw new IdentityRefused([`${path} is not JSON: ${error.message}`]);
  }
  const problems = identityProblems(identity, { version, sourceCommit });
  if (problems.length) throw new IdentityRefused(problems);
  const files = {};
  for (const target of TARGETS) {
    const row = identity.targets[target];
    const read = (file) => (existsSync(file) ? readFileSync(file) : null);
    const archive = read(join(dir, "release", row.archive.name));
    const checksum = read(join(dir, "release", row.checksum.name));
    const addon = row.addon ? read(join(dir, "addons", target, "zfb-css.node")) : null;
    if (!archive || sha256(archive) !== row.archive.sha256)
      problems.push(`${target}: ${row.archive.name} is missing or differs from the identity`);
    if (!checksum || sha256(checksum) !== row.checksum.sha256)
      problems.push(`${target}: ${row.checksum.name} is missing or differs from the identity`);
    if (row.addon && (!addon || sha256(addon) !== row.addon.sha256))
      problems.push(`${target}: zfb-css.node is missing or differs from the identity`);
    if (archive && sha256(archive) === row.archive.sha256) {
      try {
        if (parseChecksum(checksum ?? "", row.archive.name) !== row.archive.sha256)
          problems.push(`${target}: ${row.checksum.name} does not state the archive digest`);
        if (sha256(readHostedArchive(archive, target)) !== row.binary.sha256)
          problems.push(`${target}: the archive's binary differs from the identity`);
      } catch (error) {
        problems.push(`${target}: ${error.message}`);
      }
    }
    files[target] = { archive, checksum, addon };
  }
  if (problems.length) throw new IdentityRefused(problems);
  return { identity, files };
}

export function writeIdentityDir(dir, identity, files) {
  mkdirSync(join(dir, "release"), { recursive: true });
  if (readdirSync(dir).some((name) => name !== "release"))
    throw new Error(`--out ${dir} must be empty`);
  for (const target of TARGETS) {
    const row = identity.targets[target];
    writeFileSync(join(dir, "release", row.archive.name), files[target].archive);
    writeFileSync(join(dir, "release", row.checksum.name), files[target].checksum);
    if (row.addon) {
      mkdirSync(join(dir, "addons", target), { recursive: true });
      writeFileSync(join(dir, "addons", target, "zfb-css.node"), files[target].addon);
    }
  }
  writeFileSync(join(dir, "identity.json"), `${JSON.stringify(identity, null, 2)}\n`);
}

// ── this run's fresh build outputs ─────────────────────────────────────────

/**
 * release.yml downloads archive-* (merged) into DIR/archives and binary-*
 * (one dir per artifact) into DIR/binaries. Returns per target what exists;
 * problems are kept per target and only matter when that target uses it.
 */
export function readFresh(dir, version) {
  const fresh = {};
  for (const target of TARGETS) {
    const spec = HOSTED_TARGETS[target];
    const entry = { archive: null, checksum: null, binary: null, addon: null, problems: [] };
    const read = (path) => (existsSync(path) ? readFileSync(path) : null);
    entry.archive = read(join(dir, "archives", archiveName(version, target)));
    entry.checksum = read(join(dir, "archives", checksumName(version, target)));
    const binDir = join(dir, "binaries", `binary-${target}`);
    entry.binary = read(join(binDir, spec.binary));
    entry.addon = read(join(binDir, "zfb-css.node"));
    if (!entry.archive || !entry.checksum) {
      entry.problems.push(`this run's ${archiveName(version, target)} or its .sha256 is missing`);
    } else {
      try {
        if (parseChecksum(entry.checksum, archiveName(version, target)) !== sha256(entry.archive))
          entry.problems.push(
            `this run's ${checksumName(version, target)} does not match its archive`,
          );
        const binary = readHostedArchive(entry.archive, target);
        if (!entry.binary || !binary.equals(entry.binary))
          entry.problems.push(
            `this run's archive binary differs from its binary-${target} artifact`,
          );
      } catch (error) {
        entry.problems.push(`this run's ${archiveName(version, target)}: ${error.message}`);
      }
    }
    fresh[target] = entry;
  }
  return fresh;
}

// ── evidence collectors (gh / registry, all read-only) ──────────────────────

/** Release assets for the six hosted names, downloaded and checked against the API digest. */
export function releaseEvidence({ tag, repo, version, gh }) {
  const assets = listReleaseAssets({ tag, repo, gh });
  const out = {};
  const problems = [];
  for (const target of TARGETS) {
    out[target] = {};
    for (const [kind, name] of [
      ["archive", archiveName(version, target)],
      ["checksum", checksumName(version, target)],
    ]) {
      const matches = assets.filter((asset) => asset.name === name);
      if (matches.length === 0) continue;
      if (matches.length > 1 || (matches[0].state ?? "uploaded") !== "uploaded") {
        problems.push(
          `${target}: Release asset ${name} is ambiguous (${matches.length} entries, state ${matches[0].state})`,
        );
        continue;
      }
      const dir = freshTemp("zfb-hosted-release-");
      try {
        gh(["release", "download", tag, "--repo", repo, "--pattern", name, "--dir", dir]);
        const bytes = readFileSync(join(dir, name));
        const api = /^sha256:([0-9a-f]{64})$/.exec(matches[0].digest ?? "")?.[1];
        if (api && api !== sha256(bytes)) {
          problems.push(`${target}: downloaded ${name} differs from the Release API digest`);
          continue;
        }
        out[target][kind] = bytes;
      } finally {
        rmSync(dir, { recursive: true, force: true });
      }
    }
  }
  return { assets: out, problems };
}

/**
 * Whether a release.yml run may vouch for this release's hosted bytes. It must
 * have run the trusted workflow for exactly this tag, not a dry run:
 *   - `release` event (publishing the Release) at the source commit;
 *   - a tag dispatch (release coordinator) from v<version> at the source commit;
 *   - a recovery dispatch from `main`, whose workflow is the reviewed control.
 * Any other branch could carry an edited release.yml that forges an identity.
 */
export function runBinding(run, { version, sourceCommit }) {
  const tag = `v${version}`;
  if (run?.path !== RELEASE_WORKFLOW_PATH) return `workflow ${run?.path}, not release.yml`;
  if (run.display_title !== `Release ${tag}`)
    return `run title "${run.display_title}" is not "Release ${tag}" (another tag, a dry run or finalize-only)`;
  if (run.event === "release" && run.head_sha === sourceCommit) return null;
  if (run.event === "workflow_dispatch" && run.head_branch === tag && run.head_sha === sourceCommit)
    return null;
  if (run.event === "workflow_dispatch" && run.head_branch === "main") return null;
  return `event ${run.event} on ${run.head_branch} at ${run.head_sha} is not a release, tag dispatch or main recovery run of ${tag}`;
}

/**
 * Every `hosted-cli-originals` artifact of a release.yml run bound to this
 * release (runBinding), each re-verified file by file. Artifacts of unbound
 * runs are ignored before anything is downloaded; a bound artifact that is
 * unreadable, corrupt or for another source/version is a problem (fail closed).
 */
export function originalsEvidence({ repo, version, sourceCommit, gh, log }) {
  const listing = parseJsonLines(
    gh([
      "api",
      "--paginate",
      `repos/${repo}/actions/artifacts?name=${ORIGINALS_ARTIFACT}&per_page=100`,
      "--jq",
      ".artifacts[] | {id, expired, run: .workflow_run.id, head_sha: .workflow_run.head_sha, head_branch: .workflow_run.head_branch}",
    ]),
  );
  const originals = [];
  const problems = [];
  for (const artifact of listing) {
    if (artifact.expired) {
      log(`  originals artifact ${artifact.id} (run ${artifact.run}) has expired; not evidence`);
      continue;
    }
    // Cheap pre-filter from the listing; the run record below is authoritative.
    if (artifact.head_sha !== sourceCommit && artifact.head_branch !== "main") continue;
    const run = JSON.parse(
      gh([
        "api",
        `repos/${repo}/actions/runs/${artifact.run}`,
        "--jq",
        "{id, path, head_sha, head_branch, event, display_title}",
      ]),
    );
    const unbound = runBinding(run, { version, sourceCommit });
    if (unbound) {
      log(`  originals artifact ${artifact.id} (run ${artifact.run}) ignored: ${unbound}`);
      continue;
    }
    const dir = freshTemp("zfb-hosted-originals-");
    try {
      gh([
        "run",
        "download",
        String(artifact.run),
        "--repo",
        repo,
        "--name",
        ORIGINALS_ARTIFACT,
        "--dir",
        dir,
      ]);
      let parsed;
      try {
        parsed = JSON.parse(readFileSync(join(dir, "identity.json"), "utf8"));
      } catch (error) {
        problems.push(
          `originals artifact ${artifact.id} (run ${artifact.run}): unreadable identity.json: ${error.message}`,
        );
        continue;
      }
      if (String(parsed?.run?.id) !== String(artifact.run)) {
        problems.push(
          `originals artifact ${artifact.id}: identity names run ${parsed?.run?.id}, artifact belongs to run ${artifact.run}`,
        );
        continue;
      }
      try {
        const { identity, files } = readIdentityDir(dir, { version, sourceCommit });
        originals.push({
          runId: String(artifact.run),
          artifactId: String(artifact.id),
          identity,
          files,
        });
      } catch (error) {
        problems.push(
          `originals artifact ${artifact.id} (run ${artifact.run}) is corrupt: ${error.message.replace(/\n/g, "; ")}`,
        );
      }
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  }
  return { originals, problems };
}

/**
 * Whether the SOURCE's @takazudo/zfb exports ./css: the same rule pack uses to
 * place zfb-css.node in the carriers. Read as data from the source commit;
 * unreadable is an error (fail closed).
 */
export function sourceExportsCss({ repo, sourceCommit, gh = execGh }) {
  const reply = JSON.parse(
    gh(["api", `repos/${repo}/contents/packages/zfb/package.json?ref=${sourceCommit}`]),
  );
  if (reply?.encoding !== "base64" || typeof reply.content !== "string")
    throw new Error(`packages/zfb/package.json at ${sourceCommit} is not a readable file`);
  const pkg = JSON.parse(Buffer.from(reply.content, "base64").toString("utf8"));
  return Boolean(pkg.publishConfig?.exports?.["./css"]);
}

/** Strip ANSI escapes and BOM; return the `<sha256>  <name>` digests a build job printed. */
export function digestsInLog(text, name) {
  const found = new Set();
  for (const raw of String(text).replace(/^﻿/, "").split(/\r?\n/)) {
    // eslint-disable-next-line no-control-regex
    const line = raw.replace(/\u001b\[[0-9;]*m/g, "");
    const match = /^\d{4}-\d\d-\d\dT[\d:.]+Z ([0-9a-f]{64}) {2}(\S+)$/.exec(line);
    if (match && match[2] === name) found.add(match[1]);
  }
  return [...found];
}

function jobLog(gh, repo, jobId) {
  const path = `repos/${repo}/actions/jobs/${jobId}/logs`;
  try {
    return gh(["api", "--allow-escape-sequences", path]);
  } catch (error) {
    // gh < 2.97 has no such flag and prints the raw log anyway.
    if (/unknown flag/i.test(error.stderr ?? error.message)) return gh(["api", path]);
    throw error;
  }
}

/** The commits a job's actions/checkout steps checked out, from its log. */
export function checkoutsInLog(text) {
  // Every `git checkout --progress --force` line counts, echoed command or not.
  // Its target is returned verbatim: anything but a bare 40-hex SHA (a branch,
  // tag or `-B` form) can never equal the source and so fails the proof.
  const found = new Set();
  for (const raw of String(text)
    .replace(/^\uFEFF/, "")
    .split(/\r?\n/)) {
    // eslint-disable-next-line no-control-regex
    const line = raw.replace(/\u001b\[[0-9;]*m/g, "");
    const match = /\bgit(?:\.exe)?"?\s+checkout\s+--progress\s+--force\s+(.*?)\s*$/.exec(line);
    if (match) found.add(/^[0-9a-f]{40}$/.test(match[1]) ? match[1] : `unproven:${match[1]}`);
  }
  return [...found];
}

/**
 * Archive digests printed by successful `Build <target>` jobs of release.yml
 * runs bound to this release (runBinding): the release event or a tag
 * dispatch at the source commit, or a recovery dispatch from main, which runs
 * main's workflow but checks the source out for its builds. Each job's own log
 * must show that every checkout was the source commit; a log that cannot prove
 * it is not evidence. Logs are immutable and bound to run/job ids.
 */
export function buildLogEvidence({ repo, version, sourceCommit, gh, log }) {
  const listRuns = (query) =>
    parseJsonLines(
      gh([
        "api",
        "--paginate",
        `repos/${repo}/actions/workflows/release.yml/runs?${query}&per_page=100`,
        "--jq",
        ".workflow_runs[] | {id, run_attempt, path, head_sha, head_branch, event, display_title}",
      ]),
    );
  const byId = new Map();
  for (const run of [
    ...listRuns(`head_sha=${sourceCommit}`),
    ...listRuns("event=workflow_dispatch&branch=main"),
  ]) {
    if (byId.has(String(run.id))) continue;
    const unbound = runBinding(run, { version, sourceCommit });
    if (unbound) continue;
    byId.set(String(run.id), run);
  }
  const out = Object.fromEntries(TARGETS.map((target) => [target, []]));
  const seenJobs = new Set();
  for (const run of byId.values()) {
    for (let attempt = 1; attempt <= Number(run.run_attempt ?? 1); attempt++) {
      const jobs = parseJsonLines(
        gh([
          "api",
          "--paginate",
          `repos/${repo}/actions/runs/${run.id}/attempts/${attempt}/jobs?per_page=100`,
          "--jq",
          ".jobs[] | {id, name, conclusion}",
        ]),
      );
      for (const job of jobs) {
        const target = TARGETS.find((t) => job.name === `Build ${t}`);
        if (!target || job.conclusion !== "success" || seenJobs.has(job.id)) continue;
        seenJobs.add(job.id);
        let text;
        try {
          text = jobLog(gh, repo, job.id);
        } catch (error) {
          log(
            `  build log of job ${job.id} (run ${run.id}) unavailable: ${error.message.split("\n")[0]}`,
          );
          continue;
        }
        const checkouts = checkoutsInLog(text);
        if (checkouts.length === 0 || checkouts.some((sha) => sha !== sourceCommit)) {
          log(
            `  build log of job ${job.id} (run ${run.id}) does not prove a checkout of ${sourceCommit} (checked out: ${checkouts.join(", ") || "none"}); not evidence`,
          );
          continue;
        }
        for (const digest of digestsInLog(text, archiveName(version, target))) {
          out[target].push({
            runId: String(run.id),
            attempt,
            jobId: String(job.id),
            sha256: digest,
          });
        }
      }
    }
  }
  return out;
}

/** The three hosted carriers' registry state, bound to the source commit, with payloads. */
export async function registryEvidence({
  version,
  sourceCommit,
  targets = TARGETS,
  collect = collectStates,
  ...rest
}) {
  const out = Object.fromEntries(TARGETS.map((target) => [target, { state: "absent" }]));
  if (!targets.length) return out;
  const report = await collect({
    version,
    sourceCommit,
    packages: targets.map((target) => HOSTED_TARGETS[target].name),
    keepFiles: true,
    ...rest,
  });
  for (const target of targets) {
    out[target] = report.packages.find((p) => p.name === HOSTED_TARGETS[target].name);
  }
  return out;
}

// ── the decision (pure) ─────────────────────────────────────────────────────

function carrierPayload(result, target) {
  const binary = result.files?.get(HOSTED_TARGETS[target].binary)?.data;
  const addon = result.files?.get("zfb-css.node")?.data ?? null;
  return { binary: binary ? Buffer.from(binary) : null, addon: addon ? Buffer.from(addon) : null };
}

/**
 * Decide one target. evidence = { release: {archive?, checksum?}, registry:
 * state result (+files), originals: [{runId, artifactId, identity, files}],
 * logs: [{runId, jobId, sha256}], fresh: readFresh() entry }.
 * Returns { row, files } or { problems }.
 */
export function decideTarget(target, version, evidence) {
  const spec = HOSTED_TARGETS[target];
  const aName = archiveName(version, target);
  const cName = checksumName(version, target);
  const problems = [];
  const { release = {}, registry, originals = [], logs = [], fresh, hasCss } = evidence;
  if (typeof hasCss !== "boolean") throw new Error("decideTarget needs the source's hasCss");
  const state = registry?.state ?? "absent";
  if (!["absent", "present-verified"].includes(state)) {
    return {
      problems: [
        `${target}: carrier ${spec.name}@${version} is ${state}${registry?.detail || registry?.error ? ` (${registry.detail ?? registry.error})` : ""}; its bytes cannot anchor or be checked against an identity`,
      ],
    };
  }
  let carrier = null;
  if (state === "present-verified") {
    carrier = carrierPayload(registry, target);
    if (!carrier.binary)
      return { problems: [`${target}: published carrier has no ${spec.binary}`] };
  }
  const originalFor = (predicate) =>
    originals
      .map((o) => ({ o, row: o.identity.targets[target], files: o.files[target] }))
      .filter(predicate);

  let archive = null;
  let checksum = null;
  let archiveSource = null;
  let checksumSource = null;
  const recorded = [];

  if (release.archive) {
    archive = release.archive;
    archiveSource = "release";
    let binary;
    try {
      binary = readHostedArchive(archive, target);
    } catch (error) {
      return { problems: [`${target}: Release ${aName} is corrupt: ${error.message}`] };
    }
    if (release.checksum) {
      try {
        if (parseChecksum(release.checksum, aName) !== sha256(archive))
          problems.push(
            `${target}: Release ${cName} states a digest other than the Release archive's`,
          );
      } catch (error) {
        problems.push(`${target}: Release ${cName} ${error.message}`);
      }
      checksum = release.checksum;
      checksumSource = "release";
    }
    if (carrier) {
      if (!carrier.binary.equals(binary)) {
        problems.push(
          `${target}: published ${spec.name}@${version} holds ${spec.binary} ${sha256(carrier.binary)}, the Release archive holds ${sha256(binary)}; they have diverged`,
        );
      } else
        recorded.push({ kind: "registry-carrier", package: spec.name, method: registry.method });
    }
    for (const { o } of originalFor(({ row }) => row.archive.sha256 === sha256(archive))) {
      recorded.push({ kind: "original-artifact", run_id: o.runId, artifact_id: o.artifactId });
    }
    for (const entry of logs.filter((e) => e.sha256 === sha256(archive))) {
      recorded.push({ kind: "build-log", run_id: entry.runId, job_id: entry.jobId });
    }
    if (!recorded.length && !problems.length) {
      problems.push(
        `${target}: Release ${aName} (${sha256(archive)}) has no independent evidence — no originals artifact, no build-job log digest and no published carrier ties it to a release.yml build of this source`,
      );
    }
  } else if (release.checksum || carrier) {
    // Something original exists without its archive: only an originals
    // artifact can supply the exact bytes.
    let want = null;
    if (release.checksum) {
      try {
        want = parseChecksum(release.checksum, aName);
      } catch (error) {
        return { problems: [`${target}: Release ${cName} ${error.message}`] };
      }
    }
    const candidates = originalFor(
      ({ row, files }) =>
        (!want || (row.archive.sha256 === want && files.checksum.equals(release.checksum))) &&
        (!carrier || row.binary.sha256 === sha256(carrier.binary)),
    );
    const archives = new Set(candidates.map(({ row }) => row.archive.sha256));
    if (archives.size !== 1) {
      return {
        problems: [
          `${target}: ${release.checksum ? `Release has ${cName} but not ${aName}` : `${spec.name}@${version} is published but ${aName} is not on the Release`}; ${archives.size ? "originals artifacts disagree" : "no originals artifact holds matching bytes"}`,
        ],
      };
    }
    const chosen = candidates[0];
    archive = chosen.files.archive;
    checksum = chosen.files.checksum;
    archiveSource = "original-artifact";
    checksumSource = release.checksum ? "release" : "original-artifact";
    for (const { o } of candidates)
      recorded.push({ kind: "original-artifact", run_id: o.runId, artifact_id: o.artifactId });
    if (carrier)
      recorded.push({ kind: "registry-carrier", package: spec.name, method: registry.method });
  } else {
    if (fresh.problems.length) return { problems: fresh.problems.map((p) => `${target}: ${p}`) };
    archive = fresh.archive;
    checksum = fresh.checksum;
    archiveSource = "this-run";
    checksumSource = "this-run";
    recorded.push({ kind: "this-run" });
  }
  if (problems.length) return { problems };

  const binary = readHostedArchive(archive, target);
  if (!checksum) {
    checksum = canonicalChecksum(version, target, sha256(archive));
    checksumSource = "generated";
  }
  // Addon: only when the source exports ./css (pack places it only then).
  // The published carrier's, else the original run's, else this run's (only
  // for a carrier nobody has published yet).
  let addon = null;
  let addonSource = null;
  if (!hasCss) {
    // An older layout ships no addon, whatever the build produced.
  } else if (carrier) {
    addon = carrier.addon;
    addonSource = addon ? "registry" : null;
    const published = addon ? sha256(addon) : null;
    for (const { row } of originalFor(({ row }) => row.archive.sha256 === sha256(archive))) {
      if ((row.addon?.sha256 ?? null) !== published) {
        return {
          problems: [
            `${target}: the originals artifact's CSS addon differs from the published carrier's`,
          ],
        };
      }
    }
  } else {
    const fromOriginal = originalFor(
      ({ row }) => row.archive.sha256 === sha256(archive) && row.addon,
    );
    const addons = new Set(fromOriginal.map(({ row }) => row.addon.sha256));
    if (addons.size > 1)
      return { problems: [`${target}: originals artifacts name different CSS addons`] };
    if (fromOriginal.length) {
      addon = fromOriginal[0].files.addon;
      addonSource = "original-artifact";
    } else if (fresh?.addon) {
      addon = fresh.addon;
      addonSource = "this-run";
    }
  }
  // pack places zfb-css.node whenever the source exports ./css; refuse now,
  // before release-assets writes anything, rather than at pack.
  if (hasCss && !addon) {
    return {
      problems: [
        `${target}: the source exports ./css but no CSS addon is available (${carrier ? `published ${spec.name}@${version} has no zfb-css.node` : "neither an originals artifact nor this run's build supplies zfb-css.node"})`,
      ],
    };
  }
  const row = {
    platform: spec.dir,
    package: spec.name,
    state: archiveSource === "this-run" ? "first-publication" : "reuse-original",
    carrier: carrier ? "present-verified" : "absent",
    archive: { name: aName, sha256: sha256(archive), source: archiveSource },
    checksum: { name: cName, sha256: sha256(checksum), source: checksumSource },
    binary: { name: spec.binary, sha256: sha256(binary) },
    addon: addon ? { sha256: sha256(addon), source: addonSource } : null,
    evidence: recorded,
  };
  return { row, files: { archive, checksum, addon } };
}

/**
 * Whole resolution. deps = { gh, collect (registry), log }; tag null = a
 * tag-less dry run (no Release, nothing published: fresh bytes only).
 */
export async function resolveIdentity({
  version,
  sourceCommit,
  tag,
  repo,
  freshDir,
  hasCss,
  activePackages,
  run = null,
  gh = execGh,
  registryOptions = {},
  log = () => {},
}) {
  if (!Array.isArray(activePackages))
    throw new Error("resolveIdentity needs the source policy's active package names");
  const active = new Set(activePackages);
  const activeTargets = TARGETS.filter((t) => active.has(HOSTED_TARGETS[t].name));
  const fresh = readFresh(freshDir, version);
  const problems = [];
  let release = Object.fromEntries(TARGETS.map((t) => [t, {}]));
  let registry = Object.fromEntries(TARGETS.map((t) => [t, { state: "absent" }]));
  let originals = [];
  let logs = Object.fromEntries(TARGETS.map((t) => [t, []]));
  if (tag) {
    const releaseRead = releaseEvidence({ tag, repo, version, gh });
    release = releaseRead.assets;
    problems.push(...releaseRead.problems);
    registry = await registryEvidence({
      version,
      sourceCommit,
      targets: activeTargets,
      // npm can hold an accepted carrier in processing; receipts keep that
      // from reading as absent (#4716).
      receiptsLoader: () => loadReceipts({ tag, repo, gh }),
      ...registryOptions,
    });
    const anyOriginal = TARGETS.some(
      (t) => release[t].archive || release[t].checksum || registry[t]?.state !== "absent",
    );
    if (anyOriginal) {
      const found = originalsEvidence({ repo, version, sourceCommit, gh, log });
      originals = found.originals;
      problems.push(...found.problems);
      if (TARGETS.some((t) => release[t].archive))
        logs = buildLogEvidence({ repo, version, sourceCommit, gh, log });
    }
  }
  const targets = {};
  const files = {};
  for (const target of TARGETS) {
    if (!active.has(HOSTED_TARGETS[target].name)) {
      const pair = suspendedTarget(target, version, release[target], fresh[target], {
        allowFresh: true,
      });
      if (pair.problems) problems.push(...pair.problems);
      else {
        targets[target] = pair.row;
        files[target] = pair.files;
      }
      continue;
    }
    const decided = decideTarget(target, version, {
      release: release[target],
      registry: registry[target],
      originals,
      logs: logs[target],
      fresh: fresh[target],
      hasCss,
    });
    if (decided.problems) problems.push(...decided.problems);
    else {
      targets[target] = decided.row;
      files[target] = decided.files;
    }
  }
  if (problems.length) throw new IdentityRefused(problems);
  const identity = {
    schema: HOSTED_IDENTITY_SCHEMA,
    version,
    source_commit: sourceCommit,
    tag: tag ?? null,
    run,
    targets,
  };
  return { identity, files };
}

/**
 * A target the source policy suspends (v7.0.0 style): never packed, published
 * or promoted, so no carrier depends on it and only a consistent Release pair
 * is required. Without an archive on the Release, recovery takes this run's
 * build (allowFresh); finalization never builds and refuses. Returns
 * { row, files } or { problems }.
 */
export function suspendedTarget(target, version, release = {}, fresh, { allowFresh }) {
  const spec = HOSTED_TARGETS[target];
  const aName = archiveName(version, target);
  const cName = checksumName(version, target);
  const row = (archive, checksum, binary, archiveSource, checksumSource, evidence) => ({
    row: {
      platform: spec.dir,
      package: spec.name,
      state: archiveSource === "this-run" ? "first-publication" : "not-published",
      carrier: "suspended",
      archive: { name: aName, sha256: sha256(archive), source: archiveSource },
      checksum: { name: cName, sha256: sha256(checksum), source: checksumSource },
      binary: { name: spec.binary, sha256: sha256(binary) },
      addon: null,
      evidence,
    },
    files: { archive, checksum, addon: null },
  });
  const statesArchive = (checksum, archive) => parseChecksum(checksum, aName) === sha256(archive);
  if (release.archive) {
    let binary;
    try {
      binary = readHostedArchive(release.archive, target);
      if (release.checksum && !statesArchive(release.checksum, release.archive))
        return {
          problems: [
            `${target}: Release ${cName} states a digest other than the Release archive's`,
          ],
        };
    } catch (error) {
      return { problems: [`${target}: Release ${aName}/${cName}: ${error.message}`] };
    }
    if (!release.checksum && !allowFresh)
      return { problems: [`${target}: Release ${cName} is missing`] };
    const checksum =
      release.checksum ?? canonicalChecksum(version, target, sha256(release.archive));
    return row(
      release.archive,
      checksum,
      binary,
      "release",
      release.checksum ? "release" : "generated",
      [{ kind: "release-pair", reason: "suspended by the source publication policy" }],
    );
  }
  if (!allowFresh) return { problems: [`${target}: Release ${aName} is missing`] };
  if (!fresh || fresh.problems.length)
    return { problems: (fresh?.problems ?? ["no build"]).map((p) => `${target}: ${p}`) };
  try {
    if (release.checksum && !statesArchive(release.checksum, fresh.archive))
      return {
        problems: [
          `${target}: Release has ${cName} but not ${aName}, and it does not state this run's archive`,
        ],
      };
  } catch (error) {
    return { problems: [`${target}: Release ${cName} ${error.message}`] };
  }
  return row(
    fresh.archive,
    release.checksum ?? fresh.checksum,
    fresh.binary,
    "this-run",
    release.checksum ? "release" : "this-run",
    [{ kind: "this-run" }],
  );
}

/**
 * Finalization (#5037): nothing is built and every carrier is already
 * published, so the identity is the Release archive confirmed by the
 * published carrier (registry results must carry `files`, collectStates
 * keepFiles). A carrier that differs from the Release archive, a missing or
 * corrupt archive, or a conflicting .sha256 is refused. Returns { identity }
 * or { problems }.
 */
export function finalizeIdentity({
  tag,
  repo,
  version,
  sourceCommit,
  registry,
  activePackages,
  hasCss,
  gh = execGh,
}) {
  const active = new Set(activePackages);
  const problems = [];
  const releaseRead = releaseEvidence({ tag, repo, version, gh });
  problems.push(...releaseRead.problems);
  const noBuild = {
    problems: ["finalization never builds; a missing hosted original is a recovery case"],
  };
  const targets = {};
  for (const target of TARGETS) {
    if (!active.has(HOSTED_TARGETS[target].name)) {
      // Suspended by the source policy (v7.0.0 style): never packed, published
      // or promoted, so no carrier depends on it. Only the Release pair is checked.
      const pair = suspendedTarget(target, version, releaseRead.assets[target], null, {
        allowFresh: false,
      });
      if (pair.problems) problems.push(...pair.problems);
      else targets[target] = pair.row;
      continue;
    }
    const result = registry.find((p) => p.name === HOSTED_TARGETS[target].name);
    if (result?.state !== "present-verified") {
      problems.push(
        `${target}: ${HOSTED_TARGETS[target].name}@${version} is ${result?.state ?? "not inspected"}`,
      );
      continue;
    }
    const decided = decideTarget(target, version, {
      release: releaseRead.assets[target],
      registry: result,
      fresh: noBuild,
      hasCss,
    });
    if (decided.problems) problems.push(...decided.problems);
    else targets[target] = decided.row;
  }
  if (problems.length) return { problems };
  return {
    identity: {
      schema: HOSTED_IDENTITY_SCHEMA,
      version,
      source_commit: sourceCommit,
      tag,
      run: null,
      targets,
    },
  };
}

// ── consumers ───────────────────────────────────────────────────────────────

/**
 * Place each carrier's binary (extracted from the identity archive, never a
 * separate build output) and addon into the package tree. Unix 0755.
 */
export function placeCarriers({ dir, packagesRoot, css }) {
  const { identity, files } = readIdentityDir(dir);
  const placed = [];
  for (const target of Object.keys(HOSTED_TARGETS)) {
    const spec = HOSTED_TARGETS[target];
    const row = identity.targets[target];
    // Suspended by the source policy: pack never includes it.
    if (row.carrier === "suspended") {
      placed.push(`${spec.dir}: suspended, not placed`);
      continue;
    }
    const destDir = join(packagesRoot, spec.dir);
    if (!existsSync(join(destDir, "package.json")))
      throw new IdentityRefused([`${spec.dir}/package.json is missing from the package tree`]);
    const binaryPath = join(destDir, spec.binary);
    writeFileSync(binaryPath, readHostedArchive(files[target].archive, target));
    if (spec.ext === "tar.gz") chmodSync(binaryPath, 0o755);
    if (css) {
      if (!row.addon)
        throw new IdentityRefused([
          `${target}: the source exports ./css but the identity has no CSS addon`,
        ]);
      writeFileSync(join(destDir, "zfb-css.node"), files[target].addon);
      chmodSync(join(destDir, "zfb-css.node"), 0o644);
    }
    placed.push(`${spec.dir}/${spec.binary} ${row.binary.sha256} (${row.state})`);
  }
  return placed;
}

/** Read-only: the six hosted Release assets must equal the identity's bytes. */
export function verifyRelease({ identity, tag, repo, gh = execGh }) {
  const assets = listReleaseAssets({ tag, repo, gh });
  const problems = [];
  for (const target of TARGETS) {
    for (const kind of ["archive", "checksum"]) {
      const { name, sha256: want } = identity.targets[target][kind];
      const matches = assets.filter((asset) => asset.name === name);
      if (matches.length !== 1) {
        problems.push(`${name}: expected one Release asset, found ${matches.length}`);
        continue;
      }
      let got = /^sha256:([0-9a-f]{64})$/.exec(matches[0].digest ?? "")?.[1];
      if (!got) {
        const dir = freshTemp("zfb-hosted-verify-");
        try {
          gh(["release", "download", tag, "--repo", repo, "--pattern", name, "--dir", dir]);
          got = sha256(readFileSync(join(dir, name)));
        } finally {
          rmSync(dir, { recursive: true, force: true });
        }
      }
      if (got !== want)
        problems.push(`${name}: Release sha256 ${got} differs from the hosted identity ${want}`);
    }
  }
  return problems;
}

// ── CLI ─────────────────────────────────────────────────────────────────────

const FLAGS = {
  resolve: [
    "--version",
    "--source-commit",
    "--fresh",
    "--out",
    "--tag",
    "--run-id",
    "--run-attempt",
    "--repo",
  ],
  "verify-dir": ["--dir", "--version", "--source-commit"],
  place: ["--dir", "--packages-root"],
  "verify-release": ["--identity", "--tag", "--repo"],
};

export function parseArgs(argv) {
  const [command, ...rest] = argv;
  if (!FLAGS[command]) return null;
  const opts = { command, css: false };
  for (let i = 0; i < rest.length; i++) {
    const arg = rest[i];
    if (command === "place" && arg === "--css") opts.css = true;
    else if (FLAGS[command].includes(arg) && rest[i + 1] !== undefined) {
      opts[arg.slice(2).replace(/-([a-z])/g, (_, c) => c.toUpperCase())] = rest[++i];
    } else return null;
  }
  const sha = /^[0-9a-f]{40}$/;
  if (command === "resolve") {
    if (!opts.version || !sha.test(opts.sourceCommit ?? "") || !opts.fresh || !opts.out)
      return null;
    if (opts.tag && opts.tag !== `v${opts.version}`) return null;
  }
  if (command === "verify-dir" && !opts.dir) return null;
  if (command === "place" && (!opts.dir || !opts.packagesRoot)) return null;
  if (command === "verify-release" && (!opts.identity || !/^v\d/.test(opts.tag ?? ""))) return null;
  return opts;
}

export async function main(
  argv,
  { gh = execGh, env = process.env, registryOptions = {}, out = process.stdout } = {},
) {
  const opts = parseArgs(argv);
  if (!opts) {
    process.stderr.write(
      "usage: hosted-cli-identity.mjs resolve --version V --source-commit SHA --fresh DIR --out DIR [--tag vV] [--run-id ID] [--run-attempt N] [--repo R]\n" +
        "       hosted-cli-identity.mjs verify-dir --dir DIR [--version V --source-commit SHA]\n" +
        "       hosted-cli-identity.mjs place --dir DIR --packages-root DIR [--css]\n" +
        "       hosted-cli-identity.mjs verify-release --identity FILE --tag vV [--repo R]\n",
    );
    return 2;
  }
  const repo = opts.repo ?? repoFromEnv(env);
  const log = (line) => out.write(`${line}\n`);
  try {
    if (opts.command === "resolve") {
      const { identity, files } = await resolveIdentity({
        version: opts.version,
        sourceCommit: opts.sourceCommit,
        tag: opts.tag ?? null,
        repo,
        freshDir: opts.fresh,
        hasCss: sourceExportsCss({ repo, sourceCommit: opts.sourceCommit, gh }),
        activePackages: policyForRelease(opts.sourceCommit, { gh, repo }).names,
        run: opts.runId ? { id: opts.runId, attempt: Number(opts.runAttempt ?? 1) } : null,
        gh,
        registryOptions: { log: (line) => process.stderr.write(line), ...registryOptions },
        log,
      });
      writeIdentityDir(opts.out, identity, files);
      for (const [target, row] of Object.entries(identity.targets)) {
        log(
          `${target}: ${row.state}, archive ${row.archive.sha256} (${row.archive.source}), binary ${row.binary.sha256}, addon ${row.addon ? `${row.addon.sha256} (${row.addon.source})` : "none"}, carrier ${row.carrier}; evidence ${row.evidence.map((e) => e.kind).join("+")}`,
        );
      }
    } else if (opts.command === "verify-dir") {
      readIdentityDir(opts.dir, { version: opts.version, sourceCommit: opts.sourceCommit });
      log(`hosted identity directory ${opts.dir} verified`);
    } else if (opts.command === "place") {
      for (const line of placeCarriers({
        dir: opts.dir,
        packagesRoot: opts.packagesRoot,
        css: opts.css,
      }))
        log(`placed ${line}`);
    } else {
      const identity = JSON.parse(readFileSync(opts.identity, "utf8"));
      const shape = identityProblems(identity, { version: opts.tag.slice(1) });
      const problems = shape.length ? shape : verifyRelease({ identity, tag: opts.tag, repo, gh });
      if (problems.length) throw new IdentityRefused(problems);
      log(`Release ${opts.tag} hosted assets equal the hosted identity`);
    }
  } catch (error) {
    if (error instanceof IdentityRefused) {
      for (const problem of error.problems) out.write(`::error::${problem}\n`);
      return 1;
    }
    process.stderr.write(`hosted-cli-identity: ${error.message}\n`);
    return 2;
  }
  return 0;
}

if (isMain(import.meta.url)) {
  process.exitCode = await main(process.argv.slice(2));
}
