// The `zfb new` template list in docs/.../api/cli.mdx (EN and JA) must name
// every template the binary embeds from crates/zfb/templates/ (#5141).
import { readFileSync, readdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vite-plus/test";

const REPO_ROOT = join(dirname(fileURLToPath(import.meta.url)), "..", "..");
const templates = readdirSync(join(REPO_ROOT, "crates", "zfb", "templates"), {
  withFileTypes: true,
})
  .filter((entry) => entry.isDirectory())
  .map((entry) => entry.name)
  .sort();

const COUNT_WORDS = { 2: ["two", "2 つ"], 3: ["three", "3 つ"], 4: ["four", "4 つ"] };

describe.each([
  ["en", "docs/src/content/docs/api/cli.mdx", 0],
  ["ja", "docs/src/content/docs-ja/api/cli.mdx", 1],
])("zfb new templates in the %s CLI reference", (_lang, path, wordIndex) => {
  const text = readFileSync(join(REPO_ROOT, path), "utf8");

  it("lists and exemplifies every embedded template", () => {
    for (const name of templates) {
      expect(text, `${path} lacks a bullet for ${name}`).toMatch(new RegExp(`^- \`${name}\``, "m"));
      expect(text).toContain(`zfb new my-site --template ${name}\n`);
    }
  });

  it("states the template count", () => {
    expect(templates.length in COUNT_WORDS).toBe(true);
    expect(text).toContain(
      `zfb ${wordIndex === 0 ? "ships " : "は "}${COUNT_WORDS[templates.length][wordIndex]}`,
    );
  });
});
