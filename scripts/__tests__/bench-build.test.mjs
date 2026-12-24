import { describe, expect, it } from "vitest";
import { childCpuMsFromStat, median, parseArgs, summarize } from "../bench-build.mjs";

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
      bin: "/b/zfb",
      project: "/p",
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
});
