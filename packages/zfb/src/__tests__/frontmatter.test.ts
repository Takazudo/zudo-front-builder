// BCI-3: verify that `parseFrontmatter` is reachable via the `zfb/frontmatter`
// subpath, independently from `zfb/content`. This guards against the subpath
// export being accidentally removed from `package.json` AND against the fs-free
// guarantee being silently broken by a future refactor. The `zfb/content`
// barrel is held to the same fs-free rule: every content source is a provider,
// and nothing on that subpath reads the filesystem.

import { readFile } from "node:fs/promises";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { describe, expect, it } from "vite-plus/test";

import { parseFrontmatter as parseFrontmatterFromContent } from "../content.js";
import { parseFrontmatter } from "../frontmatter.js";
import type { ParsedFrontmatter } from "../frontmatter.js";

async function collectNodeFsImporters(
  entry: string,
): Promise<{ visited: Set<string>; offenders: string[] }> {
  // Walk the relative import graph reachable from `entry` and record every
  // module that imports `node:fs`, `node:fs/promises`, `fs` or `fs/...`
  // (static `from` and side-effect `import` forms). Source uses `.js`
  // extensions per ESM conventions while the files live as `.ts`.
  const visited = new Set<string>();
  const offenders: string[] = [];
  const fsForbidden =
    /from\s+["'](?:node:)?fs(?:\/[^"']*)?["']|import\s+["'](?:node:)?fs(?:\/[^"']*)?["']/;
  async function visit(absPath: string): Promise<void> {
    if (visited.has(absPath)) return;
    visited.add(absPath);
    const src = await readFile(absPath, "utf8");
    if (fsForbidden.test(src)) offenders.push(absPath);
    const importRe = /(?:from|import)\s+["'](\.[^"']+)["']/g;
    let m: RegExpExecArray | null;
    while ((m = importRe.exec(src)) !== null) {
      const spec = m[1];
      if (!spec) continue;
      const resolvedJs = resolve(dirname(absPath), spec);
      const resolvedTs = resolvedJs.endsWith(".js")
        ? resolvedJs.slice(0, -".js".length) + ".ts"
        : resolvedJs;
      await visit(resolvedTs);
    }
  }
  await visit(entry);
  return { visited, offenders };
}

const here = dirname(fileURLToPath(import.meta.url));

describe("parseFrontmatter", () => {
  it("returns empty data and full body when no frontmatter is present", () => {
    const { data, body } = parseFrontmatter("hello world\n");
    expect(data).toEqual({});
    expect(body).toBe("hello world\n");
  });

  it("parses simple key/value scalars", () => {
    const raw = "---\ntitle: Hello\ndate: 2026-04-20\n---\nbody text\n";
    const { data, body } = parseFrontmatter(raw);
    expect(data).toEqual({ title: "Hello", date: "2026-04-20" });
    expect(body).toBe("body text\n");
  });

  it("unwraps single- and double-quoted scalar values", () => {
    const raw = ["---", 'title: "Hello, World"', "subtitle: 'with comma'", "---", "body"].join(
      "\n",
    );
    const { data } = parseFrontmatter(raw);
    expect(data["title"]).toBe("Hello, World");
    expect(data["subtitle"]).toBe("with comma");
  });

  it("parses block-list arrays", () => {
    const raw = ["---", "tags:", "  - intro", "  - framework", "---", ""].join("\n");
    const { data } = parseFrontmatter(raw);
    expect(data["tags"]).toEqual(["intro", "framework"]);
  });

  it("handles empty frontmatter (---\\n---\\nbody)", () => {
    const raw = "---\n---\nbody text\n";
    const { data, body } = parseFrontmatter(raw);
    expect(data).toEqual({});
    expect(body).toBe("body text\n");
  });

  it("accepts a closing fence at end-of-string with no trailing newline", () => {
    const raw = "---\ntitle: Hello\n---";
    const { data, body } = parseFrontmatter(raw);
    expect(data).toEqual({ title: "Hello" });
    expect(body).toBe("");
  });

  it("handles empty frontmatter terminated at end-of-string (---\\n---)", () => {
    const raw = "---\n---";
    const { data, body } = parseFrontmatter(raw);
    expect(data).toEqual({});
    expect(body).toBe("");
  });
});

describe("parseFrontmatter (via zfb/frontmatter subpath)", () => {
  it("is importable from the frontmatter subpath module", () => {
    expect(typeof parseFrontmatter).toBe("function");
  });

  it("ParsedFrontmatter type is re-exported (type-level smoke test)", () => {
    // This is a type-only test: the cast must not produce a TS error.
    const result: ParsedFrontmatter = parseFrontmatter("---\ntitle: Hello\n---\nbody");
    expect(result.data["title"]).toBe("Hello");
    expect(result.body).toBe("body");
  });

  it("delegates to the same implementation as zfb/content", () => {
    expect(parseFrontmatterFromContent).toBe(parseFrontmatter);
    const raw = "---\ntags:\n  - a\n  - b\n---\nbody text\n";
    const { data, body } = parseFrontmatter(raw);
    expect(data["tags"]).toEqual(["a", "b"]);
    expect(body).toBe("body text\n");
  });

  it("does not transitively import node:fs* (Workers / edge bundle hygiene)", async () => {
    const { visited, offenders } = await collectNodeFsImporters(
      resolve(here, "..", "frontmatter.ts"),
    );
    expect(offenders).toEqual([]);
    expect(visited.size).toBeGreaterThanOrEqual(1);
  });

  it("keeps the zfb/content barrel free of node:fs* imports", async () => {
    const { visited, offenders } = await collectNodeFsImporters(resolve(here, "..", "content.ts"));
    expect(offenders).toEqual([]);
    // The walk reached the content view implementation, not just the barrel.
    expect([...visited].some((path) => path.endsWith("content-view.ts"))).toBe(true);
  });
});
