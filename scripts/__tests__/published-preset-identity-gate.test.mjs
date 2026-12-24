import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vite-plus/test";
import {
  FATAL_CONSOLE_TYPES,
  consoleOracleFailures,
  isFatalConsoleMessage,
} from "../../tests/published-preset-identity/console-policy.mjs";
import { parseBinaryMode } from "../../tests/published-preset-identity/carrier.mjs";
import { skipRecord } from "../../tests/published-preset-identity/record-skip.mjs";
import { runs, stepIf, workflowStepBlock } from "./helpers/workflow-step-gate.mjs";

const root = join(dirname(fileURLToPath(import.meta.url)), "..", "..");
const read = (path) => readFileSync(join(root, path), "utf8");

// #5223: the fixture runs in health (debug build) and in Scaffold E2E
// (release build) until the evidence of both matches.
const LANES = [
  {
    lane: "health.yml",
    workflow: read(".github/workflows/health.yml"),
    bin: "build_binary",
    binaryPath: "${{ runner.temp }}/zfb-pinned/zfb",
  },
  {
    lane: "node-free-smoke.yml scaffold-e2e",
    workflow: read(".github/workflows/node-free-smoke.yml"),
    bin: "release_binary",
    binaryPath: "${{ runner.temp }}/zfb-release/zfb",
  },
];

describe.each(LANES)("published-preset fixture gate in $lane (#4177)", (lane) => {
  const { workflow, bin } = lane;
  const stepBlock = (marker) => workflowStepBlock(workflow, marker);
  const fixture = stepBlock("name: Published-preset runtime identity fixture (#3331)");
  const record = stepBlock("name: Record published-preset fixture prerequisite skip (#4177)");
  const upload = stepBlock("name: Upload published-preset identity evidence (#3331)");
  const ok = () => ({ [bin]: "success", chromium: "success" });

  function simulate(state) {
    const fixtureRuns = runs(fixture, state);
    const outcomes = { ...state.outcomes, published_preset: fixtureRuns ? "success" : "skipped" };
    return {
      fixture: fixtureRuns,
      record: runs(record, { ...state, outcomes }),
      upload: runs(upload, { ...state, outcomes }),
    };
  }

  it("names both prerequisite steps the gate depends on", () => {
    expect(workflow).toMatch(new RegExp(`^ {6}(?:- | {2})id: ${bin}$`, "m"));
    expect(workflow).toMatch(/^ {8}id: chromium$/m);
    expect(fixture).toMatch(/^ {8}id: published_preset$/m);
    expect(stepIf(fixture)).toBe(
      `!cancelled() && steps.${bin}.outcome == 'success' && steps.chromium.outcome == 'success'`,
    );
    expect(record).toContain(`PREREQ_BUILD_BINARY: \${{ steps.${bin}.outcome }}`);
    expect(record).toContain("PREREQ_CHROMIUM: ${{ steps.chromium.outcome }}");
  });

  // #4910: the transition pin to the installed carrier is gone; the fixture builds
  // the published presets with this commit's zfb again.
  it("runs the fixture on this commit's binary, not an installed carrier", () => {
    expect(fixture).not.toContain("ZFB_PRESET_BINARY");
    expect(parseBinaryMode(undefined)).toBe("workspace");
    expect(fixture.split("\n")).toContain(`          ZFB_BIN: ${lane.binaryPath}`);
  });

  it("sets ZFB_PRESET_BINARY nowhere in the workflow, so installed mode cannot creep back", () => {
    expect(workflow).not.toContain("ZFB_PRESET_BINARY");
  });

  it("keeps the fixture a hard failure: no continue-on-error, no always()", () => {
    for (const block of [fixture, record]) expect(block).not.toContain("continue-on-error");
    expect(stepIf(fixture)).not.toContain("always()");
  });

  it("runs when its prerequisites succeeded", () => {
    expect(simulate({ outcomes: ok() })).toEqual({ fixture: true, record: false, upload: true });
  });

  it("still runs after an unrelated earlier failure", () => {
    expect(simulate({ outcomes: ok(), failed: true })).toEqual({
      fixture: true,
      record: false,
      upload: true,
    });
  });

  it.each([
    ["the binary step failed", "failure", "success"],
    ["the binary step was skipped", "skipped", "success"],
    ["the Chromium install failed", "success", "failure"],
  ])("records an explicit skip when %s", (_label, binary, browser) => {
    const outcomes = { [bin]: binary, chromium: browser };
    expect(simulate({ outcomes, failed: true })).toEqual({
      fixture: false,
      record: true,
      upload: true,
    });
  });

  it("records an explicit skip on cancellation", () => {
    expect(simulate({ outcomes: ok(), cancelled: true })).toEqual({
      fixture: false,
      record: true,
      upload: true,
    });
  });
});

describe("health.yml builds the binary the fixture uses (#4930)", () => {
  const workflow = LANES[0].workflow;
  it("pins the build_binary output", () => {
    expect(workflowStepBlock(workflow, "id: build_binary")).toMatch(
      /^ {8}run: cargo build --workspace --all-targets$/m,
    );
  });
});

describe("published-preset skip record (#4177)", () => {
  it("names the unmet prerequisite and is never a pass", () => {
    const value = skipRecord({
      outcomes: { build_binary: "failure", chromium: "success" },
      jobStatus: "failure",
    });
    expect(value).toMatchObject({
      status: "skipped",
      reason: "prerequisite-not-met",
      unmet: ["build_binary"],
      prerequisites: { build_binary: "failure", chromium: "success" },
    });
  });

  it("distinguishes cancellation", () => {
    const value = skipRecord({
      outcomes: { build_binary: "success", chromium: "success" },
      jobStatus: "cancelled",
    });
    expect(value).toMatchObject({ status: "skipped", reason: "cancelled", unmet: [] });
  });

  it("refuses to record a skip the gate should not have produced", () => {
    expect(() =>
      skipRecord({
        outcomes: { build_binary: "success", chromium: "success" },
        jobStatus: "failure",
      }),
    ).toThrow(/every prerequisite succeeded/);
  });
});

describe("published-preset positive console oracle (#4177)", () => {
  it("treats warnings as fatal alongside errors", () => {
    expect(FATAL_CONSOLE_TYPES).toEqual(["error", "warning"]);
    expect(isFatalConsoleMessage("warning")).toBe(true);
    expect(isFatalConsoleMessage("error")).toBe(true);
    for (const type of ["log", "info", "debug"]) expect(isFatalConsoleMessage(type)).toBe(false);
  });

  it("fails on a warning, an error or a page error", () => {
    expect(consoleOracleFailures({ console: ["warning: deprecated"], pageErrors: [] })).toEqual([
      "console errors/warnings: warning: deprecated",
    ]);
    expect(consoleOracleFailures({ console: ["error: boom"], pageErrors: [] })).toHaveLength(1);
    expect(consoleOracleFailures({ console: [], pageErrors: ["TypeError"] })).toEqual([
      "page errors: TypeError",
    ]);
    expect(consoleOracleFailures({ console: [], pageErrors: [] })).toEqual([]);
  });

  it("is wired into the harness with no allowlist", () => {
    const harness = readFileSync(join(root, "tests/published-preset-identity/run.mjs"), "utf8");
    expect(harness).toContain("isFatalConsoleMessage(message.type())");
    expect(harness).toContain("failures.push(...consoleOracleFailures(facts));");
    expect(harness).not.toMatch(/allowlist|ignoreWarning/i);
  });
});
