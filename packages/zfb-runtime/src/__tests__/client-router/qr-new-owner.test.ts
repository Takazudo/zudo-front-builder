/**
 * @vitest-environment happy-dom
 */
// The gating matrix for #2436 — router.ts's two module-scope side-effect blocks
// folded into init().
//
// The fold needs TWO once-guards with different eligibility rules, which is the
// most likely regression area:
//
//   - the page-state phase (history restore/seed + marking already-executed
//     scripts) runs on EVERY browser page, even a view-transition-ineligible
//     one, and must therefore run BEFORE init()'s eligibility early-return;
//   - the activation phase (popstate/load/pageshow/scroll + click/submit
//     listeners) is view-transition-gated and must NOT latch on an ineligible
//     call, so a later eligible init() still activates.
//
// Every case below loads a FRESH copy of router.ts via vi.resetModules(), since
// both guards latch for the lifetime of a module instance. `supportsViewTransitions`
// is captured at module-eval and happy-dom never defines document.startViewTransition,
// so eligibility here is driven entirely by the fallback meta: content="none"
// makes the page ineligible, its absence yields the "animate" default.

import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

import { drainHappyDom, installHappyDomShim, resetDocument } from "./_helpers.js";

vi.mock("@takazudo/zfb/runtime", () => ({
  mountNewIslands: vi.fn(),
  cancelPendingIslands: vi.fn(),
  unmountIslands: vi.fn(),
}));

installHappyDomShim();

// The fallback simulation path calls these from updateDOM(); happy-dom omits
// both. Only the navigate()-driven case below reaches them.
if (typeof document.getAnimations !== "function") {
  Object.defineProperty(document, "getAnimations", { configurable: true, value: () => [] });
}
if (typeof (globalThis as { KeyframeEffect?: unknown }).KeyframeEffect === "undefined") {
  (globalThis as { KeyframeEffect: unknown }).KeyframeEffect = class KeyframeEffect {};
}

type RouterModule = typeof import("../../client-router/router.js");

/**
 * Load a router instance whose two once-guards are both unlatched. Importing it
 * must itself be inert — that is case 1 below.
 */
async function freshRouter(): Promise<RouterModule> {
  vi.resetModules();
  return await import("../../client-router/router.js");
}

function addMeta(name: string, content: string): void {
  const meta = document.createElement("meta");
  meta.setAttribute("name", name);
  meta.setAttribute("content", content);
  document.head.appendChild(meta);
}

/** Opt the page into view transitions; optionally pin the fallback strategy. */
function primePage(options: { fallback?: "none" | "animate" | "swap" } = {}): void {
  resetDocument();
  addMeta("zfb-view-transitions-enabled", "true");
  if (options.fallback) addMeta("zfb-view-transitions-fallback", options.fallback);
}

function appendScript(): HTMLScriptElement {
  const script = document.createElement("script");
  script.textContent = `/* ${Math.random()} */`;
  document.body.appendChild(script);
  return script;
}

/** Listener-type names the router registered on window / document. */
function registeredTypes(spy: { mock: { calls: unknown[][] } }): string[] {
  return spy.mock.calls.map((c) => String(c[0]));
}

beforeEach(() => {
  primePage();
  // A known history entry per case; individual cases overwrite it.
  history.replaceState({ index: 0, scrollX: 0, scrollY: 0 }, "", "/gating-base");
});

afterEach(async () => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  await drainHappyDom();
});

it("fragment target synchronously hands off to another entry", async () => {
  const payload = { index: 8, scrollX: 0, scrollY: 762, app: { draft: 99 } };
  const target = document.createElement("h2");
  target.id = "section";
  document.body.append(target);
  history.replaceState({ index: 7, scrollX: 0, scrollY: 0 }, "", "/a#section");
  sessionStorage.setItem("zfb-router:fragment-reload", location.href);
  target.scrollIntoView = () => {
    history.pushState(payload, "", "/winner");
  };
  const router = await freshRouter();
  router.init();
  expect(location.pathname).toBe("/winner");
  expect(history.state).toEqual(payload);
});
