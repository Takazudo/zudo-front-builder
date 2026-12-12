// `zfb dev` and build-time SSG resolve `node:async_hooks` to a stub whose
// exports throw "node:* is not available under the SSG runtime" on
// construction (crates/zfb-js-host/src/js/node_async_hooks.js). This file
// mocks that stub so the read path is proven never to construct storage.

import { afterEach, describe, expect, it, vi } from "vite-plus/test";

const STUB_ERROR = "node:* is not available under the SSG runtime";

vi.mock("node:async_hooks", () => {
  function AsyncLocalStorage(): never {
    throw new Error(STUB_ERROR);
  }
  return { AsyncLocalStorage, default: { AsyncLocalStorage } };
});

const STORAGE_KEY = "__zfb_cf_adapter_als__";

afterEach(() => {
  delete (globalThis as Record<string, unknown>)[STORAGE_KEY];
});

describe("getCloudflareContext with a stubbed node:async_hooks", () => {
  it("throws the actionable scope error, not the stub error", async () => {
    delete (globalThis as Record<string, unknown>)[STORAGE_KEY];
    const { getCloudflareContext } = await import("../index.js");

    let message = "";
    try {
      getCloudflareContext();
    } catch (err) {
      message = (err as Error).message;
    }

    expect(message).toMatch(/outside a Cloudflare Worker request scope/);
    expect(message).toContain("ctx.request");
    expect(message).not.toContain(STUB_ERROR);
    expect(Object.hasOwn(globalThis, STORAGE_KEY)).toBe(false);
  });

  it("still surfaces the stub error on the write path", async () => {
    const { runWithCloudflareContext } = await import("../index.js");
    const ctx = { waitUntil: () => undefined, passThroughOnException: () => undefined };

    expect(() =>
      runWithCloudflareContext(
        { env: {}, ctx, request: new Request("https://example.test/") },
        () => undefined,
      ),
    ).toThrow(STUB_ERROR);
  });
});
