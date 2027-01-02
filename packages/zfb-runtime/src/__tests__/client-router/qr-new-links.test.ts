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

import { captureDocumentLoads } from "./_helpers.js";
const hooks = vi.spyOn(document, "addEventListener");
const router = await freshRouter();
router.init();
const click = hooks.mock.calls.find(([n]) => n === "click")![1] as (event: MouseEvent) => void;
const submit = hooks.mock.calls.find(([n]) => n === "submit")![1] as (event: SubmitEvent) => void;
const payload = { index: 7, scrollX: 0, scrollY: 762, app: { draft: 42 } };
beforeEach(() => {
  history.replaceState(payload, "", "/a#section");
  history.scrollRestoration = "manual";
});
it.each(["prevented", "ctrl", "blank", "download", "hash", "plain"])("link %s", (mode) => {
  const a = document.createElement("a");
  a.href = mode === "hash" ? "#other" : "/b";
  if (mode === "blank") a.target = "_blank";
  if (mode === "download") a.setAttribute("download", "");
  if (mode === "hash") a.setAttribute("data-zfb-reload", "");
  document.body.append(a);
  const ev = new MouseEvent("click", {
    bubbles: true,
    cancelable: true,
    button: 0,
    ctrlKey: mode === "ctrl",
  });
  Object.defineProperty(ev, "target", { value: a });
  if (mode === "prevented") ev.preventDefault();
  click(ev);
  expect(ev.defaultPrevented).toBe(mode === "prevented");
  expect(history.state).toEqual(payload);
  expect(history.scrollRestoration).toBe(mode === "plain" ? "auto" : "manual");
});
it.each(["get", "post"])("native %s", (method) => {
  const form = document.createElement("form");
  form.method = method;
  form.action = "/b";
  document.body.append(form);
  const ev = new SubmitEvent("submit", { bubbles: true, cancelable: true });
  Object.defineProperty(ev, "target", { value: form });
  submit(ev);
  expect(ev.defaultPrevented).toBe(false);
  expect(history.scrollRestoration).toBe("auto");
});
it("imperative nonparticipating cross-page push", async () => {
  const loads = captureDocumentLoads();
  try {
    await router.navigate("/b");
    expect(loads.assigned).toEqual([new URL("/b", location.href).href]);
    expect(history.scrollRestoration).toBe("auto");
  } finally {
    loads.restore();
  }
});
