import { resolve } from "node:path";
import { describe, expect, it } from "vitest";
import {
  childCpuMsFromStat,
  median,
  parseArgs,
  parseTimingTable,
  summarize,
} from "../bench-build.mjs";

describe("bench-build", () => {
  it("takes the middle value, or the mean of the two middle values", () => {
    expect(median([5, 1, 3])).toBe(3);
    expect(median([4, 1, 3, 2])).toBe(2.5);
    expect(median([])).toBeNaN();
  });

  it("parses options and passes everything after -- to zfb build", () => {
    const options = parseArgs([
      "--bin",
      "/b/zfb",
      "--project",
      "/p",
      "--runs",
      "3",
      "--",
      "--minify-html",
    ]);
    expect(options).toMatchObject({
      bin: resolve("/b/zfb"),
      project: resolve("/p"),
      runs: 3,
      warmup: 1,
      extra: ["--minify-html"],
    });
  });

  it("rejects a missing binary, an unknown option and a bad run count", () => {
    expect(() => parseArgs(["--project", "/p"])).toThrow(/--bin and --project/);
    expect(() => parseArgs(["--bin", "/b", "--project", "/p", "--nope", "x"])).toThrow(
      /unknown option/,
    );
    expect(() => parseArgs(["--bin", "/b", "--project", "/p", "--runs", "0"])).toThrow(
      /whole number/,
    );
  });

  it("reads children's user and system time after a command name with spaces", () => {
    const fields = Array.from({ length: 50 }, (_, i) => String(i));
    fields[13] = "150"; // cutime
    fields[14] = "50"; // cstime
    const stat = `123 (node my script) ${fields.join(" ")}`;
    expect(childCpuMsFromStat(stat, 100)).toBe(2000);
  });

  it("summarizes medians of wall and CPU time", () => {
    const summary = summarize([
      { wallMs: 10, cpuMs: 30 },
      { wallMs: 30, cpuMs: 10 },
      { wallMs: 20, cpuMs: 20 },
    ]);
    expect(summary).toMatchObject({ medianWallMs: 20, medianCpuMs: 20 });
  });

  it("keeps the render and runtime bundles apart and refuses a repeated phase", () => {
    const table = (second) =>
      [
        "build timing:",
        "  phase                    time   share",
        "  render-bundle          0.200s   20.0%",
        `  ${second}         0.100s   10.0%`,
        "  total                  1.000s  100.0%",
        "",
      ].join("\n");
    expect(parseTimingTable(table("runtime-bundle")).phases).toEqual({
      "render-bundle": 200,
      "runtime-bundle": 100,
      total: 1000,
    });
    expect(() => parseTimingTable(table("render-bundle "))).toThrow(
      'duplicate timing phase "render-bundle"',
    );
  });

  it("reads the zfb build --timing table and reports medians per phase and hook", () => {
    const table = (render, hook) =>
      [
        "✓ Built 1 page into dist/ in 0.77s (12 KB, no warnings)",
        "build timing:",
        "  phase                    time   share",
        "  config-load            0.001s    0.1%",
        "  production-assets      0.010s    1.3%",
        `    css                  ${render}    1.0%`,
        "  total                  0.766s  100.0%",
        "",
        "plugin hooks:",
        "  plugin  hook                           calls       time",
        `  demo    virtual module "virtual:data"      1     ${hook}`,
        "",
      ].join("\n");
    expect(parseTimingTable(table("0.008s", "0.002s"))).toEqual({
      phases: { "config-load": 1, "production-assets": 10, css: 8, total: 766 },
      hooks: { 'demo virtual module "virtual:data"': 2 },
    });
    expect(
      parseTimingTable("✓ Built 1 page into dist/ in 0.77s (12 KB, no warnings)\n"),
    ).toBeNull();

    const runs = ["0.004s", "0.008s", "0.020s"].map((css, i) => ({
      wallMs: 10,
      cpuMs: 10,
      timing: parseTimingTable(table(css, `0.00${i + 1}s`)),
    }));
    const summary = summarize(runs);
    expect(summary.medianPhaseMs.css).toBe(8);
    expect(summary.medianPluginHookMs['demo virtual module "virtual:data"']).toBe(2);
    expect(summary.runs[0]).toEqual({ wallMs: 10, cpuMs: 10 });
  });
});
