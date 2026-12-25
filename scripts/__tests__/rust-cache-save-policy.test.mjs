// Only a push to main saves a Rust cache (#5259). A PR-scoped save can only be
// restored by that PR's re-runs, and one cold PR run saved about 6.3 GB, so
// PR saves evicted main's caches from the repository's 10 GB budget. Release
// workflows keep their own policy and are not checked here.
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vite-plus/test";
import { parse } from "yaml";

const dir = fileURLToPath(new URL("../../.github/workflows", import.meta.url));
const SAVE_IF = "${{ github.event_name == 'push' && github.ref == 'refs/heads/main' }}";
const RELEASE = new Set(["release.yml", "release-coordinator.yml"]);

const cacheSteps = [];
for (const file of readdirSync(dir).filter((name) => /\.ya?ml$/.test(name))) {
  const workflow = parse(readFileSync(join(dir, file), "utf8"));
  const on = workflow.on ?? workflow[true] ?? {};
  const triggers = typeof on === "string" ? [on] : Array.isArray(on) ? on : Object.keys(on);
  for (const [job, body] of Object.entries(workflow.jobs ?? {}))
    for (const step of body.steps ?? [])
      if (String(step.uses ?? "").startsWith("Swatinem/rust-cache@"))
        cacheSteps.push({ file, job, step, onPullRequest: triggers.includes("pull_request") });
}

describe("rust-cache save policy", () => {
  it("finds the caches it governs", () => {
    const governed = cacheSteps.filter((c) => c.onPullRequest && !RELEASE.has(c.file));
    expect(governed.map((c) => `${c.file}:${c.job}`).sort()).toEqual([
      "docs-checks.yml:wind-previews",
      "health.yml:build-no-v8",
      "health.yml:health-rust",
      "health.yml:wasm-md",
      "node-free-smoke.yml:build-binary",
      "wind-computed-style.yml:wind-computed-style",
    ]);
  });

  it.each(cacheSteps.filter((c) => c.onPullRequest && !RELEASE.has(c.file)))(
    "$file $job saves only on a push to main",
    ({ step }) => {
      expect(step.with?.["save-if"]).toBe(SAVE_IF);
    },
  );

  it("keeps the scheduled quarantine-heavy run on health's exact inputs", () => {
    const exam = cacheSteps.find((c) => c.file === "exam.yml" && c.step.with?.["shared-key"]);
    const health = cacheSteps.find((c) => c.file === "health.yml" && c.job === "health-rust");
    expect(exam.step.with).toEqual(health.step.with);
  });

  it("leaves the release workflows' caches alone", () => {
    for (const c of cacheSteps.filter((c) => RELEASE.has(c.file)))
      expect(c.step.with?.["save-if"]).toBeUndefined();
  });
});
