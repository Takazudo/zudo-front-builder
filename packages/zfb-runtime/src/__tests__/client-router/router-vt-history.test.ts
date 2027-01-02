/**
 * @vitest-environment happy-dom
 */
// Regression tests for the WebKit "single Back falls off the site" bug
// (zudolab/zzmod#662): history.pushState() issued *inside* the
// document.startViewTransition() update callback is not reliably committed by
// WebKit, so no distinct back/forward entry is created. The router commits the
// SPA history entry BEFORE starting the View Transition — these tests pin that
// the write happens outside the transition's update callback.
//
// CRITICAL SEAM: `supportsViewTransitions` is captured ONCE at router
// module-eval (`inBrowser && !!document.startViewTransition`). Defining
// startViewTransition *after* importing the router would not flip it, and the
// router would silently take the fallback path — exercising the wrong branch.
// So this dedicated spec defines document.startViewTransition BEFORE the late
// router import (mirroring how router.test.ts primes the opt-in meta first).

import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

import {
  captureDocumentLoads,
  drainHappyDom,
  installHappyDomShim,
  resetDocument,
} from "./_helpers.js";
import { cancelPendingIslands, mountNewIslands, unmountIslands } from "@takazudo/zfb/runtime";

vi.mock("@takazudo/zfb/runtime", () => ({
  mountNewIslands: vi.fn(),
  cancelPendingIslands: vi.fn(),
  unmountIslands: vi.fn(),
}));

// `supportsViewTransitions` is captured at router module-eval as
// `!!document.startViewTransition`. ES imports are hoisted above ordinary
// top-level statements, so a plain pre-import assignment runs too late. vi.hoisted
// runs BEFORE the hoisted router import — define startViewTransition (and the
// animate() stubs the VT path may touch) here so the module captures it as true.
vi.hoisted(() => {
  if (typeof document === "undefined") return;
  if (typeof document.startViewTransition !== "function") {
    Object.defineProperty(document, "startViewTransition", {
      configurable: true,
      writable: true,
      // Minimal truthy stub for module-eval; beforeEach installs the real fake.
      value: (cb: () => Promise<void> | void) => {
        const done = Promise.resolve().then(() => cb());
        return {
          updateCallbackDone: done,
          ready: done,
          finished: done,
          skipTransition() {},
          types: new Set(),
        };
      },
    });
  }
  if (typeof document.getAnimations !== "function") {
    Object.defineProperty(document, "getAnimations", { configurable: true, value: () => [] });
  }
  const g = globalThis as { KeyframeEffect?: unknown };
  if (typeof g.KeyframeEffect === "undefined") g.KeyframeEffect = class KeyframeEffect {};
});

installHappyDomShim();

let loads: ReturnType<typeof captureDocumentLoads> | undefined;

function enableTransitions(): void {
  const meta = document.createElement("meta");
  meta.setAttribute("name", "zfb-view-transitions-enabled");
  meta.setAttribute("content", "true");
  document.head.appendChild(meta);
  document.head.insertAdjacentHTML(
    "beforeend",
    '<meta name="zfb-traversal-recovery" content="guaranteed">',
  );
}

// The per-test recorder replaces document.startViewTransition with an
// order-logging variant; the router reads it live at call time, so swapping it
// per test is sufficient.
type VTCallback = () => Promise<void> | void;
interface FakeViewTransition {
  updateCallbackDone: Promise<void>;
  ready: Promise<void>;
  finished: Promise<void>;
  skipTransition: () => void;
  types: Set<string>;
}
function makeFakeStartViewTransition(onCall?: () => void) {
  return (cb: VTCallback): FakeViewTransition => {
    onCall?.();
    // Run the update callback on a microtask, like the browser, and resolve
    // updateCallbackDone when it settles (transition() awaits this).
    const updateCallbackDone = Promise.resolve().then(() => cb()) as Promise<void>;
    return {
      updateCallbackDone,
      ready: updateCallbackDone,
      finished: updateCallbackDone,
      skipTransition: () => {},
      types: new Set<string>(),
    };
  };
}

// Late import after vi.hoisted has primed document.startViewTransition.
import {
  init,
  navigate,
  supportsViewTransitions,
  syncHistoryEntry,
} from "../../client-router/router.js";

beforeEach(() => {
  resetDocument();
  enableTransitions();
  // Install a fresh fake VT for each test (default recorder; tests that need
  // ordering swap in their own).
  (document as unknown as { startViewTransition: unknown }).startViewTransition =
    makeFakeStartViewTransition();
  // Reset location + a managed history entry to a known root so each test's
  // navigate target differs from the current URL (the commit-before guard skips
  // a write when to.href === location.href). resetDocument does not touch
  // history/location.
  history.replaceState({ index: 0, scrollX: 0, scrollY: 0 }, "", "/");
});

afterEach(async () => {
  loads?.restore();
  loads = undefined;
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  (document as unknown as { startViewTransition: unknown }).startViewTransition =
    makeFakeStartViewTransition();
  await drainHappyDom();
});

function htmlResponse(body: string): Response {
  return new Response(body, { headers: { "content-type": "text/html; charset=utf-8" } });
}
function pageHtml(title: string, mainContent: string): string {
  return `<!doctype html><html><head>
    <meta name="zfb-traversal-recovery" content="guaranteed"><meta name="zfb-view-transitions-enabled" content="true">
    <title>${title}</title>
  </head><body><main>${mainContent}</main></body></html>`;
}

describe("VT-path precondition", () => {
  it("supportsViewTransitions is true (startViewTransition defined before import)", () => {
    // Without this, every assertion below would silently test the fallback path.
    expect(supportsViewTransitions).toBe(true);
  });
});

describe("native ViewTransition.ready cancellation", () => {
  it.each(["AbortError", "InvalidStateError"])(
    "observes a %s ready rejection while completing the DOM and history update",
    async (name) => {
      vi.stubGlobal(
        "fetch",
        vi.fn(async () => htmlResponse(pageHtml("B", "page b"))),
      );
      (document as unknown as { startViewTransition: unknown }).startViewTransition = (
        callback: VTCallback,
      ): FakeViewTransition => {
        const updateCallbackDone = Promise.resolve().then(callback) as Promise<void>;
        return {
          updateCallbackDone,
          ready: Promise.reject(new DOMException("Transition was skipped", name)),
          finished: updateCallbackDone,
          skipTransition: () => {},
          types: new Set<string>(),
        };
      };

      await navigate("/ready-skipped");

      expect(location.pathname).toBe("/ready-skipped");
      expect(Number.isInteger(history.state.index)).toBe(true);
      expect(document.querySelector("main")?.textContent).toBe("page b");
      // Vitest also fails this test if the independent ready promise rejects
      // without a rejection handler during the following event-loop turn.
      await new Promise((resolve) => setTimeout(resolve, 0));
    },
  );

  it("observes ready when a newer navigation skips the previous transition", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: RequestInfo) =>
        htmlResponse(pageHtml("Page", `content for ${new URL(String(url)).pathname}`)),
      ),
    );

    let rejectFirstReady!: (reason: Error) => void;
    let finishFirst!: () => void;
    let skips = 0;
    let calls = 0;
    (document as unknown as { startViewTransition: unknown }).startViewTransition = (
      callback: VTCallback,
    ): FakeViewTransition => {
      calls++;
      const updateCallbackDone = Promise.resolve().then(callback) as Promise<void>;
      if (calls > 1) {
        return {
          updateCallbackDone,
          ready: updateCallbackDone,
          finished: updateCallbackDone,
          skipTransition: () => {},
          types: new Set<string>(),
        };
      }
      const ready = new Promise<void>((_resolve, reject) => {
        rejectFirstReady = reject;
      });
      const finished = new Promise<void>((resolve) => {
        finishFirst = resolve;
      });
      return {
        updateCallbackDone,
        ready,
        finished,
        skipTransition: () => {
          skips++;
          rejectFirstReady(new DOMException("Transition was skipped", "AbortError"));
          finishFirst();
        },
        types: new Set<string>(),
      };
    };

    await navigate("/rapid-a");
    const firstIndex = history.state.index;
    await navigate("/rapid-b");

    expect(skips).toBe(1);
    expect(location.pathname).toBe("/rapid-b");
    expect(history.state.index).toBe(firstIndex + 1);
    expect(document.querySelector("main")?.textContent).toBe("content for /rapid-b");
    await new Promise((resolve) => setTimeout(resolve, 0));
  });

  it("still reports a real update callback error", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => htmlResponse(pageHtml("B", "page b"))),
    );
    const error = new Error("update failed");
    const log = vi.spyOn(console, "log").mockImplementation(() => {});
    (document as unknown as { startViewTransition: unknown }).startViewTransition =
      (): FakeViewTransition => {
        const updateCallbackDone = Promise.reject(error);
        return {
          updateCallbackDone,
          ready: updateCallbackDone,
          finished: updateCallbackDone,
          skipTransition: () => {},
          types: new Set<string>(),
        };
      };

    await navigate("/update-failed");

    expect(log).toHaveBeenCalledWith("[zfb]", "Error", "update failed", error.stack);
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
});

describe("history entry is committed outside the startViewTransition callback (zzmod#662)", () => {
  it("forward push: pushState runs BEFORE the startViewTransition callback", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => htmlResponse(pageHtml("B", "page b"))),
    );

    const order: string[] = [];
    const origPush = History.prototype.pushState.bind(history);
    vi.spyOn(history, "pushState").mockImplementation(
      (...args: Parameters<History["pushState"]>) => {
        order.push("pushState");
        return origPush(...args);
      },
    );
    (document as unknown as { startViewTransition: unknown }).startViewTransition =
      makeFakeStartViewTransition(() => order.push("startViewTransition"));

    await navigate("/page-b");

    // Both must have happened, and the history write must precede the VT
    // callback — i.e. the entry is committed outside the callback frame, which
    // is exactly what WebKit requires to create a distinct back/forward entry.
    expect(order).toContain("pushState");
    expect(order).toContain("startViewTransition");
    expect(order.indexOf("pushState")).toBeLessThan(order.indexOf("startViewTransition"));
    // The swap still completed on the VT path.
    expect(document.querySelector("main")?.textContent).toBe("page b");
  });

  it("forward push: each nav adds one entry with a +1 index and commits the target URL", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: RequestInfo) => htmlResponse(pageHtml("P", `at ${String(url)}`))),
    );

    const pushCalls: Array<{ index: number; url: string }> = [];
    const origPush = History.prototype.pushState.bind(history);
    vi.spyOn(history, "pushState").mockImplementation(
      (...args: Parameters<History["pushState"]>) => {
        const [state, , url] = args;
        pushCalls.push({ index: (state as { index: number }).index, url: String(url) });
        return origPush(...args);
      },
    );

    // Two forward navs. The tracked index is a module-level counter that
    // persists across tests, so assert the increment relatively (+1), not an
    // absolute value.
    await navigate("/page-b1");
    await navigate("/page-b2");

    expect(pushCalls).toHaveLength(2);
    expect(pushCalls[1]!.index).toBe(pushCalls[0]!.index + 1);
    expect(pushCalls[0]!.url).toContain("/page-b1");
    expect(pushCalls[1]!.url).toContain("/page-b2");
  });

  it("replace nav: uses replaceState (no new entry) before the callback, index preserved", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => htmlResponse(pageHtml("R", "replaced"))),
    );

    const order: string[] = [];
    const pushSpy = vi
      .spyOn(history, "pushState")
      .mockImplementation((...args: Parameters<History["pushState"]>) => {
        order.push("pushState");
        return History.prototype.pushState.apply(history, args);
      });
    // The entry-committing replaceState carries a URL (3rd arg); the scroll-save
    // replaceState from updateScrollPosition does not — filter on the URL so we
    // only record the navigation's own write.
    const origReplace = History.prototype.replaceState.bind(history);
    vi.spyOn(history, "replaceState").mockImplementation(
      (...args: Parameters<History["replaceState"]>) => {
        const [state, , url] = args;
        if (url != null && String(url).includes("/replace-target")) {
          order.push(`replaceState:${(state as { index: number }).index}`);
        }
        return origReplace(...args);
      },
    );
    (document as unknown as { startViewTransition: unknown }).startViewTransition =
      makeFakeStartViewTransition(() => order.push("startViewTransition"));

    await navigate("/replace-target", { history: "replace" });

    // No new history entry was pushed.
    expect(pushSpy).not.toHaveBeenCalled();
    // The navigation's replaceState ran, preserved index 0, and came before the
    // VT callback.
    const replaceMarker = order.find((o) => o.startsWith("replaceState:"));
    expect(replaceMarker).toBe("replaceState:0");
    expect(order.indexOf(replaceMarker!)).toBeLessThan(order.indexOf("startViewTransition"));
  });

  it("back/forward (popstate) does NOT create a new history entry", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: RequestInfo) => {
        const u = String(url);
        if (u.includes("/page-a")) return htmlResponse(pageHtml("A", "page a"));
        if (u.includes("/page-b")) return htmlResponse(pageHtml("B", "page b"));
        throw new Error(`unexpected fetch: ${u}`);
      }),
    );

    await navigate("/page-a");
    await navigate("/page-b");

    // Now drive a back navigation via popstate carrying history state.
    const pushSpy = vi.spyOn(history, "pushState");
    history.replaceState({ index: 0, scrollX: 0, scrollY: 0 }, "", "/page-a");
    window.dispatchEvent(
      new PopStateEvent("popstate", { state: { index: 0, scrollX: 0, scrollY: 0 } }),
    );
    await new Promise((r) => setTimeout(r, 0));

    // A traverse (historyState) navigation must not write a new entry — the
    // browser already moved.
    expect(pushSpy).not.toHaveBeenCalled();
  });
});

describe("zfb:before-swap `to` mutation does not double-push the history entry (#1398)", () => {
  it("a before-swap listener redirecting `to` produces exactly ONE new entry — the redirect corrects the URL via replaceState, not a second pushState", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => htmlResponse(pageHtml("B", "page b"))),
    );

    const pushCalls: Array<{ index: number; url: string }> = [];
    const origPush = History.prototype.pushState.bind(history);
    vi.spyOn(history, "pushState").mockImplementation(
      (...args: Parameters<History["pushState"]>) => {
        const [state, , url] = args;
        pushCalls.push({ index: (state as { index: number }).index, url: String(url) });
        return origPush(...args);
      },
    );

    const replaceCalls: Array<{ index: number; url: string }> = [];
    const origReplace = History.prototype.replaceState.bind(history);
    vi.spyOn(history, "replaceState").mockImplementation(
      (...args: Parameters<History["replaceState"]>) => {
        const [state, , url] = args;
        if (url != null) {
          replaceCalls.push({ index: (state as { index: number }).index, url: String(url) });
        }
        return origReplace(...args);
      },
    );

    // A zfb:before-swap listener redirects the destination — `to` is writable
    // on the event per Astro parity (events.ts BeforeEvent). By this point
    // transition()'s early WebKit-workaround commit has ALREADY pushed a new
    // entry for the ORIGINAL (pre-redirect) target.
    const redirectedTo = new URL("/page-b-redirected", location.href);
    const onBeforeSwap = (ev: Event) => {
      (ev as unknown as { to: URL }).to = redirectedTo;
    };
    document.addEventListener("zfb:before-swap", onBeforeSwap);

    await navigate("/page-b");

    document.removeEventListener("zfb:before-swap", onBeforeSwap);

    // Exactly one NEW entry for this navigation — the early commit. A second
    // pushState here would be the bug: one navigation, two entries, a phantom
    // Back stop.
    expect(pushCalls).toHaveLength(1);
    expect(pushCalls[0]!.url).toContain("/page-b");

    // The redirect still lands: moveToLocation corrects the already-committed
    // entry's URL to the listener-mutated `to` via replaceState — same index,
    // not a fresh one.
    const correctingReplace = replaceCalls.find((r) => r.url.includes("/page-b-redirected"));
    expect(correctingReplace).toBeDefined();
    expect(correctingReplace!.index).toBe(pushCalls[0]!.index);

    expect(location.pathname).toBe("/page-b-redirected");
  });
});

describe("Back wins after the early history commit but before swap (#2603)", () => {
  it("keeps page A and re-adopts its history index without teardown or post-swap lifecycle", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: RequestInfo) =>
        htmlResponse(pageHtml("Page", `content for ${new URL(String(url)).pathname}`)),
      ),
    );

    // Establish the real outgoing page and then activate popstate handling at
    // that URL so originalLocation and currentHistoryIndex both describe A.
    await navigate("/race-page-a");
    init();
    const pageAIndex = (history.state as { index: number }).index;
    vi.mocked(cancelPendingIslands).mockClear();
    vi.mocked(unmountIslands).mockClear();
    vi.mocked(mountNewIslands).mockClear();

    const replaceCalls: string[] = [];
    const originalReplace = History.prototype.replaceState.bind(history);
    vi.spyOn(history, "replaceState").mockImplementation(
      (...args: Parameters<History["replaceState"]>) => {
        if (args[2] != null) replaceCalls.push(String(args[2]));
        return originalReplace(...args);
      },
    );
    const pushedIndexes: Array<{ index: number; url: string }> = [];
    const originalPush = History.prototype.pushState.bind(history);
    vi.spyOn(history, "pushState").mockImplementation(
      (...args: Parameters<History["pushState"]>) => {
        pushedIndexes.push({
          index: (args[0] as { index: number }).index,
          url: String(args[2]),
        });
        return originalPush(...args);
      },
    );

    const afterSwap = vi.fn();
    const pageLoad = vi.fn();
    const aborted = vi.fn();
    const onBeforeSwap = (event: Event) => {
      const swapEvent = event as Event & { to: URL };
      if (!swapEvent.to.pathname.endsWith("/race-page-b")) return;

      // Model the browser having already traversed Back to A while B's
      // old-page animation is yielding. onPopState aborts B synchronously and
      // the same-page fast path re-adopts A's finite index.
      history.replaceState({ index: pageAIndex, scrollX: 0, scrollY: 0 }, "", "/race-page-a");
      window.dispatchEvent(
        new PopStateEvent("popstate", {
          state: { index: pageAIndex, scrollX: 0, scrollY: 0 },
        }),
      );
    };
    document.addEventListener("zfb:before-swap", onBeforeSwap);
    document.addEventListener("zfb:after-swap", afterSwap);
    document.addEventListener("zfb:page-load", pageLoad);
    document.addEventListener("zfb:navigation-aborted", aborted);

    await navigate("/race-page-b");

    document.removeEventListener("zfb:before-swap", onBeforeSwap);
    document.removeEventListener("zfb:after-swap", afterSwap);
    document.removeEventListener("zfb:page-load", pageLoad);
    document.removeEventListener("zfb:navigation-aborted", aborted);

    expect(location.pathname).toBe("/race-page-a");
    expect(document.querySelector("main")?.textContent).toBe("content for /race-page-a");
    expect(replaceCalls.some((url) => url.includes("/race-page-b"))).toBe(false);
    expect(aborted).toHaveBeenCalledOnce();
    expect(afterSwap).not.toHaveBeenCalled();
    expect(pageLoad).not.toHaveBeenCalled();
    expect(cancelPendingIslands).not.toHaveBeenCalled();
    expect(unmountIslands).not.toHaveBeenCalled();
    expect(mountNewIslands).not.toHaveBeenCalled();
    expect(document.documentElement.hasAttribute("data-zfb-transition")).toBe(false);

    // A subsequent push must reuse A+1. If popstate failed to re-adopt A's
    // index, the aborted B commit would leave the counter one step too high.
    await navigate("/race-page-c");
    const pageCPush = pushedIndexes.find((entry) => entry.url.includes("/race-page-c"));
    expect(pageCPush?.index).toBe(pageAIndex + 1);
  });

  it("emits navigation-aborted when native VT skips the update callback entirely", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: RequestInfo) =>
        htmlResponse(pageHtml("Page", `content for ${new URL(String(url)).pathname}`)),
      ),
    );

    await navigate("/skipped-callback-a");
    init();
    const pageAIndex = (history.state as { index: number }).index;
    vi.mocked(cancelPendingIslands).mockClear();
    vi.mocked(unmountIslands).mockClear();
    vi.mocked(mountNewIslands).mockClear();

    let settleUpdate!: () => void;
    const updateCallbackDone = new Promise<void>((resolve) => {
      settleUpdate = resolve;
    });
    const updateCallback = vi.fn();
    let markStarted!: () => void;
    const started = new Promise<void>((resolve) => {
      markStarted = resolve;
    });
    (document as unknown as { startViewTransition: unknown }).startViewTransition = (
      callback: VTCallback,
    ): FakeViewTransition => {
      updateCallback.mockImplementation(callback);
      markStarted();
      return {
        updateCallbackDone,
        ready: updateCallbackDone,
        finished: updateCallbackDone,
        skipTransition: settleUpdate,
        types: new Set<string>(),
      };
    };

    const beforeSwap = vi.fn();
    const afterSwap = vi.fn();
    const pageLoad = vi.fn();
    const aborted = vi.fn();
    document.addEventListener("zfb:before-swap", beforeSwap);
    document.addEventListener("zfb:after-swap", afterSwap);
    document.addEventListener("zfb:page-load", pageLoad);
    document.addEventListener("zfb:navigation-aborted", aborted);

    const pageBNavigation = navigate("/skipped-callback-b");
    await started;
    expect(location.pathname).toBe("/skipped-callback-b");

    // Model a real Back traversal restoring A and Chromium canceling the
    // pending native transition without invoking its update callback.
    history.replaceState({ index: pageAIndex, scrollX: 0, scrollY: 0 }, "", "/skipped-callback-a");
    window.dispatchEvent(
      new PopStateEvent("popstate", {
        state: { index: pageAIndex, scrollX: 0, scrollY: 0 },
      }),
    );
    settleUpdate();
    await pageBNavigation;

    document.removeEventListener("zfb:before-swap", beforeSwap);
    document.removeEventListener("zfb:after-swap", afterSwap);
    document.removeEventListener("zfb:page-load", pageLoad);
    document.removeEventListener("zfb:navigation-aborted", aborted);

    expect(updateCallback).not.toHaveBeenCalled();
    expect(aborted).toHaveBeenCalledOnce();
    expect(beforeSwap).not.toHaveBeenCalled();
    expect(afterSwap).not.toHaveBeenCalled();
    expect(pageLoad).not.toHaveBeenCalled();
    expect(cancelPendingIslands).not.toHaveBeenCalled();
    expect(unmountIslands).not.toHaveBeenCalled();
    expect(mountNewIslands).not.toHaveBeenCalled();
    expect(location.pathname).toBe("/skipped-callback-a");
    expect(document.querySelector("main")?.textContent).toBe("content for /skipped-callback-a");
    expect(document.documentElement.hasAttribute("data-zfb-transition")).toBe(false);
  });
});

describe("rejected History writes on the native View Transition path (#4127)", () => {
  let events: string[];
  const LIFECYCLE = [
    "zfb:before-swap",
    "zfb:after-swap",
    "zfb:page-load",
    "zfb:navigation-aborted",
  ] as const;
  const record = (event: Event) => events.push(event.type);
  const abs = (path: string) => new URL(path, location.href).href;
  const rejection = () => new DOMException("History write rejected", "SecurityError");

  beforeEach(() => {
    loads = captureDocumentLoads();
    events = [];
    for (const type of LIFECYCLE) document.addEventListener(type, record);
    document.body.innerHTML = "<main>old page</main>";
    vi.mocked(cancelPendingIslands).mockClear();
    vi.mocked(unmountIslands).mockClear();
    vi.mocked(mountNewIslands).mockClear();
    vi.spyOn(console, "log").mockImplementation(() => {});
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: RequestInfo) =>
        htmlResponse(pageHtml("Page", `content for ${new URL(String(url)).pathname}`)),
      ),
    );
  });

  afterEach(() => {
    for (const type of LIFECYCLE) document.removeEventListener(type, record);
  });

  function expectOldPageKept(path: string): void {
    expect(location.pathname).toBe(path);
    expect(document.querySelector("main")?.textContent).toBe("old page");
    expect(events).not.toContain("zfb:after-swap");
    expect(events).not.toContain("zfb:page-load");
    expect(events.filter((type) => type === "zfb:navigation-aborted")).toHaveLength(1);
    expect(cancelPendingIslands).not.toHaveBeenCalled();
    expect(unmountIslands).not.toHaveBeenCalled();
    expect(mountNewIslands).not.toHaveBeenCalled();
    expect(document.documentElement.hasAttribute("data-zfb-transition")).toBe(false);
  }

  function retargetTo(path: string): () => void {
    const listener = (event: Event) => {
      (event as Event & { to: URL }).to = new URL(path, location.href);
    };
    document.addEventListener("zfb:before-swap", listener);
    return () => document.removeEventListener("zfb:before-swap", listener);
  }

  it("a rejected early push never starts the transition and recovers with one document load", async () => {
    const startViewTransition = vi.fn(makeFakeStartViewTransition());
    (document as unknown as { startViewTransition: unknown }).startViewTransition =
      startViewTransition;
    vi.spyOn(history, "pushState").mockImplementation(() => {
      throw rejection();
    });

    await navigate("/vt-rejected");

    expect(startViewTransition).not.toHaveBeenCalled();
    expectOldPageKept("/");
    expect(events).not.toContain("zfb:before-swap");
    expect(loads.assigned).toEqual([abs("/vt-rejected")]);
    expect(loads.replaced).toEqual([]);
  });

  it("early push, then a rejected correction inside the callback: replace-recovery before teardown", async () => {
    const pushes: string[] = [];
    const nativePush = History.prototype.pushState;
    vi.spyOn(history, "pushState").mockImplementation((...args) => {
      pushes.push(String(args[2]));
      return nativePush.apply(history, args);
    });
    const nativeReplace = History.prototype.replaceState;
    vi.spyOn(history, "replaceState").mockImplementation((...args) => {
      if (args[2] != null) throw rejection();
      return nativeReplace.apply(history, args);
    });
    const stop = retargetTo("/vt-final");

    await navigate("/vt-early");
    stop();

    expect(pushes).toEqual([abs("/vt-early")]);
    expectOldPageKept("/vt-early");
    expect(events.filter((type) => type === "zfb:before-swap")).toHaveLength(1);
    expect(loads.replaced).toEqual([abs("/vt-final")]);
    expect(loads.assigned).toEqual([]);
  });

  it("no early entry, late new target: no push inside the callback, document load to the final target", async () => {
    const pushState = vi.spyOn(history, "pushState");
    const stop = retargetTo("/vt-late");

    // The prepared destination is the live URL, so transition() writes nothing
    // before the callback; only the before-swap listener asks for a new entry.
    await navigate("/");
    stop();

    expect(pushState).not.toHaveBeenCalled();
    expectOldPageKept("/");
    expect(events.filter((type) => type === "zfb:before-swap")).toHaveLength(1);
    expect(loads.assigned).toEqual([abs("/vt-late")]);
    expect(loads.replaced).toEqual([]);
  });

  it("a submitted form swaps outside native View Transitions, writing History once after before-swap", async () => {
    const order: string[] = [];
    const startViewTransition = vi.fn(makeFakeStartViewTransition());
    (document as unknown as { startViewTransition: unknown }).startViewTransition =
      startViewTransition;
    const nativePush = History.prototype.pushState;
    vi.spyOn(history, "pushState").mockImplementation((...args) => {
      order.push(`pushState ${new URL(String(args[2])).pathname}`);
      return nativePush.apply(history, args);
    });
    const onBeforeSwap = () => order.push("before-swap");
    document.addEventListener("zfb:before-swap", onBeforeSwap);
    const formData = new FormData();
    formData.set("name", "value");

    await navigate("/vt-form", { formData });
    document.removeEventListener("zfb:before-swap", onBeforeSwap);

    expect(startViewTransition).not.toHaveBeenCalled();
    expect(order).toEqual(["before-swap", "pushState /vt-form"]);
    expect(location.pathname).toBe("/vt-form");
    expect(document.querySelector("main")?.textContent).toBe("content for /vt-form");
    expect(events.filter((type) => type === "zfb:after-swap")).toHaveLength(1);
  });
});

describe("null-state traversal supersedes pending navigation", () => {
  const events: string[] = [];
  const names = ["zfb:navigation-aborted", "zfb:after-swap", "zfb:page-load"];
  const record = (event: Event) => events.push(event.type);
  const deferred = <T>() => {
    let resolve!: (value: T) => void;
    const promise = new Promise<T>((done) => (resolve = done));
    return { promise, resolve };
  };

  beforeEach(async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => htmlResponse(pageHtml("A", "page a"))),
    );
    await navigate("/null-race-a");
    init();
    history.replaceState(null, "", "/null-race-a#second");
    loads = captureDocumentLoads();
    events.length = 0;
    names.forEach((name) => document.addEventListener(name, record));
    vi.mocked(cancelPendingIslands).mockClear();
    vi.mocked(unmountIslands).mockClear();
    vi.mocked(mountNewIslands).mockClear();
  });

  afterEach(() => names.forEach((name) => document.removeEventListener(name, record)));

  function popNull(url = "/null-race-a#first") {
    history.replaceState(null, "", url);
    const event = new PopStateEvent("popstate");
    Object.defineProperty(event, "state", { value: null });
    window.dispatchEvent(event);
  }

  function expectNoStaleEffects() {
    expect(document.querySelector("main")?.textContent).toBe("page a");
    expect(events).toEqual(["zfb:navigation-aborted"]);
    expect(loads?.assigned).toEqual([]);
    expect(loads?.replaced).toEqual([]);
    expect(cancelPendingIslands).not.toHaveBeenCalled();
    expect(unmountIslands).not.toHaveBeenCalled();
    expect(mountNewIslands).not.toHaveBeenCalled();
  }

  it.each(["json", "html"])(
    "ignores a late %s response without fetching the traversed fragment",
    async (kind) => {
      const response = deferred<Response>();
      const arrived = deferred<AbortSignal>();
      const fetch = vi.fn((_url: RequestInfo, options: RequestInit) => {
        arrived.resolve(options.signal!);
        return response.promise;
      });
      vi.stubGlobal("fetch", fetch);
      const navigation = navigate("/null-race-b");
      const signal = await arrived.promise;
      popNull();
      const push = vi.spyOn(history, "pushState");
      const replace = vi.spyOn(history, "replaceState");
      const scroll = vi.spyOn(window, "scrollTo");
      response.resolve(
        kind === "json"
          ? new Response("{}", { headers: { "content-type": "application/json" } })
          : htmlResponse(pageHtml("B", "page b")),
      );
      await navigation;
      expect(signal.aborted).toBe(true);
      expect(location.hash).toBe("#first");
      expect(history.state).toBeNull();
      expect(fetch).toHaveBeenCalledOnce();
      expect(push).not.toHaveBeenCalled();
      expect(replace).not.toHaveBeenCalled();
      expect(scroll).not.toHaveBeenCalled();
      expectNoStaleEffects();
    },
  );

  it("cancels a queued native View Transition callback before teardown", async () => {
    const entered = deferred<void>();
    const release = deferred<void>();
    (document as unknown as { startViewTransition: unknown }).startViewTransition = (
      callback: VTCallback,
    ): FakeViewTransition => {
      const done = release.promise.then(callback) as Promise<void>;
      entered.resolve();
      return {
        updateCallbackDone: done,
        ready: done,
        finished: done,
        skipTransition() {},
        types: new Set(),
      };
    };
    const fetch = vi.fn(async () => htmlResponse(pageHtml("B", "page b")));
    vi.stubGlobal("fetch", fetch);
    const navigation = navigate("/null-race-b");
    await entered.promise;
    popNull();
    release.resolve();
    await navigation;
    expect(location.pathname + location.hash).toBe("/null-race-a#first");
    expect(history.state).toBeNull();
    expect(fetch).toHaveBeenCalledOnce();
    expectNoStaleEffects();
  });

  it("cancels a submitted-form fallback update before the DOM commit", async () => {
    const onSwap = () => popNull();
    document.addEventListener("zfb:before-swap", onSwap, { once: true });
    await navigate("/null-race-b", { formData: new FormData() });
    expect(location.pathname + location.hash).toBe("/null-race-a#first");
    expectNoStaleEffects();
  });

  it("supersedes pending navigation on an app-owned raw-query entry without fetching it", async () => {
    const response = deferred<Response>();
    const arrived = deferred<AbortSignal>();
    const fetch = vi.fn((_url: RequestInfo, options: RequestInit) => {
      arrived.resolve(options.signal!);
      return response.promise;
    });
    vi.stubGlobal("fetch", fetch);
    const navigation = navigate("/null-race-b");
    const signal = await arrived.promise;
    popNull("/null-race-a?q=filter");
    response.resolve(htmlResponse(pageHtml("B", "page b")));
    await navigation;
    expect(signal.aborted).toBe(true);
    expect(location.search).toBe("?q=filter");
    expect(fetch).toHaveBeenCalledOnce();
    expectNoStaleEffects();
  });

  it("does not abort a committed same-document navigation during its synchronous native hash popstate", async () => {
    const hrefDescriptor = Object.getOwnPropertyDescriptor(location, "href")!;
    Object.defineProperty(location, "href", {
      ...hrefDescriptor,
      set: (url: string) => {
        popNull(url);
      },
    });
    const push = vi.spyOn(history, "pushState");
    await navigate("/null-race-a#first");
    expect(location.hash).toBe("#first");
    expect(history.state).toMatchObject({ index: expect.any(Number) });
    expect(push).toHaveBeenCalledOnce();
    expect(events).toEqual([]);
    expect(document.querySelector("main")?.textContent).toBe("page a");
  });

  it("does not announce an abort for already committed DOM", async () => {
    const onSwap = () => popNull("/null-race-b#first");
    document.addEventListener("zfb:after-swap", onSwap, { once: true });
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => htmlResponse(pageHtml("B", "page b"))),
    );
    await navigate("/null-race-b");
    expect(location.pathname + location.hash).toBe("/null-race-b#first");
    expect(document.querySelector("main")?.textContent).toBe("page b");
    expect(events).toEqual(["zfb:after-swap", "zfb:page-load"]);
  });

  it.each(["signal", "event"])(
    "keeps navigation C started synchronously by an abort %s listener",
    async (source) => {
      const response = deferred<Response>();
      const arrived = deferred<AbortSignal>();
      const cResponse = deferred<Response>();
      let cNavigation: Promise<void> | undefined;
      let cFrom: string | undefined;
      const onPreparation = (event: Event) => {
        const prep = event as Event & { from: URL; to: URL };
        if (prep.to.pathname === "/null-race-c") cFrom = prep.from.href;
      };
      const startC = () => {
        cNavigation = navigate("/null-race-c");
      };
      vi.stubGlobal(
        "fetch",
        vi.fn((url: RequestInfo, options: RequestInit) => {
          if (String(url).includes("null-race-c")) return cResponse.promise;
          arrived.resolve(options.signal!);
          return response.promise;
        }),
      );
      const bNavigation = navigate("/null-race-b");
      const signal = await arrived.promise;
      document.addEventListener("zfb:before-preparation", onPreparation);
      if (source === "signal") signal.addEventListener("abort", startC, { once: true });
      else document.addEventListener("zfb:navigation-aborted", startC, { once: true });
      popNull();
      response.resolve(new Response("{}", { headers: { "content-type": "application/json" } }));
      await bNavigation;
      cResponse.resolve(htmlResponse(pageHtml("C", "page c")));
      await cNavigation;
      document.removeEventListener("zfb:before-preparation", onPreparation);
      document.removeEventListener("zfb:navigation-aborted", startC);
      expect(cNavigation).toBeDefined();
      expect(cFrom).toBe(new URL("/null-race-a#first", location.href).href);
      expect(location.pathname).toBe("/null-race-c");
      expect(document.querySelector("main")?.textContent).toBe("page c");
      expect(events.filter((name) => name === "zfb:navigation-aborted")).toHaveLength(1);
      expect(events.filter((name) => name === "zfb:after-swap")).toHaveLength(1);
      expect(loads?.assigned).toEqual([]);
    },
  );
});

// The zero-write veto belongs to preparation. Keep the original late
// mutation as a separate check of the non-cancelable before-swap contract.
it.each(["/review-a#part", "/review-a"])(
  "loader veto preserves the original entry for %s",
  async (target) => {
    syncHistoryEntry("/", { replace: true });
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => htmlResponse(pageHtml("A", "A"))),
    );
    loads = captureDocumentLoads();
    const length = history.length;
    document.addEventListener(
      "zfb:before-preparation",
      (event) => {
        const prep = event as Event & { loader: () => Promise<void>; newDocument: Document };
        const load = prep.loader;
        prep.loader = async () => {
          await load();
          prep.newDocument.head.querySelector('[name="zfb-traversal-recovery"]')!.remove();
        };
      },
      { once: true },
    );
    await navigate(target);
    expect({
      added: history.length - length,
      pathname: location.pathname,
      assigned: loads.assigned,
      replaced: loads.replaced,
    }).toEqual({
      added: 0,
      pathname: "/",
      assigned: [new URL(target, location.href).href],
      replaced: [],
    });
  },
);

it.each(["/review-a#part", "/review-a"])(
  "native late declaration edit completes only the accepted visit to %s",
  async (target) => {
    syncHistoryEntry("/", { replace: true });
    const fetchMock = vi.fn(async () => htmlResponse(pageHtml("A", "A")));
    vi.stubGlobal("fetch", fetchMock);
    loads = captureDocumentLoads();
    const length = history.length;
    const push = vi.spyOn(history, "pushState");
    const start = vi.spyOn(document, "startViewTransition");
    const seen: string[] = [];
    const aborted = vi.fn();
    document.addEventListener("zfb:navigation-aborted", aborted);
    document.addEventListener(
      "zfb:before-swap",
      (event) => {
        seen.push(String(event.cancelable), location.pathname);
        event.preventDefault();
        (event as Event & { newDocument: Document }).newDocument.head
          .querySelector('[name="zfb-traversal-recovery"]')!
          .remove();
      },
      { once: true },
    );
    try {
      await navigate(target);
    } finally {
      document.removeEventListener("zfb:navigation-aborted", aborted);
    }
    expect(seen).toEqual(["false", "/review-a"]);
    expect(aborted).not.toHaveBeenCalled();
    expect(push).toHaveBeenCalledOnce();
    expect(start).toHaveBeenCalledOnce();
    expect(push.mock.invocationCallOrder[0]).toBeLessThan(start.mock.invocationCallOrder[0]!);
    expect(history.length).toBe(length + 1);
    expect(location.pathname + location.hash).toBe(target);
    expect(document.title).toBe("A");
    expect(document.querySelector("main")?.textContent).toBe("A");
    expect(document.head.querySelector('[name="zfb-traversal-recovery"]')).toBeNull();
    expect(loads.replaced).toEqual([]);
    // The normal post-swap anchor scroll assigns the fragment URL once.
    expect(loads.assigned).toEqual(target.includes("#") ? [location.href] : []);
    await navigate("/next");
    expect(loads.assigned.at(-1)).toBe(new URL("/next", location.href).href);
    expect(fetchMock).toHaveBeenCalledOnce();
    expect(push).toHaveBeenCalledOnce();
  },
);

// Exercise the last validation after preparation, including the await for
// the previous transition. The incoming document is still owned by the loader.
describe("precommit recovery decision (#5387)", () => {
  beforeEach(() => syncHistoryEntry("/", { replace: true }));
  for (const target of ["/review-a#part", "/review-a"]) {
    it.each(["source", "destination", "prevent"])(
      "honors %s veto before native history for " + target,
      async (mode) => {
        vi.stubGlobal(
          "fetch",
          vi.fn(async () => htmlResponse(pageHtml("A", "A"))),
        );
        loads = captureDocumentLoads();
        let veto!: () => void;
        const finish = Promise.withResolvers<void>();
        // An existing native animation can synchronously mutate preparation
        // on skip. This is after the loader but before the new history write.
        (document as unknown as { startViewTransition: unknown }).startViewTransition = (
          cb: VTCallback,
        ) => ({
          ...makeFakeStartViewTransition()(cb),
          finished: finish.promise,
          skipTransition: () => {
            veto();
            finish.resolve();
          },
        });
        await navigate("/previous");
        const length = history.length;
        const push = vi.spyOn(history, "pushState");
        const start = vi.spyOn(document, "startViewTransition");
        const swap = vi.fn();
        document.addEventListener("zfb:before-swap", swap);
        document.addEventListener(
          "zfb:before-preparation",
          (event) => {
            const prep = event as Event & { newDocument: Document };
            veto = () => {
              if (mode === "prevent") prep.preventDefault();
              else
                (mode === "source" ? document : prep.newDocument).head
                  .querySelector('[name="zfb-traversal-recovery"]')!
                  .remove();
            };
          },
          { once: true },
        );
        try {
          await navigate(target);
        } finally {
          document.removeEventListener("zfb:before-swap", swap);
        }
        expect(push).not.toHaveBeenCalled();
        expect(start).not.toHaveBeenCalled();
        expect(swap).not.toHaveBeenCalled();
        expect(history.length).toBe(length);
        expect(location.pathname).toBe("/previous");
        expect(loads.assigned).toEqual([new URL(target, location.href).href]);
        expect(loads.replaced).toEqual([]);
      },
    );
  }

  it.each(["hard", "native POST"])(
    "a reentrant %s winner prevents the early push",
    async (mode) => {
      init();
      vi.stubGlobal(
        "fetch",
        vi.fn(async () => htmlResponse(pageHtml("A", "A"))),
      );
      loads = captureDocumentLoads();
      const length = history.length;
      const push = vi.spyOn(history, "pushState");
      const start = vi.spyOn(document, "startViewTransition");
      const form = document.createElement("form");
      form.action = "/winner";
      form.method = "post";
      form.setAttribute("data-zfb-reload", "");
      document.body.append(form);
      const submit = new SubmitEvent("submit", { cancelable: true, bubbles: true });
      document.addEventListener(
        "zfb:after-preparation",
        () => {
          if (mode === "hard") {
            document.head.querySelector('[name="zfb-traversal-recovery"]')!.remove();
            void navigate("/winner", { history: "replace" });
          } else form.dispatchEvent(submit);
        },
        { once: true },
      );
      await navigate("/review-a#part");
      expect(submit.defaultPrevented).toBe(false);
      expect(push).not.toHaveBeenCalled();
      expect(start).not.toHaveBeenCalled();
      expect(history.length).toBe(length);
      expect(loads.assigned).toEqual([]);
      expect(loads.replaced).toEqual(
        mode === "hard" ? [new URL("/winner", location.href).href] : [],
      );
    },
  );
});

describe("rejected fragment after the native early commit (#5387)", () => {
  const target = "/review-a#part";
  const payload = { app: { draft: 42 } };

  beforeEach(() => {
    init();
    syncHistoryEntry("/review-b", { replace: true });
    document.title = "B";
    document.body.innerHTML = "<main>B</main>";
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => htmlResponse(pageHtml("A", "A"))),
    );
    loads = captureDocumentLoads();
  });

  function rejectAtSwap(mode: string) {
    const seen: unknown[] = [];
    document.addEventListener(
      "zfb:before-swap",
      (event) => {
        const swap = event as Event & { newDocument: Document; to: URL };
        seen.push({
          url: location.pathname + location.hash,
          title: document.title,
          state: history.state,
        });
        if (mode === "replacement") {
          swap.newDocument = document.implementation.createHTMLDocument("unapproved");
        } else if (mode === "router") {
          swap.newDocument.head
            .querySelector('meta[name="zfb-view-transitions-enabled"]')!
            .remove();
        } else {
          swap.newDocument.head.querySelector('meta[name="zfb-traversal-recovery"]')!.remove();
          swap.to = new URL("#other", swap.to);
        }
      },
      { once: true },
    );
    return seen;
  }

  it.each(["replacement", "router", "retarget"])(
    "reloads only the owned entry for %s",
    async (mode) => {
      const length = history.length;
      const push = vi.spyOn(history, "pushState");
      const reloads: string[] = [];
      vi.spyOn(location, "reload").mockImplementation(() => {
        reloads.push(location.pathname + location.hash);
      });
      const seen = rejectAtSwap(mode);
      const aborted = vi.fn();
      document.addEventListener("zfb:navigation-aborted", aborted);
      try {
        await navigate(target, { state: payload });
      } finally {
        document.removeEventListener("zfb:navigation-aborted", aborted);
      }
      const state = { ...payload, index: expect.any(Number), scrollX: 0, scrollY: 0 };
      expect(seen).toEqual([{ url: target, title: "B", state }]);
      expect(aborted).toHaveBeenCalledOnce();
      expect(fetch).toHaveBeenCalledOnce();
      expect(push).toHaveBeenCalledOnce();
      expect(history.length).toBe(length + 1);
      expect(document.title).toBe("B");
      expect(document.querySelector("main")?.textContent).toBe("B");
      expect(history.state).toEqual(push.mock.calls[0]![0]);
      const final = mode === "retarget" ? "/review-a#other" : target;
      expect({ reloads, assigned: loads!.assigned, replaced: loads!.replaced }).toEqual({
        reloads: [final],
        assigned: [],
        replaced: [],
      });
      expect(location.pathname + location.hash).toBe(final);
    },
  );

  it.each(["hard", "native POST", "raw state", "new URL", "soft"])(
    "an abort listener's %s wins before a fragment correction",
    async (mode) => {
      const reload = vi.spyOn(location, "reload").mockImplementation(() => {});
      const length = history.length;
      const push = vi.spyOn(history, "pushState");
      const form = document.createElement("form");
      form.action = "/native-winner";
      form.method = "post";
      form.setAttribute("data-zfb-reload", "");
      document.body.append(form);
      const submit = new SubmitEvent("submit", { bubbles: true, cancelable: true });
      let winner: Promise<void> | undefined;
      rejectAtSwap("retarget");
      const listener = vi.fn(() => {
        if (mode === "hard") {
          document.head.querySelector('meta[name="zfb-traversal-recovery"]')!.remove();
          winner = navigate("/hard-winner");
        } else if (mode === "native POST") {
          form.dispatchEvent(submit);
        } else if (mode === "soft") {
          winner = navigate("/soft-winner");
        } else {
          history.replaceState(
            { winner: true },
            "",
            mode === "raw state" ? location.href : "/review-b#modal",
          );
        }
      });
      document.addEventListener("zfb:navigation-aborted", listener, { once: true });
      await navigate(target, { state: payload });
      await winner;
      expect(listener).toHaveBeenCalledOnce();
      expect(reload).not.toHaveBeenCalled();
      expect(loads!.assigned).toEqual([]);
      expect(loads!.replaced).toEqual(
        mode === "hard" ? [new URL("/hard-winner", location.href).href] : [],
      );
      expect(submit.defaultPrevented).toBe(false);
      expect(fetch).toHaveBeenCalledTimes(mode === "soft" ? 2 : 1);
      expect(history.length).toBe(length + 1);
      expect(push).toHaveBeenCalledOnce();
      if (mode === "raw state" || mode === "new URL")
        expect(history.state).toEqual({ winner: true });
      if (mode === "soft") expect(location.pathname).toBe("/soft-winner");
      else
        expect(location.pathname + location.hash).toBe(
          mode === "new URL" ? "/review-b#modal" : target,
        );
    },
  );

  it.each(["refused correction", "cancelled reload"])(
    "a %s protects the unrendered entry until a later visit consumes it",
    async (mode) => {
      const reload = vi.spyOn(location, "reload").mockImplementation(() => {});
      const length = history.length;
      const push = vi.spyOn(history, "pushState");
      const corrections: unknown[] = [];
      const replace = History.prototype.replaceState;
      vi.spyOn(history, "replaceState").mockImplementation((...args) => {
        if (String(args[2]).endsWith("#other")) {
          corrections.push(args[0]);
          if (mode === "refused correction") throw new DOMException("Quota", "SecurityError");
        }
        return replace.apply(history, args);
      });
      rejectAtSwap("retarget");
      await navigate(target, { state: payload });
      expect(corrections).toEqual([push.mock.calls[0]![0]]);
      expect(reload).toHaveBeenCalledTimes(mode === "refused correction" ? 0 : 1);
      expect(location.hash).toBe(mode === "refused correction" ? "#part" : "#other");
      expect(loads!.replaced).toEqual([]);
      expect(loads!.assigned).toEqual([]);
      vi.stubGlobal("scrollY", 762);
      window.dispatchEvent(new Event("scrollend"));
      expect(history.state).toEqual(push.mock.calls[0]![0]);
      const writes = vi.mocked(history.replaceState);
      writes.mockClear();
      await navigate("/later");
      expect(writes.mock.calls.map((args) => args[2])).toEqual([
        new URL("/later", location.href).href,
      ]);
      expect(history.length).toBe(length + 1);
      expect(push).toHaveBeenCalledOnce();
      expect(location.pathname).toBe("/later");
      expect(history.state.scrollY).toBe(0);
      expect(document.title).toBe("A");
    },
  );

  it.each(["hard", "native POST"])(
    "a %s during the correction wins before reload",
    async (mode) => {
      const reload = vi.spyOn(location, "reload").mockImplementation(() => {});
      const form = document.createElement("form");
      form.method = "post";
      form.setAttribute("data-zfb-reload", "");
      document.body.append(form);
      const submit = new SubmitEvent("submit", { bubbles: true, cancelable: true });
      const replace = History.prototype.replaceState;
      let changed = 0;
      vi.spyOn(history, "replaceState").mockImplementation((...args) => {
        replace.apply(history, args);
        if (!String(args[2]).endsWith("#other")) return;
        // A Navigation API currententrychange listener can reenter synchronously.
        changed++;
        if (mode === "native POST") form.dispatchEvent(submit);
        else {
          document.head.querySelector('meta[name="zfb-traversal-recovery"]')!.remove();
          void navigate("/new-owner");
        }
      });
      rejectAtSwap("retarget");
      await navigate(target, { state: payload });
      expect(changed).toBe(1);
      expect(submit.defaultPrevented).toBe(false);
      expect(fetch).toHaveBeenCalledOnce();
      expect(loads!.assigned).toEqual([]);
      expect(loads!.replaced).toEqual(
        mode === "hard" ? [new URL("/new-owner", location.href).href] : [],
      );
      expect(reload).not.toHaveBeenCalled();
    },
  );

  // Unlike happy-dom, a browser clones classic state, assigns a fresh ID
  // even on replace and synchronously notifies currententrychange listeners.
  function modelHistory(mode = "normal") {
    let serial = 0;
    const entry = (key: string) => ({
      key,
      id: String(++serial),
      url: location.href,
      state: structuredClone(history.state),
    });
    const stack = [entry("base")];
    const api = Object.assign(new EventTarget(), { currentEntry: stack[0]! });
    if (mode !== "legacy") vi.stubGlobal("navigation", api);
    function change(from: typeof api.currentEntry, navigationType: string | null) {
      api.dispatchEvent(Object.assign(new Event("currententrychange"), { from, navigationType }));
    }
    for (const method of ["pushState", "replaceState"] as const) {
      vi.spyOn(history, method).mockImplementation(
        (state: unknown, unused: string, url?: string | URL | null) => {
          const from = api.currentEntry;
          const push = method === "pushState";
          if (String(url).endsWith("#other")) {
            if (mode === "throw") throw new DOMException("refused", "SecurityError");
            if (mode === "silent") return;
          }
          History.prototype[method].call(history, structuredClone(state), unused, url);
          api.currentEntry = entry(push ? "key-" + serial : from.key);
          if (push) stack.push(api.currentEntry);
          else stack[stack.length - 1] = api.currentEntry;
          change(from, push ? "push" : "replace");
        },
      );
    }
    function during(hash: string, callback: () => void, capture = false) {
      const listener = () => {
        if (location.hash !== hash) return;
        api.removeEventListener("currententrychange", listener, capture);
        callback();
      };
      api.addEventListener("currententrychange", listener, capture);
    }
    return { api, stack, during, stateOnly: () => change(api.currentEntry, null) };
  }

  describe("synchronous history ownership", () => {
    it.each(["raw copy", "sync", "later hard"])(
      "an earlier capture request yields to a subsequent %s",
      async (mode) => {
        const { during, stack } = modelHistory();
        const reload = vi.spyOn(location, "reload").mockImplementation(() => {});
        const requests: Promise<void>[] = [];
        during(
          "#part",
          () => {
            const marker = document.head.querySelector('meta[name="zfb-traversal-recovery"]')!;
            marker.remove();
            requests.push(navigate("/obsolete"));
            if (mode === "raw copy") history.replaceState(history.state, "", location.href);
            if (mode === "sync")
              syncHistoryEntry(location.href, { replace: true, state: { winner: true } });
            if (mode === "later hard") requests.push(navigate("/latest"));
            else document.head.append(marker);
          },
          true,
        );
        await navigate(target, { state: payload });
        await Promise.all(requests);
        expect(requests.length).toBe(mode === "later hard" ? 2 : 1);
        expect(reload).not.toHaveBeenCalled();
        expect(loads!.assigned).toEqual([]);
        expect(loads!.replaced).toEqual(
          mode === "later hard" ? [new URL("/latest", location.href).href] : [],
        );
        if (mode !== "later hard") {
          const base = stack[1]!.state.index;
          await navigate("/later");
          expect(stack.map((entry) => entry.state.index)).toEqual([
            stack[0]!.state.index,
            base,
            base + 1,
          ]);
        }
      },
    );

    it.each(["early", "final", "correction"])(
      "an earlier capture listener consumes only its %s push",
      async (phase) => {
        const { during } = modelHistory();
        const reload = vi.spyOn(location, "reload").mockImplementation(() => {});
        during(
          phase === "early" ? "#part" : "#other",
          () => {
            document.head.querySelector('meta[name="zfb-traversal-recovery"]')!.remove();
            void navigate("/hard-winner");
          },
          true,
        );
        if (phase === "correction") rejectAtSwap("retarget");
        if (phase === "final")
          document.addEventListener(
            "zfb:before-swap",
            (event) => {
              (event as Event & { to: URL }).to = new URL("#other", location.href);
            },
            { once: true },
          );
        await navigate(target, { state: payload });
        expect(reload).not.toHaveBeenCalled();
        expect(loads!.assigned).toEqual([]);
        expect(loads!.replaced).toEqual([new URL("/hard-winner", location.href).href]);
        expect(document.title).toBe("B");
      },
    );

    for (const capture of [true, false]) {
      it.each(["sync replace", "sync push", "soft"])(
        "keeps managed indexes after early %s (capture=" + capture + ")",
        async (mode) => {
          window.dispatchEvent(Object.assign(new Event("pageshow"), { persisted: true }));
          const { during, stack } = modelHistory();
          let next: Promise<void> | undefined;
          during(
            "#part",
            () => {
              if (mode === "soft") next = navigate("/soft-winner");
              else
                syncHistoryEntry(location.href, {
                  replace: mode === "sync replace",
                  state: { winner: true },
                });
            },
            capture,
          );
          await navigate(target, { state: payload });
          await next;
          expect(document.title).toBe(mode === "soft" ? "A" : "B");
          await navigate("/later");
          expect(stack.map((entry) => entry.state.index)).toEqual(
            mode === "sync push" ? [0, 1, 2, 3] : [0, 1, 2],
          );
        },
      );
    }

    it.each(["sync", "raw"])(
      "preserves an unrendered %s replacement until a real swap",
      async (mode) => {
        const { api, stack } = modelHistory();
        let winner: typeof api.currentEntry | undefined;
        document.addEventListener(
          "zfb:before-swap",
          () => {
            if (mode === "sync")
              syncHistoryEntry(location.href, { replace: true, state: { winner: true } });
            else history.replaceState({ ...history.state, winner: true }, "", location.href);
            winner = api.currentEntry;
          },
          { once: true },
        );
        await navigate(target, { state: payload });
        expect(document.title).toBe("B");
        expect(winner?.state).toMatchObject({ winner: true, scrollY: 0 });
        vi.stubGlobal("scrollY", 321);
        window.dispatchEvent(new Event("scrollend"));
        await navigate("/review-a#next");
        expect(fetch).toHaveBeenCalledTimes(2);
        expect(document.title).toBe("A");
        expect(stack.at(-2)).toBe(winner);
        expect(stack.at(-2)?.state).toMatchObject({ winner: true, scrollY: 0 });
        expect(location.hash).toBe("#next");
      },
    );

    it.each(["soft", "native POST", "cancelled POST", "other target"])(
      "%s during a witnessed correction respects the final owner",
      async (mode) => {
        const { during } = modelHistory();
        const length = history.length;
        const reload = vi.spyOn(location, "reload").mockImplementation(() => {});
        const form = document.createElement("form");
        form.method = "post";
        form.action = "/submit";
        form.setAttribute("data-zfb-reload", "");
        if (mode === "other target") form.target = "_blank";
        document.body.append(form);
        const submit = new SubmitEvent("submit", { cancelable: true, bubbles: true });
        if (mode === "cancelled POST")
          document.addEventListener("submit", (event) => event.preventDefault(), { once: true });
        let next: Promise<void> | undefined;
        during("#other", () => {
          if (mode === "soft") next = navigate("/soft-winner");
          else form.dispatchEvent(submit);
        });
        rejectAtSwap("retarget");
        await navigate(target, { state: payload });
        await next;
        expect(reload).toHaveBeenCalledTimes(
          mode === "cancelled POST" || mode === "other target" ? 1 : 0,
        );
        expect(submit.defaultPrevented).toBe(mode === "cancelled POST");
        expect(fetch).toHaveBeenCalledTimes(mode === "soft" ? 2 : 1);
        expect(history.length).toBe(length + 1);
        expect(location.pathname + location.hash).toBe(
          mode === "soft" ? "/soft-winner" : "/review-a#other",
        );
        expect(loads!.assigned).toEqual([]);
        expect(loads!.replaced).toEqual([]);
      },
    );

    it.each(["raw", "sync", "own"])(
      "legacy %s correction respects observable changes",
      async (mode) => {
        const { during } = modelHistory("legacy");
        const reload = vi.spyOn(location, "reload").mockImplementation(() => {});
        const length = history.length;
        during("#other", () => {
          if (mode === "raw")
            history.replaceState({ ...history.state, changed: true }, "", location.href);
          if (mode === "sync")
            syncHistoryEntry(location.href, { replace: true, state: history.state });
        });
        rejectAtSwap("retarget");
        await navigate(target, { state: payload });
        expect(reload).toHaveBeenCalledTimes(mode === "own" ? 1 : 0);
        await navigate("/later");
        expect(history.length).toBe(length + (mode === "own" ? 1 : 2));
      },
    );

    it.each(["early", "final", "correction"])(
      "a direct winner consumes exactly the %s entry",
      async (phase) => {
        const { during } = modelHistory();
        const reload = vi.spyOn(location, "reload").mockImplementation(() => {});
        during(phase === "early" ? "#part" : "#other", () => {
          document.head.querySelector('meta[name="zfb-traversal-recovery"]')!.remove();
          void navigate("/hard-winner");
        });
        if (phase === "correction") rejectAtSwap("retarget");
        if (phase === "final")
          document.addEventListener(
            "zfb:before-swap",
            (event) => {
              (event as Event & { to: URL }).to = new URL("#other", location.href);
            },
            { once: true },
          );
        await navigate(target, { state: payload });
        expect(reload).not.toHaveBeenCalled();
        expect(loads!.assigned).toEqual([]);
        expect(loads!.replaced).toEqual([new URL("/hard-winner", location.href).href]);
        expect(document.title).toBe("B");
      },
    );

    it.each(["raw", "sync"])("a later %s entry cannot inherit an abandoned push", async (mode) => {
      const { api, stack } = modelHistory();
      vi.spyOn(location, "reload").mockImplementation(() => {});
      rejectAtSwap("retarget");
      await navigate(target, { state: payload });
      if (mode === "raw") history.replaceState(history.state, "", location.href);
      else syncHistoryEntry(location.href, { replace: true, state: history.state });
      const winner = api.currentEntry;
      const length = history.length;
      await navigate("/later");
      expect(history.length).toBe(length + 1);
      expect(stack.at(-2)).toBe(winner);
    });

    it.each([
      "raw push",
      "raw replace",
      "sync push",
      "sync replace",
      "other URL",
      "copy",
      "nested",
    ])("retains the %s winner through the next push", async (mode) => {
      const { api, stack, during } = modelHistory();
      const reload = vi.spyOn(location, "reload").mockImplementation(() => {});
      const length = history.length;
      let winner: typeof api.currentEntry | undefined;
      during(
        "#other",
        () => {
          const state = { app: { winner: mode }, index: 61, scrollX: 5, scrollY: 762 };
          if (mode.startsWith("sync"))
            syncHistoryEntry(location.href, { replace: mode === "sync replace", state });
          else if (mode === "other URL") history.pushState(state, "", "/winner");
          else if (mode === "raw push") history.pushState(state, "", location.href);
          else if (mode === "raw replace") history.replaceState(state, "", location.href);
          else {
            history.replaceState(history.state, "", location.href);
            if (mode === "nested") history.replaceState(history.state, "", location.href);
          }
          winner = api.currentEntry;
        },
        mode === "nested",
      );
      rejectAtSwap("retarget");
      await navigate(target, { state: payload });
      expect(winner).toBeDefined();
      expect(api.currentEntry).toBe(winner);
      expect(reload).not.toHaveBeenCalled();
      expect(loads!.assigned).toEqual([]);
      expect(loads!.replaced).toEqual([]);
      expect(document.title).toBe("B");
      vi.stubGlobal("scrollY", 321);
      window.dispatchEvent(new Event("scrollend"));
      const before = history.length;
      if (mode === "other URL") expect(before).toBe(length + 2);
      await navigate("/later");
      expect(history.length).toBe(before + 1);
      expect(stack.at(-2)).toBe(winner);
      expect(stack.at(-2)?.state).toEqual(winner!.state);
      expect(document.title).toBe("A");
    });

    it.each(["early", "final"])(
      "stops before teardown when the %s write is superseded",
      async (phase) => {
        const { api, during } = modelHistory();
        const reload = vi.spyOn(location, "reload").mockImplementation(() => {});
        const after = vi.fn();
        vi.mocked(unmountIslands).mockClear();
        vi.mocked(cancelPendingIslands).mockClear();
        let winner: typeof api.currentEntry | undefined;
        during(
          phase === "early" ? "#part" : "#other",
          () => {
            history.replaceState({ winner: true }, "", location.href);
            winner = api.currentEntry;
          },
          true,
        );
        if (phase === "final")
          document.addEventListener(
            "zfb:before-swap",
            (event) => {
              (event as Event & { to: URL }).to = new URL("#other", location.href);
            },
            { once: true },
          );
        document.addEventListener("zfb:after-swap", after);
        try {
          await navigate(target, { state: payload });
        } finally {
          document.removeEventListener("zfb:after-swap", after);
        }
        expect(winner).toBeDefined();
        expect(api.currentEntry).toBe(winner);
        expect(document.title).toBe("B");
        expect(after).not.toHaveBeenCalled();
        expect(unmountIslands).not.toHaveBeenCalled();
        expect(cancelPendingIslands).not.toHaveBeenCalled();
        expect(reload).not.toHaveBeenCalled();
        expect(loads!.assigned).toEqual([]);
        expect(loads!.replaced).toEqual([]);
      },
    );

    it.each(["normal", "state only", "throw", "silent"])(
      "handles %s correction without losing the push",
      async (mode) => {
        const { api, stack, during, stateOnly } = modelHistory(mode);
        const reload = vi.spyOn(location, "reload").mockImplementation(() => {});
        const length = history.length;
        if (mode === "state only") during("#other", stateOnly, true);
        rejectAtSwap("retarget");
        await navigate(target, { state: payload });
        const refused = mode === "throw" || mode === "silent";
        expect(reload).toHaveBeenCalledTimes(refused ? 0 : 1);
        expect(location.hash).toBe(refused ? "#part" : "#other");
        expect(history.state).toMatchObject({ ...payload, scrollY: 0 });
        const owned = api.currentEntry;
        vi.stubGlobal("scrollY", 123);
        window.dispatchEvent(new Event("scrollend"));
        expect(api.currentEntry).toBe(owned);
        await navigate("/later");
        expect(history.length).toBe(length + 1);
        expect(stack.length).toBe(2);
        expect(location.pathname).toBe("/later");
      },
    );
  });
});
