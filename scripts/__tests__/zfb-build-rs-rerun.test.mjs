// Issue #4925: crates/zfb/build.rs must rerun exactly when an embedded vendor
// input changes. The real build.rs is copied byte-for-byte into an independent
// Cargo workspace outside the repo (with its own target dir) laid out like the
// repo, and Cargo's own `-v` output decides Fresh vs rerun. The heavy zfb crate
// is never compiled: the fixture's crate is a one-line binary.
//
// Mtimes are set explicitly instead of sleeping. Before every step the whole
// fixture is rewound to a fixed past time (never newer than any build), and a
// changed input is pushed one hour into the future (always newer than the last
// build). Cargo reruns a build script when a watched path's newest mtime is
// strictly greater than the previous invocation's start time, so neither
// filesystem timestamp granularity nor build speed can flip a verdict.
import { execFile } from "node:child_process";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  renameSync,
  rmSync,
  statSync,
  copyFileSync,
  unlinkSync,
  utimesSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, relative } from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { afterAll, beforeAll, describe, expect, it } from "vite-plus/test";

const execFileAsync = promisify(execFile);
const REPO = join(dirname(fileURLToPath(import.meta.url)), "..", "..");
const BUILD_RS = join(REPO, "crates/zfb/build.rs");
const HONO_VERSION = JSON.parse(
  readFileSync(join(REPO, "packages/zfb-runtime/package.json"), "utf8"),
).dependencies.hono.replace(/^\^/, "");

const PAST = new Date("2001-01-01T00:00:00Z");
const future = () => new Date(Date.now() + 3600_000);
const PACKAGES = ["zfb", "zfb-runtime", "zfb-slugify"];

let root;
let ws;
let target;
let env;

function write(rel, text) {
  const path = join(ws, rel);
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, text);
  return path;
}

function walk(dir, visit) {
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const path = join(dir, entry.name);
    if (entry.isDirectory()) walk(path, visit);
    visit(path, entry);
  }
}

function rewindAll() {
  walk(ws, (path) => utimesSync(path, PAST, PAST));
  utimesSync(ws, PAST, PAST);
}

function touchFuture(rel) {
  const t = future();
  utimesSync(join(ws, rel), t, t);
}

async function build(extraEnv = {}) {
  const { stdout, stderr } = await execFileAsync("cargo", ["build", "-v", "--offline"], {
    cwd: ws,
    env: { ...env, ...extraEnv },
    maxBuffer: 16 * 1024 * 1024,
  });
  const log = stdout + stderr;
  return {
    log,
    // Cargo <1.100 runs build/zfb-<hash>/build-script-build; the 1.100 build-dir
    // layout runs build/zfb/<hash>/out/build_script_build.
    rerun: /Running `[^`]*[/\\]build[-_]script[-_]build(\.exe)?`/.test(log),
    fresh: /^\s*Fresh zfb v0\.0\.0/m.test(log),
  };
}

function expectFresh(result) {
  expect(result.rerun, result.log).toBe(false);
  expect(result.fresh, result.log).toBe(true);
}

function expectRerun(result) {
  expect(result.rerun, result.log).toBe(true);
}

function listFiles(dir) {
  const files = {};
  if (!existsSync(dir)) return files;
  walk(dir, (path, entry) => {
    if (entry.isFile())
      files[relative(dir, path).replaceAll("\\", "/")] = readFileSync(path, "utf8");
  });
  return files;
}

// Mirrors copy_ts_src: package.json plus src/**/*.ts, skipping any entry
// named `__*` or `.*` at every depth.
function expectedVendor() {
  const files = {};
  for (const pkg of PACKAGES) {
    const pkgDir = join(ws, "packages", pkg);
    files[`@takazudo/${pkg}/package.json`] = readFileSync(join(pkgDir, "package.json"), "utf8");
    const visit = (dir, rel) => {
      for (const entry of readdirSync(dir, { withFileTypes: true })) {
        if (entry.name.startsWith("__") || entry.name.startsWith(".")) continue;
        const path = join(dir, entry.name);
        const relPath = `${rel}/${entry.name}`;
        if (entry.isDirectory()) visit(path, relPath);
        else if (entry.isFile() && entry.name.endsWith(".ts")) {
          files[`@takazudo/${pkg}/src${relPath}`] = readFileSync(path, "utf8");
        }
      }
    };
    visit(join(pkgDir, "src"), "");
  }
  const honoDir = join(ws, `node_modules/.pnpm/hono@${HONO_VERSION}/node_modules/hono`);
  for (const [rel, text] of Object.entries(listFiles(honoDir))) {
    if (!rel.endsWith(".map")) files[`hono/${rel}`] = text;
  }
  return files;
}

function stagedVendor() {
  const buildDir = join(target, "debug/build");
  // Old layout: build/zfb-<hash>/out; Cargo 1.100 layout: build/zfb/<hash>/out.
  const flat = readdirSync(buildDir)
    .filter((name) => name.startsWith("zfb-"))
    .map((name) => join(buildDir, name, "out/vendor"));
  const nestedRoot = join(buildDir, "zfb");
  const nested = existsSync(nestedRoot)
    ? readdirSync(nestedRoot).map((hash) => join(nestedRoot, hash, "out/vendor"))
    : [];
  const outs = [...flat, ...nested].filter((path) => existsSync(path));
  expect(outs).toHaveLength(1);
  return listFiles(outs[0]);
}

function expectStagedMatches() {
  expect(stagedVendor()).toEqual(expectedVendor());
}

beforeAll(async () => {
  // Every surface that runs this suite (health, docs-only health JS subset,
  // b4push) installs Rust; a missing cargo is a failure, never a skip.
  await execFileAsync("cargo", ["--version"]).catch((error) => {
    throw new Error(`cargo is required for the build.rs rerun suite: ${error.message}`);
  });
  expect(HONO_VERSION).toMatch(/^\d+\.\d+\.\d+/);

  root = mkdtempSync(join(tmpdir(), "zfb-build-rs-rerun-"));
  ws = join(root, "ws");
  target = join(root, "target");
  // CI exports CARGO_TERM_COLOR=always, which wraps "Running"/"Fresh" in ANSI codes.
  env = { ...process.env, CARGO_TARGET_DIR: target, CARGO_TERM_COLOR: "never" };
  delete env.ZFB_RELEASE_VERSION;
  delete env.CARGO_BUILD_TARGET;

  write("Cargo.toml", '[workspace]\nmembers = ["crates/zfb"]\nresolver = "2"\n');
  copyFileSync(join(REPO, "rust-toolchain.toml"), join(ws, "rust-toolchain.toml"));
  write(
    "crates/zfb/Cargo.toml",
    '[package]\nname = "zfb"\nversion = "0.0.0"\nedition = "2021"\npublish = false\n',
  );
  mkdirSync(join(ws, "crates/zfb"), { recursive: true });
  copyFileSync(BUILD_RS, join(ws, "crates/zfb/build.rs"));
  write("crates/zfb/src/main.rs", 'fn main() {\n    println!("{}", env!("ZFB_VENDOR_DIR"));\n}\n');

  for (const pkg of PACKAGES) {
    const deps = pkg === "zfb-runtime" ? `,"dependencies":{"hono":"^${HONO_VERSION}"}` : "";
    write(`packages/${pkg}/package.json`, `{"name":"@takazudo/${pkg}","version":"0.0.0"${deps}}\n`);
    write(`packages/${pkg}/src/index.ts`, `export const name = "${pkg}";\n`);
    write(`packages/${pkg}/README.md`, `# ${pkg}\n`);
  }
  write("packages/zfb/src/sub/a.ts", "export const a = 1;\n");
  write("packages/zfb/src/sub/b.ts", "export const b = 1;\n");
  write("packages/zfb/src/sub/notes.md", "not embedded\n");
  write("packages/zfb/src/__tests__/index.test.ts", "test\n");
  write("packages/zfb/src/__helper.ts", "helper\n");
  write("packages/zfb/src/.hidden.ts", "hidden\n");
  const hono = `node_modules/.pnpm/hono@${HONO_VERSION}/node_modules/hono`;
  write(`${hono}/package.json`, `{"name":"hono","version":"${HONO_VERSION}"}\n`);
  write(`${hono}/dist/index.js`, "export const hono = 1;\n");
  write(`${hono}/dist/index.js.map`, "{}\n");

  rewindAll();
  expectRerun(await build());
  expectStagedMatches();
}, 180_000);

afterAll(() => {
  if (root) rmSync(root, { recursive: true, force: true });
});

describe("crates/zfb/build.rs rerun-if-changed scope (#4925)", { timeout: 120_000 }, () => {
  it("stays Fresh when nothing changed", async () => {
    rewindAll();
    expectFresh(await build());
  });

  it.each([
    ["README edit", () => write("packages/zfb/README.md", "# changed\n")],
    ["new dist/ output", () => write("packages/zfb-runtime/dist/index.js", "built\n")],
    ["test helper outside src", () => write("packages/zfb/test-helpers/helper.ts", "x\n")],
    ["package-local node_modules", () => write("packages/zfb/node_modules/x/index.js", "x\n")],
    ["vitest/tsconfig", () => write("packages/zfb-slugify/tsconfig.json", "{}\n")],
  ])("does not rerun for %s outside src", async (_label, mutate) => {
    rewindAll();
    const path = mutate();
    const t = future();
    // The file, its directory and the package directory all look new.
    for (let p = path; p !== join(ws, "packages"); p = dirname(p)) utimesSync(p, t, t);
    expectFresh(await build());
  });

  it("reruns for a .ts content edit and stages the new bytes", async () => {
    rewindAll();
    write("packages/zfb/src/index.ts", 'export const name = "edited";\n');
    touchFuture("packages/zfb/src/index.ts");
    expectRerun(await build());
    expectStagedMatches();
    rewindAll();
    expectFresh(await build());
  });

  it("reruns for an added .ts file", async () => {
    rewindAll();
    write("packages/zfb-runtime/src/added.ts", "export const added = 1;\n");
    rewindAll();
    touchFuture("packages/zfb-runtime/src/added.ts");
    expectRerun(await build());
    expectStagedMatches();
  });

  it("reruns for a new nested directory and file", async () => {
    rewindAll();
    write("packages/zfb-slugify/src/deep/er/x.ts", "export const x = 1;\n");
    rewindAll();
    touchFuture("packages/zfb-slugify/src/deep/er/x.ts");
    expectRerun(await build());
    expect(stagedVendor()).toHaveProperty(["@takazudo/zfb-slugify/src/deep/er/x.ts"]);
    expectStagedMatches();
  });

  // Delete and rename leave every remaining file at its past mtime, so only
  // the containing directory's mtime can trigger the rerun: this pins that
  // Cargo's directory scan counts directory entries, at every depth.
  it.each([
    ["delete in src", "packages/zfb/src", () => unlinkSync(join(ws, "packages/zfb/src/index.ts"))],
    [
      "nested delete",
      "packages/zfb-slugify/src/deep/er",
      () => unlinkSync(join(ws, "packages/zfb-slugify/src/deep/er/x.ts")),
    ],
    [
      "rename in src",
      "packages/zfb-runtime/src",
      () =>
        renameSync(
          join(ws, "packages/zfb-runtime/src/added.ts"),
          join(ws, "packages/zfb-runtime/src/renamed.ts"),
        ),
    ],
    [
      "nested rename",
      "packages/zfb/src/sub",
      () =>
        renameSync(join(ws, "packages/zfb/src/sub/b.ts"), join(ws, "packages/zfb/src/sub/c.ts")),
    ],
  ])("reruns for %s and drops the old path", async (_label, dirRel, mutate) => {
    rewindAll();
    const before = expectedVendor();
    mutate();
    // The OS itself updated the directory mtime; pushing it into the future
    // only removes the same-timestamp-granule race with the previous build.
    expect(statSync(join(ws, dirRel)).mtimeMs).toBeGreaterThan(PAST.getTime());
    touchFuture(dirRel);
    expectRerun(await build());
    const staged = stagedVendor();
    expect(staged).toEqual(expectedVendor());
    expect(Object.keys(staged).filter((key) => !(key in before)).length).toBeLessThanOrEqual(1);
    expect(Object.keys(before).filter((key) => !(key in staged))).toHaveLength(1);
    rewindAll();
    expectFresh(await build());
  });

  it("reruns for a package.json edit", async () => {
    rewindAll();
    write(
      "packages/zfb-runtime/package.json",
      `{"name":"@takazudo/zfb-runtime","version":"9.9.9","dependencies":{"hono":"^${HONO_VERSION}"}}\n`,
    );
    touchFuture("packages/zfb-runtime/package.json");
    expectRerun(await build());
    expectStagedMatches();
  });

  it("refuses a runtime manifest whose hono is not ^X.Y.Z", async () => {
    const manifest = "packages/zfb-runtime/package.json";
    const original = readFileSync(join(ws, manifest), "utf8");
    rewindAll();
    write(manifest, original.replace(`"^${HONO_VERSION}"`, `"~${HONO_VERSION}"`));
    touchFuture(manifest);
    await expect(build()).rejects.toThrow(/must declare hono exactly once as "\^X\.Y\.Z"/);
    write(manifest, original);
    touchFuture(manifest);
    expectRerun(await build());
    expectStagedMatches();
  });

  it("reruns for a Hono tree edit", async () => {
    rewindAll();
    const rel = `node_modules/.pnpm/hono@${HONO_VERSION}/node_modules/hono/dist/index.js`;
    write(rel, "export const hono = 2;\n");
    touchFuture(rel);
    expectRerun(await build());
    expectStagedMatches();
  });

  it("reruns when ZFB_RELEASE_VERSION changes", async () => {
    rewindAll();
    expectRerun(await build({ ZFB_RELEASE_VERSION: "1.2.3" }));
    expectFresh(await build({ ZFB_RELEASE_VERSION: "1.2.3" }));
    expectRerun(await build());
  });
});
