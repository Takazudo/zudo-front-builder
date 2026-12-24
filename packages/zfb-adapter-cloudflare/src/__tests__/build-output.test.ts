import {
  lstat,
  mkdtemp,
  mkdir,
  readdir,
  readFile,
  realpath,
  rename,
  rm,
  symlink,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it } from "vitest";
// @ts-expect-error The CLI implementation is shared with plain JS.
import { packageBuildOutput } from "../build-output.mjs";

const roots: string[] = [];
afterEach(async () => {
  await Promise.all(roots.splice(0).map((root) => rm(root, { recursive: true, force: true })));
});

it("publishes separated, mode-specific output and preserves the previous package on failure", async () => {
  const root = await mkdtemp(join(tmpdir(), "zfb-cloudflare-"));
  roots.push(root);
  const dist = join(root, "dist");
  await mkdir(dist);
  await writeFile(
    join(root, "cloudflare.config.ts"),
    `import * as entrypoint from "./dist/_worker.js" with { type: "cf-worker" };
     export default ({ mode }) => ({ worker: {
       name: "zfb-test", entrypoint, compatibilityDate: "2024-12-01",
       domains: mode === "production" ? ["zfb-test.example.com"] : [],
     } });`,
  );
  const manifest = {
    mainModule: "_worker.js",
    modules: {
      "_worker.js": { type: "esm" },
      "_zfb_inner.mjs": { type: "esm" },
      "payload.wasm": { type: "wasm" },
    },
  };
  await writeFile(join(dist, ".zfb-cloudflare-modules.json"), JSON.stringify(manifest));
  await writeFile(join(dist, "_worker.js"), "export { default } from './_zfb_inner.mjs';");
  await writeFile(join(dist, "_zfb_inner.mjs"), "export default {};");
  await writeFile(join(dist, "payload.wasm"), new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]));
  await writeFile(join(dist, "index.html"), "<h1>index</h1>");
  await writeFile(join(dist, "stale.txt"), "old");
  await writeFile(join(dist, ".assetsignore"), "!payload.wasm\n");
  const output: string = await packageBuildOutput({ root, mode: "production" });
  const worker = join(output, "workers/default");
  expect(await readFile(join(worker, "bundle/payload.wasm"))).toHaveLength(8);
  await expect(readFile(join(worker, "assets/payload.wasm"))).rejects.toMatchObject({
    code: "ENOENT",
  });
  expect(JSON.parse(await readFile(join(worker, "worker.config.json"), "utf8")).domains).toEqual([
    "zfb-test.example.com",
  ]);
  await rm(join(dist, "payload.wasm"));
  await expect(packageBuildOutput({ root, mode: "preview" })).rejects.toMatchObject({
    code: "ENOENT",
  });
  expect(JSON.parse(await readFile(join(output, "config.json"), "utf8")).buildContext.mode).toBe(
    "production",
  );
  await writeFile(join(dist, "payload.wasm"), new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]));
  await rm(join(dist, "stale.txt"));
  await packageBuildOutput({ root, mode: "preview" });
  await expect(readFile(join(worker, "assets/stale.txt"))).rejects.toMatchObject({
    code: "ENOENT",
  });
  expect(JSON.parse(await readFile(join(output, "config.json"), "utf8")).buildContext.mode).toBe(
    "preview",
  );
});

const WASM = new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]);
const WORKER_CONFIG = (entrypoint: string) =>
  `import * as entrypoint from "${entrypoint}" with { type: "cf-worker" };
   export default { worker: { name: "zfb-test", entrypoint, compatibilityDate: "2024-12-01" } };`;

async function tempDir(base: string) {
  const dir = await mkdtemp(join(base, "zfb-cloudflare-"));
  roots.push(dir);
  return dir;
}

async function writeWorkerProject(root: string, entrypoint = "./dist/_worker.js") {
  const dist = join(root, "dist");
  await mkdir(dist, { recursive: true });
  await writeFile(join(root, "cloudflare.config.ts"), WORKER_CONFIG(entrypoint));
  await writeFile(
    join(dist, ".zfb-cloudflare-modules.json"),
    JSON.stringify({
      mainModule: "_worker.js",
      modules: {
        "_worker.js": { type: "esm" },
        "_zfb_inner.mjs": { type: "esm" },
        "payload.wasm": { type: "wasm" },
      },
    }),
  );
  await writeFile(join(dist, "_worker.js"), "export { default } from './_zfb_inner.mjs';");
  await writeFile(join(dist, "_zfb_inner.mjs"), "export default {};");
  await writeFile(join(dist, "payload.wasm"), WASM);
  await writeFile(join(dist, "index.html"), "<h1>index</h1>");
  await mkdir(join(dist, "drafts"));
  await writeFile(join(dist, "drafts", "secret.html"), "<h1>draft</h1>");
  await writeFile(join(dist, ".assetsignore"), "drafts/\n");
  return dist;
}

async function expectWorkerOutput(output: string) {
  const worker = join(output, "workers/default");
  expect((await readdir(join(worker, "bundle"))).sort()).toEqual([
    "_worker.js",
    "_zfb_inner.mjs",
    "payload.wasm",
  ]);
  expect(await readFile(join(worker, "assets/index.html"), "utf8")).toBe("<h1>index</h1>");
  for (const hidden of [
    "_worker.js",
    "_zfb_inner.mjs",
    "payload.wasm",
    ".assetsignore",
    ".zfb-cloudflare-modules.json",
    "drafts",
  ]) {
    await expect(lstat(join(worker, "assets", hidden))).rejects.toMatchObject({ code: "ENOENT" });
  }
  const config = JSON.parse(await readFile(join(worker, "worker.config.json"), "utf8"));
  expect(config.name).toBe("zfb-test");
}

describe("project root identity", () => {
  it("packages a project under a canonical (non-symlinked) root", async () => {
    const root = await tempDir(await realpath(tmpdir()));
    await writeWorkerProject(root);
    const output: string = await packageBuildOutput({ root });
    expect(output).toBe(join(root, ".cloudflare/output/v1"));
    await expectWorkerOutput(output);
  });

  it("packages a project reached through a symlinked root", async () => {
    const base = await tempDir(await realpath(tmpdir()));
    const real = join(base, "real");
    await mkdir(real);
    await writeWorkerProject(real);
    const link = join(base, "link");
    await symlink(real, link, "dir");
    expect(await realpath(link)).not.toBe(link);

    const output: string = await packageBuildOutput({ root: link });
    expect(output).toBe(join(link, ".cloudflare/output/v1"));
    await expectWorkerOutput(join(real, ".cloudflare/output/v1"));
  });

  it("packages a project under the native os.tmpdir() without canonicalizing it", async () => {
    const root = await tempDir(tmpdir());
    // macOS hands out /var/folders/..., an alias of /private/var/...; elsewhere this
    // is the plain canonical-root case.
    if (process.platform === "darwin" && tmpdir().startsWith("/var/")) {
      expect(await realpath(root)).not.toBe(root);
    }
    await writeWorkerProject(root);
    await expectWorkerOutput(await packageBuildOutput({ root }));
  });
});

describe("entrypoint validation", () => {
  const MISMATCH = "Point cloudflare.config.ts at the _worker.js generated by zfb build.";

  it("rejects an entrypoint other than the generated _worker.js", async () => {
    const root = await tempDir(tmpdir());
    const dist = await writeWorkerProject(root, "./dist/other.js");
    await writeFile(join(dist, "other.js"), "export default {};");
    await expect(packageBuildOutput({ root })).rejects.toThrow(MISMATCH);
  });

  it("rejects a same-named _worker.js outside the build directory", async () => {
    const root = await tempDir(tmpdir());
    await writeWorkerProject(root, "./_worker.js");
    await writeFile(join(root, "_worker.js"), "export default {};");
    await expect(packageBuildOutput({ root })).rejects.toThrow(MISMATCH);
  });

  it("rejects a missing entrypoint file", async () => {
    const root = await tempDir(tmpdir());
    const dist = await writeWorkerProject(root);
    await rm(join(dist, "_worker.js"));
    await expect(packageBuildOutput({ root })).rejects.toMatchObject({ code: "ENOENT" });
    await expect(lstat(join(root, ".cloudflare/output/v1"))).rejects.toMatchObject({
      code: "ENOENT",
    });
  });

  it("rejects a _worker.js symlink that escapes the project", async () => {
    const base = await tempDir(tmpdir());
    const root = join(base, "project");
    await mkdir(root);
    const dist = await writeWorkerProject(root);
    const outside = join(base, "outside.js");
    await writeFile(outside, "export default {};");
    await rm(join(dist, "_worker.js"));
    await symlink(outside, join(dist, "_worker.js"));
    await expect(packageBuildOutput({ root })).rejects.toThrow(
      "Worker module resolves outside the ZFB build: _worker.js",
    );
    await expect(lstat(join(root, ".cloudflare/output/v1"))).rejects.toMatchObject({
      code: "ENOENT",
    });
  });

  it("keeps the previously valid output when a later run is rejected", async () => {
    const base = await tempDir(await realpath(tmpdir()));
    const real = join(base, "real");
    await mkdir(real);
    await writeWorkerProject(real);
    const link = join(base, "link");
    await symlink(real, link, "dir");
    const output: string = await packageBuildOutput({ root: link });
    await writeFile(join(real, "cloudflare.config.ts"), WORKER_CONFIG("./_worker.js"));
    await writeFile(join(real, "_worker.js"), "export default {};");
    await expect(packageBuildOutput({ root: link })).rejects.toThrow(MISMATCH);
    await expectWorkerOutput(output);
    expect((await readdir(join(real, ".cloudflare/output"))).sort()).toEqual(["v1"]);
  });
});

it("restores the previous output left only in an interrupted run's stage, even when the next run fails", async () => {
  const root = await tempDir(await realpath(tmpdir()));
  await writeWorkerProject(root);
  const output: string = await packageBuildOutput({ root });
  // A run killed between moving v1 aside and moving its new output in.
  const stage = join(root, ".cloudflare/output/.zfb-stage-killed");
  await mkdir(stage);
  await rename(output, join(stage, "previous"));
  await writeFile(join(root, "cloudflare.config.ts"), "export default {};");
  await expect(packageBuildOutput({ root })).rejects.toThrow();
  await expectWorkerOutput(output);
  expect((await readdir(join(root, ".cloudflare/output"))).sort()).toEqual(["v1"]);
});

it("packages assets-only output through a symlinked root without a Worker bundle", async () => {
  const base = await tempDir(await realpath(tmpdir()));
  const real = join(base, "real");
  const dist = join(real, "dist");
  await mkdir(join(dist, "drafts"), { recursive: true });
  await writeFile(
    join(real, "cloudflare.config.ts"),
    `export default { worker: { name: "zfb-assets", compatibilityDate: "2024-12-01" } };`,
  );
  await writeFile(join(dist, "index.html"), "<h1>index</h1>");
  await writeFile(join(dist, "drafts", "secret.html"), "<h1>draft</h1>");
  await writeFile(join(dist, ".assetsignore"), "drafts/\n");
  const link = join(base, "link");
  await symlink(real, link, "dir");

  const worker = join(
    await packageBuildOutput({ root: link, assetsOnly: true }),
    "workers/default",
  );
  expect(await readFile(join(worker, "assets/index.html"), "utf8")).toBe("<h1>index</h1>");
  await expect(lstat(join(worker, "bundle"))).rejects.toMatchObject({ code: "ENOENT" });
  await expect(lstat(join(worker, "assets/drafts"))).rejects.toMatchObject({ code: "ENOENT" });
  await expect(lstat(join(worker, "assets/.assetsignore"))).rejects.toMatchObject({
    code: "ENOENT",
  });
  await expect(packageBuildOutput({ root: link })).rejects.toThrow(
    "Cloudflare config entrypoint does not match the selected ZFB build type.",
  );
});
