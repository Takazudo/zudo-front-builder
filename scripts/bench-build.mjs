#!/usr/bin/env node
// Measures `zfb build` for before/after comparisons of speed changes.
//
//   node scripts/bench-build.mjs --bin <zfb> --project <dir> [--runs 5]
//        [--warmup 1] [--json <file>] [-- <extra zfb build args>]
//
// Each run removes the output directory first, so every run is a full build.
// CPU time is user + system time of the build process and its children;
// wall time is the elapsed time of the run. Medians are reported, because a
// shared machine adds outliers in one direction only.
//
// With `-- --timing`, the median of each phase and plugin hook in the table
// `zfb build --timing` prints is reported too.
import { spawnSync } from "node:child_process";
import { readFileSync, rmSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";

export function parseArgs(argv) {
  const options = {
    bin: null,
    project: null,
    runs: 5,
    warmup: 1,
    json: null,
    outdir: "dist",
    extra: [],
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--") {
      options.extra = argv.slice(i + 1);
      break;
    }
    const value = argv[i + 1];
    if (value === undefined) throw new Error(`${arg} needs a value`);
    i += 1;
    switch (arg) {
      case "--bin":
        options.bin = resolve(value);
        break;
      case "--project":
        options.project = resolve(value);
        break;
      case "--runs":
      case "--warmup": {
        const n = Number(value);
        if (!Number.isInteger(n) || n < (arg === "--runs" ? 1 : 0)) {
          throw new Error(`${arg} must be a whole number, got ${value}`);
        }
        options[arg.slice(2)] = n;
        break;
      }
      case "--json":
        options.json = resolve(value);
        break;
      case "--outdir":
        options.outdir = value;
        break;
      default:
        throw new Error(`unknown option ${arg}`);
    }
  }
  if (!options.bin || !options.project) throw new Error("--bin and --project are required");
  return options;
}

export function median(values) {
  if (values.length === 0) return Number.NaN;
  const sorted = [...values].sort((a, b) => a - b);
  const mid = Math.floor(sorted.length / 2);
  return sorted.length % 2 ? sorted[mid] : (sorted[mid - 1] + sorted[mid]) / 2;
}

// Linux: cumulative CPU time of waited-for children, from /proc/self/stat
// (cutime + cstime, in clock ticks). Fields are counted after the `)` that
// ends the command name, which may itself contain spaces.
export function childCpuMsFromStat(stat, ticksPerSecond) {
  const fields = stat.slice(stat.lastIndexOf(")") + 2).split(" ");
  const cutime = Number(fields[13]);
  const cstime = Number(fields[14]);
  return ((cutime + cstime) * 1000) / ticksPerSecond;
}

// The `zfb build --timing` table on stderr as milliseconds per phase and per
// "plugin hook" row. Nested phase names lose their indentation.
export function parseTimingTable(stderr) {
  const lines = stderr.split("\n");
  const start = lines.findIndex((line) => line === "build timing:");
  if (start === -1) return null;
  const phases = {};
  const hooks = {};
  let section = "phases";
  for (const line of lines.slice(start + 2)) {
    if (line === "") continue;
    if (line === "plugin hooks:") {
      section = "header";
      continue;
    }
    if (section === "header") {
      section = "hooks";
      continue;
    }
    const cells = line.trim().split(/\s+/);
    if (section === "phases") {
      const match = /^(\S+)\s+([\d.]+)s\s/.exec(line.trim());
      if (!match) break;
      // Two rows with one name would be merged into one median; the build
      // names every phase uniquely, so a repeat means the table changed.
      if (match[1] in phases) throw new Error(`duplicate timing phase "${match[1]}"`);
      phases[match[1]] = Number(match[2]) * 1000;
    } else {
      const seconds = /^([\d.]+)s$/.exec(cells.at(-1) ?? "");
      if (!seconds || cells.length < 4) break;
      hooks[cells.slice(0, -2).join(" ")] = Number(seconds[1]) * 1000;
    }
  }
  return { phases, hooks };
}

function medianByKey(tables) {
  const keys = [...new Set(tables.flatMap((table) => Object.keys(table)))];
  return Object.fromEntries(keys.map((key) => [key, median(tables.map((t) => t[key] ?? 0))]));
}

function clockTicks() {
  const out = spawnSync("getconf", ["CLK_TCK"], { encoding: "utf8" });
  const n = Number(out.stdout?.trim());
  return Number.isFinite(n) && n > 0 ? n : 100;
}

function childCpuMs(ticks) {
  return childCpuMsFromStat(readFileSync("/proc/self/stat", "utf8"), ticks);
}

function runOnce(options, ticks) {
  rmSync(resolve(options.project, options.outdir), {
    recursive: true,
    force: true,
  });
  const cpuBefore = childCpuMs(ticks);
  const started = process.hrtime.bigint();
  const result = spawnSync(options.bin, ["build", ...options.extra], {
    cwd: options.project,
    encoding: "utf8",
    maxBuffer: 256 * 1024 * 1024,
  });
  const wallMs = Number(process.hrtime.bigint() - started) / 1e6;
  const cpuMs = childCpuMs(ticks) - cpuBefore;
  if (result.status !== 0) {
    throw new Error(
      `zfb build failed (status ${result.status}, signal ${result.signal})\n${result.stdout}\n${result.stderr}`,
    );
  }
  return { wallMs, cpuMs, timing: parseTimingTable(result.stderr) };
}

export function summarize(runs) {
  const summary = {
    runs: runs.map(({ wallMs, cpuMs }) => ({ wallMs, cpuMs })),
    medianWallMs: median(runs.map((r) => r.wallMs)),
    medianCpuMs: median(runs.map((r) => r.cpuMs)),
  };
  const timings = runs.map((r) => r.timing).filter(Boolean);
  if (timings.length > 0) {
    summary.medianPhaseMs = medianByKey(timings.map((t) => t.phases));
    summary.medianPluginHookMs = medianByKey(timings.map((t) => t.hooks));
  }
  return summary;
}

function main() {
  if (process.platform !== "linux") {
    throw new Error("bench-build.mjs reads child CPU time from /proc and runs on Linux only");
  }
  const options = parseArgs(process.argv.slice(2));
  const ticks = clockTicks();
  for (let i = 0; i < options.warmup; i += 1) runOnce(options, ticks);
  const runs = [];
  for (let i = 0; i < options.runs; i += 1) {
    const run = runOnce(options, ticks);
    runs.push(run);
    console.log(
      `run ${i + 1}/${options.runs}: wall ${run.wallMs.toFixed(0)} ms, cpu ${run.cpuMs.toFixed(0)} ms`,
    );
  }
  const summary = summarize(runs);
  console.log(
    `median of ${runs.length}: wall ${summary.medianWallMs.toFixed(0)} ms, cpu ${summary.medianCpuMs.toFixed(0)} ms`,
  );
  for (const [label, table] of [
    ["phase", summary.medianPhaseMs],
    ["plugin hook", summary.medianPluginHookMs],
  ]) {
    for (const [name, ms] of Object.entries(table ?? {})) {
      console.log(`  ${label} ${name}: ${ms.toFixed(0)} ms`);
    }
  }
  if (options.json) {
    writeFileSync(
      options.json,
      `${JSON.stringify({ bin: options.bin, project: options.project, args: options.extra, ...summary }, null, 2)}\n`,
    );
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try {
    main();
  } catch (error) {
    console.error(`bench-build: ${error.message}`);
    process.exit(1);
  }
}
