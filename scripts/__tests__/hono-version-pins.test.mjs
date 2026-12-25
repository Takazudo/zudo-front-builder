// The Hono that crates/zfb/build.rs embeds must be the one the workspace
// installs and the runtime package declares, or the binary ships a router that
// differs from the one its tests resolved.
import { readdirSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vite-plus/test";

const root = join(dirname(fileURLToPath(import.meta.url)), "..", "..");
const read = (path) => readFileSync(join(root, path), "utf8");

function embeddedHonoVersion() {
  const found = [
    ...read("crates/zfb/build.rs").matchAll(/^const HONO_VERSION: &str = "([^"]+)";$/gm),
  ];
  expect(found, "crates/zfb/build.rs must declare exactly one HONO_VERSION").toHaveLength(1);
  return found[0][1];
}

describe("Hono version pins", () => {
  it("keeps every Hono pin in the repository on the embedded version", () => {
    const version = embeddedHonoVersion();
    expect(JSON.parse(read("packages/zfb-runtime/package.json")).dependencies.hono).toBe(
      "^" + version,
    );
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
