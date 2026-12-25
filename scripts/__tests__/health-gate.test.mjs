// The required `health` check is a gate job over health-scripts and
// health-rust (#5258). These tests run its real verdict script with bash over
// every child outcome, and keep its `needs` equal to the workflow's children.
import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vite-plus/test";
import { parse } from "yaml";

const root = fileURLToPath(new URL("../..", import.meta.url));
const workflow = parse(readFileSync(resolve(root, ".github/workflows/health.yml"), "utf8"));
const gate = workflow.jobs.health;
const verdict = gate.steps[0];

// Jobs of health.yml that are not children of the gate: the detector, the
// separately required `build (no-v8)`, the optional md-wasm jobs and the gate.
const NOT_CHILDREN = new Set([
  "changed-files",
  "build-no-v8",
  "wasm-md",
  "wasm-md-browser",
  "health",
]);
const children = Object.keys(workflow.jobs).filter((id) => !NOT_CHILDREN.has(id));
const resultVar = (child) => `RESULT_${child.toUpperCase().replaceAll("-", "_")}`;

function run(results, { detector = "success", docsOnly = "false" } = {}) {
  const env = { PATH: process.env.PATH, DETECTOR_RESULT: detector, DOCS_ONLY: docsOnly };
  env.HEALTH_CHILDREN = verdict.env.HEALTH_CHILDREN;
  for (const [child, result] of Object.entries(results)) {
    if (result !== undefined) env[resultVar(child)] = result;
  }
  return spawnSync("bash", ["-c", verdict.run], { env, encoding: "utf8" });
}
const all = (result) => Object.fromEntries(children.map((child) => [child, result]));

describe("health gate wiring", () => {
  it("keeps the required name and reports on every run", () => {
    expect(gate.name).toBe("health");
    expect(gate.if).toBe("${{ always() }}");
  });

  it("needs every child, and checks every child by name", () => {
    expect(children.length).toBeGreaterThanOrEqual(2);
    expect([...gate.needs].sort()).toEqual(["changed-files", ...children].sort());
    expect(verdict.env.HEALTH_CHILDREN.split(/\s+/).sort()).toEqual([...children].sort());
    for (const child of children) {
      expect(verdict.env[resultVar(child)]).toBe(`\${{ needs.${child}.result }}`);
    }
    expect(verdict.env.DETECTOR_RESULT).toBe("${{ needs.changed-files.result }}");
    expect(verdict.env.DOCS_ONLY).toBe("${{ needs.changed-files.outputs.docs_only }}");
  });

  it("lets wasm-md-browser wait only for the job that uploads the binary", () => {
    const needs = workflow.jobs["wasm-md-browser"].needs;
    expect(needs).toContain("health-rust");
    expect(needs).not.toContain("health");
  });
});

describe("health gate verdict (real script, bash)", () => {
  it("passes when every child succeeded", () => {
    expect(run(all("success")).status).toBe(0);
    expect(run(all("success"), { docsOnly: "true" }).status).toBe(0);
  });

  it("passes on a docs-only change where every child was skipped", () => {
    expect(run(all("skipped"), { docsOnly: "true" }).status).toBe(0);
  });

  for (const bad of ["failure", "cancelled", "skipped", "", undefined]) {
    it(`fails when one child ended '${bad}' outside a docs-only change`, () => {
      for (const child of children) {
        const results = { ...all("success"), [child]: bad };
        const out = run(results);
        expect(out.status).not.toBe(0);
        expect(out.stdout).toContain(`::error::health: ${child}`);
      }
    });
  }

  for (const bad of ["failure", "cancelled"]) {
    it(`fails on a docs-only change when one child ended '${bad}'`, () => {
      for (const child of children) {
        expect(run({ ...all("skipped"), [child]: bad }, { docsOnly: "true" }).status).not.toBe(0);
      }
    });
  }

  it("fails closed when the detector did not succeed or its output is missing", () => {
    for (const detector of ["failure", "cancelled", "skipped"]) {
      expect(run(all("skipped"), { detector, docsOnly: "true" }).status).not.toBe(0);
    }
    expect(run(all("skipped"), { docsOnly: "" }).status).not.toBe(0);
  });
});
