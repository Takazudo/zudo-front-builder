// The Hono that crates/zfb/build.rs embeds must be the one the workspace
// installs and the runtime package declares, or the binary ships a router that
// differs from the one its tests resolved.
import { readdirSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vite-plus/test";

const root = join(dirname(fileURLToPath(import.meta.url)), "..", "..");
const read = (path) => readFileSync(join(root, path), "utf8");

// crates/zfb/build.rs embeds X.Y.Z from the runtime's "^X.Y.Z" range.
function embeddedHonoVersion() {
  const range = JSON.parse(read("packages/zfb-runtime/package.json")).dependencies.hono;
  expect(range, "packages/zfb-runtime must declare hono as ^X.Y.Z").toMatch(/^\^\d+\.\d+\.\d+$/);
  return range.slice(1);
}

describe("Hono version pins", () => {
  it("keeps every Hono pin in the repository on the embedded version", () => {
    const version = embeddedHonoVersion();
    expect(read("crates/zfb/build.rs")).not.toMatch(/HONO_VERSION|\b4\.\d+\.\d+\b/);
    expect(read("pnpm-workspace.yaml")).toContain(`\n  hono: "^${version}"\n`);
    expect([...read("pnpm-lock.yaml").matchAll(/^ {2}hono@([^:]+):$/gm)].map((m) => m[1])).toEqual([
      version,
    ]);
    const workflows = join(root, ".github/workflows");
    for (const file of readdirSync(workflows).filter((name) => /\.ya?ml$/.test(name))) {
      for (const match of read(`.github/workflows/${file}`).matchAll(/\bhono@([0-9][^\s"']*)/g)) {
        expect(match[1], `${file} installs hono@${match[1]}`).toBe(version);
      }
    }
  });
});
