// The Cloudflare toolchain dependencies use caret ranges so a consumer that also depends on
// wrangler or `cf` resolves one workerd and one vite (#5200). Exact pins forced a second
// ~150 MB workerd binary and a second vite. The protection an exact pin gave against a bad
// upstream release now comes from the docs preview request in docs-checks.yml and the weekly
// fresh-install leg in drift-net.yml.
import { readFile } from "node:fs/promises";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vite-plus/test";

const PKG_DIR = join(dirname(fileURLToPath(import.meta.url)), "../..");
const CARET_DEPENDENCIES = [
  "@cloudflare/build-output-utils",
  "@cloudflare/config",
  "@cloudflare/vite-plugin",
  "vite",
];

describe("Cloudflare toolchain dependency ranges (#5200)", () => {
  it.each(CARET_DEPENDENCIES)("declares %s as a caret range dependency", async (name) => {
    const pkg = JSON.parse(await readFile(join(PKG_DIR, "package.json"), "utf8"));
    expect(pkg.dependencies?.[name]).toMatch(/^\^\d+\.\d+\.\d+$/);
    expect(pkg.peerDependencies?.[name]).toBeUndefined();
    expect(pkg.optionalDependencies?.[name]).toBeUndefined();
  });
});
