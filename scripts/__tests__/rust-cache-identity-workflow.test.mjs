// Rust cache identity for the Linux workspace families (#4924): health `health`
// and exam `quarantine-heavy` (shared) and island-size-darwin `rust-linux`.
import { spawnSync } from "node:child_process";
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vite-plus/test";
import { parse } from "yaml";

const root = join(dirname(fileURLToPath(import.meta.url)), "..", "..");
const read = (path) => readFileSync(join(root, path), "utf8");

// v2.9.3 fixes the Cargo build-dir V2 cleanup (Swatinem/rust-cache#371, 66b1e95).
const PIN = "Swatinem/rust-cache@d1527c8f67ef9af357290475d4af4b0fab8f12e0";
const OLD_PIN = "e18b497796c12c097a38f9edb9d0641fb99eee32";
const IDENTITY = "Compute Rust cache identity";
const REPAIR = "Re-run the v8 build script when its archive is absent";
const FAMILIES = [
  [".github/workflows/health.yml", "health"],
  [".github/workflows/exam.yml", "quarantine-heavy"],
  [".github/workflows/island-size-darwin.yml", "rust-linux"],
];

const steps = (workflow, job) => parse(read(workflow)).jobs[job].steps;
const index = (list, predicate) => list.findIndex(predicate);
const isCache = (step) => String(step.uses ?? "").startsWith("Swatinem/rust-cache@");
const cacheStep = (workflow, job) => steps(workflow, job).find(isCache);
const identityRun = (workflow, job) => steps(workflow, job).find((s) => s.name === IDENTITY).run;

const windRepair = parse(read(".github/workflows/wind-computed-style.yml")).jobs[
  "wind-computed-style"
].steps.find((s) => s.name === REPAIR);

const temporary = [];
afterEach(() => {
  for (const directory of temporary.splice(0)) rmSync(directory, { recursive: true, force: true });
});

const MANIFEST = `[workspace]
members = ["crates/*"]
resolver = "2"

[workspace.dependencies]
# a comment
serde = { version = "1", features = ["derive"] }
anyhow = "1"

[profile.release]
strip = "symbols"
`;

const script = identityRun(...FAMILIES[0]);

// Same invocation as the Actions default `shell: bash` plus the identity step's own set -euo pipefail.
function runIdentity(manifest, { imageOS = "ubuntu24", path = process.env.PATH } = {}) {
  const cwd = mkdtempSync(join(tmpdir(), "rust-cache-identity-"));
  temporary.push(cwd);
  if (manifest !== undefined) writeFileSync(join(cwd, "Cargo.toml"), manifest);
  const output = join(cwd, "github-output");
  writeFileSync(output, "");
  const env = { PATH: path, GITHUB_OUTPUT: output };
  if (imageOS !== null) env.ImageOS = imageOS;
  const result = spawnSync("bash", ["--noprofile", "--norc", "-eo", "pipefail", "-c", script], {
    cwd,
    env,
    encoding: "utf8",
  });
  const outputs = Object.fromEntries(
    readFileSync(output, "utf8")
      .split("\n")
      .filter(Boolean)
      .map((line) => line.split("=")),
  );
  return { status: result.status, stderr: result.stderr, outputs };
}

// Key composition of rust-cache v2.9.3 src/config.ts (CacheConfig.new): prefix-key, then
// `-${shared-key}` (which replaces `key` and the job id), then `-${os.type()}-${os.arch()}`,
// then `-${envHash}` = the restore key; the exact key appends `-${lockHash}`.
function composeKeys(workflow, job, outputs) {
  const expand = (value) =>
    String(value).replace(
      /\$\{\{\s*steps\.rust-cache-identity\.outputs\.([a-z-]+)\s*\}\}/g,
      (_, k) => {
        expect(outputs[k], k).toBeDefined();
        return outputs[k];
      },
    );
  const inputs = cacheStep(workflow, job).with;
  const restoreKey = `${expand(inputs["prefix-key"])}-${expand(inputs["shared-key"])}-Linux-x64-envhash0`;
  return { restoreKey, cacheKey: `${restoreKey}-lockhash`, inputs };
}

describe("Linux workspace rust-cache families (#4924)", () => {
  it.each(FAMILIES)("%s %s pins v2.9.3 and keeps cache-workspace-crates=false", (workflow, job) => {
    const step = cacheStep(workflow, job);
    expect(step.uses).toBe(PIN);
    expect(read(workflow)).toContain(`${PIN} # v2.9.3`);
    expect(JSON.stringify(steps(workflow, job))).not.toContain(OLD_PIN);
    expect(step.with["cache-workspace-crates"] ?? "false").toBe("false");
    expect(step.with.key).toBeUndefined();
  });

  it.each(FAMILIES)("%s %s keys on identity outputs only, never a commit", (workflow, job) => {
    const { inputs } = composeKeys(workflow, job, { "image-family": "x", "root-manifest": "y" });
    for (const name of ["prefix-key", "shared-key"]) {
      expect(inputs[name]).not.toMatch(/github\.(sha|event|ref|run)|hashFiles/);
      const expressions = String(inputs[name]).match(/\$\{\{[^}]*\}\}/g) ?? [];
      for (const expression of expressions)
        expect(expression).toMatch(/steps\.rust-cache-identity\.outputs\./);
    }
    expect(inputs["prefix-key"]).toMatch(/^v3-zfb-/);
    expect(inputs["prefix-key"]).toContain("${{ steps.rust-cache-identity.outputs.image-family }}");
    expect(inputs["shared-key"]).toContain(
      "${{ steps.rust-cache-identity.outputs.root-manifest }}",
    );
  });

  it.each(FAMILIES)(
    "%s %s computes identity before the cache and repairs v8 before Cargo",
    (workflow, job) => {
      const list = steps(workflow, job);
      const identity = index(list, (s) => s.name === IDENTITY);
      const cache = index(list, isCache);
      const repair = index(list, (s) => s.name === REPAIR);
      const firstCargo = index(
        list,
        (s, i) =>
          i > cache &&
          typeof s.run === "string" &&
          /\bcargo (build|test|nextest|clippy|check|run)\b/.test(s.run),
      );
      expect(identity).toBeGreaterThanOrEqual(0);
      expect(identity).toBeLessThan(cache);
      expect(list[identity].id).toBe("rust-cache-identity");
      expect(list[identity].if).toBeUndefined();
      expect(repair).toBe(cache + 1);
      expect(repair).toBeLessThan(firstCargo);
      expect(list[repair].if).toBeUndefined();
      expect(list[repair].run).toBe(windRepair.run);
    },
  );

  it("uses one identity script in all three jobs", () => {
    for (const family of FAMILIES) expect(identityRun(...family)).toBe(script);
  });

  it("shares health and quarantine-heavy, and keeps rust-linux separate", () => {
    const outputs = { "image-family": "ubuntu24", "root-manifest": "0123456789abcdef" };
    const [health, exam, linux] = FAMILIES.map(([w, j]) => composeKeys(w, j, outputs));
    expect(exam.restoreKey).toBe(health.restoreKey);
    expect(exam.inputs).toEqual(health.inputs);
    expect(linux.restoreKey).not.toBe(health.restoreKey);
    expect(linux.restoreKey.startsWith(health.restoreKey)).toBe(false);
    expect(health.restoreKey).toBe(
      "v3-zfb-ubuntu24-workspace-all-targets-0123456789abcdef-Linux-x64-envhash0",
    );
    expect(linux.restoreKey).toBe(
      "v3-zfb-rust-linux-ubuntu24-workspace-all-targets-0123456789abcdef-Linux-x64-envhash0",
    );
  });
});

describe("Compute Rust cache identity step", () => {
  it("is stable for identical inputs and ignores comments and whitespace", () => {
    const first = runIdentity(MANIFEST);
    expect(first.status, first.stderr).toBe(0);
    expect(first.outputs["image-family"]).toBe("ubuntu24");
    expect(first.outputs["root-manifest"]).toMatch(/^[0-9a-f]{16}$/);
    expect(runIdentity(MANIFEST).outputs).toEqual(first.outputs);
    const reformatted = MANIFEST.replace("# a comment", "# another comment\n\n").replace(
      'anyhow = "1"',
      'anyhow   =   "1"   # trailing',
    );
    expect(runIdentity(reformatted).outputs).toEqual(first.outputs);
  });

  it.each([
    ["profile", MANIFEST.replace('strip = "symbols"', 'strip = "debuginfo"')],
    ["workspace dependency features", MANIFEST.replace('["derive"]', '["derive", "rc"]')],
    ["[patch]", `${MANIFEST}\n[patch.crates-io]\nanyhow = { path = "../anyhow" }\n`],
    ["members", MANIFEST.replace('["crates/*"]', '["crates/*", "tools/*"]')],
  ])("changes the root-manifest identity on a %s edit", (_, edited) => {
    const before = runIdentity(MANIFEST);
    const after = runIdentity(edited);
    expect(after.status, after.stderr).toBe(0);
    expect(after.outputs["root-manifest"]).not.toBe(before.outputs["root-manifest"]);
    expect(after.outputs["image-family"]).toBe(before.outputs["image-family"]);
  });

  it("splits both the restore and exact keys on the runner image family", () => {
    const u24 = runIdentity(MANIFEST, { imageOS: "ubuntu24" });
    const u26 = runIdentity(MANIFEST, { imageOS: "ubuntu26" });
    expect(u26.status, u26.stderr).toBe(0);
    expect(u26.outputs["root-manifest"]).toBe(u24.outputs["root-manifest"]);
    for (const [workflow, job] of FAMILIES) {
      const a = composeKeys(workflow, job, u24.outputs);
      const b = composeKeys(workflow, job, u26.outputs);
      expect(a.restoreKey).not.toBe(b.restoreKey);
      expect(a.cacheKey).not.toBe(b.cacheKey);
      // Restore-key fallback is a prefix match, so neither family may prefix the other.
      expect(b.restoreKey.startsWith(a.restoreKey)).toBe(false);
      expect(a.restoreKey).toContain("ubuntu24");
      expect(a.restoreKey).toContain(u24.outputs["root-manifest"]);
    }
  });

  it.each([
    ["missing ImageOS", null],
    ["empty ImageOS", ""],
    ["an image version instead of a family", "20261122.23.1"],
  ])("fails on %s", (_, imageOS) => {
    const result = runIdentity(MANIFEST, { imageOS });
    expect(result.status).not.toBe(0);
    expect(result.outputs).toEqual({});
  });

  it("fails on an unparseable or missing root Cargo.toml", () => {
    for (const manifest of ["[workspace\nmembers = [", undefined]) {
      const result = runIdentity(manifest);
      expect(result.status).not.toBe(0);
      expect(result.outputs).toEqual({});
    }
  });

  it("fails when python3 has no tomllib", () => {
    const real = spawnSync("bash", ["-c", "command -v python3"], {
      encoding: "utf8",
    }).stdout.trim();
    const bin = mkdtempSync(join(tmpdir(), "rust-cache-identity-bin-"));
    temporary.push(bin);
    mkdirSync(bin, { recursive: true });
    writeFileSync(
      join(bin, "python3"),
      `#!/usr/bin/env bash\nexec "${real}" -c 'import sys; sys.modules["tomllib"] = None; exec(compile(sys.stdin.read(), "<stdin>", "exec"))'\n`,
    );
    chmodSync(join(bin, "python3"), 0o755);
    const result = runIdentity(MANIFEST, { path: `${bin}:${process.env.PATH}` });
    expect(result.status).not.toBe(0);
    expect(result.stderr).toMatch(/tomllib/);
    expect(result.outputs).toEqual({});
  });
});
