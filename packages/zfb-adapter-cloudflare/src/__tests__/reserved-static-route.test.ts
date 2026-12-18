// #5161 seam: on an ASSETS miss the emitted `_worker.js` forwards the original
// request, so an SSR page at a static route with reserved punctuation receives
// the raw browser spelling (`/a+b`), not the build's canonical `/a%2Bb`. The
// real zfb-runtime page router must still select that page.
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { afterEach, expect, it } from "vite-plus/test";

import { createContentRuntime } from "../../../zfb/src/content.js";
import { createPageRouter } from "../../../zfb-runtime/src/server.js";
import { emitWorker } from "../build.js";

const HANDLER_KEY = "__zfb_test_reserved_static_route_inner__";

let scratchDir: string | undefined;

afterEach(async () => {
  delete (globalThis as Record<string, unknown>)[HANDLER_KEY];
  if (scratchDir) await rm(scratchDir, { recursive: true, force: true });
  scratchDir = undefined;
});

it("reaches a raw `+` SSR route through the inner router after an ASSETS miss", async () => {
  const router = createPageRouter({
    pages: [
      {
        route: "/a+b",
        module: async () => ({
          prerender: false,
          default: (_props: Record<string, unknown>, ctx: { request: Request }) =>
            `ssr ${new URL(ctx.request.url).pathname}`,
        }),
      },
    ],
    content: createContentRuntime({ providers: [] }),
  });
  (globalThis as Record<string, unknown>)[HANDLER_KEY] = router;

  scratchDir = await mkdtemp(join(tmpdir(), "zfb-adapter-cf-reserved-"));
  const inputPath = join(scratchDir, "inner.mjs");
  await writeFile(
    inputPath,
    `export default { fetch: (request) => globalThis[${JSON.stringify(HANDLER_KEY)}](request) };\n`,
    "utf8",
  );
  const out = await emitWorker({
    inputBundlePath: inputPath,
    outdir: join(scratchDir, "dist"),
  });
  const worker = (await import(pathToFileURL(out.workerPath).href)) as {
    default: {
      fetch: (request: Request, env: Record<string, unknown>, ctx: unknown) => Promise<Response>;
    };
  };

  const probed: string[] = [];
  const env = {
    ASSETS: {
      fetch: async (request: Request) => {
        probed.push(new URL(request.url).pathname);
        return new Response("not found", { status: 404 });
      },
    },
  };
  const ctx = {
    waitUntil: () => undefined,
    passThroughOnException: () => undefined,
  };

  const response = await worker.default.fetch(new Request("https://worker.test/a+b"), env, ctx);
  expect(probed).toEqual(["/a+b"]);
  expect(response.status).toBe(200);
  expect(await response.text()).toBe("ssr /a+b");
});
