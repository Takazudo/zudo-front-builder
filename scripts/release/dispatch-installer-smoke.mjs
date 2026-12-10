#!/usr/bin/env node
// dispatch-installer-smoke.mjs — decision logic of release.yml's
// installer-smoke-dispatch job (#5015).
//
// node-free-smoke.yml's smoke-released job fires on a successful workflow_run
// whose head_branch starts with `v`. A finalize_only run dispatched from main
// has head_branch `main`, and a run created with GITHUB_TOKEN may not trigger
// workflow_run at all, so after a workflow_dispatch release nothing ran the
// installer smoke. This script makes sure exactly one usable installer run for
// the tag exists, reusing one or dispatching one.
//
//   node scripts/release/dispatch-installer-smoke.mjs
//        --version X.Y.Z --sha <40-hex release source> [--repo owner/name] [--json PATH]
//
// Reuse rule, keyed by tag + release source SHA (a run is only considered when
// it was dispatched (workflow_dispatch), its headBranch is the tag AND its
// headSha is the release source commit; a workflow_run installer takes the
// default branch's ref and SHA, so it can never match and is not considered):
//   - a run still in flight is reused only once its `Smoke released (install.sh)`
//     job exists and has not finished unsuccessfully. That job has no `needs`, so
//     its gate (the dispatch's release_tag input) is decided when the run's jobs
//     are created; a run with no jobs yet cannot prove the smoke will run (e.g. a
//     manual dispatch with a mistyped release_tag), so it is not reused;
//   - a completed run is reused only when that job itself succeeded: a green
//     workflow does not count, because the job can be skipped;
//   - anything else (skipped/failed job, other SHA, terminal failure) is never
//     reused: dispatch `node-free-smoke.yml --ref refs/tags/<tag> -f release_tag=<tag>`.
// The dispatch ref is the tag itself, so the run's checkout, and the
// zfb-installer-bytes/v1 record its image prints, bind the tag's commit; the
// new run's headSha must equal the tag commit or this script fails.
//
// Residual race: a workflow_run installer for the same Release run can start
// after the listing below (or after our dispatch), so two installer runs may
// exist concurrently. Both bind the same tag commit and both only read the
// published Release, so the duplicate is harmless; the verifier is handed the
// run ID recorded here.
//
// Exit codes: 0 run recorded, 1 refused/failed (reason printed), 2 usage error.
import { appendFileSync, writeFileSync } from "node:fs";
import { execGh, isMain, repoFromEnv } from "./gh.mjs";

export const WORKFLOW = "node-free-smoke.yml";
export const SMOKE_JOB_NAME = "Smoke released (install.sh)";
export const VERSION_RE =
  /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(-(next|beta|rc)\.(0|[1-9]\d*))?$/;
export const SHA_RE = /^[0-9a-f]{40}$/;
const RUN_LIST_LIMIT = 100;
const RUN_FIELDS = "databaseId,status,conclusion,event,headBranch,headSha,createdAt,url";

export class DispatchError extends Error {
  constructor(code, message) {
    super(message);
    this.code = code;
  }
}

function tagCommit(io, tag) {
  const ref = JSON.parse(io.gh(["api", `repos/${io.repo}/git/ref/tags/${tag}`]));
  let object = ref.object;
  for (let depth = 0; object?.type === "tag" && depth < 5; depth++) {
    object = JSON.parse(io.gh(["api", `repos/${io.repo}/git/tags/${object.sha}`])).object;
  }
  if (object?.type !== "commit") {
    throw new DispatchError("TAG_NOT_COMMIT", `${tag} does not resolve to a commit`);
  }
  return object.sha;
}

function listRuns(io, tag) {
  const runs = JSON.parse(
    io.gh([
      "run",
      "list",
      "--repo",
      io.repo,
      "--workflow",
      WORKFLOW,
      "--branch",
      tag,
      "--limit",
      String(RUN_LIST_LIMIT),
      "--json",
      RUN_FIELDS,
    ]),
  );
  if (runs.length >= RUN_LIST_LIMIT) {
    throw new DispatchError(
      "RUNS_TRUNCATED",
      `${WORKFLOW} run list for ${tag} reached ${RUN_LIST_LIMIT} entries; an older reusable run cannot be ruled out`,
    );
  }
  return runs;
}

function smokeJob(io, runId) {
  const { jobs = [] } = JSON.parse(
    io.gh(["run", "view", String(runId), "--repo", io.repo, "--json", "jobs"]),
  );
  return { jobs, job: jobs.find((j) => j.name === SMOKE_JOB_NAME) };
}

/** Pure: can this run (already matched to the tag + source) be reused? */
export function classifyRun(run, { jobs, job }) {
  if (run.status !== "completed") {
    // No jobs yet: the smoke job's gate is not decided, so it is no proof the
    // smoke will run. A duplicate dispatch is harmless (see the race note above).
    if (jobs.length === 0) return { reuse: false, reason: "in flight, jobs not created yet" };
    if (!job) return { reuse: false, reason: "in flight but has no smoke-released job" };
    if (job.status === "completed" && job.conclusion !== "success") {
      return { reuse: false, reason: `in flight, smoke job already ${job.conclusion}` };
    }
    return { reuse: true, reason: "in flight" };
  }
  if (job?.status === "completed" && job.conclusion === "success") {
    return { reuse: true, reason: "completed, smoke job succeeded" };
  }
  return {
    reuse: false,
    reason: `completed ${run.conclusion}, smoke job ${job ? job.conclusion || job.status : "absent"}`,
  };
}

export function findReusableRun(io, tag, sha) {
  const candidates = listRuns(io, tag)
    .filter(
      (run) => run.headBranch === tag && run.headSha === sha && run.event === "workflow_dispatch",
    )
    .sort((a, b) => Date.parse(b.createdAt) - Date.parse(a.createdAt));
  const decisions = [];
  for (const run of candidates) {
    const verdict = classifyRun(run, smokeJob(io, run.databaseId));
    decisions.push(`${run.databaseId}: ${verdict.reason}`);
    if (verdict.reuse) return { run, reason: verdict.reason, decisions };
  }
  return { run: null, decisions };
}

export async function ensureInstallerSmoke(
  io,
  { version, sha },
  { readbackAttempts = 24, intervalMs = 5000 } = {},
) {
  if (!VERSION_RE.test(version)) throw new DispatchError("BAD_VERSION", `bad version: ${version}`);
  if (!SHA_RE.test(sha)) throw new DispatchError("BAD_SHA", `bad release source SHA: ${sha}`);
  const tag = `v${version}`;
  const actual = tagCommit(io, tag);
  if (actual !== sha) {
    throw new DispatchError(
      "TAG_NOT_AT_SOURCE",
      `${tag} resolves to ${actual}, not the release source ${sha}`,
    );
  }
  const found = findReusableRun(io, tag, sha);
  if (found.run) {
    return { tag, sha, kind: "reused", run: found.run, reason: found.reason };
  }
  const before = new Set(listRuns(io, tag).map((r) => r.databaseId));
  const startedAt = io.now();
  io.gh([
    "workflow",
    "run",
    WORKFLOW,
    "--repo",
    io.repo,
    "--ref",
    `refs/tags/${tag}`,
    "-f",
    `release_tag=${tag}`,
  ]);
  for (let attempt = 0; attempt < readbackAttempts; attempt++) {
    await io.sleep(intervalMs);
    const created = listRuns(io, tag)
      .filter(
        (r) =>
          !before.has(r.databaseId) &&
          r.event === "workflow_dispatch" &&
          Date.parse(r.createdAt) >= startedAt - 60_000,
      )
      .sort((a, b) => Date.parse(b.createdAt) - Date.parse(a.createdAt))[0];
    if (!created) continue;
    if (created.headSha !== sha) {
      throw new DispatchError(
        "DISPATCHED_RUN_WRONG_SOURCE",
        `dispatched run ${created.databaseId} has headSha ${created.headSha}, not the tag commit ${sha}`,
      );
    }
    return {
      tag,
      sha,
      kind: "dispatched",
      run: created,
      reason: `no reusable run (${found.decisions.join("; ") || "none listed"})`,
    };
  }
  throw new DispatchError(
    "DISPATCH_READBACK_PENDING",
    `${WORKFLOW} was dispatched at ${tag} but its run is not listed yet; check \`gh run list --workflow ${WORKFLOW} --branch ${tag}\``,
  );
}

export function parseArgs(argv) {
  const opts = {};
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (["--version", "--sha", "--repo", "--json"].includes(arg) && argv[i + 1] !== undefined) {
      opts[arg.slice(2)] = argv[++i];
    } else return null;
  }
  return opts;
}

function record(env, result, error) {
  if (env.GITHUB_OUTPUT && result) {
    appendFileSync(
      env.GITHUB_OUTPUT,
      `installer_run_id=${result.run.databaseId}\ninstaller_kind=${result.kind}\n`,
    );
  }
  if (!env.GITHUB_STEP_SUMMARY) return;
  const lines = ["### Installer smoke", ""];
  if (error) lines.push(`**Failed: ${error.code ?? "error"}**`, "", "```", error.message, "```");
  else {
    lines.push(
      "| | |",
      "| --- | --- |",
      `| tag | \`${result.tag}\` |`,
      `| release source | \`${result.sha}\` |`,
      `| installer run | ${result.run.url} (\`${result.run.databaseId}\`) |`,
      `| kind | \`${result.kind}\` |`,
      `| basis | ${result.reason} |`,
    );
  }
  appendFileSync(env.GITHUB_STEP_SUMMARY, `${lines.join("\n")}\n`);
}

export async function main(argv, { io: injected, env = process.env } = {}) {
  const opts = parseArgs(argv);
  if (!opts?.version || !opts.sha) {
    process.stderr.write(
      "usage: dispatch-installer-smoke.mjs --version X.Y.Z --sha <40-hex> [--repo owner/name] [--json PATH]\n",
    );
    return 2;
  }
  const io = injected ?? {
    repo: opts.repo ?? repoFromEnv(env),
    gh: (args) => execGh(args),
    now: () => Date.now(),
    sleep: (ms) => new Promise((resolve) => setTimeout(resolve, ms)),
    log: (line) => console.log(line),
  };
  try {
    const result = await ensureInstallerSmoke(io, { version: opts.version, sha: opts.sha });
    io.log(
      `installer smoke run ${result.run.databaseId} (${result.kind}): ${result.run.url} — ${result.reason}`,
    );
    if (opts.json) writeFileSync(opts.json, `${JSON.stringify(result, null, 2)}\n`);
    record(env, result, null);
    return 0;
  } catch (error) {
    // GhError messages carry gh's stderr, i.e. the API's own message.
    io.log(`::error::installer smoke dispatch failed: ${error.message}`);
    record(env, null, error);
    return 1;
  }
}

if (isMain(import.meta.url)) {
  process.exitCode = await main(process.argv.slice(2));
}
