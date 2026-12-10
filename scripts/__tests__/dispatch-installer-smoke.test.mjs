// Offline tests for scripts/release/dispatch-installer-smoke.mjs (#5015): a fake
// `gh` answers every call; nothing reaches GitHub and nothing is dispatched.
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, it } from "vite-plus/test";
import { GhError } from "../release/gh.mjs";
import {
  SMOKE_JOB_NAME,
  classifyRun,
  ensureInstallerSmoke,
  main,
} from "../release/dispatch-installer-smoke.mjs";

const VERSION = "8.3.2";
const TAG = `v${VERSION}`;
const SHA = "a".repeat(40);
const OTHER = "b".repeat(40);
const NOW = Date.parse("2026-12-10T10:00:00Z");

const run = (over = {}) => ({
  databaseId: 100,
  status: "completed",
  conclusion: "success",
  event: "workflow_dispatch",
  headBranch: TAG,
  headSha: SHA,
  createdAt: "2026-12-10T09:00:00Z",
  url: "https://github.com/o/r/actions/runs/100",
  ...over,
});
const smoke = (status, conclusion) => ({ name: SMOKE_JOB_NAME, status, conclusion });

// world: { runs, jobs: {id: [jobs]}, tagSha, dispatchError, afterDispatch(world) }
function makeIo(world) {
  const calls = [];
  return {
    calls,
    repo: "o/r",
    now: () => NOW,
    sleep: async () => {},
    log: () => {},
    gh(args) {
      calls.push(args);
      const joined = args.join(" ");
      if (args[0] === "api" && joined.includes("git/ref/tags/")) {
        return JSON.stringify({ object: { type: "commit", sha: world.tagSha ?? SHA } });
      }
      if (args[0] === "run" && args[1] === "list") return JSON.stringify(world.runs);
      if (args[0] === "run" && args[1] === "view") {
        return JSON.stringify({ jobs: world.jobs[args[2]] ?? [] });
      }
      if (args[0] === "workflow" && args[1] === "run") {
        if (world.dispatchError) {
          throw new GhError(args, { stderr: world.dispatchError, status: 1 });
        }
        world.runs = [...world.runs, ...(world.created ?? [])];
        return "";
      }
      throw new Error(`unexpected gh call: ${joined}`);
    },
  };
}
const dispatches = (io) => io.calls.filter((c) => c[0] === "workflow" && c[1] === "run");
const go = (world) => {
  const io = makeIo(world);
  return ensureInstallerSmoke(io, { version: VERSION, sha: SHA }).then(
    (result) => ({ result, io }),
    (error) => ({ error, io }),
  );
};
const created = (over = {}) =>
  run({
    databaseId: 200,
    event: "workflow_dispatch",
    status: "queued",
    conclusion: "",
    createdAt: "2026-12-10T10:00:05Z",
    ...over,
  });

describe("installer smoke reuse rule", () => {
  it("reuses a run that is in flight", async () => {
    const { result, io } = await go({
      runs: [run({ status: "in_progress", conclusion: "" })],
      jobs: { 100: [smoke("in_progress", "")] },
    });
    expect(result).toMatchObject({ kind: "reused", run: { databaseId: 100 } });
    expect(dispatches(io)).toEqual([]);
  });

  it("reuses a completed run whose smoke-released job succeeded", async () => {
    const { result, io } = await go({
      runs: [run()],
      jobs: { 100: [smoke("completed", "success")] },
    });
    expect(result.kind).toBe("reused");
    expect(dispatches(io)).toEqual([]);
  });

  for (const conclusion of ["skipped", "failure", "cancelled"]) {
    it(`dispatches when the completed run's smoke job was ${conclusion}`, async () => {
      const world = {
        runs: [run({ conclusion: conclusion === "failure" ? "failure" : "success" })],
        jobs: { 100: [smoke("completed", conclusion)] },
        created: [created()],
      };
      const { result, io } = await go(world);
      expect(result).toMatchObject({ kind: "dispatched", run: { databaseId: 200 } });
      expect(dispatches(io)).toEqual([
        [
          "workflow",
          "run",
          "node-free-smoke.yml",
          "--repo",
          "o/r",
          "--ref",
          `refs/tags/${TAG}`,
          "-f",
          `release_tag=${TAG}`,
        ],
      ]);
    });
  }

  it("does not trust a green workflow whose smoke job is absent", async () => {
    const { result } = await go({ runs: [run()], jobs: { 100: [] }, created: [created()] });
    expect(result.kind).toBe("dispatched");
  });

  it("does not reuse an in-flight run whose smoke job already finished unsuccessfully", async () => {
    const { result } = await go({
      runs: [run({ status: "in_progress", conclusion: "" })],
      jobs: { 100: [smoke("completed", "skipped")] },
      created: [created()],
    });
    expect(result.kind).toBe("dispatched");
  });

  it("dispatches when the only matching run built another SHA", async () => {
    const { result } = await go({
      runs: [run({ headSha: OTHER })],
      jobs: { 100: [smoke("completed", "success")] },
      created: [created()],
    });
    expect(result.kind).toBe("dispatched");
  });

  it("ignores runs of other events and other branches", async () => {
    const { result } = await go({
      runs: [run({ event: "push" }), run({ databaseId: 101, headBranch: "main" })],
      jobs: { 100: [smoke("completed", "success")], 101: [smoke("completed", "success")] },
      created: [created()],
    });
    expect(result.kind).toBe("dispatched");
  });

  it("prefers the newest reusable run", async () => {
    const { result } = await go({
      runs: [
        run({ databaseId: 1, createdAt: "2026-12-10T08:00:00Z" }),
        run({ databaseId: 2, createdAt: "2026-12-10T09:30:00Z" }),
      ],
      jobs: { 1: [smoke("completed", "success")], 2: [smoke("completed", "success")] },
    });
    expect(result.run.databaseId).toBe(2);
  });

  it("classifyRun does not reuse an in-flight run whose jobs are not created yet", () => {
    // Its smoke job's gate is undecided: a mistyped release_tag would skip it.
    expect(classifyRun(run({ status: "queued" }), { jobs: [], job: undefined }).reuse).toBe(false);
  });

  it("classifyRun reuses an in-flight run once its smoke job is queued", () => {
    const jobs = [smoke("queued", null)];
    expect(classifyRun(run({ status: "in_progress" }), { jobs, job: jobs[0] }).reuse).toBe(true);
  });

  it("never considers a workflow_run installer (it carries the default branch ref/SHA)", async () => {
    const { result, io } = await go({
      runs: [run({ event: "workflow_run" })],
      jobs: { 100: [smoke("completed", "success")] },
      created: [created()],
    });
    expect(result.kind).toBe("dispatched");
    expect(dispatches(io)).toHaveLength(1);
  });
});

describe("installer smoke dispatch safety", () => {
  it("refuses when the tag is not at the release source", async () => {
    const { error, io } = await go({ runs: [], jobs: {}, tagSha: OTHER });
    expect(error.code).toBe("TAG_NOT_AT_SOURCE");
    expect(dispatches(io)).toEqual([]);
  });

  it("fails when the dispatched run is not at the tag commit", async () => {
    const { error } = await go({
      runs: [],
      jobs: {},
      created: [created({ headSha: OTHER })],
    });
    expect(error.code).toBe("DISPATCHED_RUN_WRONG_SOURCE");
  });

  it("fails closed when the dispatched run never appears", async () => {
    const { error } = await go({ runs: [], jobs: {}, created: [] });
    expect(error.code).toBe("DISPATCH_READBACK_PENDING");
  });

  it("does not adopt a pre-existing dispatch run as the new one", async () => {
    const stale = created({ databaseId: 150, conclusion: "failure", status: "completed" });
    const { result } = await go({
      runs: [stale],
      jobs: { 150: [smoke("completed", "failure")] },
      created: [created()],
    });
    expect(result.run.databaseId).toBe(200);
  });

  it("refuses a truncated run list instead of guessing", async () => {
    const runs = Array.from({ length: 100 }, (_, i) => run({ databaseId: i + 1, headSha: OTHER }));
    const { error } = await go({ runs, jobs: {} });
    expect(error.code).toBe("RUNS_TRUNCATED");
  });

  it("rejects malformed version and SHA", async () => {
    const io = makeIo({ runs: [], jobs: {} });
    await expect(ensureInstallerSmoke(io, { version: "x", sha: SHA })).rejects.toThrow(/version/);
    await expect(ensureInstallerSmoke(io, { version: VERSION, sha: "abc" })).rejects.toThrow(/SHA/);
  });
});

describe("installer smoke CLI", () => {
  const files = () => {
    const dir = mkdtempSync(join(tmpdir(), "zfb-installer-dispatch-"));
    return { output: join(dir, "out"), summary: join(dir, "summary") };
  };

  it("exits non-zero with the API message when the dispatch fails", async () => {
    const { output, summary } = files();
    writeFileSync(output, "");
    const lines = [];
    const io = makeIo({ runs: [], jobs: {}, dispatchError: "HTTP 403: Resource not accessible" });
    io.log = (line) => lines.push(line);
    const code = await main(["--version", VERSION, "--sha", SHA], {
      io,
      env: { GITHUB_OUTPUT: output, GITHUB_STEP_SUMMARY: summary },
    });
    expect(code).toBe(1);
    expect(lines.join("\n")).toContain("HTTP 403: Resource not accessible");
    expect(readFileSync(output, "utf8")).toBe("");
    expect(readFileSync(summary, "utf8")).toContain("HTTP 403: Resource not accessible");
  });

  it("writes the run id and kind to the job output and summary", async () => {
    const { output, summary } = files();
    writeFileSync(output, "");
    const io = makeIo({
      runs: [run()],
      jobs: { 100: [smoke("completed", "success")] },
    });
    const code = await main(["--version", VERSION, "--sha", SHA], {
      io,
      env: { GITHUB_OUTPUT: output, GITHUB_STEP_SUMMARY: summary },
    });
    expect(code).toBe(0);
    expect(readFileSync(output, "utf8")).toBe("installer_run_id=100\ninstaller_kind=reused\n");
    expect(readFileSync(summary, "utf8")).toContain("`reused`");
  });

  it("exits 2 on a usage error", async () => {
    expect(await main(["--version", VERSION], { io: makeIo({ runs: [], jobs: {} }) })).toBe(2);
  });
});
