// The full Wind lane runs on main as its own workflow (#5259 K11), outside
// the required `health` check. Pull requests keep the Chromium lane inside
// health-rust.
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vite-plus/test";
import { parse } from "yaml";

const read = (name) =>
  parse(
    readFileSync(
      fileURLToPath(new URL(`../../.github/workflows/${name}`, import.meta.url)),
      "utf8",
    ),
  );
const windFull = read("wind-full.yml");
const health = read("health.yml");
const job = windFull.jobs["wind-full"];
const healthRust = health.jobs["health-rust"];
const step = (steps, predicate) => {
  const found = steps.find(predicate);
  expect(found).toBeDefined();
  return found;
};
const named = (name) => (s) => s.name === name;
const isCache = (s) => String(s.uses ?? "").startsWith("Swatinem/rust-cache@");

describe("wind-full workflow", () => {
  it("runs for every main push and by hand, never for a pull request", () => {
    const on = windFull.on ?? windFull[true];
    expect(Object.keys(on).sort()).toEqual(["push", "workflow_dispatch"]);
    expect(on.push.branches).toEqual(["main"]);
    expect(on.workflow_dispatch.inputs.wind_full.default).toBe(true);
  });

  it("is never cancelled by a later main push", () => {
    expect(windFull.concurrency).toEqual({
      group: "wind-full-${{ github.sha }}",
      "cancel-in-progress": false,
    });
    expect(job.name).toBe("wind-full");
  });

  it("runs the full lane, routed and asserted as full", () => {
    expect(step(job.steps, named("Required Wind comparison and shipping evidence")).run).toBe(
      "bash scripts/wind-compatibility/ci-run.sh full",
    );
    const route = step(job.steps, named("Route Wind compatibility evidence"));
    expect(route.run).toContain("node scripts/wind-compatibility/ci-route.mjs");
    expect(route.run).toContain("grep -qx 'mode=full'");
    const evidence = step(job.steps, named("Retain Wind evidence and exact runner inputs"));
    expect(evidence.if).toBe("always()");
    expect(evidence.with.name).toBe("wind-required-health-evidence");
  });

  it("restores health-rust's cache without saving it, with the same identity and v8 repair", () => {
    const cache = step(job.steps, isCache);
    const healthCache = step(healthRust.steps, isCache);
    expect(cache.uses).toBe(healthCache.uses);
    expect(cache.with["prefix-key"]).toBe(healthCache.with["prefix-key"]);
    expect(cache.with["shared-key"]).toBe(healthCache.with["shared-key"]);
    expect(cache.with["save-if"]).toBe(false);
    for (const name of [
      "Compute Rust cache identity",
      "Re-run the v8 build script when its archive is absent",
    ])
      expect(step(job.steps, named(name)).run).toBe(step(healthRust.steps, named(name)).run);
    expect(job.env).toEqual({ CARGO_PROFILE_DEV_DEBUG: healthRust.env.CARGO_PROFILE_DEV_DEBUG });
  });
});

describe("health keeps only the pull-request Wind lane", () => {
  it("routes Wind only on pull requests and has no manual full input", () => {
    const route = step(healthRust.steps, named("Route required Wind compatibility evidence"));
    expect(route.if).toBe("${{ github.event_name == 'pull_request' }}");
    expect(route.env.WIND_FULL).toBeUndefined();
    const on = health.on ?? health[true];
    expect(on.workflow_dispatch.inputs.wind_full).toBeUndefined();
  });

  it("drops the full-lane-only steps", () => {
    for (const name of [
      "Free disk space for full Wind lane (issue #4376)",
      "Report disk headroom after full Wind lane (issue #4376)",
    ])
      expect(healthRust.steps.some(named(name))).toBe(false);
    expect(JSON.stringify(healthRust)).not.toContain("health-wind-full");
  });
});
