import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vite-plus/test";
import { runs, stepIf, workflowStepBlock } from "./helpers/workflow-step-gate.mjs";

const root = join(dirname(fileURLToPath(import.meta.url)), "..", "..");
const read = (path) => readFileSync(join(root, path), "utf8");
const recorderPath = join(root, "scripts/linked-package-token-probe-skip.mjs");
const temporaryDirectories = [];

// #5223: the probe runs in Scaffold E2E on the release binary; health ran it on
// its debug build until the evidence of both lanes matched.
const LANES = [
  {
    lane: "node-free-smoke.yml scaffold-e2e",
    workflow: read(".github/workflows/node-free-smoke.yml"),
    job: "scaffold-e2e",
    bin: "release_binary",
    binaryPath: "${{ runner.temp }}/zfb-release/zfb",
    chromiumMarker: "name: Install CSS API verification tools",
  },
];

afterEach(() => {
  for (const directory of temporaryDirectories.splice(0)) {
    rmSync(directory, { recursive: true, force: true });
  }
});

function laneSteps({ workflow, chromiumMarker }) {
  const stepBlock = (marker) => workflowStepBlock(workflow, marker);
  return {
    stepBlock,
    chromium: stepBlock(chromiumMarker),
    probe: stepBlock("name: Linked-package token identity probe and hydration (#3931)"),
    record: stepBlock("name: Record linked-package token probe prerequisite skip (#4200)"),
    upload: stepBlock("name: Upload linked-package token probe evidence (#3931)"),
  };
}

function simulate({ probe, record, upload }, state, executedOutcome = "success") {
  const probeRuns = runs(probe, state);
  const outcomes = {
    ...state.outcomes,
    linked_probe: probeRuns ? executedOutcome : "skipped",
  };
  const finalState = {
    ...state,
    outcomes,
    failed: state.failed || executedOutcome === "failure",
  };
  return {
    probe: probeRuns,
    outcome: outcomes.linked_probe,
    record: runs(record, finalState),
    upload: runs(upload, finalState),
  };
}

// Invoke the real recorder with the outcome/status values wired by the
// workflow, rather than a separate model of its record format or validation.
function invokeRecorder(
  { record },
  job,
  state,
  { probeOutcome = "skipped", existingResults } = {},
) {
  const directory = mkdtempSync(join(tmpdir(), "linked-probe-gate-"));
  temporaryDirectories.push(directory);
  const resultsPath = join(directory, "results.json");
  const summaryPath = join(directory, "summary.md");
  if (existingResults !== undefined) writeFileSync(resultsPath, existingResults);
  const outcomes = { ...state.outcomes, linked_probe: probeOutcome };
  const jobStatus = state.cancelled ? "cancelled" : state.failed ? "failure" : "success";
  const env = {};
  for (const name of ["PROBE_OUTCOME", "PREREQ_BUILD_BINARY", "PREREQ_CHROMIUM", "JOB_STATUS"]) {
    const value = record.match(new RegExp(`^ {10}${name}: (.+)$`, "m"))?.[1];
    expect(value, `${name} must be wired in the actual recorder step`).toBeTruthy();
    env[name] = value
      .replace(/\$\{\{ steps\.(\w+)\.outcome \}\}/g, (_expression, step) => outcomes[step] ?? "")
      .replace("${{ job.status }}", jobStatus);
    expect(env[name]).not.toContain("${{");
  }
  const invocation = spawnSync(process.execPath, [recorderPath], {
    encoding: "utf8",
    timeout: 2_000,
    env: {
      ...process.env,
      ...env,
      ZFB_PROBE_EVIDENCE_DIR: directory,
      GITHUB_STEP_SUMMARY: summaryPath,
      GITHUB_SHA: "183402a4afe30a68d86b894810be285c9cc54b3b",
      GITHUB_REPOSITORY: "Takazudo/zudo-front-builder",
      GITHUB_RUN_ID: "38359942316",
      GITHUB_RUN_ATTEMPT: "1",
      GITHUB_JOB: job,
      GITHUB_REF: "refs/pull/4196/merge",
      GITHUB_SERVER_URL: "https://github.com",
    },
  });
  return {
    ...invocation,
    results: existsSync(resultsPath) ? readFileSync(resultsPath, "utf8") : null,
    summary: existsSync(summaryPath) ? readFileSync(summaryPath, "utf8") : null,
  };
}

describe.each(LANES)(
  "linked-package probe current-run prerequisite gate in $lane (#4200)",
  (lane) => {
    const steps = laneSteps(lane);
    const { chromium, probe, record, upload } = steps;
    const { bin, job } = lane;
    const ok = () => ({ [bin]: "success", chromium: "success" });
    const recorder = (state, options) => invokeRecorder(steps, job, state, options);

    it("uses stable step ids and current-run outcomes, with failures remaining fatal", () => {
      expect(chromium).toMatch(/^ {8}id: chromium$/m);
      expect(lane.workflow).toMatch(new RegExp(`^ {6}(?:- | {2})id: ${bin}$`, "m"));
      expect(probe).toMatch(/^ {8}id: linked_probe$/m);
      expect(probe).toContain("run: node scripts/linked-package-token-probe.mjs");
      expect(probe).toMatch(
        new RegExp(`^ {10}ZFB_PROBE_BINARY: ${lane.binaryPath.replace(/[$.{}]/g, "\\$&")}$`, "m"),
      );
      expect(record).toContain("run: node scripts/linked-package-token-probe-skip.mjs");
      expect(stepIf(probe)).toBe(
        `!cancelled() && steps.${bin}.outcome == 'success' && steps.chromium.outcome == 'success'`,
      );
      for (const block of [chromium, probe, record])
        expect(block).not.toContain("continue-on-error");
    });

    it.each([false, true])("executes with successful prerequisites, prior failure=%s", (failed) => {
      expect(simulate(steps, { outcomes: ok(), failed })).toEqual({
        probe: true,
        outcome: "success",
        record: false,
        upload: true,
      });
    });

    it.each([
      ["failure", "success", ["build_binary"]],
      ["skipped", "success", ["build_binary"]],
      ["success", "failure", ["chromium"]],
      ["success", "skipped", ["chromium"]],
      ["skipped", "skipped", ["build_binary", "chromium"]],
      [undefined, undefined, ["build_binary", "chromium"]],
    ])("records binary=%s Chromium=%s as a prerequisite skip", (binary, browser, unmet) => {
      const state = {
        outcomes: { [bin]: binary, chromium: browser },
        failed: true,
      };
      expect(simulate(steps, state)).toEqual({
        probe: false,
        outcome: "skipped",
        record: true,
        upload: true,
      });
      const actual = recorder(state);
      expect(actual.status, actual.stderr).toBe(0);
      expect(JSON.parse(actual.results)).toMatchObject({
        status: "skipped",
        reason: "prerequisite-not-met",
        prerequisites: {
          build_binary: binary ?? null,
          chromium: browser ?? null,
        },
        unmet,
        jobStatus: "failure",
      });
      expect(actual.stdout).toContain("SKIPPED (not passed)");
      expect(actual.summary).toContain("SKIPPED (not passed)");
    });

    it("starts no probe work on cancellation, with cleanup only attempted", () => {
      const state = { outcomes: ok(), cancelled: true };
      expect(simulate(steps, state)).toEqual({
        probe: false,
        outcome: "skipped",
        record: true,
        upload: true,
      });
      const actual = recorder(state);
      expect(actual.status, actual.stderr).toBe(0);
      expect(JSON.parse(actual.results)).toMatchObject({
        status: "skipped",
        reason: "cancelled",
        unmet: [],
      });
      // A true upload condition only admits cleanup; it cannot guarantee the
      // cancelled runner completes it. Missing files must remain visible.
      expect(upload).toContain("if-no-files-found: warn");
    });

    it("preserves the early failure and avoids a cascading missing-binary probe", () => {
      const state = {
        outcomes: { [bin]: "skipped", chromium: "skipped" },
        failed: true,
      };
      expect(simulate(steps, state).probe).toBe(false);
      const actual = recorder(state);
      expect(actual.status, actual.stderr).toBe(0);
      expect(JSON.parse(actual.results)).toMatchObject({
        status: "skipped",
        jobStatus: "failure",
      });
      expect(actual.results).not.toContain("ENOENT");
    });

    it("keeps an executed probe failure fatal and leaves its diagnostic bytes intact", () => {
      expect(simulate(steps, { outcomes: ok() }, "failure")).toEqual({
        probe: true,
        outcome: "failure",
        record: false,
        upload: true,
      });
      const failedResults = '{"status":"failed","failure":"spawn target/debug/zfb ENOENT"}\n';
      const actual = recorder(
        { outcomes: ok() },
        { probeOutcome: "failure", existingResults: failedResults },
      );
      expect(actual.status).not.toBe(0);
      expect(actual.stderr).toContain("outcome is failure, not skipped");
      expect(actual.results).toBe(failedResults);
      expect(actual.summary).toBeNull();
    });

    it.each(["success", "failure", "cancelled"])(
      "never records a prerequisite skip for an executed probe outcome %s",
      (linked_probe) => {
        const state = {
          outcomes: { ...ok(), linked_probe },
          failed: linked_probe === "failure",
          cancelled: linked_probe === "cancelled",
        };
        expect(runs(record, state)).toBe(false);
        expect(runs(upload, state)).toBe(true);
      },
    );

    it("refuses to overwrite executed evidence even if called with a skipped outcome", () => {
      const state = {
        outcomes: { [bin]: "skipped", chromium: "skipped" },
        failed: true,
      };
      const failedResults = '{"status":"failed","failure":"hydration identity mismatch"}\n';
      const actual = recorder(state, { existingResults: failedResults });
      expect(actual.status).not.toBe(0);
      expect(actual.stderr).toContain("EEXIST");
      expect(actual.results).toBe(failedResults);
      expect(actual.summary).toBeNull();
    });

    it("rejects an unjustified skip when prerequisites succeeded despite unrelated failure", () => {
      const actual = recorder({ outcomes: ok(), failed: true });
      expect(actual.status).not.toBe(0);
      expect(actual.stderr).toContain("every prerequisite succeeded");
      expect(actual.results).toBeNull();
      expect(actual.summary).toBeNull();
    });

    it.each(["success", "cancelled", "", undefined])(
      "rejects recorder execution for probe outcome %s",
      (probeOutcome) => {
        const state = {
          outcomes: { [bin]: "skipped", chromium: "skipped" },
          failed: true,
        };
        const actual = recorder(state, { probeOutcome: probeOutcome ?? "" });
        expect(actual.status).not.toBe(0);
        expect(actual.stderr).toContain("not skipped");
        expect(actual.results).toBeNull();
      },
    );

    it("records available source/run identity in the same uploaded evidence directory", () => {
      const state = {
        outcomes: { [bin]: "skipped", chromium: "skipped" },
        failed: true,
      };
      const actual = recorder(state);
      expect(actual.status, actual.stderr).toBe(0);
      expect(JSON.parse(actual.results)).toMatchObject({
        checkoutSha: "183402a4afe30a68d86b894810be285c9cc54b3b",
        run: {
          repository: "Takazudo/zudo-front-builder",
          id: "38359942316",
          attempt: "1",
          job,
          ref: "refs/pull/4196/merge",
          url: "https://github.com/Takazudo/zudo-front-builder/actions/runs/38359942316",
        },
      });
      for (const block of [probe, record]) {
        expect(block).toContain(
          "ZFB_PROBE_EVIDENCE_DIR: ${{ runner.temp }}/linked-package-token-probe",
        );
      }
      expect(upload).toContain("path: ${{ runner.temp }}/linked-package-token-probe/");
      expect(stepIf(upload)).toBe("always()");
    });
  },
);

describe("health.yml Chromium install (#4200)", () => {
  const health = read(".github/workflows/health.yml");
  const stepBlock = (marker) => workflowStepBlock(health, marker);
  const chromium = stepBlock("name: Install Chromium for scanner boundary acceptance");

  it("installs Chromium only after this run's successful build", () => {
    expect(chromium).toMatch(/^ {8}id: chromium$/m);
    expect(stepBlock("id: build_binary")).toContain("run: cargo build --workspace --all-targets");
    expect(runs(chromium, { outcomes: { build_binary: "success" }, failed: true })).toBe(true);
    expect(runs(chromium, { outcomes: { build_binary: "success" }, cancelled: true })).toBe(false);
  });

  it.each(["failure", "skipped", "cancelled", undefined])(
    "does not install Chromium when this run's build outcome is %s",
    (build_binary) => {
      expect(runs(chromium, { outcomes: { build_binary }, failed: true })).toBe(false);
    },
  );

  it("models GitHub's implicit success check for conditions without a status function", () => {
    const state = { outcomes: { build_binary: "success" }, failed: true };
    expect(runs("        if: steps.build_binary.outcome == 'success'", state)).toBe(false);
    expect(runs("        if: !cancelled() && steps.build_binary.outcome == 'success'", state)).toBe(
      true,
    );
  });

  it("keeps independent browser installations", () => {
    // Two separate helper invocations: the early Chromium stage and the
    // later Wind stage keep independent outcomes and receipts.
    expect(stepBlock("name: Install profile browser engines")).toContain(
      "node scripts/install-playwright-linux.mjs --label health-wind-chromium --engines chromium ",
    );
    // The full three-engine lane runs in wind-full.yml on main (#5259 K11).
    expect(
      readFileSync(new URL("../../.github/workflows/wind-full.yml", import.meta.url), "utf8"),
    ).toContain(
      "node scripts/install-playwright-linux.mjs --label health-wind-full --engines chromium,firefox,webkit",
    );
    expect(chromium).toMatch(
      /^ {8}run: node scripts\/install-playwright-linux\.mjs --label health-chromium --engines chromium /m,
    );
    expect(stepBlock("name: Install profile browser engines")).not.toMatch(/^ {8}id: chromium$/m);
  });

  it("leaves the linked-package probe and SDK alias consumer to Scaffold E2E (#5223)", () => {
    for (const script of [
      "scripts/linked-package-token-probe.mjs",
      "scripts/linked-package-token-probe-skip.mjs",
      "tests/sdk-alias-consumer/run.mjs",
    ]) {
      expect(health).not.toContain(script);
    }
    expect(LANES[0].workflow).toContain("node tests/sdk-alias-consumer/run.mjs");
  });
});

describe("Scaffold E2E pins its release binary for the fixtures (#5223)", () => {
  const { stepBlock } = laneSteps(LANES[0]);
  const pin = stepBlock("name: Pin the release zfb for fixture consumers (#5223)");

  it("copies the downloaded release binary read-only, only after this run's download", () => {
    expect(stepBlock("name: Download built binary (amd64)")).toMatch(/^ {8}id: binary$/m);
    expect(pin).toMatch(/^ {8}id: release_binary$/m);
    expect(pin).toContain('install -D -m 0555 smoke-ctx/zfb-bin "$RUNNER_TEMP/zfb-release/zfb"');
    expect(stepIf(pin)).toBe("!cancelled() && steps.binary.outcome == 'success'");
    expect(runs(pin, { outcomes: { binary: "success" }, failed: true })).toBe(true);
    for (const binary of ["failure", "skipped", undefined]) {
      expect(runs(pin, { outcomes: { binary }, failed: true })).toBe(false);
    }
    expect(runs(pin, { outcomes: { binary: "success" }, cancelled: true })).toBe(false);
  });
});

describe("declared linked-dist rows run in the workspace nextest (#5225)", () => {
  const source = read("crates/zfb/tests/dev_sibling_watch_1678_e2e.rs");
  const names = [
    "e2e_3163_nested_site_compiled_dist_sibling_edit_is_served",
    "e2e_3926_ignored_undeclared_sibling_writes_do_not_tick",
  ];

  it.each(names)("%s is a normal tokio test with no #[ignore]", (name) => {
    const at = source.indexOf(`async fn ${name}()`);
    expect(at).toBeGreaterThan(0);
    const attributes = source.slice(source.lastIndexOf("\n\n", at), at);
    expect(attributes).toContain('#[tokio::test(flavor = "multi_thread")]');
    expect(attributes).not.toContain("#[ignore");
  });

  it("leaves no separate cargo test step or exam.yml entry for them", () => {
    const exam = read(".github/workflows/exam.yml");
    const health = read(".github/workflows/health.yml");
    for (const name of names) {
      expect(health).not.toContain(name);
      expect(exam).not.toContain(name);
    }
    expect(health).not.toContain("Declared linked dist dev watch row");
  });
});

describe("SDK alias consumer gate in Scaffold E2E (#3939, #5223)", () => {
  const { stepBlock } = laneSteps(LANES[0]);
  const sdk = stepBlock("name: SDK alias packed consumer and dev rebundle (#3939)");
  const upload = stepBlock("name: Upload SDK alias consumer evidence (#3939)");
  const ok = { release_binary: "success", chromium: "success" };

  it("runs this commit's release binary with its source SHA, as a hard failure", () => {
    expect(stepIf(sdk)).toBe(
      "!cancelled() && steps.release_binary.outcome == 'success' && steps.chromium.outcome == 'success'",
    );
    expect(sdk).toContain('ZFB_BINARY="$RUNNER_TEMP/zfb-release/zfb" \\');
    expect(sdk).toContain('ZFB_BINARY_SOURCE_SHA="$(git rev-parse HEAD)" \\');
    expect(sdk).toContain("node tests/sdk-alias-consumer/run.mjs");
    expect(sdk).toContain("ZFB_SDK_ALIAS_EVIDENCE_DIR: ${{ runner.temp }}/sdk-alias-consumer");
    expect(sdk).not.toContain("continue-on-error");
    expect(stepIf(sdk)).not.toContain("always()");
  });

  it.each([false, true])("runs with successful prerequisites, prior failure=%s", (failed) => {
    expect(runs(sdk, { outcomes: ok, failed })).toBe(true);
  });

  it.each([
    ["failure", "success"],
    ["skipped", "success"],
    ["success", "failure"],
    ["success", "skipped"],
    [undefined, undefined],
  ])("does not run with release_binary=%s Chromium=%s", (binary, browser) => {
    const outcomes = { release_binary: binary, chromium: browser };
    expect(runs(sdk, { outcomes, failed: true })).toBe(false);
  });

  it("does not start on cancellation", () => {
    expect(runs(sdk, { outcomes: ok, cancelled: true })).toBe(false);
  });

  it("always attempts the evidence upload and keeps missing files visible", () => {
    expect(stepIf(upload)).toBe("always()");
    expect(upload).toContain("path: ${{ runner.temp }}/sdk-alias-consumer/");
    expect(upload).toContain("if-no-files-found: warn");
    for (const state of [
      { outcomes: ok },
      { outcomes: ok, failed: true },
      { outcomes: ok, cancelled: true },
    ]) {
      expect(runs(upload, state)).toBe(true);
    }
  });
});
