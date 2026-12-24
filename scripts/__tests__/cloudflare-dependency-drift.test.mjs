import { describe, expect, it } from "vite-plus/test";
import { parseArgs } from "../cloudflare-preview-smoke.mjs";
import { installedVersions, verdict } from "../count-workerd-copies.mjs";

describe("count-workerd-copies (#5200)", () => {
  it("reads versions from pnpm virtual-store names, peer suffixes included", () => {
    const entries = [
      "workerd@1.20261208.1",
      "workerd@1.20261217.1",
      "@cloudflare+workerd-linux-64@1.20261208.1",
      "vite@8.4.2_@types+node@22.19.17",
      "vite@8.4.5",
      "vite-node@3.0.0",
      "miniflare@4.20261208.0",
    ];
    expect(installedVersions(entries, "workerd")).toEqual(["1.20261208.1", "1.20261217.1"]);
    expect(installedVersions(entries, "vite")).toEqual(["8.4.2", "8.4.5"]);
    expect(installedVersions(entries, "@cloudflare/workerd-linux-64")).toEqual(["1.20261208.1"]);
  });

  it("only reports duplicates while the installed adapter exact-pins", () => {
    const workerd = ["1.20261208.1", "1.20261217.1"];
    expect(verdict({ workerd, vite: [], adapterRange: "2.0.3" })).toMatchObject({
      enforced: false,
      ok: true,
    });
    expect(verdict({ workerd, vite: [], adapterRange: undefined }).ok).toBe(true);
  });

  it("fails duplicates once the installed adapter declares a caret range", () => {
    expect(
      verdict({ workerd: ["1.20261208.1", "1.20261217.1"], vite: [], adapterRange: "^2.0.3" }),
    ).toMatchObject({ enforced: true, ok: false });
    expect(verdict({ workerd: ["1.20261217.1"], vite: ["8.4.5"], adapterRange: "^2.0.3" }).ok).toBe(
      true,
    );
  });
});

describe("cloudflare-preview-smoke arguments (#5200)", () => {
  it("applies defaults and requires a project", () => {
    expect(parseArgs(["--cwd", "docs"])).toEqual({
      cwd: "docs",
      port: 4329,
      path: "/",
      expect: "<html",
      timeoutMs: 180_000,
    });
    expect(() => parseArgs([])).toThrow(/--cwd/);
    expect(() => parseArgs(["--cwd", "x", "--path", "docs"])).toThrow(/--path/);
    expect(() => parseArgs(["--cwd", "x", "--bogus"])).toThrow(/unknown/);
  });
});
