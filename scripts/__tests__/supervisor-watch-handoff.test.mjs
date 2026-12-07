import { execFileSync } from "node:child_process";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { afterEach, describe, expect, it } from "vite-plus/test";

import {
  cleanupFixtures,
  jobLog,
  jobLogNoRecords,
  jobsJson,
  makeRun,
  readCalls,
  setupFixtures,
} from "./fixtures/gh-fixture-tree.mjs";
import { runCli } from "../supervisor-watch.mjs";

const ENV_DIGEST = "sha256:ed62f5285936a0ca";
const NOW = new Date("2026-09-08T12:00:00Z");
const SINCE = "2026-08-31T12:00:00Z";

function sink() {
  const writes = [];
  return {
    stream: { write: (chunk) => writes.push(String(chunk)) },
    text: () => writes.join(""),
  };
}

function readIfPresent(path) {
  return existsSync(path) ? readFileSync(path, "utf8") : "";
}

function population({ silentPr = false, oneRun = false } = {}) {
  const runs = [makeRun({ databaseId: 1001, headBranch: "main" })];
  const jobsById = { 1001: jobsJson(5001) };
  const logsByJobId = {
    5001: jobLog({ outcome: "ok", firstUpLine: 430, total: 540, env: ENV_DIGEST }),
  };

  if (!oneRun) {
    runs.push(makeRun({ databaseId: 1002, headBranch: "feat/pre-emitter" }));
    jobsById[1002] = jobsJson(5002);
    logsByJobId[5002] = silentPr
      ? jobLogNoRecords()
      : jobLog({ outcome: "ok", firstUpLine: 430, total: 540, env: ENV_DIGEST });
  }

  return setupFixtures({ runs, jobsById, logsByJobId });
}

async function runWatch(fixtures, { tar } = {}) {
  const outDir = join(fixtures.dir, "out");
  const githubOutput = join(fixtures.dir, "gh-output.txt");
  const stepSummary = join(fixtures.dir, "gh-step-summary.md");
  const stdout = sink();
  const stderr = sink();
  const hadFixtureDir = Object.hasOwn(process.env, "GH_STUB_FIXTURES_DIR");
  const previousFixtureDir = process.env.GH_STUB_FIXTURES_DIR;

  process.env.GH_STUB_FIXTURES_DIR = fixtures.dir;
  try {
    const exitCode = await runCli(
      ["--out-dir", outDir, "--since", SINCE, "--gh", fixtures.stubPath],
      {
        env: {
          ...process.env,
          GITHUB_OUTPUT: githubOutput,
          GITHUB_STEP_SUMMARY: stepSummary,
          WATCH_RETRY_DELAY_MS: "0",
        },
        stdout: stdout.stream,
        stderr: stderr.stream,
        now: NOW,
        tar,
      },
    );
    return {
      exitCode,
      outDir,
      githubOutput,
      stepSummary,
      stdout: stdout.text(),
      stderr: stderr.text(),
    };
  } finally {
    if (hadFixtureDir) process.env.GH_STUB_FIXTURES_DIR = previousFixtureDir;
    else delete process.env.GH_STUB_FIXTURES_DIR;
  }
}

afterEach(() => {
  cleanupFixtures();
});

describe("supervisor watch workflow handoff and artifacts", () => {
  it("writes workflow outputs, folds pass-A logs into one artifact, and reuses them for pass B", async () => {
    const fixtures = population({ silentPr: true });
    const previousFixtureDir = process.env.GH_STUB_FIXTURES_DIR;
    const result = await runWatch(fixtures);

    expect(process.env.GH_STUB_FIXTURES_DIR).toBe(previousFixtureDir);
    expect(result.exitCode).toBe(0);
    expect(result.stdout).toBe("verdict=green all=ok:0/0 main=ok:1/0\n");
    expect(readFileSync(result.githubOutput, "utf8")).toBe(
      "verdict=green\ndetail=all=ok:0/0 main=ok:1/0\n",
    );

    const summary = readFileSync(result.stepSummary, "utf8");
    expect(summary).toContain("## Supervisor watch — green\n");
    expect(summary).toContain("### Runs with failed supervisor records");
    expect(summary).toContain("### Green health jobs with zero records");
    expect(summary).toContain("### Runs the harvester could not fetch or parse");
    expect(summary).toContain("### Harvest window and notices");
    expect(summary).toContain("### Summary — all branches");
    expect(summary).toContain("### Summary — main only (strict identity, 1 run(s))");

    const archive = join(result.outDir, "job-logs.tar.gz");
    const members = execFileSync("tar", ["-tzf", archive], { encoding: "utf8" }).trim().split("\n");
    expect(members).toContain("job-logs/run-1001-job-5001.log");
    expect(members).toContain("job-logs/run-1002-job-5002.log");
    expect(existsSync(join(result.outDir, "job-logs"))).toBe(false);

    const mainRuns = readFileSync(join(result.outDir, "main", "runs.txt"), "utf8")
      .trim()
      .split("\n");
    expect(mainRuns).toHaveLength(1);
    expect(mainRuns[0]).toMatch(/^run=1001 /);
    expect(mainRuns[0]).not.toContain("run=1002");

    const calls = readCalls(fixtures.dir);
    // The default stub guard (GH_STUB_ESCAPE_GUARD=1) mirrors CI's gh
    // >= 2.97, so the probed job-log calls below carry the flag (#2986).
    expect(calls.filter((call) => call === "api --help")).toHaveLength(1);
    expect(
      calls.filter(
        (call) =>
          call === "api --allow-escape-sequences repos/{owner}/{repo}/actions/jobs/5001/logs",
      ),
    ).toHaveLength(1);
    expect(
      calls.filter(
        (call) =>
          call === "api --allow-escape-sequences repos/{owner}/{repo}/actions/jobs/5002/logs",
      ),
    ).toHaveLength(1);
    expect(
      calls.filter(
        (call) => call === "api repos/{owner}/{repo}/actions/runs/1001/jobs?per_page=100",
      ),
    ).toHaveLength(1);
    expect(
      calls.filter(
        (call) => call === "api repos/{owner}/{repo}/actions/runs/1002/jobs?per_page=100",
      ),
    ).toHaveLength(1);
    // Pass A enumerates once (one run-list page here); pass B re-reads the
    // saved logs and never enumerates again.
    expect(
      calls.filter((call) => call.includes("/actions/workflows/health.yml/runs?")),
    ).toHaveLength(1);
    expect(calls.filter((call) => call.startsWith("api "))).toHaveLength(6);
    expect(calls.filter((call) => call.startsWith("run view "))).toEqual([]);

    expect(readFileSync(join(result.outDir, "failed-runs.txt"), "utf8")).toBe("");
    expect(readFileSync(join(result.outDir, "harvest-notices.txt"), "utf8")).toContain(
      `window: since=${SINCE} until=2026-09-08T10:00:00Z settle-margin=120m`,
    );
    const enumeration = readFileSync(join(result.outDir, "enumeration.txt"), "utf8");
    expect(enumeration).toMatch(/^window: since=2026-08-31T12:00:00Z until=2026-09-08T10:00:00Z /m);
    expect(enumeration).toMatch(
      /^page: .* page=1 returned=2 new=2 total_count=2 exhausted=short-page$/m,
    );
    expect(enumeration).toMatch(/^enumeration: complete=yes runs=2 /m);
    expect(enumeration).toMatch(/^runs=2 .* complete=yes /m);
    expect(readFileSync(join(result.outDir, "unavailable-runs.txt"), "utf8")).toBe("");
    expect(summary).toContain(
      "### Runs with unavailable evidence (incomplete window; never green)",
    );
    expect(readFileSync(join(result.outDir, "silent-runs.txt"), "utf8")).toMatch(
      /^run=1002 .* branch=feat\/pre-emitter .* lines=0 /m,
    );
  });
});

describe("supervisor watch archive failures", () => {
  it("withholds the verdict and preserves triage output when tar fails outright", async () => {
    const fixtures = population();
    const result = await runWatch(fixtures, {
      tar: async () => {
        throw new Error("simulated tar failure");
      },
    });

    expect(result.exitCode).not.toBe(0);
    expect(result.stdout).not.toContain("verdict=");
    expect(readIfPresent(result.githubOutput)).not.toContain("verdict=");
    expect(existsSync(join(result.outDir, "job-logs.tar.gz"))).toBe(false);
    expect(existsSync(join(result.outDir, "job-logs", "run-1001-job-5001.log"))).toBe(true);
    expect(existsSync(join(result.outDir, "job-logs", "run-1002-job-5002.log"))).toBe(true);
    expect(existsSync(join(result.outDir, "failed-runs.txt"))).toBe(true);
    expect(existsSync(join(result.outDir, "harvest-notices.txt"))).toBe(true);
    expect(readFileSync(result.stepSummary, "utf8")).toContain("## Supervisor watch — green");
    expect(result.stderr).toContain("failed; kept the plain directory, wrote no verdict");
  });

  it("removes a partly written archive while preserving its source log and handoffs", async () => {
    const fixtures = population({ oneRun: true });
    const result = await runWatch(fixtures, {
      tar: async (args) => {
        if (args[0] === "-czf") writeFileSync(args[1], "not a real gzip stream");
        throw new Error("simulated mid-write tar failure");
      },
    });

    expect(result.exitCode).not.toBe(0);
    expect(result.stdout).not.toContain("verdict=");
    expect(readIfPresent(result.githubOutput)).not.toContain("verdict=");
    expect(existsSync(join(result.outDir, "job-logs.tar.gz"))).toBe(false);
    expect(existsSync(join(result.outDir, "job-logs", "run-1001-job-5001.log"))).toBe(true);
    expect(existsSync(join(result.outDir, "failed-runs.txt"))).toBe(true);
    expect(existsSync(join(result.outDir, "harvest-notices.txt"))).toBe(true);
    expect(readFileSync(result.stepSummary, "utf8")).toContain("## Supervisor watch — green");
  });
});

function populationWithExpiredRun() {
  const runs = [
    makeRun({ databaseId: 2001, headBranch: "main" }),
    makeRun({ databaseId: 2002, headBranch: "main" }),
  ];
  const jobsById = { 2001: jobsJson(6001), 2002: jobsJson(6002) };
  const logsByJobId = {
    6001: jobLog({ outcome: "ok", firstUpLine: 430, total: 540, env: ENV_DIGEST }),
  };
  return setupFixtures({ runs, jobsById, logsByJobId, goneJobIds: [6002] });
}

function populationAllExpired() {
  const runs = [makeRun({ databaseId: 2003, headBranch: "main" })];
  const jobsById = { 2003: jobsJson(6003) };
  return setupFixtures({ runs, jobsById, goneJobIds: [6003] });
}

describe("supervisor watch job-log expiry (#2996)", () => {
  it("names a gone job beside a harvested job without turning the watch red", async () => {
    const fixtures = populationWithExpiredRun();
    const result = await runWatch(fixtures);

    expect(result.exitCode).toBe(0);
    expect(result.stdout).toContain("verdict=green");
    expect(readFileSync(join(result.outDir, "harvest-errors.txt"), "utf8")).toBe("");

    const expiredRuns = readFileSync(join(result.outDir, "expired-runs.txt"), "utf8");
    expect(expiredRuns).toMatch(/^run=2002 .* job=6002 skipped=log-expired$/m);

    const summary = readFileSync(result.stepSummary, "utf8");
    expect(summary).toContain(
      "### Runs whose job log had already expired (retention; skipped, not red)",
    );
    expect(summary).toMatch(/run=2002 .* job=6002 skipped=log-expired/);
  });

  it("still names the expired run when the whole harvest is expired (verdict=no-data, not green)", async () => {
    const fixtures = populationAllExpired();
    const result = await runWatch(fixtures);

    expect(result.stdout).toContain("verdict=no-data");
    expect(result.stdout).not.toContain("verdict=green");

    const expiredRuns = readFileSync(join(result.outDir, "expired-runs.txt"), "utf8");
    expect(expiredRuns).toMatch(/^run=2003 .* job=6003 skipped=log-expired$/m);

    const summary = readFileSync(result.stepSummary, "utf8");
    expect(summary).toMatch(/run=2003 .* job=6003 skipped=log-expired/);
  });
});

describe("supervisor watch incomplete-window handoff (#3230)", () => {
  it("writes verdict=incomplete and names the unavailable cancelled job in every handoff", async () => {
    const runs = [
      makeRun({ databaseId: 3001, headBranch: "main" }),
      makeRun({ databaseId: 3002, headBranch: "feat/x", conclusion: "cancelled" }),
    ];
    const fixtures = setupFixtures({
      runs,
      jobsById: {
        3001: jobsJson(7001),
        3002: {
          total_count: 1,
          jobs: [
            {
              name: "health",
              id: 7002,
              conclusion: "cancelled",
              steps: [
                { name: "Set up job", conclusion: "success" },
                { name: "Run pnpm test:workspace", conclusion: "success" },
              ],
            },
          ],
        },
      },
      logsByJobId: {
        7001: jobLog({ outcome: "ok", firstUpLine: 430, total: 540, env: ENV_DIGEST }),
      },
      blobNotFoundJobIds: [7002],
    });
    const result = await runWatch(fixtures);

    expect(result.exitCode).toBe(3);
    expect(result.stdout).toBe("verdict=incomplete all=incomplete:5/0 main=ok:1/0\n");
    expect(readFileSync(result.githubOutput, "utf8")).toBe(
      "verdict=incomplete\ndetail=all=incomplete:5/0 main=ok:1/0\n",
    );

    const unavailable = readFileSync(join(result.outDir, "unavailable-runs.txt"), "utf8");
    expect(unavailable).toMatch(
      /^run=3002 .* job=7002 unavailable=cancelled-job-log-404 job-conclusion=cancelled test-step=success$/m,
    );
    // Missing evidence is not a harvest error, an expiry, or a silent job.
    expect(readFileSync(join(result.outDir, "harvest-errors.txt"), "utf8")).toBe("");
    expect(readFileSync(join(result.outDir, "expired-runs.txt"), "utf8")).toBe("");
    expect(readFileSync(join(result.outDir, "silent-runs.txt"), "utf8")).toBe("");

    const enumeration = readFileSync(join(result.outDir, "enumeration.txt"), "utf8");
    expect(enumeration).toMatch(/^enumeration: complete=yes runs=2 /m);
    expect(enumeration).toMatch(/^incomplete: reason=unavailable-evidence runs=1 /m);
    expect(enumeration).toMatch(/^runs=2 .* unavailable=1 complete=no /m);

    const summary = readFileSync(result.stepSummary, "utf8");
    expect(summary).toContain("## Supervisor watch — incomplete\n");
    expect(summary).toMatch(
      /### Runs with unavailable evidence \(incomplete window; never green\)\n\n```\nrun=3002 /,
    );
    expect(summary).toMatch(/incomplete: reason=unavailable-evidence/);
  });
});

// #4975: a red watch explains its strict findings in the tracking issue.
// These drive the real watch into GITHUB_OUTPUT, then hand its `reason`
// output to the real scripts/file-exam-issue.sh exactly as
// supervisor-watch.yml's filing step does (DETAILS env), with a `gh` stub
// that records the issue body it would have posted.
const WORKFLOW_PATH = new URL("../../.github/workflows/supervisor-watch.yml", import.meta.url);
const FILER_PATH = new URL("../file-exam-issue.sh", import.meta.url);

function readOutputs(path) {
  const outputs = {};
  for (const line of readIfPresent(path).split("\n")) {
    const eq = line.indexOf("=");
    if (eq > 0) outputs[line.slice(0, eq)] = line.slice(eq + 1);
  }
  return outputs;
}

function mainLog(options) {
  return jobLog({ outcome: "ok", firstUpLine: 115, total: 540, env: ENV_DIGEST, ...options });
}

function strictPopulation(entries) {
  const runs = [];
  const jobsById = {};
  const logsByJobId = {};
  entries.forEach(({ branch = "main", log }, index) => {
    const runId = 4001 + index;
    const jobId = 8001 + index;
    runs.push(makeRun({ databaseId: runId, headBranch: branch }));
    jobsById[runId] = jobsJson(jobId);
    logsByJobId[jobId] = log;
  });
  return setupFixtures({ runs, jobsById, logsByJobId });
}

// Runs the filer as the workflow's filing step would, against a `gh` stub
// that either has no open tracking issue (create) or one (repeat comment).
function fileIssue(dir, { details, existing = false }) {
  const bin = join(dir, "filer-bin");
  const log = join(dir, "filer-gh.log");
  execFileSync("mkdir", ["-p", bin]);
  writeFileSync(log, "");
  writeFileSync(
    join(bin, "gh"),
    [
      "#!/bin/sh",
      'case "$1 $2" in',
      "  'label list') printf '[{\"name\":\"exam-failure\"}]' ;;",
      `  'issue list') printf '%s' '${existing ? '[{"number":4962,"title":"[exam-failure] Supervisor watch is failing"}]' : "[]"}' ;;`,
      '  *) for arg in "$@"; do printf \'%s\\n\' "$arg"; done >>"$FILER_GH_LOG" ;;',
      "esac",
      "",
    ].join("\n"),
    { mode: 0o755 },
  );
  const env = {
    ...process.env,
    PATH: `${bin}:${process.env.PATH}`,
    FILER_GH_LOG: log,
    REPO: "owner/repo",
    RUN_URL: "https://example.test/run/1",
    LEG: "supervisor watch (verdict=red)",
  };
  if (details === undefined) delete env.DETAILS;
  else env.DETAILS = details;
  execFileSync("bash", [FILER_PATH.pathname, "Supervisor watch"], { env, stdio: "pipe" });
  const args = readFileSync(log, "utf8");
  const body = args.split("\n--body\n")[1]?.split("\n--label\n")[0] ?? "";
  return { args, body: body.replace(/\n$/, "") };
}

describe("supervisor watch strict-finding reason in the tracking issue (#4975)", () => {
  it("the workflow hands the watch's reason output to the filer as DETAILS", () => {
    const workflow = readFileSync(WORKFLOW_PATH, "utf8");
    const filingStep = workflow.slice(
      workflow.indexOf("- name: File or comment on tracking issue"),
    );
    expect(filingStep.slice(0, filingStep.indexOf("run:"))).toContain(
      "DETAILS: ${{ steps.watch.outputs.reason }}",
    );
  });

  it("reference incident: main-only zudoDoc drift names the pass, the field, and every version", async () => {
    const versions = ["15.0.2", "15.0.1", "15.0.0", "10.0.3"];
    const fixtures = strictPopulation(versions.map((zudoDoc) => ({ log: mainLog({ zudoDoc }) })));
    const result = await runWatch(fixtures);

    expect(result.exitCode).toBe(2);
    expect(result.stdout).toBe("verdict=red all=ok:0/0 main=red:4/2\n");
    const outputs = readOutputs(result.githubOutput);
    expect(outputs.verdict).toBe("red");
    expect(outputs.detail).toBe("all=ok:0/0 main=red:4/2");
    const reason =
      "Strict findings: main: zudoDoc identity drift in case up+boom (env contract v1): 10.0.3, 15.0.0, 15.0.1, 15.0.2";
    expect(outputs.reason).toBe(reason);
    expect(readFileSync(result.stepSummary, "utf8")).toContain(`\`${reason}\``);

    for (const existing of [false, true]) {
      const filed = fileIssue(fixtures.dir, { details: outputs.reason, existing });
      expect(filed.args).toMatch(existing ? /^issue\ncomment\n4962\n/ : /^issue\ncreate\n/);
      expect(filed.body).toBe(
        `Failing leg: supervisor watch (verdict=red)\nRun: https://example.test/run/1\n${reason}`,
      );
    }
  });

  it("R-A: a failed record names the rule and every pass it tripped", async () => {
    const fixtures = strictPopulation([{ log: mainLog({ outcome: "failed" }) }]);
    const result = await runWatch(fixtures);

    expect(result.stdout).toContain("verdict=red");
    expect(readOutputs(result.githubOutput).reason).toBe(
      "Strict findings: all: R-A outcome=failed in 1 record(s) (case(s): up+boom)" +
        " | main: R-A outcome=failed in 1 record(s) (case(s): up+boom)",
    );
  });

  it("R-B: a timing breach names the pass, the observed max, and the threshold", async () => {
    const fixtures = strictPopulation([
      { log: mainLog() },
      { branch: "feat/slow", log: mainLog({ firstUpLine: 12_500 }) },
    ]);
    const result = await runWatch(fixtures);

    expect(result.stdout).toBe("verdict=red all=red:0/2 main=ok:1/0\n");
    expect(readOutputs(result.githubOutput).reason).toBe(
      "Strict findings: all: R-B pre-UP timing breach in case up+boom (env contract v1): max 12500ms >= threshold 12000ms (0.75 x 16000ms budget)",
    );
  });

  // Values are sorted (numeric-aware), independent of harvest order.
  it("simultaneous findings are all preserved, in strict-evaluation order", async () => {
    const fixtures = strictPopulation([
      { log: mainLog({ zudoDoc: "15.0.2" }) },
      { log: mainLog({ zudoDoc: "15.0.1", env: "sha256:173aae2cffffffff", firstUpLine: 13_000 }) },
    ]);
    const result = await runWatch(fixtures);

    expect(readOutputs(result.githubOutput).reason).toBe(
      "Strict findings: all: R-B pre-UP timing breach in case up+boom (env contract v1): max 13000ms >= threshold 12000ms (0.75 x 16000ms budget)" +
        " | main: zudoDoc identity drift in case up+boom (env contract v1): 15.0.1, 15.0.2" +
        " | main: env identity drift in case up+boom (env contract v1): v1:sha256:173aae2cffffffff, v1:sha256:ed62f5285936a0ca" +
        " | main: R-B pre-UP timing breach in case up+boom (env contract v1): max 13000ms >= threshold 12000ms (0.75 x 16000ms budget)",
    );
  });

  it("allow-listed (all-branch) drift is not reported and leaves the green outputs unchanged", async () => {
    const fixtures = strictPopulation([
      { log: mainLog() },
      { branch: "feat/bump", log: mainLog({ zudoDoc: "16.0.0" }) },
    ]);
    const result = await runWatch(fixtures);

    expect(result.stdout).toBe("verdict=green all=ok:0/0 main=ok:1/0\n");
    expect(readFileSync(result.githubOutput, "utf8")).toBe(
      "verdict=green\ndetail=all=ok:0/0 main=ok:1/0\n",
    );
  });

  it("a red verdict without a strict finding (silent main job) keeps the fallback issue text", async () => {
    const fixtures = strictPopulation([{ log: mainLog() }, { log: jobLogNoRecords() }]);
    const result = await runWatch(fixtures);

    expect(result.stdout).toBe("verdict=red all=ok:0/0 main=silent:2/0\n");
    const outputs = readOutputs(result.githubOutput);
    expect(Object.keys(outputs)).toEqual(["verdict", "detail"]);
    expect(fileIssue(fixtures.dir, { details: outputs.reason }).body).toBe(
      "Failing leg: supervisor watch (verdict=red)\nRun: https://example.test/run/1",
    );
  });

  it("an archive failure writes no outputs, so the filer keeps the fallback text", async () => {
    const versions = ["15.0.2", "15.0.1"];
    const fixtures = strictPopulation(versions.map((zudoDoc) => ({ log: mainLog({ zudoDoc }) })));
    const result = await runWatch(fixtures, {
      tar: async () => {
        throw new Error("simulated tar failure");
      },
    });

    expect(readIfPresent(result.githubOutput)).toBe("");
    // GitHub expands a never-written step output to the empty string.
    expect(fileIssue(fixtures.dir, { details: "" }).body).toBe(
      "Failing leg: supervisor watch (verdict=red)\nRun: https://example.test/run/1",
    );
  });
});
