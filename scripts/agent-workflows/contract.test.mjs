import test from "node:test";
import assert from "node:assert/strict";
import {
  mkdtempSync,
  mkdirSync,
  readFileSync,
  writeFileSync,
  cpSync,
  symlinkSync,
  rmSync,
  readdirSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname, resolve } from "node:path";
import { execFileSync } from "node:child_process";
import { parse } from "yaml";
import { plan, choose, apply } from "./resolve-bumps.mjs";
import { check, names } from "./check.mjs";
import { next } from "./round.mjs";
import { REQUIRED_CONTEXTS } from "../release/verify-source-ci.mjs";
const read = (f) => readFileSync(f, "utf8");
const put = (file, value) => {
  mkdirSync(dirname(file), { recursive: true });
  writeFileSync(file, typeof value === "string" ? value : JSON.stringify(value));
};
async function fixture(run) {
  const cwd = process.cwd(),
    dir = mkdtempSync(join(tmpdir(), "zfb-contract-"));
  try {
    process.chdir(dir);
    await run(cwd);
  } finally {
    process.chdir(cwd);
    rmSync(dir, { recursive: true, force: true });
  }
}
const snapshot = () =>
  readdirSync(".", { recursive: true, withFileTypes: true })
    .filter((e) => e.isFile())
    .map((e) => join(e.parentPath, e.name))
    .sort()
    .map((f) => [f, read(f)]);
test("ordinary checkout, aliases, scope, forwarding, fail closed and idempotent", () =>
  fixture((root) => {
    for (const d of [".", "docs", ".github", "crates"])
      for (const n of ["AGENTS", "CLAUDE"]) {
        const f = join(d, n + ".md");
        cpSync(join(root, f), f);
      }
    for (const d of [".agents", ".claude", ".grok"])
      cpSync(join(root, d, "skills"), join(d, "skills"), { recursive: true });
    check();
    const before = snapshot();
    check(true);
    check(true);
    assert.deepEqual(snapshot(), before);
    for (const name of names) {
      const file = ".claude/skills/" + name + "/SKILL.md";
      assert(read(file).includes("$ARGUMENTS"));
      put(file, "stale");
      assert.throws(() => check());
      check(true);
      rmSync(file);
      assert.throws(() => check());
      check(true);
    }
    put("docs/CLAUDE.md", "@CLAUDE.md");
    assert.throws(() => check());
    put("docs/CLAUDE.md", "@AGENTS.md\n");
    put(".codex/skills/l-release/SKILL.md", "duplicate");
    assert.throws(() => check());
    rmSync(".codex/skills/l-release/SKILL.md");
    rmSync(".agents/skills/l-release/SKILL.md");
    assert.throws(() => check(true));
  }));
const meta = {
  "dist-tags": { latest: "1.2.0", next: "2.0.0-next.9" },
  versions: Object.fromEntries(["1.2.0", "2.0.0-next.9", "2.0.0-next.10"].map((v) => [v, {}])),
};
test("release lines, stale channel, graduation and no downgrade", () => {
  for (const p of ["", "^", "~"]) assert.equal(choose(p + "1.0.0", meta).to, p + "1.2.0");
  assert.equal(choose("2.0.0-next.9", meta).candidate, "2.0.0-next.10");
  assert.equal(choose("1.1.0-next.9", meta).reason, "confirm graduation");
  assert(!choose("2.0.0", meta).to);
  for (const spec of [
    "latest",
    "*",
    "workspace:^",
    "npm:alias@1",
    "catalog:",
    "file:a",
    "link:b",
    "git:c",
    "https://x",
  ])
    assert(!choose(spec, meta).to);
});
test("one inventory and lookup, mixed roots, peer, advisory deltas and atomic validation", () =>
  fixture(async (root) => {
    const name = "@takazudo/a",
      pkg = {
        dependencies: { [name]: "^1.0.0", local: "workspace:*", alias: "npm:a", tool: "catalog:" },
        peerDependencies: { [name]: "1.0.0" },
      };
    put("pnpm-lock.yaml", "");
    put("pnpm-workspace.yaml", "catalog: {tool: 1.0.0}");
    put("package.json", pkg);
    put("docs/package-lock.json", {});
    put("docs/package.json", pkg);
    put("fixtures/package.json", "broken");
    put("sub/.git", "gitdir: elsewhere");
    put("sub/package.json", "broken");
    symlinkSync(".", "loop");
    let count = 0;
    const audit = ({ manager }) => ({ manager, metadata: { vulnerabilities: { high: 1 } } });
    const before = snapshot(),
      result = await plan({
        composite: true,
        audit,
        get: async (n) => {
          assert.equal(n, name);
          count++;
          return meta;
        },
      });
    assert.equal(count, 1);
    assert.equal(result.changes.length, 2);
    assert.deepEqual(result.audits.map((x) => x.manager).sort(), ["npm", "pnpm"]);
    assert(
      result.review.some((r) => r.catalog) &&
        result.review.some((r) => r.section === "peerDependencies"),
    );
    apply(result, true);
    await assert.rejects(
      plan({
        get: () => {
          throw Error("offline");
        },
      }),
    );
    await assert.rejects(
      plan({
        composite: true,
        audit: () => {
          throw Error("registry");
        },
      }),
    );
    assert.throws(() => apply({ ...result, changes: [...result.changes, { file: "unsafe" }] }));
    assert.deepEqual(snapshot(), before);
    put("review.json", result);
    const cli = join(root, "scripts/agent-workflows/resolve-bumps.mjs");
    const saved = snapshot();
    execFileSync(process.execPath, [cli, "--apply", "review.json", "--dry-run"]);
    assert.deepEqual(snapshot(), saved);
    apply(result, false);
    assert.equal(JSON.parse(read("docs/package.json")).dependencies[name], "^1.2.0");
    const after = await plan({
      auditOnly: true,
      audit: () => ({ metadata: { vulnerabilities: { high: 0 } } }),
    });
    assert(after.audits.every((r) => !r.metadata.vulnerabilities.high));
    put("docs/package.json", "broken");
    await assert.rejects(plan());
  }));
test("policy and real Actions job identities", () => {
  const config = parse(read("pnpm-workspace.yaml"));
  assert.equal(config.minimumReleaseAge, 1440);
  assert.deepEqual(config.minimumReleaseAgeExclude, ["@takazudo/*"]);
  const allowed = (name, h) =>
    h * 60 >= config.minimumReleaseAge ||
    config.minimumReleaseAgeExclude.some((s) => name.startsWith(s.slice(0, -1)));
  assert(
    allowed("@takazudo/new", 1) &&
      allowed("normal", 25) &&
      !allowed("@other/new", 1) &&
      !allowed("create-zfb", 1),
  );
  const workflows = {};
  for (const file of readdirSync(".github/workflows")) {
    const body = read(".github/workflows/" + file),
      w = (workflows[file] = parse(body));
    if (w.on.pull_request?.branches)
      for (const branch of ["main", "develop", "base/**"])
        assert(w.on.pull_request.branches.includes(branch), file);
    if (w.on.push) assert(!w.on.push.branches?.includes("develop"), file);
    if (body.includes("BASE_REF:")) assert(!body.includes('[ "$BASE_REF" = "main" ]'));
  }
  assert.equal(workflows["docs-deploy.yml"].jobs.build.if, "github.ref == 'refs/heads/main'");
  assert.deepEqual(Object.keys(workflows["release.yml"].on).sort(), [
    "release",
    "workflow_dispatch",
  ]);
  for (const { workflow, context } of REQUIRED_CONTEXTS) {
    const w = workflows[workflow];
    assert(Object.hasOwn(w.on, "pull_request") && !w.on.pull_request?.paths);
    assert(
      Object.values(w.jobs).some(
        (j) =>
          j.name === context ||
          j.strategy?.matrix?.platform?.some(
            (p) => j.name.replace("${{ matrix.platform.target }}", p.target) === context,
          ),
      ),
      context,
    );
    assert(read("scripts/apply-main-ruleset.sh").includes('"' + context + '"'));
  }
});
test("fake writer reserves once, freezes develop, invalidates evidence and resumes only missing deliveries", async () => {
  const state = {
    target: "main",
    authorized: true,
    head: "h",
    base: "b",
    accepted: "a",
    develop: "d",
    version: "1",
    packages: ["one", "two"].map((name) => ({ name, state: "absent" })),
  };
  const checks = Object.fromEntries(REQUIRED_CONTEXTS.map(({ context }) => [context, "success"]));
  state.proof = {
    head: "h",
    base: "b",
    develop: "d",
    accepted: "a",
    sourceCI: true,
    audit: true,
    admission: true,
    checks,
  };
  for (const kind of ["feature", "sync"])
    assert.equal(next({ ...state, kind, target: "develop" }), "no publication");
  for (const key of ["head", "base", "develop"])
    assert.throws(() => next({ ...state, [key]: "changed" }));
  checks.health = "skipped";
  assert.throws(() => next(state));
  checks.health = "success";
  state.head = "bot";
  assert.throws(() => next(state));
  state.proof.head = "bot";
  let reservation;
  const claim = async (sha) => (reservation ??= { ...state, develop: sha });
  const [a, b] = await Promise.all([claim("d"), claim("later")]);
  assert.equal(a, b);
  assert.equal(b.develop, "d");
  const sent = [];
  function deliver() {
    const p = state.packages.find((p) => next(state).endsWith(" " + p.name));
    sent.push(p.name);
    Object.assign(p, { state: "verified", source: "a", version: "1" });
  }
  deliver();
  state.packages[1].state = "unknown";
  assert.throws(deliver);
  state.packages[1].state = "absent";
  deliver();
  assert.deepEqual(sent, ["one", "two"]);
  assert.equal(next(state), "verify delivery and sync");
});

test("audit errors are distinct from nonzero findings for each manager", async () => {
  const { advisory } = await import("./resolve-bumps.mjs");
  for (const manager of ["pnpm", "npm"]) {
    const root = { manager, dir: "." };
    const run = (status, body) => (cmd, args) => {
      assert.equal(cmd, manager);
      assert.deepEqual(args, ["audit", "--json"]);
      return { status, stdout: JSON.stringify(body) };
    };
    for (const high of [1, 0]) {
      const body = { metadata: { vulnerabilities: { high } } };
      assert.deepEqual(advisory(root, run(high, body)).report, body);
    }
    assert.throws(() => advisory(root, run(1, { error: "auth" })));
    assert.throws(() => advisory(root, run(1, { code: "ENOTFOUND" })));
  }
});

test("published surfaces exclude agent guides and workflows", () => {
  const dirs = readdirSync("packages")
    .map((d) => "packages/" + d)
    .concat("crates/zfb-md-wasm/npm");
  const pkgs = dirs.map((d) => JSON.parse(read(d + "/package.json")));
  assert.equal(pkgs.length, 11);
  assert.equal(new Set(pkgs.map((p) => p.version)).size, 1);
  for (const pkg of pkgs) {
    assert(pkg.files.length);
    for (const path of pkg.files)
      assert(
        !/AGENTS\.md|CLAUDE\.md|\.agents|\.claude|\.grok|agent-workflows|^\.\./.test(path),
        path,
      );
  }
  const config = read("docs/zfb.config.ts");
  assert(!/docSources\s*:|AGENTS\.md|CLAUDE\.md|agent-workflows/.test(config));
  for (const path of readdirSync("docs/src/content", { recursive: true }))
    assert(!/(?:^|\/)(?:AGENTS|CLAUDE)\.md$/.test(path));
});
