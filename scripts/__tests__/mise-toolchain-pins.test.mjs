// mise.toml is the Node/pnpm source of truth. Most workflows read it through
// .github/actions/setup-node-pnpm; the jobs that still pin a literal (release
// and deploy paths, base-ref or arbitrary-ref checkouts) and the version files
// for other managers must stay on the same pins.
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vite-plus/test";
import { parse } from "yaml";
import { scriptsDir } from "./helpers/darwin-fixture.mjs";

const rootDir = join(scriptsDir, "..");
const read = (path) => readFileSync(join(rootDir, path), "utf8");

function misePin(tool) {
  const tools = read("mise.toml").split(/^\[tools\]\s*$/m)[1] ?? "";
  const match = tools.match(new RegExp(`^${tool}\\s*=\\s*"([^"]+)"`, "m"));
  if (!match) throw new Error(`mise.toml has no [tools] ${tool} pin`);
  return match[1];
}

// Deliberate non-workspace Node pins: the 24.0.0 native-addon floor and the
// 24.14.0 island-size byte oracle. Every other literal must equal mise.toml.
const NODE_ORACLE_PINS = new Set(["24.0.0", "24.14.0"]);

function workflowSteps() {
  const dir = join(rootDir, ".github", "workflows");
  const steps = [];
  for (const file of readdirSync(dir).filter((f) => /\.ya?ml$/.test(f))) {
    const workflow = parse(readFileSync(join(dir, file), "utf8"));
    for (const [jobName, job] of Object.entries(workflow.jobs ?? {})) {
      for (const step of job.steps ?? []) steps.push({ where: `${file} ${jobName}`, step });
    }
  }
  return steps;
}

describe("mise.toml toolchain pins", () => {
  it("matches .node-version and .nvmrc", () => {
    expect(read(".node-version").trim()).toBe(misePin("node"));
    expect(read(".nvmrc").trim()).toBe(misePin("node"));
  });

  it("matches package.json packageManager", () => {
    const { packageManager } = JSON.parse(read("package.json"));
    expect(packageManager.split("+")[0]).toBe(`pnpm@${misePin("pnpm")}`);
  });

  it("matches every literal node-version in workflows except the oracle pins", () => {
    const mismatched = workflowSteps()
      .filter(({ step }) => String(step.uses ?? "").startsWith("actions/setup-node@"))
      .map(({ where, step }) => ({ where, version: String(step.with?.["node-version"] ?? "") }))
      .filter(({ version }) => !NODE_ORACLE_PINS.has(version) && version !== misePin("node"));
    expect(mismatched).toEqual([]);
  });

  it("matches every explicit pnpm/action-setup version in workflows", () => {
    const mismatched = workflowSteps()
      .filter(({ step }) => String(step.uses ?? "").startsWith("pnpm/action-setup@"))
      .filter(({ step }) => step.with?.version !== undefined)
      .filter(({ step }) => String(step.with.version) !== misePin("pnpm"))
      .map(({ where }) => where);
    expect(mismatched).toEqual([]);
  });
});
