import { readdirSync, readFileSync, writeFileSync, existsSync } from "node:fs";
import { join, relative, sep } from "node:path";
import { spawnSync } from "node:child_process";
import assert from "node:assert/strict";
import { parse } from "yaml";

const json = (file) => JSON.parse(readFileSync(file, "utf8"));
const locks = { "pnpm-lock.yaml": "pnpm", "package-lock.json": "npm" };
const sections = ["dependencies", "devDependencies", "optionalDependencies", "peerDependencies"];
export function inventory(root = ".") {
  const roots = [],
    manifests = [],
    review = [];
  function walk(dir, parent) {
    if (dir !== root && existsSync(join(dir, ".git"))) return;
    const entries = readdirSync(dir, { withFileTypes: true });
    const files = entries.filter((e) => e.isFile()).map((e) => e.name);
    const lock = files.filter((f) => Object.hasOwn(locks, f));
    assert(
      lock.length < 2 && !files.some((f) => ["yarn.lock", "bun.lock", "bun.lockb"].includes(f)),
      "Review unsupported or mixed locks in " + dir,
    );
    if (lock.length) {
      parent = { dir, manager: locks[lock[0]] };
      roots.push(parent);
    }
    if (files.includes("pnpm-workspace.yaml")) {
      const { catalog, catalogs, overrides } = parse(
        readFileSync(join(dir, "pnpm-workspace.yaml"), "utf8"),
      );
      review.push({ dir, catalog, catalogs, overrides });
    }
    if (files.includes("package.json")) {
      const file = join(dir, "package.json"),
        pkg = json(file);
      assert(parent, "No lock root: " + file);
      manifests.push({ file, pkg, root: parent.dir });
      if (pkg.overrides || pkg.pnpm || pkg.resolutions)
        review.push({
          file,
          overrides: pkg.overrides,
          pnpm: pkg.pnpm,
          resolutions: pkg.resolutions,
        });
    }
    for (const entry of entries) {
      const n = entry.name,
        path = join(dir, n);
      if (
        !entry.isDirectory() ||
        n.startsWith(".") ||
        [
          "node_modules",
          "target",
          "dist",
          "out",
          "build",
          "coverage",
          "vendor",
          "worktrees",
          "cache",
        ].includes(n)
      )
        continue;
      if (
        /^(templates?|fixtures?|__fixtures__|generated|demos?)$/.test(n) ||
        ["tests/md-wasm-browser-smoke", "tests/published-preset-identity"].includes(
          relative(root, path).split(sep).join("/"),
        )
      ) {
        review.push({ excluded: path });
        continue;
      }
      walk(path, parent);
    }
  }
  walk(root);
  return { roots, manifests, review };
}
function version(v) {
  const m =
    /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-([\w.-]+))?(?:\+[a-zA-Z0-9-]+(?:\.[a-zA-Z0-9-]+)*)?$/.exec(
      v,
    );
  if (!m) return;
  const pre = m[4]?.split(".") ?? [];
  if (pre.some((p) => !p || /^0\d+$|_/.test(p))) return;
  return { v, core: m.slice(1, 4), pre };
}
function compare(a, b) {
  const parts = (x, y) => {
    for (let i = 0; i < Math.min(x.length, y.length); i++) {
      if (x[i] === y[i]) continue;
      const nx = /^\d+$/.test(x[i]),
        ny = /^\d+$/.test(y[i]);
      if (nx !== ny) return nx ? -1 : 1;
      if (nx && x[i].length !== y[i].length) return x[i].length - y[i].length;
      return x[i] < y[i] ? -1 : 1;
    }
    return x.length - y.length;
  };
  return (
    parts(a.core, b.core) || Number(!a.pre.length) - Number(!b.pre.length) || parts(a.pre, b.pre)
  );
}
const split = (spec) => [spec.match(/^[~^]?/)[0], version(spec.replace(/^[~^]/, ""))];
export function choose(spec, metadata, third = false) {
  const [prefix, old] = split(spec);
  if (!old) return { reason: "manual spec" };
  const versions = Object.keys(metadata.versions).map(version).filter(Boolean).sort(compare);
  const tags = metadata["dist-tags"],
    latest = version(tags.latest);
  assert(
    latest && (old.pre.length || !latest.pre.length) && Object.hasOwn(metadata.versions, latest.v),
    "Invalid latest",
  );
  let best = latest;
  if (old.pre.length) {
    const channel = old.pre[0];
    best = versions
      .filter((t) => t.core.join(".") === old.core.join(".") && t.pre[0] === channel)
      .at(-1);
    if (!latest.pre.length && compare(latest, old) > 0)
      return { reason: "confirm graduation", candidate: latest.v, prerelease: best?.v };
    if (!best) return { reason: "missing line" };
    if (compare(best, old) < 0) return { reason: "ahead of registry" };
    if (tags[channel] !== best.v) return { reason: "review stale tag", candidate: prefix + best.v };
  } else if (third) {
    best = versions
      .filter((t) => !t.pre.length && t.core[0] === old.core[0] && compare(t, latest) <= 0)
      .at(-1);
  }
  if (!best || compare(best, old) <= 0) return { reason: "current or ahead" };
  return { to: prefix + best.v };
}
export function advisory({ manager, dir }, run = spawnSync) {
  const result = run(manager, ["audit", "--json"], {
    cwd: dir,
    encoding: "utf8",
    maxBuffer: 32 * 1024 * 1024,
  });
  if (result.error) throw result.error;
  const report = JSON.parse(result.stdout);
  assert(
    !report.error &&
      !report.code &&
      report.metadata?.vulnerabilities &&
      [0, 1].includes(result.status),
    "Audit unavailable: " + dir,
  );
  assert(
    result.status === 0 ||
      report.metadata.vulnerabilities.total > 0 ||
      Object.values(report.metadata.vulnerabilities).some((v) => v > 0),
    "Audit failed: " + dir,
  );
  return { dir, report };
}
async function lookup(name) {
  assert(/^(@[\w.-]+\/)?[\w.-]+$/.test(name), name);
  const response = await fetch("https://registry.npmjs.org/" + encodeURIComponent(name), {
    signal: AbortSignal.timeout(30000),
    headers: { accept: "application/vnd.npm.install-v1+json" },
  });
  if (!response.ok) throw Error(name + " registry " + response.status);
  return response.json();
}
export async function plan({
  root = ".",
  composite = false,
  auditOnly = false,
  filters = [],
  get = lookup,
  audit = advisory,
} = {}) {
  const { roots, manifests, review } = inventory(root);
  const audits = composite || auditOnly ? roots.map((r) => audit(r)) : [];
  const changes = [],
    cache = new Map();
  if (!auditOnly)
    for (const { file, pkg, root } of manifests)
      for (const section of sections) {
        for (const [name, from] of Object.entries(pkg[section] ?? {})) {
          const row = { root, file, section, name, from };
          if (section === "peerDependencies" || !split(from)[1]) {
            review.push(row);
            continue;
          }
          const third = !name.startsWith("@takazudo/");
          if (
            (third && !composite) ||
            (filters.length && !filters.includes("all") && !filters.includes(name))
          )
            continue;
          if (!cache.has(name)) cache.set(name, await get(name));
          const result = choose(from, cache.get(name), third);
          (result.to ? changes : review).push({ ...row, ...result });
        }
      }
  return { roots, audits, changes, review };
}
export function apply(saved, dry) {
  const { manifests } = inventory();
  const edits = new Map();
  for (const { file, section, name, from, to, root } of saved.changes) {
    const pkg = manifests.find((m) => m.file === file && m.root === root)?.pkg;
    assert(
      pkg &&
        sections.slice(0, 3).includes(section) &&
        Object.hasOwn(pkg[section], name) &&
        pkg[section][name] === from,
      "Stale or unsafe plan",
    );
    const [p, a] = split(from),
      [q, b] = split(to);
    assert(
      p === q &&
        a &&
        b &&
        compare(b, a) > 0 &&
        (name.startsWith("@takazudo/") || a.core[0] === b.core[0]),
    );
    pkg[section][name] = to;
    edits.set(file, JSON.stringify(pkg, null, 2) + "\n");
  }
  if (!dry) for (const [file, body] of edits) writeFileSync(file, body);
}
if (import.meta.main) {
  const args = process.argv.slice(2),
    has = (v) => args.includes(v);
  for (const a of args)
    assert(
      !a.startsWith("-") ||
        ["--apply", "--composite", "--dry-run", "--json", "--audit-only"].includes(a),
      a,
    );
  if (has("--apply")) apply(json(args[args.indexOf("--apply") + 1]), has("--dry-run"));
  else
    console.log(
      JSON.stringify(
        await plan({
          filters: args.filter((a) => !a.startsWith("-")),
          composite: has("--composite"),
          auditOnly: has("--audit-only"),
        }),
        null,
        has("--json") ? 0 : 2,
      ),
    );
}
