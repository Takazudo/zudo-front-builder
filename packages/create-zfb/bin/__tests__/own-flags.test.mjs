// #5343: `create-zfb --help` printed "Usage: zfb new" and `--version` was an
// error from `zfb new`.

import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vite-plus/test";

import { createZfbHelp, ownFlag } from "../own-flags.mjs";

const bin = fileURLToPath(new URL("../create-zfb.mjs", import.meta.url));
const { version } = JSON.parse(
  readFileSync(new URL("../../package.json", import.meta.url), "utf8"),
);

// `zfb new --help` as the 10.1.0 binary prints it, plus the --no-install row.
const ZFB_NEW_HELP = `Scaffold a new project from a template

Usage: zfb new [OPTIONS] <NAME>

Arguments:
  <NAME>  Name of the new project (used as the destination directory)

Options:
      --template <TEMPLATE>  Template to scaffold from: basic-blog (default), cloudflare, or node-free [default: basic-blog]
      --no-install           Do not install dependencies. Without this flag, zfb new installs them with the package manager that started it (npm, pnpm, yarn or bun), or with pnpm, then npm, when run directly
  -h, --help                 Print help
`;

describe("ownFlag", () => {
  it("finds create-zfb's own flags before any --", () => {
    expect(ownFlag(["--help"])).toBe("help");
    expect(ownFlag(["my-site", "-h"])).toBe("help");
    expect(ownFlag(["--version"])).toBe("version");
    expect(ownFlag(["-V"])).toBe("version");
    expect(ownFlag(["my-site", "--template", "cloudflare"])).toBeNull();
    expect(ownFlag(["my-site", "--", "--help"])).toBeNull();
  });
});

describe("createZfbHelp", () => {
  it("names create-zfb instead of zfb new", () => {
    const help = createZfbHelp(ZFB_NEW_HELP);
    expect(help).toContain("Usage: create-zfb [OPTIONS] <NAME>");
    expect(help).not.toMatch(/\bzfb new\b/);
    expect(help).toContain("--no-install");
    expect(help).toContain("npm create zfb@latest my-site -- --no-install");
  });
});

describe("create-zfb --version", () => {
  it.each(["--version", "-V"])("%s prints the package version and exits 0", (flag) => {
    const result = spawnSync(process.execPath, [bin, flag], { encoding: "utf8" });
    expect(result.status).toBe(0);
    expect(result.stdout).toBe(`${version}\n`);
    expect(result.stderr).toBe("");
  });
});
