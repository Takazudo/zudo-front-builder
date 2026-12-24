// The health job's steps gate on their own prerequisites instead of the
// implicit success(), so one red check does not hide the others' results, and
// the Rust lane still refuses to run after a stale packdump, a failed clippy or
// a failed build. These tests evaluate the real `if:` expressions of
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
function simulate(overrides = {}, cancelBefore) {
  const steps = {};
  let failed = false,
    cancelled = false;
  const seen = [];
  for (const step of workflow.jobs.health.steps) {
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
  it("still reports the fast checks and the Rust lane after early tests fail", () => {
    const run = simulate({ workspace_tests: "failure" });
    for (const id of [...fastChecks, "workspace_clippy", ...rustTests]) {
      expect(run.seen).toContain(id);
    }
    expect(run.result).toBe("failure");
    for (const id of [...fastChecks, "workspace_clippy", ...rustTests]) {
      const step = workflow.jobs.health.steps.find((s) => (s.id ?? s.name ?? s.run) === id);
      expect(step["continue-on-error"]).toBeUndefined();
    }
  });
  it("evaluates the Scanner browser consumer on its own prerequisites", () => {
    const scanner = "Scanner boundary acceptance (Chromium)";
    const early = simulate({ workspace_tests: "failure" });
    expect(early.seen).toContain(scanner);
    expect(early.result).toBe("failure");
    expect(simulate({ workspace_nextest: "failure" }).seen).not.toContain(scanner);
    expect(simulate({ chromium: "failure" }).seen).not.toContain(scanner);
    expect(simulate({ build_binary: "failure" }).seen).not.toContain(scanner);
    expect(simulate({}, scanner).seen).not.toContain(scanner);
  });
  it("does not start a fast check or clippy after cancellation", () => {
    for (const id of [...fastChecks, "workspace_clippy"]) {
      const run = simulate({}, id);
      expect(run.seen).not.toContain(id);
      expect(run.result).toBe("cancelled");
    }
  });
  it("lints and tests nothing after a stale packdump", () => {
    const run = simulate({ packdump: "failure" });
    for (const id of ["workspace_clippy", ...rustTests]) expect(run.seen).not.toContain(id);
    expect(run.result).toBe("failure");
  });
  it("keeps the clippy short-circuit and the build prerequisite for the Rust tests", () => {
    const lint = simulate({ workspace_clippy: "failure" });
    for (const id of rustTests) expect(lint.seen).not.toContain(id);
    expect(lint.result).toBe("failure");
    const build = simulate({ build_binary: "failure" });
    for (const id of ["workspace_clippy", ...rustTests]) expect(build.seen).not.toContain(id);
    expect(build.result).toBe("failure");
    const setup = simulate({ native_prerequisites: "failure" });
    for (const id of [...fastChecks, "workspace_clippy", ...rustTests]) {
      expect(setup.seen).not.toContain(id);
    }
    for (const id of rustTests) expect(simulate({}, id).seen).not.toContain(id);
  });
  it("keeps health red when the early workspace tests fail", () => {
    expect(simulate({ workspace_tests: "failure" }).result).toBe("failure");
    expect(
      workflow.jobs.health.steps.find((s) => s.id === "workspace_tests")["continue-on-error"],
    ).toBeUndefined();
  });
});
