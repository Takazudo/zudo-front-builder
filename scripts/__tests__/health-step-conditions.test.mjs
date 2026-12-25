// The health-scripts and health-rust jobs (#5258) gate their steps on their
// own prerequisites instead of the implicit success(), so one red check does
// not hide the others' results, and the Rust lane still refuses to run after a
// stale packdump, a failed clippy or a failed build. These tests evaluate the real `if:` expressions of
// .github/workflows/health.yml over synthetic step outcomes (moved from the
// retired island-size evidence suite, #5253).
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vite-plus/test";
import { parse } from "yaml";

const root = fileURLToPath(new URL("../..", import.meta.url));
const workflow = parse(readFileSync(resolve(root, ".github/workflows/health.yml"), "utf8"));
// Execute actual YAML conditions with GitHub's implicit success() default.
// Only expensive commands/actions are replaced by synthetic outcome fixtures.
function simulate(job, overrides = {}, cancelBefore) {
  const steps = {};
  let failed = false,
    cancelled = false;
  const seen = [];
  for (const step of workflow.jobs[job].steps) {
    const id = step.id ?? step.name ?? step.run ?? step.uses;
    if (id === cancelBefore) cancelled = true;
    const expression = String(step.if ?? "success()").replace(/^\$\{\{\s*|\s*\}\}$/g, "");
    // Conditions over prior step outcomes/outputs and status functions are
    // evaluated; ones that read event, input or other contexts stay skipped.
    const relevant =
      !step.if || !/\b(github|inputs|env|needs|matrix|runner|hashFiles)\b/.test(expression);
    let run = !failed && !cancelled;
    if (relevant && step.if) {
      const explicit = /\b(success|failure|cancelled|always)\(/.test(expression);
      run =
        (explicit || (!failed && !cancelled)) &&
        // oxlint-disable-next-line typescript/no-implied-eval -- evaluates a translated workflow condition
        Function(
          "steps",
          "cancelled",
          "success",
          "failure",
          "always",
          "return (" + expression + ")",
        )(
          steps,
          () => cancelled,
          () => !failed && !cancelled,
          () => failed,
          () => true,
        );
    }
    if (!relevant) run = false;
    const outcome = run ? (overrides[id] ?? "success") : "skipped";
    if (run) seen.push(id);
    if (outcome === "failure") failed = true;
    if (outcome === "cancelled") cancelled = true;
    if (step.id) steps[step.id] = { outcome, outputs: {} };
  }
  return { steps, seen, result: cancelled ? "cancelled" : failed ? "failure" : "success" };
}
const scripts = (overrides, cancelBefore) => simulate("health-scripts", overrides, cancelBefore);
const rust = (overrides, cancelBefore) => simulate("health-rust", overrides, cancelBefore);
const step = (job, id) => workflow.jobs[job].steps.find((s) => (s.id ?? s.name ?? s.run) === id);

describe("health step conditions (synthetic outcomes)", () => {
  const fastChecks = [
    "pnpm format:check",
    "Wind policy, inventory, accounting and mutation contracts",
    "Check SSE endpoint literal ownership",
  ];
  const rustTests = [
    "Test jsx_pragma without default features (#3939)",
    "workspace_nextest",
    "cargo test --workspace --doc",
    "cargo nextest run -p zfb-md-extras --features test-utils --profile ci",
    "cargo clippy -p zfb-md-extras --features test-utils --all-targets -- -D warnings",
  ];
  it("still reports the fast checks after the early workspace tests fail", () => {
    const run = scripts({ workspace_tests: "failure" });
    for (const id of fastChecks) expect(run.seen).toContain(id);
    expect(run.result).toBe("failure");
    for (const id of fastChecks)
      expect(step("health-scripts", id)["continue-on-error"]).toBeUndefined();
  });
  it("runs the Rust lane in its own job, reading no step of health-scripts", () => {
    const ids = new Set(workflow.jobs["health-scripts"].steps.map((s) => s.id).filter(Boolean));
    ids.delete("native_prerequisites");
    for (const s of workflow.jobs["health-rust"].steps) {
      for (const id of ids) expect(String(s.if ?? "")).not.toContain(`steps.${id}.`);
    }
    const run = rust();
    for (const id of ["workspace_clippy", ...rustTests]) expect(run.seen).toContain(id);
    expect(run.result).toBe("success");
    for (const id of ["workspace_clippy", ...rustTests]) {
      expect(step("health-rust", id)["continue-on-error"]).toBeUndefined();
    }
  });
  it("evaluates the Scanner browser consumer on its own prerequisites", () => {
    const scanner = "Scanner boundary acceptance (Chromium)";
    expect(rust().seen).toContain(scanner);
    expect(rust({ workspace_nextest: "failure" }).seen).not.toContain(scanner);
    expect(rust({ chromium: "failure" }).seen).not.toContain(scanner);
    expect(rust({ build_binary: "failure" }).seen).not.toContain(scanner);
    expect(rust({}, scanner).seen).not.toContain(scanner);
  });
  it("does not start a fast check or clippy after cancellation", () => {
    for (const id of fastChecks) {
      const run = scripts({}, id);
      expect(run.seen).not.toContain(id);
      expect(run.result).toBe("cancelled");
    }
    const run = rust({}, "workspace_clippy");
    expect(run.seen).not.toContain("workspace_clippy");
    expect(run.result).toBe("cancelled");
  });
  it("lints and tests nothing after a stale packdump", () => {
    const run = rust({ packdump: "failure" });
    for (const id of ["workspace_clippy", ...rustTests]) expect(run.seen).not.toContain(id);
    expect(run.result).toBe("failure");
  });
  it("keeps the clippy short-circuit and the build prerequisite for the Rust tests", () => {
    const lint = rust({ workspace_clippy: "failure" });
    for (const id of rustTests) expect(lint.seen).not.toContain(id);
    expect(lint.result).toBe("failure");
    const build = rust({ build_binary: "failure" });
    for (const id of ["workspace_clippy", ...rustTests]) expect(build.seen).not.toContain(id);
    expect(build.result).toBe("failure");
    const setup = rust({ native_prerequisites: "failure" });
    for (const id of ["workspace_clippy", ...rustTests]) expect(setup.seen).not.toContain(id);
    for (const id of fastChecks) {
      expect(scripts({ native_prerequisites: "failure" }).seen).not.toContain(id);
    }
    for (const id of rustTests) expect(rust({}, id).seen).not.toContain(id);
  });
  it("keeps health-scripts red when the early workspace tests fail", () => {
    expect(scripts({ workspace_tests: "failure" }).result).toBe("failure");
    expect(step("health-scripts", "workspace_tests")["continue-on-error"]).toBeUndefined();
  });
});
