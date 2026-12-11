import { mkdtemp, mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, expect, it } from "vitest";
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
