// The docs build runs as two jobs under Docs gate (#5259 K9): the root build
// and the genuine subpath build. These tests keep the two jobs' checks equal
// to the former single job's, and run the gate's real verdict script with
// bash over every build outcome.
import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vite-plus/test";
import { parse } from "yaml";

const root = fileURLToPath(new URL("../..", import.meta.url));
const workflow = parse(readFileSync(resolve(root, ".github/workflows/docs-checks.yml"), "utf8"));
const build = workflow.jobs.build;
const subpath = workflow.jobs["build-subpath"];
const gate = workflow.jobs["docs-gate"];
const verdict = gate.steps[0];

// The single build job's steps before the split, in order.
const BEFORE = [
  "Checkout repository",
  "Setup Node.js",
  "Install dependencies",
  "Check generated guide preview sources",
  "Check generated English utility references",
  "Check generated Japanese utility references",
  "Audit exact wind docs and source coverage",
  "Test utility reference generator contract",
  "Build docs",
  "Type-check docs",
  "Validate emitted HTML",
  "Assert emitted island markers",
  "Check Cloudflare CLI pin",
  "Test built docs verification contracts",
  "Audit built routes and anchors",
  "Audit built Markdown links and fragments",
  "Install Chromium",
  "Confirm root docs previews in Chromium",
  "Package validated root docs for preview",
  "Request a page from the packaged docs preview",
  "Build genuine subpath docs",
  "Audit subpath built routes and anchors",
  "Audit subpath Markdown links and fragments",
  "Confirm subpath docs previews in Chromium",
  "Upload validated root docs output",
  "Upload browser evidence",
];
// Setup that both jobs need, and the evidence upload each job does for itself.
const SHARED = [
  "Checkout repository",
  "Setup Node.js",
  "Install dependencies",
  "Install Chromium",
  "Upload browser evidence",
];
const SUBPATH_CHECKS = [
  "Build genuine subpath docs",
  "Audit subpath built routes and anchors",
  "Audit subpath Markdown links and fragments",
  "Confirm subpath docs previews in Chromium",
];
const names = (job) => job.steps.map((step) => step.name);

describe("docs build split", () => {
  it("runs every former step in exactly one job, apart from shared setup", () => {
    const rootChecks = names(build).filter((name) => !SHARED.includes(name));
    const subpathChecks = names(subpath).filter((name) => !SHARED.includes(name));
    expect(subpathChecks).toEqual(SUBPATH_CHECKS);
    expect(rootChecks).toEqual(
      BEFORE.filter((name) => !SHARED.includes(name) && !SUBPATH_CHECKS.includes(name)),
    );
    for (const job of [build, subpath]) expect(names(job)).toEqual(expect.arrayContaining(SHARED));
  });

  it("keeps the subpath job on the same detector and gate", () => {
    expect(subpath.needs).toBe("changed-files");
    expect(subpath.if).toBe(build.if);
    expect(gate.needs).toContain("build-subpath");
    expect(verdict.env.SUBPATH_BUILD_RESULT).toBe("${{ needs.build-subpath.result }}");
    expect(verdict.env.BUILD_RESULT).toBe("${{ needs.build.result }}");
  });

  it("gives each job its own evidence artifact", () => {
    const evidence = (job) =>
      job.steps.find((step) => step.name === "Upload browser evidence").with.name;
    expect(evidence(build)).not.toBe(evidence(subpath));
  });
});

function run({ rootBuild, subpathBuild, docs }) {
  const env = {
    PATH: process.env.PATH,
    DETECTOR_RESULT: "success",
    BUILD_RESULT: rootBuild,
    SUBPATH_BUILD_RESULT: subpathBuild,
    WIND_CHANGED: "false",
    WIND_RESULT: "skipped",
    DOCS_ONLY: "false",
    DOCS_ONLY_RESULT: "skipped",
  };
  if (docs !== undefined) env.DOCS_CHANGED = docs;
  return spawnSync("bash", ["-c", verdict.run], { env, encoding: "utf8" });
}

describe("Docs gate verdict over the two builds (real script, bash)", () => {
  it("passes when both builds succeeded", () => {
    expect(run({ rootBuild: "success", subpathBuild: "success", docs: "true" }).status).toBe(0);
  });

  it("passes when both builds were skipped on an untouched docs closure", () => {
    expect(run({ rootBuild: "skipped", subpathBuild: "skipped", docs: "false" }).status).toBe(0);
  });

  for (const bad of ["failure", "cancelled", "skipped", ""]) {
    it(`fails when one build ended '${bad}' and docs changed`, () => {
      const a = run({ rootBuild: "success", subpathBuild: bad, docs: "true" });
      expect(a.status).not.toBe(0);
      expect(a.stdout).toContain("subpath");
      const b = run({ rootBuild: bad, subpathBuild: "success", docs: "true" });
      expect(b.status).not.toBe(0);
      expect(b.stdout).toContain("root");
    });
  }

  for (const bad of ["failure", "cancelled"]) {
    it(`fails when one build ended '${bad}' even with docs untouched`, () => {
      expect(run({ rootBuild: "skipped", subpathBuild: bad, docs: "false" }).status).not.toBe(0);
      expect(run({ rootBuild: bad, subpathBuild: "skipped", docs: "false" }).status).not.toBe(0);
    });
  }

  it("fails closed when one build was skipped and the detector output is missing", () => {
    expect(run({ rootBuild: "success", subpathBuild: "skipped" }).status).not.toBe(0);
    expect(run({ rootBuild: "skipped", subpathBuild: "skipped", docs: "" }).status).not.toBe(0);
  });
});
