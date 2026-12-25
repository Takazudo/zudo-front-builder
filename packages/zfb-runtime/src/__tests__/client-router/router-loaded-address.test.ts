/**
 * @vitest-environment happy-dom
 */
// #5366: init() reloads when the current history entry belongs to another page
// than the one the document was loaded for. These cases pin the guards around
// that reload; the reload itself is checked in Chromium
// (tests/router-chromium/back-before-init.chromium.spec.mjs). Each case loads a
// fresh router, since the check runs once per module instance (one document).

import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

import { drainHappyDom, installHappyDomShim, resetDocument } from "./_helpers.js";

vi.mock("@takazudo/zfb/runtime", () => ({
  mountNewIslands: vi.fn(),
  cancelPendingIslands: vi.fn(),
  unmountIslands: vi.fn(),
}));

installHappyDomShim();

const MARK = "zfb-router:loaded-address-reload";

async function freshRouter(): Promise<typeof import("../../client-router/router.js")> {
  vi.resetModules();
  return await import("../../client-router/router.js");
}

function loadedFor(name: string): void {
  vi.spyOn(performance, "getEntriesByType").mockImplementation((type: string) =>
    type === "navigation" ? ([{ name }] as unknown as PerformanceEntryList) : [],
  );
}

function stubReload() {
  const reload = vi.fn();
  vi.spyOn(location, "reload").mockImplementation(reload);
  return reload;
}

function popstateListeners(spy: { mock: { calls: unknown[][] } }): number {
  return spy.mock.calls.filter((c) => c[0] === "popstate").length;
}

beforeEach(() => {
  resetDocument();
  const meta = document.createElement("meta");
  meta.setAttribute("name", "zfb-view-transitions-enabled");
  meta.setAttribute("content", "true");
  document.head.appendChild(meta);
  sessionStorage.clear();
  // The entry the router made when /a opened /b in place.
  history.replaceState({ index: 1, scrollX: 0, scrollY: 0 }, "", "/a");
});

afterEach(async () => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  sessionStorage.clear();
  await drainHappyDom();
});

describe("init() and the address the document was loaded for (#5366)", () => {
  it("reloads once when the entry belongs to another page", async () => {
    loadedFor(new URL("/b", location.href).href);
    const reload = stubReload();
    const addListener = vi.spyOn(window, "addEventListener");
    (await freshRouter()).init();
    expect(reload).toHaveBeenCalledTimes(1);
    expect(sessionStorage.getItem(MARK)).toBe("1");
    expect(popstateListeners(addListener)).toBe(0);
  });

  it("does not reload the document that the reload produced, even on a new mismatch", async () => {
    // A page whose early script rewrites its address on every load.
    sessionStorage.setItem(MARK, "1");
    loadedFor(new URL("/a?t=2", location.href).href);
    const reload = stubReload();
    const addListener = vi.spyOn(window, "addEventListener");
    (await freshRouter()).init();
    expect(reload).not.toHaveBeenCalled();
    expect(sessionStorage.getItem(MARK)).toBeNull();
    expect(popstateListeners(addListener)).toBe(1);
  });

  it("treats a name that is not a URL as no answer and starts the router", async () => {
    loadedFor("document");
    const reload = stubReload();
    const addListener = vi.spyOn(window, "addEventListener");
    (await freshRouter()).init();
    expect(reload).not.toHaveBeenCalled();
    expect(popstateListeners(addListener)).toBe(1);
  });

  it("does not reload when it cannot leave the mark", async () => {
    loadedFor(new URL("/b", location.href).href);
    const reload = stubReload();
    vi.stubGlobal("sessionStorage", {
      getItem: () => null,
      removeItem: () => {},
      setItem: () => {
        throw new Error("storage disabled");
      },
    });
    (await freshRouter()).init();
    expect(reload).not.toHaveBeenCalled();
  });

  it("does not reload when the document belongs to the entry", async () => {
    loadedFor(new URL("/a#top", location.href).href);
    const reload = stubReload();
    (await freshRouter()).init();
    expect(reload).not.toHaveBeenCalled();
  });

  it("leaves an entry without a router index alone", async () => {
    history.replaceState({ modal: true }, "", "/a");
    loadedFor(new URL("/b", location.href).href);
    const reload = stubReload();
    (await freshRouter()).init();
    expect(reload).not.toHaveBeenCalled();
  });
});
