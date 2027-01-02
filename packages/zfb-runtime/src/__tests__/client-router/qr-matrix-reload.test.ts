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

it.each(["replacement", "marker removal", "retarget"])(
  "late %s one reload and re-entry",
  async (mode) => {
    init();
    syncHistoryEntry("/b", { replace: true });
    sessionStorage.clear();
    const key = "zfb-router:fragment-reload";
    const fetcher = vi.fn(async () => htmlResponse(pageHtml("A", "A")));
    vi.stubGlobal("fetch", fetcher);
    loads = captureDocumentLoads();
    const reload = vi.spyOn(location, "reload").mockImplementation(() => {});
    const len = history.length;
    document.addEventListener(
      "zfb:before-swap",
      (ev: any) => {
        if (mode === "replacement")
          ev.newDocument = document.implementation.createHTMLDocument("unapproved");
        else if (mode === "marker removal")
          ev.newDocument.head.querySelector('[name="zfb-view-transitions-enabled"]').remove();
        else {
          ev.newDocument.head.querySelector('[name="zfb-traversal-recovery"]').remove();
          ev.to = new URL("#section", ev.to);
        }
      },
      { once: true },
    );
    await navigate(mode === "retarget" ? "/a#part" : "/a#section", {
      state: { app: { draft: 42 } },
    });
    expect(reload).toHaveBeenCalledOnce();
    expect(fetcher).toHaveBeenCalledOnce();
    expect([...loads.assigned, ...loads.replaced]).toEqual([]);
    expect(history.length).toBe(len + 1);
    expect(sessionStorage.getItem(key)).toBe(location.href);
    expect(location.hash).toBe("#section");
    expect(history.scrollRestoration).toBe("auto");
    const saved = history.state;
    const target = document.createElement("h2");
    target.id = "section";
    target.scrollIntoView = vi.fn(() => vi.stubGlobal("scrollY", 2120));
    document.body.append(target);
    vi.resetModules();
    const router = await import("../../client-router/router.js");
    router.init();
    expect(target.scrollIntoView).toHaveBeenCalledOnce();
    expect(history.state).toEqual({ ...saved, scrollY: 2120 });
    expect(history.state.app.draft).toBe(42);
    expect(history.scrollRestoration).toBe("manual");
    expect(sessionStorage.getItem(key)).toBeNull();
    expect(history.length).toBe(len + 1);
    expect(fetcher).toHaveBeenCalledOnce();
    expect(reload).toHaveBeenCalledOnce();
  },
);
