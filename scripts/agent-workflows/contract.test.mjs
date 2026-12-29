import { analyze, verifyMerge } from "./candidate.mjs";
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
import { join, dirname } from "node:path";
import { promisify } from "node:util";
import { KNOWN_PACKAGE_DIRS } from "../release/npm-publication-policy.mjs";
import { execFileSync, execFile } from "node:child_process";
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
    const nested = read("docs/AGENTS.md");
    put("docs/AGENTS.md", read("AGENTS.md"));
    assert.throws(() => check(), /duplicate guide/);
    put("docs/AGENTS.md", nested);
    const hidden = ".codex/skills/.hidden/alias/SKILL.md";
    put(hidden, "---\n  name: 'l-release'\n---\n");
    assert.throws(() => check(), /duplicate registration/);
    put(hidden, "---\n  name: unrelated\n---\n");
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
test("four clean-room shell generators emit parseable scoped YAML", () =>
  fixture((root) => {
    const blocks = read(join(root, "scripts/smoke-packed-clean-room.sh")).match(
      /node <<'NODE'\n[\s\S]*?\nNODE$/gm,
    );
    assert.equal(blocks.length, 4);
    for (const [i, block] of blocks.entries()) {
      const dir = join(process.cwd(), String(i));
      mkdirSync(dir);
      execFileSync("bash", ["-c", block], {
        env: {
          ...process.env,
          CLEAN_ROOM_DIR: dir,
          SITE_DIR: dir,
          LINKED_SITE_DIR: dir,
          LINKED_PKG_WS: dir,
          CF_SITE_DIR: dir,
        },
      });
      const yaml = parse(read(join(dir, "pnpm-workspace.yaml")));
      assert.equal(yaml.minimumReleaseAge, 1440);
      assert.deepEqual(yaml.minimumReleaseAgeExclude, ["@takazudo/*"]);
      assert(yaml.overrides["@takazudo/zfb"]);
    }
  }));
test("prerelease-only latest and stale next resolve numerically without graduation", () => {
  const only = {
    "dist-tags": { latest: "2.0.0-next.9", next: "2.0.0-next.9" },
    versions: { "2.0.0-next.9": {}, "2.0.0-next.10": {} },
  };
  assert.deepEqual(choose("^2.0.0-next.9", only), {
    reason: "review stale tag",
    candidate: "^2.0.0-next.10",
  });
  only["dist-tags"].next = "2.0.0-next.10";
  assert.equal(choose("2.0.0-next.9", only).to, "2.0.0-next.10");
  assert.throws(() => choose("1.0.0", only));
});
test("concurrent Git reservation, approval before push, auto-delete, immutable delivery and bot refresh", () =>
  fixture(async (root) => {
    const git = (...args) => execFileSync("git", args, { encoding: "utf8" }).trim();
    git("init", "-q", "-b", "main");
    git("config", "user.name", "Fixture");
    git("config", "user.email", "fixture@example.invalid");
    git("init", "--bare", "-q", "remote.git");
    git("remote", "add", "origin", join(process.cwd(), "remote.git"));
    const version = "10.2.0";
    for (const [dir, name] of Object.entries(KNOWN_PACKAGE_DIRS))
      put(dir + "/package.json", { name, version });
    git("add", "packages", "crates");
    const tree = git("write-tree");
    const commit = (msg, ...parents) =>
      git("commit-tree", tree, "-m", msg, ...parents.flatMap((p) => ["-p", p]));
    const base = commit("main"),
      develop = commit("frozen", base),
      head = commit("release", base, develop);
    git(
      "push",
      "-q",
      "origin",
      base + ":refs/heads/main",
      develop + ":refs/heads/develop",
      head + ":refs/heads/release/round-test",
    );
    const reserve = join(root, "scripts/agent-workflows/reserve.mjs");
    const proposal = { base, develop, tree, targets: ["npm"], authorized: true, confirm: true };
    const claim = async () =>
      JSON.parse(
        (await promisify(execFile)(process.execPath, [reserve, "--claim", "proposal.json"])).stdout,
      );
    put("proposal.json", proposal);
    await assert.rejects(claim(), /owner confirmation required/);
    const lock = "refs/heads/release/reservation";
    assert.equal(git("ls-remote", "origin", lock), "");
    put("proposal.json", { ...proposal, confirmed: true, tree: base });
    await assert.rejects(claim(), /approved tree required/);
    assert.equal(git("ls-remote", "origin", lock), "");
    put("proposal.json", { ...proposal, confirmed: true });
    const results = await Promise.all([claim(), claim()]);
    assert.equal(results.filter((r) => r.claimed).length, 1);
    const reservation = results[0].reservation;
    assert.equal(results[1].reservation, reservation);
    git(
      "push",
      "-q",
      "origin",
      ":refs/heads/release/round-test",
      commit("later", develop) + ":refs/heads/develop",
    );
    assert.deepEqual(await claim(), { claimed: false, reservation });
    assert.equal(JSON.parse(git("show", "-s", "--format=%B", reservation)).develop, develop);
    const state = {
      target: "main",
      authorized: true,
      head,
      base,
      develop,
      accepted: commit("accepted", base, head),
      version,
      packages: Object.values(KNOWN_PACKAGE_DIRS).map((name) => ({
        name,
        version,
        state: "absent",
      })),
    };
    function evidence() {
      const common = { head: state.head, base, develop, tree, version, result: "success" };
      const record = (id) => ({ ...common, id: state.head + id });
      return {
        approval: { ...record("owner"), result: "approved" },
        audit: record("audit"),
        sourceCI: { ...record("ci"), accepted: state.accepted },
        admission: { ...record("admit"), accepted: state.accepted },
        checks: Object.fromEntries(
          REQUIRED_CONTEXTS.map((c) => [
            c.context,
            { ...record(c.context), workflow: c.workflow, context: c.context },
          ]),
        ),
      };
    }
    state.proof = evidence();
    for (const kind of ["feature", "sync"])
      assert.equal(next({ ...state, kind, target: "develop" }), "no publication");
    for (const key of ["head", "base", "develop"])
      assert.throws(() => next({ ...state, [key]: commit("changed") }));
    for (const v of ["99.0.0", undefined])
      assert.throws(() => next({ ...state, version: v }), /version/);
    state.proof.checks.health.result = "skipped";
    assert.throws(() => next(state));
    state.proof = evidence();
    const stale = state.proof;
    state.head = commit("bot", head);
    state.accepted = commit("bot merge", base, state.head);
    state.proof = { ...evidence(), checks: stale.checks };
    assert.throws(() => next(state), /stale head/);
    state.proof = { ...evidence(), approval: stale.approval };
    assert.throws(() => next(state), /stale head/);
    state.proof = evidence();
    const sent = [];
    function deliver() {
      const decision = next(state);
      const p = state.packages.find((p) => decision.endsWith(" " + p.name));
      sent.push(p.name);
      Object.assign(p, { state: "verified", source: state.accepted });
    }
    deliver();
    state.packages[1].state = "unknown";
    assert.throws(deliver, /reconcile/);
    state.packages[1].state = "absent";
    while (sent.length < state.packages.length) deliver();
    assert.deepEqual(sent, Object.values(KNOWN_PACKAGE_DIRS));
    assert.equal(next(state), "verify delivery and sync");
  }));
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

test("frozen release analysis includes breaking develop work, main divergence and conflicts", () =>
  fixture(() => {
    const git = (...args) => execFileSync("git", args, { encoding: "utf8" }).trim();
    git("init", "-q", "-b", "main");
    git("config", "user.name", "Fixture");
    git("config", "user.email", "fixture@example.invalid");
    const runtime = "packages/zfb-runtime/api.js";
    function change(file, value, message) {
      put(file, value);
      git("add", file);
      git("commit", "-qm", message);
      return git("rev-parse", "HEAD");
    }
    const delivered = change(runtime, "old", "last delivery");
    git("switch", "-qc", "develop");
    const develop = change(
      runtime,
      "new",
      "feat(runtime)!: remove old API\n\nBREAKING CHANGE: use new API",
    );
    change("later", "later", "later work");
    git("switch", "-q", "main");
    assert.equal(git("log", delivered + "..HEAD", "--oneline"), "");
    assert.equal(git("diff", delivered + "..HEAD", "--", runtime), "");
    const initial = analyze(delivered, develop, delivered);
    assert.match(initial.history, /BREAKING CHANGE/);
    assert.deepEqual(initial.paths, [runtime]);
    const base = change("README.md", "unrelated", "docs: unrelated main edit");
    const candidate = analyze(base, develop, delivered);
    assert.match(candidate.history, /feat\(runtime\)!/);
    assert.match(candidate.history, /unrelated main edit/);
    assert.doesNotMatch(candidate.history, /later work|last delivery/);
    assert.deepEqual(candidate.paths, ["README.md", runtime]);
    assert.equal(git("show", candidate.tree + ":" + runtime), "new");
    assert.equal(git("rev-parse", "HEAD"), base);
    assert.equal(git("status", "--porcelain"), "");
    git("merge", "-q", "--no-ff", "--no-edit", develop);
    verifyMerge(base, develop, candidate.tree);
    assert.throws(() => verifyMerge(base, develop, initial.tree));
    const wrong = git("commit-tree", initial.tree, "-p", base, "-p", develop, "-m", "wrong result");
    git("switch", "--detach", "-q", wrong);
    assert.throws(() => verifyMerge(base, develop, candidate.tree), /merge differs from proposal/);
    change(runtime, "tampered", "wrong parents");
    assert.throws(() => verifyMerge(base, develop, candidate.tree));
    git("switch", "-qc", "conflict", base);
    const conflicting = change(runtime, "different", "incompatible main");
    assert.throws(() => analyze(conflicting, develop, delivered));
    assert.equal(git("status", "--porcelain"), "");
  }));
