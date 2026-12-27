import {
  existsSync,
  readdirSync,
  lstatSync,
  readFileSync,
  writeFileSync,
  mkdirSync,
  realpathSync,
} from "node:fs";
import { resolve, dirname } from "node:path";
import { parse } from "yaml";
import assert from "node:assert/strict";

export const names = [
  "l-release",
  "l-release-audit",
  "l-release-recover",
  "l-zudo-bump",
  "l-deps-bump",
];
function read(file) {
  assert.equal(realpathSync(file), resolve(file));
  assert(lstatSync(file).isFile(), file);
  return readFileSync(file, "utf8");
}
export function check(write = false) {
  const guides = new Set();
  for (const dir of [".", "docs", "crates", ".github"]) {
    assert.equal(read(dir + "/CLAUDE.md"), "@AGENTS.md\n");
    const source = read(dir + "/AGENTS.md");
    const normalized = source.replace(/\s+/g, " ").trim();
    assert(!guides.has(normalized), "duplicate guide " + dir);
    guides.add(normalized);
    assert(
      source.length > 500 && !/@(?:\.\/)?(?:CLAUDE|AGENTS)\.md|\]\(.*CLAUDE\.md\)/i.test(source),
      dir,
    );
  }
  for (const dir of [".agents", ".claude", ".grok", ".codex"]) {
    const base = dir + "/skills";
    if (!existsSync(base)) continue;
    for (const entry of readdirSync(base, { recursive: true, withFileTypes: true })) {
      if (entry.name !== "SKILL.md" || !entry.isFile()) continue;
      const path = resolve(entry.parentPath, entry.name);
      const front = readFileSync(path, "utf8").match(/^---\r?\n([\s\S]*?)^---\s*$/m);
      if (!front || front.index !== 0) continue;
      const registered = parse(front[1])?.name;
      if (names.includes(registered))
        assert(
          dir !== ".codex" && path === resolve(base, registered, "SKILL.md"),
          "duplicate registration " + path,
        );
    }
  }
  const bodies = new Set();
  for (const name of names) {
    const canonical = ".agents/skills/" + name + "/SKILL.md";
    const source = read(canonical);
    assert(
      source.startsWith("---\nname: " + name + "\n") &&
        source.length > 500 &&
        !source.includes("skills/" + name + "/SKILL.md"),
      canonical,
    );
    const body = source.split("\n---\n").at(-1).trim();
    assert(!bodies.has(body) && !body.includes("Read [the canonical procedure]"), canonical);
    bodies.add(body);
    assert(!existsSync(".codex/skills/" + name + "/SKILL.md"), name);
    const entries = [
      [".claude", name],
      [".grok", name],
    ];
    if (name === "l-release")
      entries.push([".claude", "l-make-release"], [".agents", "zfb-release"]);
    for (const [dir, alias] of entries) {
      const file = dir + "/skills/" + alias + "/SKILL.md";
      const expected = [
        "---",
        "name: " + alias,
        source.match(/^description: .+$/m)[0],
        ...(name === "l-release-audit" ? [] : ["disable-model-invocation: true"]),
        "---",
        "",
        "Read [the canonical procedure](../../../" + canonical + ") (root: `" + canonical + "`).",
        "Stop if missing or unreadable. Forward all arguments unchanged, including flags, ordering and quoting.",
        ...(dir === ".claude" ? ["Arguments: $ARGUMENTS"] : []),
        "",
      ].join("\n");
      if (write) {
        mkdirSync(dirname(file), { recursive: true });
        assert.equal(realpathSync(dirname(file)), resolve(dirname(file)));
        if (existsSync(file)) read(file);
        else assert(!lstatSync(file, { throwIfNoEntry: false }), file);
        writeFileSync(file, expected);
      }
      assert.equal(read(file), expected, file);
    }
  }
}
if (import.meta.main) check(process.argv.includes("--write"));
