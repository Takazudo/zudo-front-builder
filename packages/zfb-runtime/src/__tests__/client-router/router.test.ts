/**
 * @vitest-environment happy-dom
 */
// Integration tests for client-router/router.
//
// These tests exercise the SPA router end-to-end inside a happy-dom
// document: a fetch mock returns canned HTML, navigate() drives the
// transition pipeline (preparation → swap), and we observe the resulting
// document state and dispatched lifecycle events.
//
// Coverage:
//   - happy path with mocked fetch + jsdom-style document
//   - fallback simulation when document.startViewTransition is undefined
//   - hash-only same-page navigation skips the transition path
//   - non-opt-in target page degrades to a graceful full-page load
//   - redirected fetch (res.redirected) preserves redirected URL
//   - idempotent init() does not double-register click/submit listeners
//
// Mocks:
//   - `@takazudo/zfb/runtime` is mocked so we don't drag the real island
//     manager into the test (it would try to load the islands manifest from
//     disk). The router only needs `mountNewIslands` and
//     `cancelPendingIslands` to be callable functions.

import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

import {
  captureDocumentLoads,
  drainHappyDom,
  installHappyDomShim,
  resetDocument,
  type DocumentLoadCapture,
} from "./_helpers.js";
import { cancelPendingIslands, mountNewIslands, unmountIslands } from "@takazudo/zfb/runtime";

vi.mock("@takazudo/zfb/runtime", () => ({
  mountNewIslands: vi.fn(),
  cancelPendingIslands: vi.fn(),
  unmountIslands: vi.fn(),
}));

installHappyDomShim();

// Inject the opt-in meta tag before the explicit `init()` below, so the
// history-seeding phase's `transitionEnabledOnThisPage()` branch sees the page
// as opted-in. Since #2436 the router reads the live document at init() time,
// not at module-eval time — but priming it up front keeps the document in the
// same shape the rest of this file assumes.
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
enableTransitions();

// Stub DOM APIs the router's fallback `animate()` helper needs (the View
// Transitions simulation calls these from `updateDOM` regardless of whether
// any animation actually runs). happy-dom does not implement them.
if (typeof document.getAnimations !== "function") {
  Object.defineProperty(document, "getAnimations", {
    configurable: true,
    value: () => [],
  });
}
// `instanceof KeyframeEffect` check inside isInfinite() — happy-dom omits the
// global. Provide a stand-in so the check returns `false` cleanly.
if (typeof (globalThis as { KeyframeEffect?: unknown }).KeyframeEffect === "undefined") {
  (globalThis as { KeyframeEffect: unknown }).KeyframeEffect = class KeyframeEffect {};
}
// `instanceof SVGAElement` check inside handleClick's link-type guard (#1400)
// — happy-dom implements most SVG*Element globals but omits SVGAElement
// specifically. Without this stand-in, dispatching ANY real "click" event
// (even on a plain HTMLButtonElement, which never satisfies the check) throws
// "SVGAElement is not defined" before the instanceof check can return false.
if (typeof (globalThis as { SVGAElement?: unknown }).SVGAElement === "undefined") {
  (globalThis as { SVGAElement: unknown }).SVGAElement = class SVGAElement {};
}

// Late import after the document is primed.
import {
  init,
  navigate,
  supportsViewTransitions,
  syncHistoryEntry,
  transitionEnabledOnThisPage,
} from "../../client-router/router.js";
// Type-only import from the PUBLIC barrel — proves SyncHistoryEntryOptions is
// re-exported from @takazudo/zfb-runtime/client-router. `import type` is erased
// at runtime, so it does not drag the barrel's <ClientRouter> module into the
// test environment.
import type {
  SyncHistoryEntryOptions,
  TransitionBeforePreparationEvent,
} from "../../client-router/index.js";

// Activate the router. Before #2436 the popstate / load / pageshow / scroll
// listeners and the history seed ran as a side effect of evaluating router.ts;
// they now run from init(), so this file has to call it explicitly — every
// describe below that dispatches a popstate/pageshow event, or that relies on
// the click/submit intercepts, depends on this one call.
//
// The registrations are captured here (rather than inside the idempotency test)
// because this is the file's ONE first init() call: the spy has to be in place
// before it to see the initial pair at all.
const firstInitListenerTypes: string[] = (() => {
  const spy = vi.spyOn(document, "addEventListener");
  init();
  const types = spy.mock.calls.map((c) => String(c[0]));
  spy.mockRestore();
  return types;
})();

// Tests that drive the router into a full-document load call captureLoads()
// instead of shimming `location.href` by hand. The one global afterEach below
// restores happy-dom's own `location` descriptors, so a later test's
// push/replaceState keeps reflecting into `location.href` (#4130).
let loads: DocumentLoadCapture | undefined;
function captureLoads(): DocumentLoadCapture {
  loads = captureDocumentLoads();
  return loads;
}

beforeEach(() => {
  resetDocument();
  // Re-inject opt-in meta tag for each test (resetDocument clears head).
  enableTransitions();
});

afterEach(async () => {
  loads?.restore();
  loads = undefined;
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  await drainHappyDom();
});

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

function htmlResponse(body: string, init?: ResponseInit): Response {
  const headers = new Headers(init?.headers);
  if (!headers.has("content-type")) headers.set("content-type", "text/html; charset=utf-8");
  return new Response(body, { ...init, headers });
}

function pageHtml(title: string, mainContent: string, optIn = true): string {
  const optInMeta = optIn
    ? `<meta name="zfb-traversal-recovery" content="guaranteed"><meta name="zfb-view-transitions-enabled" content="true">`
    : "";
  return `<!doctype html><html><head>
    ${optInMeta}
    <title>${title}</title>
  </head><body>
    <main>${mainContent}</main>
  </body></html>`;
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

describe("router top-level state", () => {
  it("supportsViewTransitions reflects document.startViewTransition presence", () => {
    // happy-dom does not implement startViewTransition by default → false.
    expect(supportsViewTransitions).toBe(false);
  });

  it("transitionEnabledOnThisPage reads the live document each call", () => {
    expect(transitionEnabledOnThisPage()).toBe(true);
    document.head.innerHTML = "";
    expect(transitionEnabledOnThisPage()).toBe(false);
  });
});

describe("navigate() — happy path with mocked fetch", () => {
  it("passes a before-swap replacement document to island teardown", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => htmlResponse(pageHtml("Fetched", "fetched"))),
    );
    vi.mocked(unmountIslands).mockClear();
    document.body.innerHTML = `<main>old</main>`;

    const replacement = document.implementation.createHTMLDocument("Replacement");
    replacement.head.innerHTML = `<meta name="zfb-traversal-recovery" content="guaranteed"><meta name="zfb-view-transitions-enabled" content="true"><title>Replacement</title>`;
    replacement.body.innerHTML = `<main>replacement</main>`;
    const replacementBody = replacement.body;
    const onBeforeSwap = (event: Event) => {
      (event as Event & { newDocument: Document }).newDocument = replacement;
    };
    document.addEventListener("zfb:before-swap", onBeforeSwap, { once: true });

    await navigate("/replacement");

    expect(unmountIslands).toHaveBeenCalledOnce();
    expect(vi.mocked(unmountIslands).mock.calls[0]?.[1]).toBe(replacementBody);
    expect(document.querySelector("main")?.textContent).toBe("replacement");
  });

  it("fetches the target URL and swaps in the new <main>", async () => {
    const fetchMock = vi.fn(async (url: RequestInfo) => {
      const u = String(url);
      if (u.endsWith("/about")) return htmlResponse(pageHtml("About", "About content"));
      throw new Error(`unexpected fetch: ${u}`);
    });
    vi.stubGlobal("fetch", fetchMock);

    document.body.innerHTML = `<main>Home content</main>`;

    await navigate("/about");

    // A document.title swap is part of moveToLocation; the new page sets
    // <title>About</title> via swapHeadElements.
    expect(document.title).toBe("About");
    expect(document.querySelector("main")?.textContent).toBe("About content");
    // Fetch should have been called exactly once for /about.
    const calls = fetchMock.mock.calls;
    expect(calls).toHaveLength(1);
    expect(String(calls[0]![0])).toContain("/about");
  });

  it("dispatches the lifecycle events in order: before-preparation, after-preparation, before-swap, after-swap", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => htmlResponse(pageHtml("Next", "next"))),
    );

    const seen: string[] = [];
    const ev = (type: string) => () => seen.push(type);
    const handlers: Array<[string, EventListener]> = [
      ["zfb:before-preparation", ev("before-preparation")],
      ["zfb:after-preparation", ev("after-preparation")],
      ["zfb:before-swap", ev("before-swap")],
      ["zfb:after-swap", ev("after-swap")],
    ];
    for (const [t, h] of handlers) document.addEventListener(t, h);

    await navigate("/next");

    for (const [t, h] of handlers) document.removeEventListener(t, h);

    // The four lifecycle events must fire and in this order. We assert
    // membership AND ordering.
    expect(seen).toEqual(["before-preparation", "after-preparation", "before-swap", "after-swap"]);
  });
});

describe("zfb:navigation-aborted — positive control (happy path does NOT fire)", () => {
  it("does not dispatch zfb:navigation-aborted on a successful SPA swap", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => htmlResponse(pageHtml("Success", "success content"))),
    );

    const seenNavigationAborted = vi.fn();
    document.addEventListener("zfb:navigation-aborted", seenNavigationAborted);

    await navigate("/success");

    document.removeEventListener("zfb:navigation-aborted", seenNavigationAborted);

    // The happy path completes the swap; navigation-aborted must NOT fire.
    expect(seenNavigationAborted).not.toHaveBeenCalled();
    expect(document.querySelector("main")?.textContent).toBe("success content");
  });
});

describe("zfb:navigation-aborted — rapid-navigation race (signal-aborted branch)", () => {
  it("fires navigation-aborted exactly once for the superseded navigation, not for the winner", async () => {
    // Build a manually-resolvable promise for /page-a so we control when A's
    // fetch completes. /page-b resolves immediately.
    let releaseA!: (r: Response) => void;
    const promiseA = new Promise<Response>((resolve) => {
      releaseA = resolve;
    });

    const fetchMock = vi.fn(async (url: RequestInfo) => {
      const u = String(url);
      if (u.includes("/page-a")) return promiseA;
      if (u.includes("/page-b")) return htmlResponse(pageHtml("B", "page b content"));
      throw new Error(`unexpected fetch: ${u}`);
    });
    vi.stubGlobal("fetch", fetchMock);

    // Swallow any full-document load the aborted navigation might request.
    captureLoads();

    const seenNavigationAborted = vi.fn();
    const seenAfterSwap = vi.fn();
    document.addEventListener("zfb:navigation-aborted", seenNavigationAborted);
    document.addEventListener("zfb:after-swap", seenAfterSwap);

    // Start /page-a navigation without awaiting so it's in-flight.
    const navAPromise = navigate("/page-a");

    // Immediately start /page-b — this aborts A's AbortController via
    // abortAndRecreateMostRecentNavigation() inside transition().
    const navBPromise = navigate("/page-b");

    // Verify A's fetch signal is aborted. The signal was the second argument
    // (init) passed to fetch for the /page-a call.
    const aFetchCall = fetchMock.mock.calls.find((c) => String(c[0]).includes("/page-a"));
    expect(aFetchCall).toBeDefined();
    const aSignal = (aFetchCall![1] as RequestInit | undefined)?.signal;
    expect(aSignal?.aborted).toBe(true);

    // Release A's promise with a valid opt-in HTML page. A's loader will
    // complete normally, but the signal is already aborted so transition()
    // will take the signal-aborted branch and fire zfb:navigation-aborted.
    releaseA(htmlResponse(pageHtml("A", "page a content")));

    // Await both navigations.
    await navAPromise;
    await navBPromise;

    document.removeEventListener("zfb:navigation-aborted", seenNavigationAborted);
    document.removeEventListener("zfb:after-swap", seenAfterSwap);

    // A fires navigation-aborted (signal-aborted branch); B fires after-swap.
    // B must NOT fire navigation-aborted.
    expect(seenNavigationAborted).toHaveBeenCalledTimes(1);
    expect(seenAfterSwap).toHaveBeenCalledTimes(1);
  });

  it("aborts cleanly when a second navigation wins before updateDOM starts", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: RequestInfo) =>
        htmlResponse(pageHtml("Page", `content for ${new URL(String(url)).pathname}`)),
      ),
    );
    vi.mocked(cancelPendingIslands).mockClear();
    vi.mocked(unmountIslands).mockClear();
    vi.mocked(mountNewIslands).mockClear();

    const seen = { beforeSwap: vi.fn(), afterSwap: vi.fn(), aborted: vi.fn(), pageLoad: vi.fn() };
    document.addEventListener("zfb:before-swap", seen.beforeSwap);
    document.addEventListener("zfb:after-swap", seen.afterSwap);
    document.addEventListener("zfb:navigation-aborted", seen.aborted);
    document.addEventListener("zfb:page-load", seen.pageLoad);

    let secondNavigation: Promise<void> | undefined;
    let queuedSecond = false;
    const originalPush = History.prototype.pushState.bind(history);
    vi.spyOn(history, "pushState").mockImplementation(
      (...args: Parameters<History["pushState"]>) => {
        const result = originalPush(...args);
        if (!queuedSecond && String(args[2]).includes("/entry-abort-a")) {
          queuedSecond = true;
          queueMicrotask(() => {
            secondNavigation = navigate("/entry-abort-b");
          });
        }
        return result;
      },
    );

    await navigate("/entry-abort-a");
    while (!secondNavigation) await Promise.resolve();
    await secondNavigation;

    document.removeEventListener("zfb:before-swap", seen.beforeSwap);
    document.removeEventListener("zfb:after-swap", seen.afterSwap);
    document.removeEventListener("zfb:navigation-aborted", seen.aborted);
    document.removeEventListener("zfb:page-load", seen.pageLoad);

    expect(seen.aborted).toHaveBeenCalledOnce();
    expect(seen.beforeSwap).toHaveBeenCalledOnce();
    expect(seen.afterSwap).toHaveBeenCalledOnce();
    expect(seen.pageLoad).toHaveBeenCalledOnce();
    expect(cancelPendingIslands).toHaveBeenCalledOnce();
    expect(unmountIslands).toHaveBeenCalledOnce();
    expect(mountNewIslands).toHaveBeenCalledOnce();
    expect(document.querySelector("main")?.textContent).toBe("content for /entry-abort-b");
    expect(document.documentElement.hasAttribute("data-zfb-transition")).toBe(false);
  });

  it("aborts the first navigation after the old-page animation await and lets the second win", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: RequestInfo) =>
        htmlResponse(pageHtml("Page", `content for ${new URL(String(url)).pathname}`)),
      ),
    );
    vi.mocked(cancelPendingIslands).mockClear();
    vi.mocked(unmountIslands).mockClear();
    vi.mocked(mountNewIslands).mockClear();

    let finishOldAnimation!: () => void;
    const oldAnimationFinished = new Promise<void>((resolve) => {
      finishOldAnimation = resolve;
    });
    const oldAnimation = { effect: null, finished: oldAnimationFinished } as unknown as Animation;
    vi.spyOn(document, "getAnimations").mockImplementation(() =>
      document.documentElement.getAttribute("data-zfb-transition-fallback") === "old"
        ? [oldAnimation]
        : [],
    );

    let reachedBeforeSwap!: () => void;
    const beforeSwapReached = new Promise<void>((resolve) => {
      reachedBeforeSwap = resolve;
    });
    const seen = { afterSwap: vi.fn(), aborted: vi.fn(), pageLoad: vi.fn() };
    const onBeforeSwap = () => reachedBeforeSwap();
    document.addEventListener("zfb:before-swap", onBeforeSwap, { once: true });
    document.addEventListener("zfb:after-swap", seen.afterSwap);
    document.addEventListener("zfb:navigation-aborted", seen.aborted);
    document.addEventListener("zfb:page-load", seen.pageLoad);

    const firstNavigation = navigate("/animation-abort-a");
    await beforeSwapReached;
    const secondNavigation = navigate("/animation-abort-b");
    finishOldAnimation();
    await firstNavigation;
    await secondNavigation;

    document.removeEventListener("zfb:after-swap", seen.afterSwap);
    document.removeEventListener("zfb:navigation-aborted", seen.aborted);
    document.removeEventListener("zfb:page-load", seen.pageLoad);

    expect(seen.aborted).toHaveBeenCalledOnce();
    expect(seen.afterSwap).toHaveBeenCalledOnce();
    expect(seen.pageLoad).toHaveBeenCalledOnce();
    expect(cancelPendingIslands).toHaveBeenCalledOnce();
    expect(unmountIslands).toHaveBeenCalledOnce();
    expect(mountNewIslands).toHaveBeenCalledOnce();
    expect(document.querySelector("main")?.textContent).toBe("content for /animation-abort-b");
    expect(document.documentElement.hasAttribute("data-zfb-transition")).toBe(false);
  });

  // A navigation superseded after its early history push never rendered its
  // page: the winner replaces that entry instead of stacking a second one, so
  // Back does not stop on the never-shown URL (#5135).
  it("replaces a superseded navigation's early entry instead of pushing a phantom one", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: RequestInfo) =>
        htmlResponse(pageHtml("Page", `content for ${new URL(String(url)).pathname}`)),
      ),
    );
    let finishOldAnimation!: () => void;
    const oldAnimationFinished = new Promise<void>((resolve) => {
      finishOldAnimation = resolve;
    });
    const oldAnimation = { effect: null, finished: oldAnimationFinished } as unknown as Animation;
    const animations = vi
      .spyOn(document, "getAnimations")
      .mockImplementation(() =>
        document.documentElement.getAttribute("data-zfb-transition-fallback") === "old"
          ? [oldAnimation]
          : [],
      );
    let reachedBeforeSwap!: () => void;
    const beforeSwapReached = new Promise<void>((resolve) => {
      reachedBeforeSwap = resolve;
    });
    document.addEventListener("zfb:before-swap", () => reachedBeforeSwap(), { once: true });

    const lengthBefore = history.length;
    const indexBefore = history.state?.index as number;
    const firstNavigation = navigate("/phantom-a");
    await beforeSwapReached;
    // The early commit already moved the URL; the page is still the old one.
    expect(location.pathname).toBe("/phantom-a");
    expect(history.length).toBe(lengthBefore + 1);
    const secondNavigation = navigate("/phantom-b");
    finishOldAnimation();
    await firstNavigation;
    await secondNavigation;
    animations.mockRestore();

    expect(document.querySelector("main")?.textContent).toBe("content for /phantom-b");
    expect(location.pathname).toBe("/phantom-b");
    expect(history.length).toBe(lengthBefore + 1);
    expect(history.state?.index).toBe(indexBefore + 1);

    // The next ordinary navigation pushes again.
    await navigate("/phantom-c");
    expect(history.length).toBe(lengthBefore + 2);
    expect(history.state?.index).toBe(indexBefore + 2);
  });

  it("finishes a committed navigation when its swap callback synchronously starts a newer one", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: RequestInfo) =>
        htmlResponse(pageHtml("Page", `content for ${new URL(String(url)).pathname}`)),
      ),
    );

    let secondNavigation: Promise<void> | undefined;
    const afterSwap = vi.fn();
    const aborted = vi.fn();
    const onBeforeSwap = (event: Event) => {
      const swapEvent = event as Event & { to: URL; swap: () => void };
      if (!swapEvent.to.pathname.endsWith("/inside-swap-a")) return;
      const originalSwap = swapEvent.swap;
      swapEvent.swap = () => {
        originalSwap();
        secondNavigation = navigate("/inside-swap-b");
      };
    };
    document.addEventListener("zfb:before-swap", onBeforeSwap);
    document.addEventListener("zfb:after-swap", afterSwap);
    document.addEventListener("zfb:navigation-aborted", aborted);

    await navigate("/inside-swap-a");
    expect(secondNavigation).toBeDefined();
    await secondNavigation;

    document.removeEventListener("zfb:before-swap", onBeforeSwap);
    document.removeEventListener("zfb:after-swap", afterSwap);
    document.removeEventListener("zfb:navigation-aborted", aborted);

    expect(aborted).not.toHaveBeenCalled();
    expect(afterSwap).toHaveBeenCalledTimes(2);
    expect(document.querySelector("main")?.textContent).toBe("content for /inside-swap-b");
  });

  it("keeps a navigation started by an abort-event listener as the newest owner", async () => {
    let releaseFirst!: (response: Response) => void;
    const firstResponse = new Promise<Response>((resolve) => {
      releaseFirst = resolve;
    });
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: RequestInfo) => {
        const pathname = new URL(String(url)).pathname;
        if (pathname === "/abort-listener-a") return firstResponse;
        return htmlResponse(pageHtml("Page", `content for ${pathname}`));
      }),
    );

    let listenerStartedNavigation: Promise<void> | undefined;
    let listenerHasStarted = false;
    const aborted = vi.fn(() => {
      if (listenerHasStarted) return;
      listenerHasStarted = true;
      listenerStartedNavigation = navigate("/abort-listener-c");
    });
    const afterSwap = vi.fn();
    document.addEventListener("zfb:navigation-aborted", aborted);
    document.addEventListener("zfb:after-swap", afterSwap);

    const pushedURLs: string[] = [];
    const originalPush = History.prototype.pushState.bind(history);
    vi.spyOn(history, "pushState").mockImplementation(
      (...args: Parameters<History["pushState"]>) => {
        pushedURLs.push(String(args[2]));
        return originalPush(...args);
      },
    );
    const supersededHref = `${location.pathname}#abort-listener-b`;
    const firstNavigation = navigate("/abort-listener-a");
    const supersededNavigation = navigate(supersededHref);
    releaseFirst(htmlResponse(pageHtml("A", "content for /abort-listener-a")));
    await firstNavigation;
    await supersededNavigation;
    expect(listenerStartedNavigation).toBeDefined();
    await listenerStartedNavigation;

    document.removeEventListener("zfb:navigation-aborted", aborted);
    document.removeEventListener("zfb:after-swap", afterSwap);

    expect(aborted).toHaveBeenCalledTimes(2);
    expect(afterSwap).toHaveBeenCalledOnce();
    expect(pushedURLs.some((url) => url.endsWith("#abort-listener-b"))).toBe(false);
    expect(document.querySelector("main")?.textContent).toBe("content for /abort-listener-c");
  });
});

describe("hash-only same-page navigation", () => {
  it("does not call fetch for `#anchor` on the same page", async () => {
    const fetchMock = vi.fn();
    vi.stubGlobal("fetch", fetchMock);

    // Seed history.state so the router's moveToLocation has something to read.
    history.replaceState({ index: 0, scrollX: 0, scrollY: 0 }, "");

    await navigate(`${location.pathname}#section-2`);

    // No fetch should have been issued — hash-only navs skip the transition path.
    expect(fetchMock).not.toHaveBeenCalled();
    expect(location.hash).toBe("#section-2");
  });

  // An empty fragment (`<a href="#">`) is still a fragment navigation: its
  // `URL.hash` is "" but the URL carries a "#" (#5132).
  it("does not call fetch for an empty `#` fragment on the same page", async () => {
    const fetchMock = vi.fn();
    vi.stubGlobal("fetch", fetchMock);
    history.replaceState({ index: 0, scrollX: 0, scrollY: 0 }, "");
    const before = document.querySelector("main");

    await navigate(`${location.pathname}#`);

    expect(fetchMock).not.toHaveBeenCalled();
    expect(location.href.endsWith("#")).toBe(true);
    expect(document.querySelector("main")).toBe(before);
  });
});

describe("redirected fetch — res.redirected", () => {
  it("uses the redirected URL as the new location while preserving the requested fragment", async () => {
    // Build a Response that reports redirected=true via Object.defineProperty,
    // since the Response constructor does not let us set `redirected`/`url`
    // directly.
    const finalUrl = "http://localhost:3000/blog/redirected-target";
    const res = htmlResponse(pageHtml("Redirected", "redirected"));
    Object.defineProperty(res, "redirected", { value: true });
    Object.defineProperty(res, "url", { value: finalUrl });
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => res),
    );

    await navigate("/blog/old-slug#section");

    // The router should have swapped to the redirected URL while keeping the
    // original hash fragment.
    expect(location.pathname).toBe("/blog/redirected-target");
    expect(location.hash).toBe("#section");
  });
});

describe("non-opt-in target page degrade", () => {
  it("delegates to a full browser load when the new page lacks the opt-in meta tag", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => htmlResponse(pageHtml("Plain", "plain content", /*optIn*/ false))),
    );

    const seenAfterSwap = vi.fn();
    const seenNavigationAborted = vi.fn();
    document.addEventListener("zfb:after-swap", seenAfterSwap);
    document.addEventListener("zfb:navigation-aborted", seenNavigationAborted);

    const { assigned } = captureLoads();

    await navigate("/plain-no-clientrouter");

    document.removeEventListener("zfb:after-swap", seenAfterSwap);
    document.removeEventListener("zfb:navigation-aborted", seenNavigationAborted);

    // The router's defaultLoader path calls `preventDefault()` on the
    // preparation event when the new page has no opt-in meta, which short-
    // circuits the swap. The before/after-preparation events fire but
    // before-swap/after-swap do NOT, and a full browser load is requested
    // by setting location.href. zfb:navigation-aborted fires in the
    // prep-aborted branch to signal that the SPA swap will not happen.
    expect(seenAfterSwap).not.toHaveBeenCalled();
    expect(seenNavigationAborted).toHaveBeenCalledOnce();
    const assignedHref = assigned.at(-1);
    expect(assignedHref).toContain("/plain-no-clientrouter");
  });
});

describe("init() — idempotent listener registration", () => {
  it("the first init() registers click + submit exactly once", () => {
    expect(firstInitListenerTypes.filter((t) => t === "click")).toHaveLength(1);
    expect(firstInitListenerTypes.filter((t) => t === "submit")).toHaveLength(1);
  });

  it("calling init() again registers nothing new", () => {
    const addListenerSpy = vi.spyOn(document, "addEventListener");

    init();
    init();
    init();

    // First call wins; subsequent init() calls must be no-ops.
    expect(addListenerSpy.mock.calls.filter((c) => c[0] === "click")).toHaveLength(0);
    expect(addListenerSpy.mock.calls.filter((c) => c[0] === "submit")).toHaveLength(0);

    addListenerSpy.mockRestore();
  });
});

describe("fallback simulation when document.startViewTransition is undefined", () => {
  it("transition completes via simulation when supportsViewTransitions is false (happy-dom default)", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => htmlResponse(pageHtml("Fallback", "fallback content"))),
    );

    // happy-dom does not provide document.startViewTransition. The router
    // resolves `supportsViewTransitions` at module top → false. The transition
    // path therefore exercises the simulation branch (manual updateDOM call
    // wrapped in a Promise).
    expect(supportsViewTransitions).toBe(false);

    await navigate("/fallback");

    // If the simulation path is wired correctly, the swap still completes.
    expect(document.querySelector("main")?.textContent).toBe("fallback content");
    expect(document.title).toBe("Fallback");
  });
});

describe("non-HTML response degrade", () => {
  it("falls back to a full browser load when the fetch returns a non-HTML content-type", async () => {
    // The router's fetchHTML helper returns null for any media type other
    // than text/html or application/xhtml+xml. The defaultLoader path then
    // calls preventDefault() on the preparation event so the browser handles
    // the URL itself.
    vi.stubGlobal(
      "fetch",
      vi.fn(
        async () =>
          new Response('{"ok":true}', {
            status: 200,
            headers: { "content-type": "application/json" },
          }),
      ),
    );

    const seenAfterSwap = vi.fn();
    const seenNavigationAborted = vi.fn();
    document.addEventListener("zfb:after-swap", seenAfterSwap);
    document.addEventListener("zfb:navigation-aborted", seenNavigationAborted);

    const { assigned } = captureLoads();

    await navigate("/api/echo");

    document.removeEventListener("zfb:after-swap", seenAfterSwap);
    document.removeEventListener("zfb:navigation-aborted", seenNavigationAborted);

    // When the response is not HTML, the preparation event is prevented and
    // zfb:navigation-aborted fires in the prep-aborted branch.
    expect(seenAfterSwap).not.toHaveBeenCalled();
    expect(seenNavigationAborted).toHaveBeenCalledOnce();
    const assignedHref = assigned.at(-1);
    expect(assignedHref).toContain("/api/echo");
  });
});

describe("submitted request whose response cannot be used (#4622)", () => {
  async function submitWith(fetchImpl: () => Promise<Response>) {
    const fetchMock = vi.fn(fetchImpl);
    vi.stubGlobal("fetch", fetchMock);
    const seenAfterSwap = vi.fn();
    const seenNavigationAborted = vi.fn();
    document.addEventListener("zfb:after-swap", seenAfterSwap);
    document.addEventListener("zfb:navigation-aborted", seenNavigationAborted);
    const { assigned } = captureLoads();
    const before = location.href;
    const formData = new FormData();
    formData.append("k", "v");
    try {
      await navigate("/api/submit", { formData });
    } finally {
      document.removeEventListener("zfb:after-swap", seenAfterSwap);
      document.removeEventListener("zfb:navigation-aborted", seenNavigationAborted);
    }
    return { fetchMock, seenAfterSwap, seenNavigationAborted, assigned, before };
  }

  it.each([
    [
      "a non-HTML response",
      async () =>
        new Response('{"ok":true}', {
          status: 200,
          headers: { "content-type": "application/json" },
        }),
    ],
    [
      "a failed fetch",
      async () => {
        throw new TypeError("Failed to fetch");
      },
    ],
    [
      "a cross-origin redirect",
      async () => {
        const res = new Response("<html></html>", {
          status: 200,
          headers: { "content-type": "text/html" },
        });
        Object.defineProperty(res, "redirected", { value: true });
        Object.defineProperty(res, "url", { value: "https://pay.example.test/checkout" });
        return res;
      },
    ],
  ])("ends the navigation without a second request after %s", async (_label, impl) => {
    const { fetchMock, seenAfterSwap, seenNavigationAborted, assigned, before } =
      await submitWith(impl);

    expect(fetchMock).toHaveBeenCalledOnce();
    expect(fetchMock.mock.calls[0]![1]).toMatchObject({ method: "POST" });
    expect(seenAfterSwap).not.toHaveBeenCalled();
    expect(seenNavigationAborted).toHaveBeenCalledOnce();
    expect(assigned).toEqual([]);
    expect(location.href).toBe(before);
  });

  it("never converts a listener-prevented submission to a bodyless GET", async () => {
    const fetchMock = vi.fn(async () => htmlResponse(pageHtml("Never", "never")));
    vi.stubGlobal("fetch", fetchMock);
    const prevent = (e: Event) => e.preventDefault();
    document.addEventListener("zfb:before-preparation", prevent);
    const { assigned, replaced } = captureLoads();
    const formData = new FormData();
    formData.append("k", "v");
    try {
      await navigate("/api/submit", { formData });
    } finally {
      document.removeEventListener("zfb:before-preparation", prevent);
    }

    expect(fetchMock).not.toHaveBeenCalled();
    expect(assigned).toEqual([]);
    expect(replaced).toEqual([]);
  });
});

// #5387: a router on A today cannot guarantee that a future Back will load
// a router on A. Decide before fetching B or creating shared-document history.
// These DOM tests observe handoff intent. Actual Back/Forward needs a browser.
describe("cross-page traversal recovery contract (#5387)", () => {
  beforeEach(() => {
    document.head
      .querySelectorAll('meta[name="zfb-traversal-recovery"]')
      .forEach((el) => el.remove());
  });

  it("rejects an unsupported body before cancelling, fetching or writing history", async () => {
    const fetchMock = vi.fn();
    vi.stubGlobal("fetch", fetchMock);
    const { assigned, replaced } = captureLoads();
    const state = { index: 7, app: 42 };
    history.replaceState(state, "", "/a");
    const abort = vi.fn();
    document.addEventListener("zfb:navigation-aborted", abort);
    try {
      for (const target of ["/a", "/b", "https://example.org/submit"]) {
        await expect(navigate(target, { formData: new FormData() })).rejects.toMatchObject({
          name: "NotSupportedError",
        });
      }
    } finally {
      document.removeEventListener("zfb:navigation-aborted", abort);
    }
    expect(abort).not.toHaveBeenCalled();
    expect(fetchMock).not.toHaveBeenCalled();
    expect(history.state).toEqual(state);
    expect([...assigned, ...replaced]).toEqual([]);
  });

  it("a rejected body cannot cancel a pending eligible GET", async () => {
    declareRecovery("guaranteed");
    const fetchMock = vi.fn(async () => htmlResponse(pageHtml("Winner", "winner")));
    vi.stubGlobal("fetch", fetchMock);
    let rejection: Promise<unknown> | undefined;
    document.addEventListener(
      "zfb:before-preparation",
      () => {
        const marker = document.head.querySelector('meta[name="zfb-traversal-recovery"]')!;
        marker.remove();
        rejection = expect(navigate("/submit", { formData: new FormData() })).rejects.toMatchObject(
          { name: "NotSupportedError" },
        );
        document.head.append(marker);
      },
      { once: true },
    );
    await navigate("/winner");
    expect(rejection).toBeDefined();
    await rejection;
    expect(fetchMock).toHaveBeenCalledOnce();
    expect(document.title).toBe("Winner");
  });

  it("leaves a nonparticipating form submission native", () => {
    const form = document.createElement("form");
    form.method = "post";
    form.action = "/submit";
    document.body.append(form);
    const event = new SubmitEvent("submit", { bubbles: true, cancelable: true });
    form.dispatchEvent(event);
    expect(event.defaultPrevented).toBe(false);
  });

  it.each([false, true])(
    "refuses an undeclared destination without replay (body %s)",
    async (body) => {
      declareRecovery("guaranteed");
      const html = pageHtml("Unsafe B", "B").replace(
        '<meta name="zfb-traversal-recovery" content="guaranteed">',
        "",
      );
      const fetchMock = vi.fn(async () => htmlResponse(html));
      vi.stubGlobal("fetch", fetchMock);
      const { assigned, replaced } = captureLoads();
      const target = new URL("/unsafe-b", location.href).href;
      const length = history.length;
      await navigate(target, { history: "replace", ...(body ? { formData: new FormData() } : {}) });
      expect(fetchMock).toHaveBeenCalledOnce();
      expect(assigned).toEqual([]);
      expect(replaced).toEqual(body ? [] : [target]);
      expect(history.length).toBe(length);
      expect(document.title).not.toBe("Unsafe B");
    },
  );

  function declareRecovery(content: string) {
    const meta = document.createElement("meta");
    meta.name = "zfb-traversal-recovery";
    meta.content = content;
    document.head.appendChild(meta);
  }

  for (const mode of ["push", "replace"] as const) {
    it.each([null, "false"])(
      `uses native ${mode} before preparation for declaration %s`,
      async (value) => {
        if (value !== null) declareRecovery(value);
        const fetchMock = vi.fn(async () => htmlResponse(pageHtml("B", "B")));
        vi.stubGlobal("fetch", fetchMock);
        const state = { index: 7, scrollX: 0, scrollY: 0, app: { draft: 42 } };
        history.replaceState(state, "", "/a#part");
        const target = new URL("/b", location.href).href;
        const length = history.length;
        const { assigned, replaced } = captureLoads();
        const prepare = vi.fn();
        document.addEventListener("zfb:before-preparation", prepare);
        try {
          await navigate("/b", { history: mode });
        } finally {
          document.removeEventListener("zfb:before-preparation", prepare);
        }
        expect(prepare).not.toHaveBeenCalled();
        expect(fetchMock).not.toHaveBeenCalled();
        expect(assigned).toEqual(mode === "push" ? [target] : []);
        expect(replaced).toEqual(mode === "replace" ? [target] : []);
        // No browser commit in this spy: a cancelled handoff keeps A intact.
        expect(history.length).toBe(length);
        expect(history.state).toEqual(state);
        expect(location.pathname + location.hash).toBe("/a#part");
      },
    );
  }

  it("allows a soft page change inside a declared recovery domain", async () => {
    declareRecovery("guaranteed");
    const html = pageHtml("Guaranteed B", '<p id="b-only">B</p>');
    const fetchMock = vi.fn(async () => htmlResponse(html));
    vi.stubGlobal("fetch", fetchMock);
    const { assigned, replaced } = captureLoads();
    await navigate("/guaranteed-b");
    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(assigned).toEqual([]);
    expect(replaced).toEqual([]);
    expect(document.title).toBe("Guaranteed B");
    expect(document.querySelector("#b-only")?.textContent).toBe("B");
    expect(location.pathname).toBe("/guaranteed-b");
  });
});

describe("navigate() — fallback=none + no View Transitions → full page load (no fetch)", () => {
  it("sets location.href directly and does not call fetch when fallback is none and VT is unsupported", async () => {
    // supportsViewTransitions is already false under happy-dom (document.startViewTransition absent).
    expect(supportsViewTransitions).toBe(false);

    // Mount the fallback=none meta so getFallback() returns "none".
    const fallbackMeta = document.createElement("meta");
    fallbackMeta.setAttribute("name", "zfb-view-transitions-fallback");
    fallbackMeta.setAttribute("content", "none");
    document.head.appendChild(fallbackMeta);

    const fetchMock = vi.fn();
    vi.stubGlobal("fetch", fetchMock);

    const { assigned } = captureLoads();

    await navigate("/foo");

    // Full page load path: location.href must be set to the resolved URL.
    const assignedHref = assigned.at(-1);
    expect(assignedHref).toBeDefined();
    expect(assignedHref).toContain("/foo");
    // The guard fires before any fetch — fetch must NOT have been called.
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it("still sends a formData navigation as a POST instead of a bodyless document load", async () => {
    expect(supportsViewTransitions).toBe(false);
    const fallbackMeta = document.createElement("meta");
    fallbackMeta.setAttribute("name", "zfb-view-transitions-fallback");
    fallbackMeta.setAttribute("content", "none");
    document.head.appendChild(fallbackMeta);
    const fetchMock = vi.fn(async (_url: RequestInfo, _init?: RequestInit) =>
      htmlResponse(pageHtml("Submitted", "posted content")),
    );
    vi.stubGlobal("fetch", fetchMock);
    const { assigned } = captureLoads();

    const formData = new FormData();
    formData.append("k", "v");
    await navigate("/submit-target", { formData });

    expect(assigned).toEqual([]);
    expect(fetchMock).toHaveBeenCalledOnce();
    const init = fetchMock.mock.calls[0]![1];
    expect(init?.method).toBe("POST");
    expect((init!.body as FormData).get("k")).toBe("v");
  });

  it("uses location.replace (not href) when options.history is 'replace'", async () => {
    expect(supportsViewTransitions).toBe(false);

    const fallbackMeta = document.createElement("meta");
    fallbackMeta.setAttribute("name", "zfb-view-transitions-fallback");
    fallbackMeta.setAttribute("content", "none");
    document.head.appendChild(fallbackMeta);

    const fetchMock = vi.fn();
    vi.stubGlobal("fetch", fetchMock);

    // The helper records href assignments and replace() calls separately so
    // we can assert push-vs-replace semantics.
    const { assigned, replaced } = captureLoads();

    await navigate("/bar", { history: "replace" });

    // Replace semantics: location.replace called with the resolved URL,
    // href setter NOT touched.
    expect(replaced).toHaveLength(1);
    expect(replaced[0]).toContain("/bar");
    expect(assigned).toHaveLength(0);
    expect(fetchMock).not.toHaveBeenCalled();
  });
});

describe("popstate — forward + back history navigation", () => {
  it("popstate with state.index > current triggers a forward transition; lower triggers back", async () => {
    const fetchMock = vi.fn(async (url: RequestInfo) => {
      const u = String(url);
      if (u.includes("/page-a")) return htmlResponse(pageHtml("A", "page a"));
      if (u.includes("/page-b")) return htmlResponse(pageHtml("B", "page b"));
      throw new Error(`unexpected fetch: ${u}`);
    });
    vi.stubGlobal("fetch", fetchMock);

    // Forward: navigate /page-a then /page-b — pushState raises currentHistoryIndex.
    await navigate("/page-a");
    await navigate("/page-b");
    expect(document.title).toBe("B");

    // Now simulate popstate going back. The onPopState handler reads
    // history.state.index and fires a "back" transition. We can't rely on
    // happy-dom's history.back() to fire popstate cleanly, so we dispatch
    // PopStateEvent manually with state.index < current.
    history.replaceState({ index: 0, scrollX: 0, scrollY: 0 }, "", "/page-a");
    const popEvent = new PopStateEvent("popstate", {
      state: { index: 0, scrollX: 0, scrollY: 0 },
    });
    window.dispatchEvent(popEvent);

    // Allow microtasks + any rAF/timers to drain.
    await new Promise((r) => setTimeout(r, 0));

    // The router should have re-fetched /page-a (back nav) and swapped.
    // Check that fetch was called for /page-a as part of the back navigation.
    const urls = fetchMock.mock.calls.map((c) => String(c[0]));
    expect(urls.some((u) => u.includes("/page-a"))).toBe(true);
  });
});

// ---------------------------------------------------------------------------
// pageshow / bfcache re-sync (WebKit Back-history fix, #1076)
// ---------------------------------------------------------------------------
//
// L2 (DOM-component) regression for the iOS/WebKit Back bug: after a real
// SPA navigation (list → detail), a bfcache restore can leave the module's
// private `currentHistoryIndex` desynced from the live `history.state.index`,
// so the popstate direction calc (`nextIndex > currentHistoryIndex`)
// misclassifies a Back as a forward navigation. The init-block `pageshow`
// listener re-seeds `currentHistoryIndex` from `history.state.index` on a
// `persisted` (bfcache) restore so the next popstate classifies correctly.
//
// DRIVE THE REAL PUBLIC PATH: the two SPA entries are seeded via navigate()
// through production code so `currentHistoryIndex` reaches 2 organically — it
// is never hand-set. We then simulate the bfcache restore (the live history
// index advanced while the page sat in cache) and assert the OBSERVABLE: the
// list page is fetched/swapped and the popstate direction is "back".
//
// BLIND SPOT (documented): happy-dom models neither bfcache nor
// `hasUAVisualTransition`, so this proves the handler's branch logic, NOT the
// real WebKit fix. Definitive proof is the Wave-2 WebKit harness on a Mac.
describe("pageshow / bfcache re-sync — WebKit Back-history (#1076)", () => {
  // Capture the direction the router classified for a popstate-driven
  // transition by listening on the `zfb:before-preparation` event, which
  // carries the resolved Direction.
  function captureDirection(): { get: () => string | undefined; dispose: () => void } {
    let seen: string | undefined;
    const handler = (ev: Event) => {
      seen = (ev as unknown as { direction: string }).direction;
    };
    document.addEventListener("zfb:before-preparation", handler);
    return {
      get: () => seen,
      dispose: () => document.removeEventListener("zfb:before-preparation", handler),
    };
  }

  const drain = () => new Promise((r) => setTimeout(r, 0));

  // happy-dom's PageTransitionEvent ignores the `persisted` init option (it
  // always reports `undefined`), so build a plain "pageshow" Event and shim the
  // read-only `persisted` getter — the same defineProperty shim pattern the
  // suite uses for location.href. `persisted: undefined` yields a no-`persisted`
  // event (plain Event), exercising the absent-property branch.
  function pageshowEvent(persisted?: boolean): Event {
    const ev = new Event("pageshow");
    if (persisted !== undefined) {
      Object.defineProperty(ev, "persisted", { configurable: true, value: persisted });
    }
    return ev;
  }

  function fetchTwoPages() {
    const fetchMock = vi.fn(async (url: RequestInfo) => {
      const u = String(url);
      if (u.includes("/list")) return htmlResponse(pageHtml("List", "list page"));
      if (u.includes("/detail")) return htmlResponse(pageHtml("Detail", "detail page"));
      if (u.includes("/home")) return htmlResponse(pageHtml("Home", "home page"));
      throw new Error(`unexpected fetch: ${u}`);
    });
    vi.stubGlobal("fetch", fetchMock);
    return fetchMock;
  }

  // Drive a browser Back: happy-dom's `history.replaceState(state, "", path)`
  // updates both `history.state` and `location.href` (same-origin path), which
  // is exactly what `onPopState` reads (`history.state` + `new URL(location.href)`).
  // We then fire the popstate the browser would have fired for that entry.
  function dispatchBackTo(path: string, index: number) {
    const state = { index, scrollX: 0, scrollY: 0 };
    history.replaceState(state, "", path);
    window.dispatchEvent(new PopStateEvent("popstate", { state }));
  }

  // Seed two SPA entries (list → detail) through production code so the module
  // index advances organically. `currentHistoryIndex` is module-global and
  // monotonically increasing across the whole file, so we read the resulting
  // live index back from `history.state.index` and compute every desync/probe
  // index RELATIVE to it — never hand-set or assume an absolute value.
  async function seedListThenDetail(): Promise<number> {
    await navigate("/list");
    await navigate("/detail");
    expect(document.title).toBe("Detail");
    return (history.state as { index: number }).index; // === module currentHistoryIndex
  }

  it("re-seeds currentHistoryIndex on persisted restore so the Back popstate classifies as 'back' (not forward)", async () => {
    const fetchMock = fetchTwoPages();

    const cur = await seedListThenDetail(); // module currentHistoryIndex === cur

    // Inject the desync: simulate a bfcache restore where the LIVE history
    // index advanced (to cur+2) while the page sat in cache — the module
    // counter is still `cur`. Without a pageshow re-seed the two disagree.
    history.replaceState({ index: cur + 2, scrollX: 0, scrollY: 0 }, "", "/detail");

    // bfcache restore notification — re-seeds currentHistoryIndex from cur+2.
    window.dispatchEvent(pageshowEvent(true));

    const dir = captureDirection();
    fetchMock.mockClear();

    // Browser Back to the list entry. In the advanced (re-seeded) stack the
    // list sits at cur+1, one below the restored detail at cur+2 → "back".
    // Without the re-seed the module still thinks current is `cur`, so
    // (cur+1) > cur misclassifies this Back as "forward".
    dispatchBackTo("/list", cur + 1);
    await drain();

    // Observable 1: the LIST page was fetched/swapped (not home).
    const urls = fetchMock.mock.calls.map((c) => String(c[0]));
    expect(urls.some((u) => u.includes("/list"))).toBe(true);
    expect(urls.some((u) => u.includes("/home"))).toBe(false);
    // Observable 2: the direction was "back".
    expect(dir.get()).toBe("back");

    dir.dispose();
  });

  it("is a no-op on a non-persisted pageshow (normal load) — does not shift the index", async () => {
    fetchTwoPages();

    const cur = await seedListThenDetail(); // module currentHistoryIndex === cur

    // Live index advanced to cur+5, but this is a NORMAL (non-bfcache)
    // pageshow: the handler must not re-seed, so the module counter stays `cur`.
    history.replaceState({ index: cur + 5, scrollX: 0, scrollY: 0 }, "", "/detail");
    window.dispatchEvent(pageshowEvent(false));

    const dir = captureDirection();
    // Probe with a popstate to cur+3. With no re-seed (module still `cur`),
    // (cur+3) > cur → "forward". A buggy re-seed to cur+5 would give
    // (cur+3) < (cur+5) → "back". We assert the no-op outcome: "forward".
    dispatchBackTo("/list", cur + 3);
    await drain();

    expect(dir.get()).toBe("forward");
    dir.dispose();
  });

  it("is a no-op on a pageshow event lacking `persisted` (plain Event)", async () => {
    fetchTwoPages();

    const cur = await seedListThenDetail(); // module currentHistoryIndex === cur

    history.replaceState({ index: cur + 5, scrollX: 0, scrollY: 0 }, "", "/detail");
    // A plain Event has no `persisted` property (undefined) → must be a no-op.
    window.dispatchEvent(pageshowEvent());

    const dir = captureDirection();
    // No re-seed happened → module index stayed `cur` → (cur+3) > cur → "forward".
    dispatchBackTo("/list", cur + 3);
    await drain();

    expect(dir.get()).toBe("forward");
    dir.dispose();
  });

  it("is idempotent: dispatching persisted pageshow twice does not shift the index or fire a transition", async () => {
    const fetchMock = fetchTwoPages();

    const cur = await seedListThenDetail();

    history.replaceState({ index: cur + 2, scrollX: 0, scrollY: 0 }, "", "/detail");

    fetchMock.mockClear();
    const dir = captureDirection();

    // Two consecutive bfcache restores. Re-seeding twice from the same live
    // index must be a stable no-op the second time — and neither dispatch may
    // trigger a spurious transition (no fetch, no direction classified).
    window.dispatchEvent(pageshowEvent(true));
    await drain();
    window.dispatchEvent(pageshowEvent(true));
    await drain();

    expect(fetchMock).not.toHaveBeenCalled();
    expect(dir.get()).toBeUndefined();

    // After the (idempotent) double re-seed to cur+2, a Back to cur+1
    // classifies as "back" exactly once, proving the index settled at cur+2
    // (a non-idempotent re-seed that shifted the index would misclassify).
    dispatchBackTo("/list", cur + 1);
    await drain();

    expect(dir.get()).toBe("back");
    dir.dispose();
  });
});

// ---------------------------------------------------------------------------
// Same-page traverse fast-path (#1374 / #1376)
// ---------------------------------------------------------------------------
//
// A Back/Forward (popstate) traversal between two history entries sharing the
// same pathname+search is served from the live DOM — no re-fetch, no re-swap,
// no zfb:* lifecycle events. This is the #1374 fix: before it, a traversal over
// a raw `history.pushState('#slug')` entry fell through to a full fetch + swap
// of the byte-identical page (overlay flash, wasted fetch, island-state loss),
// because the old hash-gate only saw router-managed navigation.
//
// The fast path routes through moveToLocation (scroll restore + originalLocation
// self-heal), NOT a bare early return — see the acceptance criteria in #1376.
//
// A per-page opt-out (`<ClientRouter traverseRefetch />` →
// meta[name="zfb-traverse-refetch"]) forces the fetch back on for per-request
// SSR pages whose content can differ between two visits to the same URL.
//
// BLIND SPOT (documented): happy-dom models neither a real fetch/paint nor
// bfcache, so this proves the gate's BRANCH LOGIC, not the real-browser
// no-flash behavior. Definitive proof is the Wave-3 chromium harness (#1378).
describe("same-page traverse fast-path (#1374 / #1376)", () => {
  const drain = () => new Promise((r) => setTimeout(r, 0));

  function fetchPages() {
    const fetchMock = vi.fn(async (url: RequestInfo) => {
      const u = String(url);
      if (u.includes("/base")) return htmlResponse(pageHtml("Base", "base content"));
      if (u.includes("/other")) return htmlResponse(pageHtml("Other", "other content"));
      throw new Error(`unexpected fetch: ${u}`);
    });
    vi.stubGlobal("fetch", fetchMock);
    return fetchMock;
  }

  // Add the opt-out meta to the CURRENT (live) document — i.e. AFTER a navigate()
  // swap has replaced the head, since the router reads it on the target page.
  function injectTraverseRefetchMeta() {
    const meta = document.createElement("meta");
    meta.setAttribute("name", "zfb-traverse-refetch");
    meta.setAttribute("content", "true");
    document.head.appendChild(meta);
  }

  // Fire the popstate a browser would fire for a history entry. happy-dom's
  // history.replaceState(state, "", path) updates BOTH history.state and
  // location.href (same-origin path) — exactly what onPopState reads. The state
  // MUST be non-null: a null-state entry takes onPopState's separate
  // browser-created-entry branch (#4165).
  function dispatchPopstate(path: string, state: Record<string, unknown>) {
    history.replaceState(state, "", path);
    window.dispatchEvent(new PopStateEvent("popstate", { state }));
  }

  // Seed one router-managed entry at /base through production code so
  // originalLocation === /base and history.state carries a finite index. The
  // module index is monotonic across the whole file, so read the resulting
  // index back rather than assuming an absolute value.
  async function seedBase(): Promise<number> {
    await navigate("/base");
    expect(document.title).toBe("Base");
    return (history.state as { index: number }).index;
  }

  it("(a) raw pushState('#modal') + Back popstate → no fetch, no before-preparation, originalLocation self-heals", async () => {
    const fetchMock = fetchPages();
    const baseIndex = await seedBase();

    // Consumer opens a modal via RAW history.pushState — NOT through the router,
    // so originalLocation stays /base and the module index is unchanged. This is
    // the #1374 trigger: the old hash-gate could not see this entry.
    history.pushState({ ...history.state }, "", "/base#modal");

    const beforePrep = vi.fn();
    document.addEventListener("zfb:before-preparation", beforePrep);
    fetchMock.mockClear();

    // User presses Back: the browser pops to the /base entry and fires popstate.
    dispatchPopstate("/base", { index: baseIndex, scrollX: 0, scrollY: 0 });
    await drain();

    document.removeEventListener("zfb:before-preparation", beforePrep);

    // Fast path: byte-identical same-page traverse never fetches or swaps, and
    // skips ALL zfb:* lifecycle events (intentional — same as the hash fast-path).
    expect(fetchMock).not.toHaveBeenCalled();
    expect(beforePrep).not.toHaveBeenCalled();

    // originalLocation self-healed by moveToLocation (NOT a bare early return):
    // a subsequent cross-page navigation behaves normally.
    await navigate("/other");
    expect(document.title).toBe("Other");
    expect(fetchMock.mock.calls.some((c) => String(c[0]).includes("/other"))).toBe(true);
  });

  it("(b) same scenario WITH the zfb-traverse-refetch meta → fetch IS called (opt-out preserved)", async () => {
    const fetchMock = fetchPages();
    const baseIndex = await seedBase();

    // Opt this page back INTO the fetch (per-request SSR). The router reads the
    // meta on the CURRENT document, so inject it after the navigate() swap.
    injectTraverseRefetchMeta();

    history.pushState({ ...history.state }, "", "/base#modal");

    fetchMock.mockClear();
    dispatchPopstate("/base", { index: baseIndex, scrollX: 0, scrollY: 0 });
    await drain();

    // The opt-out disables the traverse clause, so the same-page traverse falls
    // through to a full fetch (today's pre-fast-path behavior, preserved).
    expect(fetchMock.mock.calls.some((c) => String(c[0]).includes("/base"))).toBe(true);
  });

  it("(c) forward hash fast-path is unaffected by the gate restructure", async () => {
    const fetchMock = fetchPages();
    await seedBase();

    fetchMock.mockClear();
    const beforePrep = vi.fn();
    document.addEventListener("zfb:before-preparation", beforePrep);

    // Forward same-page hash nav via navigate() — hits `(direction !== "back" &&
    // to.hash)`, which the new traverse clause must not disturb.
    await navigate(`${location.pathname}#section-2`);

    document.removeEventListener("zfb:before-preparation", beforePrep);

    expect(fetchMock).not.toHaveBeenCalled();
    expect(beforePrep).not.toHaveBeenCalled();
    expect(location.hash).toBe("#section-2");
  });

  it("(c) back-direction hash clause (from.hash) still fast-paths even with the traverse clause opted out", async () => {
    const fetchMock = fetchPages();
    await seedBase();

    // Move forward into a hash entry so originalLocation carries a hash
    // (`from.hash` for the subsequent Back). This goes through the router.
    await navigate(`${location.pathname}#section`);
    const hashIndex = (history.state as { index: number }).index;

    // Opt OUT of the traverse fast-path so the traverse clause is disabled — the
    // back-direction hash clause `(direction === "back" && from.hash)` is then
    // the ONLY thing that can short-circuit the fetch, proving it is still live.
    injectTraverseRefetchMeta();

    fetchMock.mockClear();
    const beforePrep = vi.fn();
    document.addEventListener("zfb:before-preparation", beforePrep);

    // Browser Back from /base#section to /base: to.hash empty, from.hash "#section".
    dispatchPopstate("/base", { index: hashIndex - 1, scrollX: 0, scrollY: 0 });
    await drain();

    document.removeEventListener("zfb:before-preparation", beforePrep);

    expect(fetchMock).not.toHaveBeenCalled();
    expect(beforePrep).not.toHaveBeenCalled();
  });

  it("(d) cross-page popstate still fetches (the traverse clause is gated on samePage)", async () => {
    const fetchMock = fetchPages();

    // Two DIFFERENT pages so the traverse is cross-page (samePage false).
    await navigate("/base");
    const baseIdx = (history.state as { index: number }).index;
    await navigate("/other");

    fetchMock.mockClear();
    // Browser Back to /base (lower index) — cross-page traverse must still fetch.
    dispatchPopstate("/base", { index: baseIdx, scrollX: 0, scrollY: 0 });
    await drain();

    expect(fetchMock.mock.calls.some((c) => String(c[0]).includes("/base"))).toBe(true);
  });

  it("(e) incomplete non-null state ({}) + Back → no fetch, no crash, no scroll jump", async () => {
    const fetchMock = fetchPages();
    await seedBase();

    // Consumer opens a modal via RAW pushState with EMPTY (incomplete) state.
    history.pushState({}, "", "/base#modal");

    // User presses Back. In this raw-History flow the popstate delivers a
    // non-null but INCOMPLETE state (no index/scrollX/scrollY). The fast path
    // must tolerate it: no crash, and it must NEVER call scrollTo(undefined, …)
    // — scroll is left where it is rather than jumping to (0,0).
    const scrollSpy = vi.spyOn(window, "scrollTo");
    fetchMock.mockClear();
    const beforePrep = vi.fn();
    document.addEventListener("zfb:before-preparation", beforePrep);

    dispatchPopstate("/base", {});
    await drain();

    document.removeEventListener("zfb:before-preparation", beforePrep);

    expect(fetchMock).not.toHaveBeenCalled();
    expect(beforePrep).not.toHaveBeenCalled();
    // Partial-state hardening: no scrollTo call at all on this path.
    expect(scrollSpy).not.toHaveBeenCalled();

    scrollSpy.mockRestore();
  });
});

// A browser-created history entry — a same-document hash link or a
// `location.hash` write that the router did not intercept — carries a null
// `history.state`. Back/Forward among such entries of the rendered document is
// the browser's job (fragment scroll, no fetch, no swap). But once the router
// soft-navigates away, the same null entry names a page the live DOM no longer
// shows: before #4165, onPopState ignored every null-state popstate, so Back
// from B to A#frag restored A's URL while B stayed rendered.
//
// happy-dom never creates a fragment entry by itself (`location.hash` only
// rewrites the URL), so these tests reproduce what the browser does:
// `history.pushState(null, …)` is the null-state entry a fragment navigation
// appends for the rendered document, and the traversal is the URL/state move
// plus the null-state popstate the browser fires for it.
//
// BLIND SPOT (documented): this proves the branch decision and the router
// bookkeeping, not real popstate, anchor scrolling or View Transitions. The
// real-browser proof is tests/router-chromium/traverse.chromium.spec.mjs.
describe("browser-created (null-state) fragment entries (#4165)", () => {
  function fetchFragmentPages() {
    const fetchMock = vi.fn(async (url: RequestInfo) => {
      const u = String(url);
      if (u.includes("/frag-a")) {
        return htmlResponse(
          pageHtml("Frag A", `<p id="a-only">page a</p><h2 id="section">Section</h2>`),
        );
      }
      if (u.includes("/frag-b"))
        return htmlResponse(pageHtml("Frag B", `<p id="b-only">page b</p>`));
      throw new Error(`unexpected fetch: ${u}`);
    });
    vi.stubGlobal("fetch", fetchMock);
    return fetchMock;
  }

  // happy-dom aliases PopStateEvent to a plain Event, so `ev.state` would be
  // undefined; a browser always sets it (null for a browser-created entry).
  function popstate(state: Record<string, unknown> | null): Event {
    const ev = new PopStateEvent("popstate");
    Object.defineProperty(ev, "state", { value: state });
    return ev;
  }

  // The fragment entry a browser appends for the rendered document, plus the
  // null-state popstate it fires for a fragment navigation.
  function browserFragmentNavigation(href: string) {
    history.pushState(null, "", href);
    window.dispatchEvent(popstate(null));
  }

  // The browser has moved to an entry: the URL and history.state now name it,
  // and the popstate carries that entry's state.
  function traverseTo(path: string, state: Record<string, unknown> | null) {
    history.replaceState(state, "", path);
    window.dispatchEvent(popstate(state));
  }

  function nextPageLoad(): Promise<void> {
    return new Promise((resolve) =>
      document.addEventListener("zfb:page-load", () => resolve(), { once: true }),
    );
  }

  function recordLifecycle() {
    const seen: string[] = [];
    const prep = (e: Event) => {
      const ev = e as Event & { navigationType: string; direction: string };
      seen.push(`before-preparation:${ev.navigationType}:${ev.direction}`);
    };
    const swap = () => seen.push("after-swap");
    const load = () => seen.push("page-load");
    document.addEventListener("zfb:before-preparation", prep);
    document.addEventListener("zfb:after-swap", swap);
    document.addEventListener("zfb:page-load", load);
    return {
      seen,
      stop: () => {
        document.removeEventListener("zfb:before-preparation", prep);
        document.removeEventListener("zfb:after-swap", swap);
        document.removeEventListener("zfb:page-load", load);
      },
    };
  }

  // A rendered, then the browser-created A#section entry, then a router
  // soft navigation to B. Returns B's router state for a later Forward.
  async function seedFragmentThenB(fetchMock: ReturnType<typeof fetchFragmentPages>) {
    await navigate("/frag-a");
    expect(document.title).toBe("Frag A");

    fetchMock.mockClear();
    browserFragmentNavigation("/frag-a#section");
    // The rendered document's own fragment entry stays the browser's job.
    expect(fetchMock).not.toHaveBeenCalled();
    expect(history.state).toBeNull();

    await navigate("/frag-b");
    expect(document.title).toBe("Frag B");
    return { ...(history.state as { index: number; scrollX: number; scrollY: number }) };
  }

  it.each([false, true])(
    "prevented Back reloads only the exact entry (#5387, changed hash: %s)",
    async (changedHash) => {
      await seedFragmentThenB(fetchFragmentPages());
      const reload = vi.spyOn(location, "reload").mockImplementation(() => {});
      document.addEventListener(
        "zfb:before-preparation",
        (event) => {
          event.preventDefault();
          if (changedHash) history.replaceState(null, "", "/frag-a#different");
        },
        { once: true },
      );
      const target = new URL("/frag-a#section", location.href).href;
      traverseTo(target, null);
      const { assigned } = captureLoads();
      await drainHappyDom();
      expect(reload).toHaveBeenCalledTimes(changedHash ? 0 : 1);
      expect(assigned).toEqual([]);
    },
  );

  it("a same-URL entry substituted by an abort listener is not reloaded (#5387)", async () => {
    await seedFragmentThenB(fetchFragmentPages());
    const reload = vi.spyOn(location, "reload").mockImplementation(() => {});
    const navigation = { currentEntry: { id: "target" } };
    vi.stubGlobal("navigation", navigation);
    document.addEventListener("zfb:before-preparation", (event) => event.preventDefault(), {
      once: true,
    });
    document.addEventListener(
      "zfb:navigation-aborted",
      () => {
        history.pushState(null, "", location.href);
        navigation.currentEntry = { id: "winner" };
      },
      { once: true },
    );
    traverseTo("/frag-a#section", null);
    const { assigned, replaced } = captureLoads();
    await drainHappyDom();
    expect(navigation.currentEntry.id).toBe("winner");
    expect(reload).not.toHaveBeenCalled();
    expect([...assigned, ...replaced]).toEqual([]);
    expect(history.state).toBeNull();
  });

  async function preventedBackWithQueuedWinner(win: () => void | Promise<void>) {
    const { assigned, replaced } = captureLoads();
    const reload = vi.spyOn(location, "reload").mockImplementation(() => {});
    const aborted = vi.fn();
    const prevent = (event: Event) => event.preventDefault();
    // Register the reaction before Back. Resolving inside the abort listener queues
    // win in the very next microtask, and the promise follows navigate() to completion.
    let queueWinner!: () => void;
    const winner = new Promise<void>((resolve) => {
      queueWinner = () => resolve();
    }).then(win);
    document.addEventListener("zfb:before-preparation", prevent, { once: true });
    document.addEventListener("zfb:navigation-aborted", aborted);
    document.addEventListener("zfb:navigation-aborted", queueWinner, { once: true });
    try {
      traverseTo("/frag-a#section", null);
      await winner;
      // Cross a further microtask checkpoint even for a synchronous History write.
      await Promise.resolve();
      expect(aborted).toHaveBeenCalledTimes(1);
      return { assigned, replaced, reload };
    } finally {
      document.removeEventListener("zfb:before-preparation", prevent);
      document.removeEventListener("zfb:navigation-aborted", aborted);
      document.removeEventListener("zfb:navigation-aborted", queueWinner);
    }
  }

  it("queued abort winner navigates before prevented Back reloads (#5387)", async () => {
    const fetchMock = fetchFragmentPages();
    await seedFragmentThenB(fetchMock);
    fetchMock.mockClear();
    const target = new URL("/winner", location.href).href;
    fetchMock.mockImplementationOnce(async (url) => {
      if (String(url) !== target) throw new Error(`unexpected fetch: ${url}`);
      return htmlResponse(pageHtml("Winner", '<p id="winner">Winner</p>'));
    });

    const { assigned, replaced, reload } = await preventedBackWithQueuedWinner(() =>
      navigate("/winner"),
    );
    expect(fetchMock.mock.calls.map(([url]) => String(url))).toEqual([target]);
    expect(location.href).toBe(target);
    expect(document.title).toBe("Winner");
    expect(document.querySelector("#winner")?.textContent).toBe("Winner");
    expect(document.querySelector("#a-only, #b-only")).toBeNull();
    expect(assigned).toEqual([]);
    expect(replaced).toEqual([]);
    expect(reload).not.toHaveBeenCalled();
  });

  it("queued abort winner pushes a same-URL null entry on Back (#5387)", async () => {
    const fetchMock = fetchFragmentPages();
    await seedFragmentThenB(fetchMock);
    fetchMock.mockClear();
    const target = new URL("/frag-a#section", location.href).href;
    const navigation = { currentEntry: { id: "target" } };
    vi.stubGlobal("navigation", navigation);
    const { assigned, replaced, reload } = await preventedBackWithQueuedWinner(() => {
      expect(location.href).toBe(target);
      expect(history.state).toBeNull();
      history.pushState(null, "", target);
      navigation.currentEntry = { id: "winner" };
    });
    expect(navigation.currentEntry.id).toBe("winner");
    expect(location.href).toBe(target);
    expect(history.state).toBeNull();
    expect(document.title).toBe("Frag B");
    expect(document.querySelector("#b-only")?.textContent).toBe("page b");
    expect(document.querySelector("#a-only")).toBeNull();
    expect(fetchMock).not.toHaveBeenCalled();
    expect(assigned).toEqual([]);
    expect(replaced).toEqual([]);
    expect(reload).not.toHaveBeenCalled();
  });

  it.each(["animate", "swap"])(
    "a navigation started by the abort listener wins over prevented Back (fallback=%s, #5387)",
    async (mode) => {
      const fetchMock = fetchFragmentPages();
      await seedFragmentThenB(fetchMock);
      fetchMock.mockClear();
      const fallback = document.createElement("meta");
      fallback.name = "zfb-view-transitions-fallback";
      fallback.content = mode;
      document.head.appendChild(fallback);
      fetchMock.mockResolvedValueOnce(
        htmlResponse(pageHtml("Winner", '<p id="winner">Winner</p>')),
      );
      const reload = vi.spyOn(location, "reload").mockImplementation(() => {});
      let winner: Promise<void> | undefined;
      document.addEventListener("zfb:before-preparation", (event) => event.preventDefault(), {
        once: true,
      });
      document.addEventListener(
        "zfb:navigation-aborted",
        () => {
          winner = navigate("/winner");
        },
        { once: true },
      );

      traverseTo("/frag-a#section", null);
      const { assigned, replaced } = captureLoads();
      await drainHappyDom();
      expect(winner).toBeDefined();
      await winner;
      expect(fetchMock).toHaveBeenCalledTimes(1);
      expect(location.pathname).toBe("/winner");
      expect(document.title).toBe("Winner");
      expect(document.querySelector("#winner")).not.toBeNull();
      expect(assigned).toEqual([]);
      expect(replaced).toEqual([]);
      expect(reload).not.toHaveBeenCalled();
    },
  );

  for (const historyMode of ["push", "replace"] as const) {
    it.each(["indexed", "null"])(
      `abort listener's hard ${historyMode} wins over prevented Back to %s state (#5387)`,
      async (entry) => {
        const fetchMock = fetchFragmentPages();
        const b = await seedFragmentThenB(fetchMock);
        fetchMock.mockClear();
        expect(supportsViewTransitions).toBe(false);
        const fallback = document.createElement("meta");
        fallback.name = "zfb-view-transitions-fallback";
        fallback.content = "none";
        document.head.appendChild(fallback);

        const reload = vi.spyOn(location, "reload").mockImplementation(() => {});
        document.addEventListener("zfb:before-preparation", (event) => event.preventDefault(), {
          once: true,
        });
        document.addEventListener(
          "zfb:navigation-aborted",
          () => {
            void navigate("/winner", { history: historyMode });
          },
          { once: true },
        );

        traverseTo("/frag-a#section", entry === "null" ? null : { ...b, index: b.index - 1 });
        const { assigned, replaced } = captureLoads();
        await drainHappyDom();
        const winner = new URL("/winner", location.href).href;
        expect(fetchMock).not.toHaveBeenCalled();
        expect(assigned).toEqual(historyMode === "push" ? [winner] : []);
        expect(replaced).toEqual(historyMode === "replace" ? [winner] : []);
        expect(reload).not.toHaveBeenCalled();
      },
    );
  }

  describe("review regressions (#5387)", () => {
    it("a refused reload keeps A's scroll through the next navigation", async () => {
      const fetchMock = fetchFragmentPages();
      const b = await seedFragmentThenB(fetchMock);
      const reload = vi.spyOn(location, "reload").mockImplementation(() => {});
      document.addEventListener("zfb:before-preparation", (e) => e.preventDefault(), {
        once: true,
      });
      traverseTo("/frag-a#section", { ...b, index: b.index - 1, scrollY: 762, app: 42 });
      await drainHappyDom();
      expect(reload).toHaveBeenCalledOnce();
      expect(history.state.scrollY).toBe(762);
      const writes = vi.spyOn(history, "replaceState");
      fetchMock.mockResolvedValueOnce(htmlResponse(pageHtml("C", "C")));
      await navigate("/review-c");
      expect(document.title).toBe("C");
      expect(
        writes.mock.calls.filter(([state]) => state?.app === 42 && state.scrollY !== 762),
      ).toEqual([]);
    });

    for (const stage of ["zfb:before-preparation", "zfb:before-swap"]) {
      it.each(["raw", "sync"])(`a %s change during ${stage} owns the new UI`, async (mode) => {
        const b = await seedFragmentThenB(fetchFragmentPages());
        document.addEventListener(
          stage,
          () => {
            if (mode === "raw") history.pushState({ modal: true }, "", "/frag-b#modal");
            else syncHistoryEntry("/frag-b#modal", { state: { modal: true } });
          },
          { once: true },
        );
        traverseTo("/frag-a#section", { ...b, index: b.index - 1 });
        await drainHappyDom();
        expect(location.pathname + location.hash).toBe("/frag-b#modal");
        expect(history.state.modal).toBe(true);
        expect(document.title).toBe("Frag B");
        expect(document.querySelector("#b-only")).not.toBeNull();
      });
    }

    it("a late veto must precede sharing a fragment destination", async () => {
      await seedFragmentThenB(fetchFragmentPages());
      const length = history.length;
      const { assigned, replaced } = captureLoads();
      document.addEventListener(
        "zfb:before-swap",
        (e) => {
          (e as Event & { newDocument: Document }).newDocument.head
            .querySelector('[name="zfb-traversal-recovery"]')!
            .remove();
        },
        { once: true },
      );
      await navigate("/frag-a#section");
      expect(document.title).toBe("Frag B");
      expect(history.length).toBe(length);
      expect(location.pathname).toBe("/frag-b");
      expect(assigned).toEqual([new URL("/frag-a#section", location.href).href]);
      expect(replaced).toEqual([]);
    });

    it("a hard winner consumes the early push", async () => {
      await seedFragmentThenB(fetchFragmentPages());
      const { assigned, replaced } = captureLoads();
      let winner: Promise<void> | undefined;
      document.addEventListener(
        "zfb:before-swap",
        () => {
          document.head.querySelector('[name="zfb-traversal-recovery"]')!.remove();
          winner = navigate("/review-winner");
        },
        { once: true },
      );
      await navigate("/frag-a");
      expect(winner).toBeDefined();
      await winner;
      expect(assigned).toEqual([]);
      expect(replaced).toEqual([new URL("/review-winner", location.href).href]);
    });

    it("a named body input cannot opt the document in", async () => {
      // A previous captured document load did not actually leave the page.
      // Start from a committed, app-owned entry with no pending early push.
      syncHistoryEntry("/review-base", { replace: true });
      const html = pageHtml("Unsafe", '<input name="zfb-view-transitions-enabled">').replace(
        '<meta name="zfb-view-transitions-enabled" content="true">',
        "",
      );
      vi.stubGlobal(
        "fetch",
        vi.fn(async () => htmlResponse(html)),
      );
      const { assigned } = captureLoads();
      await navigate("/review-malformed");
      expect(assigned).toEqual([new URL("/review-malformed", location.href).href]);
      expect(document.title).not.toBe("Unsafe");
    });

    it.each(["native", "cancelled", "other target"])(
      "abort listener starts a %s POST",
      async (mode) => {
        await seedFragmentThenB(fetchFragmentPages());
        const form = document.createElement("form");
        form.action = "/review-submit";
        form.method = "post";
        form.setAttribute("data-zfb-reload", "");
        if (mode === "other target") form.target = "_blank";
        document.body.append(form);
        const event = new SubmitEvent("submit", { bubbles: true, cancelable: true });
        if (mode === "cancelled")
          document.addEventListener("submit", (e) => e.preventDefault(), { once: true });
        const reload = vi.spyOn(location, "reload").mockImplementation(() => {});
        document.addEventListener("zfb:before-preparation", (e) => e.preventDefault(), {
          once: true,
        });
        document.addEventListener("zfb:navigation-aborted", () => form.dispatchEvent(event), {
          once: true,
        });
        traverseTo("/frag-a#section", null);
        await drainHappyDom();
        expect(event.defaultPrevented).toBe(mode === "cancelled");
        expect(reload).toHaveBeenCalledTimes(mode === "native" ? 0 : 1);
      },
    );

    it.each(["push", "replace"] as const)(
      "a queued fallback-none %s from the abort listener wins over prevented Back (#5387)",
      async (mode) => {
        const fetchMock = fetchFragmentPages();
        await seedFragmentThenB(fetchMock);
        fetchMock.mockClear();
        const fallback = document.createElement("meta");
        fallback.name = "zfb-view-transitions-fallback";
        fallback.content = "none";
        document.head.appendChild(fallback);
        const url = new URL("/winner", location.href).href;
        const { assigned, replaced, reload } = await preventedBackWithQueuedWinner(() =>
          navigate("/winner", { history: mode }),
        );
        expect(assigned).toEqual(mode === "push" ? [url] : []);
        expect(replaced).toEqual(mode === "replace" ? [url] : []);
        expect(fetchMock).not.toHaveBeenCalled();
        expect(reload).not.toHaveBeenCalled();
      },
    );

    it.each(["native", "cancelled", "blank"] as const)(
      "a queued %s POST from the abort listener decides the prevented Back reload (#5387)",
      async (mode) => {
        const fetchMock = fetchFragmentPages();
        await seedFragmentThenB(fetchMock);
        fetchMock.mockClear();
        const form = document.createElement("form");
        form.action = "/winner";
        form.method = "post";
        form.setAttribute("data-zfb-reload", "");
        if (mode === "blank") form.target = "_blank";
        document.body.append(form);
        const event = new SubmitEvent("submit", { bubbles: true, cancelable: true });
        if (mode === "cancelled") {
          document.addEventListener("submit", (e) => e.preventDefault(), { once: true });
        }
        const { assigned, replaced, reload } = await preventedBackWithQueuedWinner(() => {
          form.dispatchEvent(event);
        });
        expect(event.defaultPrevented).toBe(mode === "cancelled");
        expect([...assigned, ...replaced]).toEqual([]);
        expect(fetchMock).not.toHaveBeenCalled();
        expect(reload).toHaveBeenCalledTimes(mode === "native" ? 0 : 1);
      },
    );

    it.each(["queued-post", "queued-push", "queued-replace"] as const)(
      "an uncommitted %s keeps indexed Back scroll through the next navigation (#5387)",
      async (mode) => {
        const fetchMock = fetchFragmentPages();
        const b = await seedFragmentThenB(fetchMock);
        const form = document.createElement("form");
        form.action = "/winner";
        form.method = "post";
        form.setAttribute("data-zfb-reload", "");
        document.body.append(form);
        const event = new SubmitEvent("submit", { bubbles: true, cancelable: true });
        const reload = vi.spyOn(location, "reload").mockImplementation(() => {});
        const win = () => {
          if (mode === "queued-post") {
            form.dispatchEvent(event);
            return;
          }
          document.head.insertAdjacentHTML(
            "beforeend",
            '<meta name="zfb-view-transitions-fallback" content="none">',
          );
          return navigate("/winner", { history: mode === "queued-push" ? "push" : "replace" });
        };
        document.addEventListener("zfb:before-preparation", (e) => e.preventDefault(), {
          once: true,
        });
        let winner: Promise<unknown> | undefined;
        document.addEventListener(
          "zfb:navigation-aborted",
          () => {
            winner = Promise.resolve().then(win);
          },
          { once: true },
        );
        traverseTo("/frag-a#section", { ...b, index: b.index - 1, scrollY: 762, app: 42 });
        const { assigned, replaced } = captureLoads();
        await drainHappyDom();
        expect(winner).toBeDefined();
        await winner;
        expect(reload).not.toHaveBeenCalled();
        expect(history.state.scrollY).toBe(762);
        expect(document.title).toBe("Frag B");
        document.head.querySelector('[name="zfb-view-transitions-fallback"]')?.remove();
        const writes = vi.spyOn(history, "replaceState");
        fetchMock.mockResolvedValueOnce(htmlResponse(pageHtml("C", "C")));
        await navigate("/review-c");
        expect(document.title).toBe("C");
        expect(
          writes.mock.calls.filter(([state]) => state?.app === 42 && state.scrollY !== 762),
        ).toEqual([]);
        const winnerUrl = new URL("/winner", location.href).href;
        expect(assigned).toEqual(mode === "queued-push" ? [winnerUrl] : []);
        expect(replaced).toEqual(mode === "queued-replace" ? [winnerUrl] : []);
      },
    );
  });

  it("Back from a soft-navigated page to a browser-created A#fragment entry restores A", async () => {
    const fetchMock = fetchFragmentPages();
    await seedFragmentThenB(fetchMock);

    fetchMock.mockClear();
    const lifecycle = recordLifecycle();
    const loaded = nextPageLoad();
    traverseTo("/frag-a#section", null);
    await loaded;
    lifecycle.stop();

    expect(location.pathname).toBe("/frag-a");
    expect(location.hash).toBe("#section");
    expect(document.title).toBe("Frag A");
    expect(document.querySelector("#a-only")).not.toBeNull();
    expect(document.querySelector("#b-only")).toBeNull();
    expect(fetchMock.mock.calls.map((c) => String(c[0]))).toEqual([
      expect.stringContaining("/frag-a"),
    ]);
    // A traverse with no recorded index: "back" is the safe default direction.
    expect(lifecycle.seen).toEqual(["before-preparation:traverse:back", "after-swap", "page-load"]);
  });

  it("Forward to B and Back again re-swaps each time without adding history entries", async () => {
    const fetchMock = fetchFragmentPages();
    const bState = await seedFragmentThenB(fetchMock);

    let loaded = nextPageLoad();
    traverseTo("/frag-a#section", null);
    await loaded;
    expect(document.title).toBe("Frag A");
    const lengthAfterFirstBack = history.length;

    loaded = nextPageLoad();
    const lifecycle = recordLifecycle();
    traverseTo("/frag-b", bState);
    await loaded;
    lifecycle.stop();
    expect(document.title).toBe("Frag B");
    expect(document.querySelector("#a-only")).toBeNull();
    // B's index equals the tracked one (the null entry adopted none): still Forward.
    expect(lifecycle.seen[0]).toBe("before-preparation:traverse:forward");

    loaded = nextPageLoad();
    traverseTo("/frag-a#section", null);
    await loaded;
    expect(location.href).toMatch(/\/frag-a#section$/);
    expect(document.querySelector("#a-only")).not.toBeNull();
    expect(document.querySelector("#b-only")).toBeNull();

    // A traversal never writes an entry: no phantom Back/Forward stop.
    expect(history.length).toBe(lengthAfterFirstBack);
    // The stateless entry stays stateless; the router did not stamp it.
    expect(history.state).toBeNull();
  });

  it("the tracked index stays finite and monotonic: the next push after the restore never reuses an index", async () => {
    const fetchMock = fetchFragmentPages();
    const bState = await seedFragmentThenB(fetchMock);

    const loaded = nextPageLoad();
    traverseTo("/frag-a#section", null);
    await loaded;

    await navigate("/frag-b");
    const pushed = history.state as { index: number };
    // The null entry carries no index to adopt, so the tracked index is still
    // B's; the new entry takes the next one and cannot collide with B's.
    expect(Number.isFinite(pushed.index)).toBe(true);
    expect(pushed.index).toBe(bState.index + 1);
  });

  it("Back/Forward among null-state entries of the rendered document stays no-fetch / no-swap", async () => {
    const fetchMock = fetchFragmentPages();
    await navigate("/frag-a");
    const aState = { ...(history.state as Record<string, unknown>) };
    browserFragmentNavigation("/frag-a#section");

    // Live state that a swap would destroy.
    const liveNode = document.querySelector("#a-only") as HTMLElement;
    (liveNode as HTMLElement & { liveMarker?: string }).liveMarker = "kept";
    const scrollSpy = vi.spyOn(window, "scrollTo");
    fetchMock.mockClear();
    const lifecycle = recordLifecycle();
    const drain = () => new Promise((r) => setTimeout(r, 0));

    // Back to A's router entry: the existing same-page traverse fast path.
    traverseTo("/frag-a", aState);
    await drain();
    // Forward to the browser-created A#section entry of the same document.
    traverseTo("/frag-a#section", null);
    await drain();
    lifecycle.stop();

    expect(fetchMock).not.toHaveBeenCalled();
    expect(lifecycle.seen).toEqual([]);
    expect(document.querySelector("#a-only")).toBe(liveNode);
    expect((liveNode as HTMLElement & { liveMarker?: string }).liveMarker).toBe("kept");
    // Only the router entry's saved-scroll restore scrolls; the null-state
    // entry is left to the browser.
    expect(scrollSpy).toHaveBeenCalledTimes(1);
    expect(location.hash).toBe("#section");
    scrollSpy.mockRestore();
  });

  it("a null-state entry of the rendered pathname with a different search stays no-fetch / no-swap", async () => {
    const fetchMock = fetchFragmentPages();
    await navigate("/frag-a");
    const aState = { ...(history.state as Record<string, unknown>) };
    // An app-owned filter UI writing its query through raw History.
    history.pushState(null, "", "/frag-a?q=foo");

    const liveNode = document.querySelector("#a-only") as HTMLElement;
    fetchMock.mockClear();
    const lifecycle = recordLifecycle();
    const drain = () => new Promise((r) => setTimeout(r, 0));

    traverseTo("/frag-a", aState);
    await drain();
    traverseTo("/frag-a?q=foo", null);
    await drain();
    lifecycle.stop();

    expect(fetchMock).not.toHaveBeenCalled();
    expect(lifecycle.seen).toEqual([]);
    expect(document.querySelector("#a-only")).toBe(liveNode);
    expect(location.search).toBe("?q=foo");
  });

  it("a foreign or index-less state on another page still swaps, and a repeated init() adds no second handler", async () => {
    const fetchMock = fetchFragmentPages();
    init();
    init();

    await navigate("/frag-a");
    await navigate("/frag-b");

    for (const state of [{}, { modal: true }, { index: Number.NaN }]) {
      fetchMock.mockClear();
      const lifecycle = recordLifecycle();
      let loaded = nextPageLoad();
      traverseTo("/frag-a", state);
      await loaded;
      lifecycle.stop();
      expect(document.title).toBe("Frag A");
      // One handler: exactly one fetch and one swap per traversal.
      expect(fetchMock).toHaveBeenCalledTimes(1);
      expect(lifecycle.seen).toEqual([
        "before-preparation:traverse:back",
        "after-swap",
        "page-load",
      ]);

      loaded = nextPageLoad();
      await navigate("/frag-b");
      await loaded;
    }

    // A null-state entry of another page gets the same single handling.
    fetchMock.mockClear();
    const loaded = nextPageLoad();
    traverseTo("/frag-a#section", null);
    await loaded;
    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(document.title).toBe("Frag A");
  });

  // #4179 items 1–2: the null-state guard compares against the document the
  // DOM actually shows, and a different search on that pathname is restored
  // only when the router itself rendered and left it. Each test uses its own
  // pathname: the router's departed-document memory is module state.
  describe("query-bearing documents and syncHistoryEntry aliases (#4179)", () => {
    function fetchListPages() {
      const fetchMock = vi.fn(async (url: RequestInfo) => {
        const u = new URL(String(url), location.href);
        return htmlResponse(
          pageHtml(`List ${u.pathname}${u.search}`, `<p id="page">${u.search || "none"}</p>`),
        );
      });
      vi.stubGlobal("fetch", fetchMock);
      return fetchMock;
    }

    const drain = () => new Promise((r) => setTimeout(r, 0));
    const routerState = () => ({ ...(history.state as Record<string, unknown>) });
    const fetchedUrls = (fetchMock: ReturnType<typeof fetchListPages>) =>
      fetchMock.mock.calls.map((c) => {
        const u = new URL(String(c[0]), location.href);
        return u.pathname + u.search;
      });

    // Restores the page through one fetch + full lifecycle; returns the seen events.
    async function traverseExpectingSwap(path: string, state: Record<string, unknown> | null) {
      const lifecycle = recordLifecycle();
      const loaded = nextPageLoad();
      traverseTo(path, state);
      await loaded;
      lifecycle.stop();
      return lifecycle.seen;
    }

    // Leaves the live DOM alone: no fetch, no lifecycle event, same node.
    async function traverseExpectingNoSwap(
      fetchMock: ReturnType<typeof fetchListPages>,
      path: string,
      state: Record<string, unknown> | null,
    ) {
      const liveNode = document.querySelector("#page");
      fetchMock.mockClear();
      const lifecycle = recordLifecycle();
      traverseTo(path, state);
      await drain();
      lifecycle.stop();
      expect(fetchMock).not.toHaveBeenCalled();
      expect(lifecycle.seen).toEqual([]);
      expect(document.querySelector("#page")).toBe(liveNode);
    }

    it("(a)(b) Back to a null ?page=1#item entry after a router query nav restores page 1, Forward swaps page 2 back", async () => {
      const fetchMock = fetchListPages();
      await navigate("/qa-list?page=1");
      browserFragmentNavigation("/qa-list?page=1#item");
      await navigate("/qa-list?page=2");
      const page2 = routerState();
      expect(document.querySelector("#page")?.textContent).toBe("?page=2");

      fetchMock.mockClear();
      let seen = await traverseExpectingSwap("/qa-list?page=1#item", null);
      expect(fetchedUrls(fetchMock)).toEqual(["/qa-list?page=1"]);
      expect(seen).toEqual(["before-preparation:traverse:back", "after-swap", "page-load"]);
      expect(document.querySelector("#page")?.textContent).toBe("?page=1");
      expect(location.search).toBe("?page=1");
      expect(location.hash).toBe("#item");

      fetchMock.mockClear();
      seen = await traverseExpectingSwap("/qa-list?page=2", page2);
      expect(fetchedUrls(fetchMock)).toEqual(["/qa-list?page=2"]);
      expect(seen).toEqual(["before-preparation:traverse:forward", "after-swap", "page-load"]);
      expect(document.querySelector("#page")?.textContent).toBe("?page=2");
    });

    it("(c) a raw ?q= entry after a router query nav on the same pathname stays app-owned", async () => {
      const fetchMock = fetchListPages();
      await navigate("/qc-list?page=1");
      await navigate("/qc-list?page=2");
      const page2 = routerState();
      // An app-owned filter UI writing its query through raw History.
      history.pushState(null, "", "/qc-list?q=foo");

      await traverseExpectingNoSwap(fetchMock, "/qc-list?page=2", page2);
      await traverseExpectingNoSwap(fetchMock, "/qc-list?q=foo", null);
      expect(location.search).toBe("?q=foo");
      expect(document.querySelector("#page")?.textContent).toBe("?page=2");
    });

    it("(d) a raw ?q= entry after a soft nav from another pathname stays app-owned", async () => {
      const fetchMock = fetchListPages();
      await navigate("/qd-other");
      await navigate("/qd-list");
      const listState = routerState();
      history.pushState(null, "", "/qd-list?q=foo");

      await traverseExpectingNoSwap(fetchMock, "/qd-list", listState);
      await traverseExpectingNoSwap(fetchMock, "/qd-list?q=foo", null);
      expect(document.querySelector("#page")?.textContent).toBe("none");
    });

    it("(e) Back over a syncHistoryEntry() pathname alias to a null fragment entry keeps the live page", async () => {
      const fetchMock = fetchListPages();
      await navigate("/qe-gallery");
      const galleryState = routerState();
      browserFragmentNavigation("/qe-gallery#a");
      syncHistoryEntry("/qe-photos/x/");

      // Back from the alias to the fragment entry, then to the gallery's own
      // entry: both name the rendered document, so neither refetches it.
      await traverseExpectingNoSwap(fetchMock, "/qe-gallery#a", null);
      await traverseExpectingNoSwap(fetchMock, "/qe-gallery", galleryState);
      expect(document.title).toBe("List /qe-gallery");
    });

    it("(e) a persisted pageshow on a syncHistoryEntry() alias does not relabel the rendered document", async () => {
      const fetchMock = fetchListPages();
      await navigate("/qe-bf-gallery");
      browserFragmentNavigation("/qe-bf-gallery#a");
      syncHistoryEntry("/qe-bf-photos/x/");
      const pageshow = new Event("pageshow");
      Object.defineProperty(pageshow, "persisted", { value: true });
      window.dispatchEvent(pageshow);

      await traverseExpectingNoSwap(fetchMock, "/qe-bf-gallery#a", null);
      // The alias pathname itself is still another document to the router.
      fetchMock.mockClear();
      await traverseExpectingSwap("/qe-bf-other#z", null);
      expect(fetchedUrls(fetchMock)).toEqual(["/qe-bf-other"]);
    });

    it("(f) ?page=1#item → ?page=2#item → ?page=3: every router-rendered page is restored across repeated Back/Forward", async () => {
      const fetchMock = fetchListPages();
      await navigate("/qf-list?page=1");
      const page1 = routerState();
      browserFragmentNavigation("/qf-list?page=1#item");
      await navigate("/qf-list?page=2");
      const page2 = routerState();
      browserFragmentNavigation("/qf-list?page=2#item");
      await navigate("/qf-list?page=3");
      const page3 = routerState();
      const shown = () => document.querySelector("#page")?.textContent;

      for (let round = 0; round < 2; round++) {
        fetchMock.mockClear();
        await traverseExpectingSwap("/qf-list?page=2#item", null);
        expect(shown()).toBe("?page=2");
        await traverseExpectingNoSwap(fetchMock, "/qf-list?page=2", page2);
        fetchMock.mockClear();
        // A single "last departed query" would remember only ?page=3 here.
        await traverseExpectingSwap("/qf-list?page=1#item", null);
        expect(fetchedUrls(fetchMock)).toEqual(["/qf-list?page=1"]);
        expect(shown()).toBe("?page=1");
        await traverseExpectingNoSwap(fetchMock, "/qf-list?page=1", page1);
        await traverseExpectingNoSwap(fetchMock, "/qf-list?page=1#item", null);

        fetchMock.mockClear();
        let seen = await traverseExpectingSwap("/qf-list?page=2", page2);
        expect(seen[0]).toBe("before-preparation:traverse:forward");
        expect(shown()).toBe("?page=2");
        await traverseExpectingNoSwap(fetchMock, "/qf-list?page=2#item", null);
        fetchMock.mockClear();
        seen = await traverseExpectingSwap("/qf-list?page=3", page3);
        expect(seen[0]).toBe("before-preparation:traverse:forward");
        expect(fetchedUrls(fetchMock)).toEqual(["/qf-list?page=3"]);
        expect(shown()).toBe("?page=3");
      }
    });
  });
});

describe("island lifecycle ordering during navigate()", () => {
  it("calls cancelPendingIslands then unmountIslands then mountNewIslands in that order", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => htmlResponse(pageHtml("Next", "next content"))),
    );

    const order: string[] = [];
    vi.mocked(cancelPendingIslands).mockImplementation(() => {
      order.push("cancelPendingIslands");
    });
    vi.mocked(unmountIslands).mockImplementation(() => {
      order.push("unmountIslands");
    });
    vi.mocked(mountNewIslands).mockImplementation(() => {
      order.push("mountNewIslands");
    });

    await navigate("/ordering-test");

    // cancelPendingIslands and unmountIslands happen in updateDOM (before the swap),
    // mountNewIslands happens after runScripts (post-swap). The spec requires
    // unmountIslands to be called between cancelPendingIslands and mountNewIslands.
    const cancelIdx = order.indexOf("cancelPendingIslands");
    const unmountIdx = order.indexOf("unmountIslands");
    const mountIdx = order.indexOf("mountNewIslands");

    expect(cancelIdx).toBeGreaterThanOrEqual(0);
    expect(unmountIdx).toBeGreaterThanOrEqual(0);
    expect(mountIdx).toBeGreaterThanOrEqual(0);
    expect(cancelIdx).toBeLessThan(unmountIdx);
    expect(unmountIdx).toBeLessThan(mountIdx);
  });
});

// ---------------------------------------------------------------------------
// Route announcer — timer lifecycle ownership (#1063)
// ---------------------------------------------------------------------------
//
// Covers the announce() changes from #1063: exactly one announcer element
// (fresh per navigation, never reused or accumulated) and a cancellable 60ms
// timer that a superseding navigation clears.
//
// NOT covered here (documented blind spot): the scroll-position polling
// setInterval guard (router.ts, the `else` branch when `onscrollend` is
// absent). Per #1063's own investigation, happy-dom reports
// `"onscrollend" in window === false` (so the router takes the setInterval
// branch) but `window.scrollTo()` dispatches no `scroll` event, and the
// interval is only ever started from inside the `scroll` listener — so the
// interval never starts in this environment and cannot be driven through the
// public API. Its teardown guard is defensive-only (a real browser always has
// the globals it reads). Re-announce *reliability* of the aria-live region is
// likewise a screen-reader behavior happy-dom cannot observe (Level 5/6).
describe("route announcer — timer lifecycle (#1063)", () => {
  // Flush pending microtasks WITHOUT advancing real time, so announce() (which
  // runs in the post-swap `updateCallbackDone.finally` continuation) has run but
  // its 60ms timer is still pending. Avoids setTimeout so it doesn't perturb the
  // timer spies below.
  const flushMicrotasks = async () => {
    for (let i = 0; i < 12; i++) await Promise.resolve();
  };

  beforeEach(() => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: RequestInfo) => {
        const slug = String(url).split("/").pop() || "page";
        return htmlResponse(pageHtml(`Title-${slug}`, `content-${slug}`));
      }),
    );
  });

  it("appends exactly one announcer, fresh per navigation (no reuse, no accumulation)", async () => {
    await navigate("/ann-a");
    await flushMicrotasks();
    const first = document.querySelector(".zfb-route-announcer");
    expect(first).not.toBeNull();
    // The aria-live contract the announcer is created with.
    expect(first?.getAttribute("aria-live")).toBe("assertive");
    expect(first?.getAttribute("aria-atomic")).toBe("true");

    await navigate("/ann-b");
    await flushMicrotasks();
    const announcers = document.querySelectorAll(".zfb-route-announcer");
    // Exactly one announcer ever exists ...
    expect(announcers).toHaveLength(1);
    // ... and it is a FRESH element, not the prior instance reused. A reused
    // live region re-entering the a11y tree is an unreliable SR trigger (#1063).
    expect(announcers[0]).not.toBe(first);
  });

  it("cancels the prior pending announce timer when a newer navigation supersedes it", async () => {
    const setTimeoutSpy = vi.spyOn(window, "setTimeout");
    const clearTimeoutSpy = vi.spyOn(window, "clearTimeout");
    try {
      await navigate("/sup-a");
      await flushMicrotasks();
      // announce() schedules the only 60ms setTimeout in the navigation pipeline.
      const idx = setTimeoutSpy.mock.calls.findIndex((c) => c[1] === 60);
      expect(idx).toBeGreaterThanOrEqual(0);
      const firstTimerId = setTimeoutSpy.mock.results[idx]!.value;

      await navigate("/sup-b");
      await flushMicrotasks();

      // The second navigation's announce() must clear the first's still-pending
      // 60ms timer before scheduling its own — the supersede guarantee.
      expect(clearTimeoutSpy).toHaveBeenCalledWith(firstTimerId);
    } finally {
      setTimeoutSpy.mockRestore();
      clearTimeoutSpy.mockRestore();
    }
  });
});

// ---------------------------------------------------------------------------
// syncHistoryEntry() — public history bookkeeping API (#1377)
// ---------------------------------------------------------------------------
//
// syncHistoryEntry(url, { replace?, state? }) writes a router-managed history
// entry (push/replace) WITHOUT any navigation, DOM, scroll, or lifecycle side
// effect — the supported path for consumers deep-linking transient UI state
// (dialogs/modals, a photo viewer's /photos/<slug>/ URL) that would otherwise
// hand-roll raw history.pushState and desync originalLocation + the index
// bookkeeping.
//
// `currentHistoryIndex` is module-global and monotonic across THIS whole file
// (every prior navigate() bumped it), so these tests read the resulting index
// back from history.state and assert RELATIVE deltas — never an absolute value.
//
// BLIND SPOT (documented): happy-dom models neither a real history stack nor a
// real fetch/paint, so popstate-driven assertions hand-feed the target entry's
// state and prove the router's BRANCH LOGIC (fetch vs. fast-path, direction),
// not real-browser back/forward behavior. Definitive proof is the Wave-3
// chromium harness (#1378).
describe("syncHistoryEntry() — public history bookkeeping API (#1377)", () => {
  beforeEach(() => {
    // A well-formed router-managed base entry so history.state is never null.
    history.replaceState({ index: 0, scrollX: 0, scrollY: 0 }, "", "/sync-base");
  });

  const drain = () => new Promise((r) => setTimeout(r, 0));

  function fetchPages() {
    const fetchMock = vi.fn(async (url: RequestInfo) => {
      const u = String(url);
      if (u.includes("/base")) return htmlResponse(pageHtml("Base", "base content"));
      if (u.includes("/photos")) return htmlResponse(pageHtml("Photos", "photos content"));
      if (u.includes("/gallery")) return htmlResponse(pageHtml("Gallery", "gallery content"));
      throw new Error(`unexpected fetch: ${u}`);
    });
    vi.stubGlobal("fetch", fetchMock);
    return fetchMock;
  }

  // Fire the popstate a browser would fire for a history entry. happy-dom's
  // history.replaceState(state, "", path) updates BOTH history.state and
  // location.href (same-origin path) — exactly what onPopState reads. State MUST
  // be non-null (onPopState ignores ev.state === null).
  function dispatchPopstate(path: string, state: Record<string, unknown>) {
    history.replaceState(state, "", path);
    window.dispatchEvent(new PopStateEvent("popstate", { state }));
  }

  // Capture the Direction the router classified for a popstate-driven transition,
  // read off the zfb:before-preparation event.
  function captureDirection(): { get: () => string | undefined; dispose: () => void } {
    let seen: string | undefined;
    const handler = (ev: Event) => {
      seen = (ev as unknown as { direction: string }).direction;
    };
    document.addEventListener("zfb:before-preparation", handler);
    return {
      get: () => seen,
      dispose: () => document.removeEventListener("zfb:before-preparation", handler),
    };
  }

  it("push: writes a new same-page entry with a finite index, stamping the CURRENT scroll position (#1398)", () => {
    // The user has scrolled since the last scrollend flush. The freshly-pushed
    // (same-page) entry must carry THIS scroll, not a hardcoded (0,0) — a
    // later Forward-reopen of the dialog/photo-viewer pattern traverses to
    // this entry via the fast path (moveToLocation's historyState branch),
    // which would otherwise snap the underlying page to the top under the
    // reopened dialog.
    vi.stubGlobal("scrollX", 42);
    vi.stubGlobal("scrollY", 360);

    syncHistoryEntry("/sync-base/modal-a");
    const first = history.state;
    expect(location.pathname).toBe("/sync-base/modal-a");
    expect(Number.isFinite(first.index)).toBe(true);
    expect(first.scrollX).toBe(42);
    expect(first.scrollY).toBe(360);

    // A second push increments the tracked index by exactly 1 — the bookkeeping
    // popstate direction detection relies on.
    syncHistoryEntry("/sync-base/modal-b");
    const second = history.state;
    expect(location.pathname).toBe("/sync-base/modal-b");
    expect(second.index).toBe(first.index + 1);

    vi.unstubAllGlobals();
  });

  it("replace: keeps the current entry's index (no increment) and swaps the URL in place", () => {
    syncHistoryEntry("/sync-base/page-1"); // establishes a known current index
    const before = history.state.index;

    syncHistoryEntry("/sync-base/page-1-replaced", { replace: true });
    expect(location.pathname).toBe("/sync-base/page-1-replaced");
    // Replace must NOT advance the index.
    expect(history.state.index).toBe(before);
  });

  it("replace: falls back to the tracked index when history.state.index is missing/invalid", () => {
    syncHistoryEntry("/sync-base/anchor"); // tracked index := N (module currentHistoryIndex)
    const tracked = history.state.index;

    // A raw-History consumer left the current entry with NO valid index.
    history.replaceState({ foo: "bar" }, "", "/sync-base/anchor");

    syncHistoryEntry("/sync-base/anchor-2", { replace: true });
    // The fallback stamped the tracked index, not NaN/undefined.
    expect(history.state.index).toBe(tracked);
    expect(history.state.foo).toBeUndefined(); // consumer's stale key not carried over
  });

  it("merges consumer state, with router keys (index/scrollX/scrollY) winning", () => {
    // Distinct from both the consumer's values (555/777) and (0,0), so this
    // pins that the router stamps the CURRENT scroll position — not the
    // consumer's, and not a hardcoded reset (#1398).
    vi.stubGlobal("scrollX", 11);
    vi.stubGlobal("scrollY", 22);

    syncHistoryEntry("/sync-base/dialog", {
      state: { modal: "photo", index: 999, scrollX: 555, scrollY: 777 },
    });
    const s = history.state;
    // Consumer's own (non-colliding) key is preserved.
    expect(s.modal).toBe("photo");
    // Router bookkeeping keys override the consumer's colliding values.
    expect(s.index).not.toBe(999);
    expect(Number.isFinite(s.index)).toBe(true);
    expect(s.scrollX).toBe(11);
    expect(s.scrollY).toBe(22);

    vi.unstubAllGlobals();
  });

  it("throws on a cross-origin target (never a silent full-page load)", () => {
    const before = history.state;
    expect(() => syncHistoryEntry("https://evil.example.com/x")).toThrow(/cross-origin/i);
    // The throw happens before any history write.
    expect(history.state).toBe(before);
    expect(location.pathname).toBe("/sync-base");
  });

  it("is a no-op with a console warning when called during SSR (no document)", () => {
    const warnSpy = vi.spyOn(console, "warn").mockImplementation(() => {});
    const pushSpy = vi.spyOn(history, "pushState");
    // Only this test exercises the server path, so the module's one-time
    // `syncHistoryEntryOnServerWarned` flag is still false on the first call here.
    vi.stubGlobal("document", undefined);
    try {
      syncHistoryEntry("/sync-base/should-not-run");
      const afterFirst = warnSpy.mock.calls.length;
      // Second call: no-op AND once-only (no additional warning).
      syncHistoryEntry("/sync-base/still-nothing");
      expect(warnSpy.mock.calls.length).toBe(afterFirst);
      expect(afterFirst).toBe(1);
    } finally {
      vi.unstubAllGlobals();
    }
    // No history entry was written on the server path.
    expect(pushSpy).not.toHaveBeenCalled();
    // The warning mirrors navigate()'s shape: an Error named "Warning".
    const warnedWith = warnSpy.mock.calls[0]?.[0] as Error | undefined;
    expect(warnedWith?.name).toBe("Warning");

    warnSpy.mockRestore();
    pushSpy.mockRestore();
  });

  it("push: persists the outgoing entry's live scroll before pushing the new entry", () => {
    syncHistoryEntry("/sync-base/list"); // outgoing entry
    const outgoingIndex = history.state.index;

    // The user scrolled since the last scrollend flush.
    vi.stubGlobal("scrollX", 24);
    vi.stubGlobal("scrollY", 480);

    const replaceSpy = vi.spyOn(history, "replaceState");
    syncHistoryEntry("/sync-base/detail");

    // updateScrollPosition() rewrote the OUTGOING entry's state with the live
    // scroll (a replaceState) before the new entry was pushed.
    expect(replaceSpy).toHaveBeenCalled();
    const replaced = replaceSpy.mock.calls.at(-1)?.[0] as {
      index: number;
      scrollX: number;
      scrollY: number;
    };
    expect(replaced.scrollX).toBe(24);
    expect(replaced.scrollY).toBe(480);
    // It updated the outgoing entry (same index), not a fresh one.
    expect(replaced.index).toBe(outgoingIndex);
    // The freshly pushed entry ALSO carries the current scroll (24, 480) —
    // NOT a hardcoded (0,0) reset. Both entries share the same scroll because
    // this is a same-page push: the page itself never moved. #1398.
    expect(history.state.scrollX).toBe(24);
    expect(history.state.scrollY).toBe(480);

    replaceSpy.mockRestore();
    vi.unstubAllGlobals();
  });

  it("updates originalLocation: a subsequent same-page Back takes the traverse fast path (no fetch)", async () => {
    const fetchMock = fetchPages();

    // Router-managed base so originalLocation === /base.
    await navigate("/base");

    // A photo viewer opens a NEW pathname, then a modal within it — both via
    // syncHistoryEntry, which re-points originalLocation each time.
    syncHistoryEntry("/photos/slug/");
    syncHistoryEntry("/photos/slug/#modal");
    const modalIndex = history.state.index; // finite, stamped by syncHistoryEntry

    fetchMock.mockClear();
    const beforePrep = vi.fn();
    document.addEventListener("zfb:before-preparation", beforePrep);

    // Back to /photos/slug/. originalLocation is /photos/slug/#modal (updated by
    // the last sync push), so samePage(from, to) holds → traverse fast path.
    // Had originalLocation NOT been updated it would still be /base, samePage
    // would be false, and this Back would FETCH.
    dispatchPopstate("/photos/slug/", { index: modalIndex - 1, scrollX: 0, scrollY: 0 });
    await drain();

    document.removeEventListener("zfb:before-preparation", beforePrep);

    expect(fetchMock).not.toHaveBeenCalled();
    expect(beforePrep).not.toHaveBeenCalled();
  });

  it("pathname-changed traverse still fetches normally (not a false fast-path), direction classified 'back'", async () => {
    const fetchMock = fetchPages();

    await navigate("/base");
    const baseIndex = history.state.index;

    // syncHistoryEntry pushes a DIFFERENT pathname (photo viewer) and re-points
    // originalLocation to it — and increments currentHistoryIndex, so the entry
    // carries a finite index that derivePopDirection can use.
    syncHistoryEntry("/gallery/");

    fetchMock.mockClear();
    const dir = captureDirection();

    // Back to /base: samePage(/gallery/, /base) is false → cross-page traverse
    // must fall through to a real fetch, with the direction correctly "back".
    dispatchPopstate("/base", { index: baseIndex, scrollX: 0, scrollY: 0 });
    await drain();

    expect(fetchMock.mock.calls.some((c) => String(c[0]).includes("/base"))).toBe(true);
    expect(dir.get()).toBe("back");
    dir.dispose();
  });

  it("never scrolls or mutates the DOM (push and replace are side-effect free)", () => {
    const scrollToSpy = vi.spyOn(window, "scrollTo");
    document.body.innerHTML = `<main id="marker">original</main>`;
    const bodyBefore = document.body.innerHTML;
    const titleBefore = document.title;

    syncHistoryEntry("/sync-base/quiet-push");
    syncHistoryEntry("/sync-base/quiet-replace", { replace: true });

    // No scroll side effect (no fragment-scroll, no scroll-to-top).
    expect(scrollToSpy).not.toHaveBeenCalled();
    // No DOM mutation: body and title untouched.
    expect(document.body.innerHTML).toBe(bodyBefore);
    expect(document.title).toBe(titleBefore);

    scrollToSpy.mockRestore();
  });

  it("exported SyncHistoryEntryOptions type is usable by consumers", () => {
    // Compile-time proof that the public option type covers { replace, state }.
    const opts: SyncHistoryEntryOptions = { replace: true, state: { modal: "x" } };
    expect(() => syncHistoryEntry("/sync-base/typed", opts)).not.toThrow();
  });
});

// ---------------------------------------------------------------------------
// handleSubmit — form intercept (#1400)
// ---------------------------------------------------------------------------
//
// `handleSubmit` (router.ts ~:1127-1176) had zero behavioral coverage before
// this describe: the only submit-related test was the listener-count
// idempotency check above. These tests dispatch real `submit` events (via
// `form.requestSubmit(submitter)`, which happy-dom builds into a real
// cancelable SubmitEvent with the right `.submitter`) through the
// document-level listener `init()` installs, and observe the resulting
// network call (or its absence) via the mocked global `fetch` — the same
// "dispatch → observe fetch" pattern the rest of this file uses for
// navigate()/onPopState.
describe("handleSubmit — form intercept (#1400)", () => {
  // handleSubmit calls navigate() without awaiting it (fire-and-forget, same
  // shape as onPopState above) — drain one macrotask so the fetch mock has
  // been called by the time we assert. Mirrors the `drain` helper used by the
  // same-page traverse fast-path describe above for the identical shape.
  const drain = () => new Promise<void>((r) => setTimeout(r, 0));

  function createForm(opts: {
    action?: string;
    method?: string;
    fields?: Record<string, string>;
  }): HTMLFormElement {
    const form = document.createElement("form");
    if (opts.action !== undefined) form.setAttribute("action", opts.action);
    if (opts.method !== undefined) form.setAttribute("method", opts.method);
    for (const [name, value] of Object.entries(opts.fields ?? {})) {
      const input = document.createElement("input");
      input.setAttribute("name", name);
      input.setAttribute("value", value);
      form.appendChild(input);
    }
    document.body.appendChild(form);
    return form;
  }

  it.each([
    { action: "/fallback", override: "save?old=1#result", expected: "/base/save?old=1#result" },
    { action: "save?old=1#result", expected: "/base/save?old=1#result" },
    { expected: "/current?existing=1#initial" },
    { action: "", expected: "/current?existing=1#initial" },
    { action: "/fallback", override: "", expected: "/current?existing=1#initial" },
    { action: "http://localhost:3000/absolute?old=1#result", expected: "/absolute?old=1#result" },
  ])(
    "resolves action $action override $override once against the document base",
    async (config) => {
      history.replaceState({}, "", "/current?existing=1#initial");
      const base = document.createElement("base");
      base.href = "/base/";
      document.head.append(base);
      const fetchMock = vi.fn(async (_url: RequestInfo, _init?: RequestInit) =>
        htmlResponse(pageHtml("Results", "done")),
      );
      vi.stubGlobal("fetch", fetchMock);
      const form = createForm({ action: config.action, method: "post", fields: { q: "value" } });
      for (const name of ["action", "ownerDocument", "baseURI"]) {
        Object.defineProperty(form, name, {
          value: document.createElement("input"),
          configurable: true,
        });
      }
      const button = document.createElement("button");
      if (config.override !== undefined) button.setAttribute("formaction", config.override);
      form.append(button);
      form.dispatchEvent(
        new SubmitEvent("submit", { bubbles: true, cancelable: true, submitter: button }),
      );
      await drain();
      expect(fetchMock).toHaveBeenCalledOnce();
      const [url, init] = fetchMock.mock.calls[0]!;
      const expected = new URL(config.expected, location.origin);
      expect(String(url)).toBe(expected.href);
      expect(init?.method).toBe("POST");
      expect((init!.body as FormData).get("q")).toBe("value");
    },
  );

  it.each(["post", "get"])(
    "leaves a %s submit native once the page has fallback none without view transitions",
    async (method) => {
      expect(supportsViewTransitions).toBe(false);
      const fallbackMeta = document.createElement("meta");
      fallbackMeta.setAttribute("name", "zfb-view-transitions-fallback");
      fallbackMeta.setAttribute("content", "none");
      document.head.appendChild(fallbackMeta);
      const fetchMock = vi.fn();
      vi.stubGlobal("fetch", fetchMock);
      const { assigned, replaced } = captureLoads();

      const form = createForm({ action: "/submit-target", method, fields: { k: "v" } });
      const submit = new SubmitEvent("submit", { bubbles: true, cancelable: true });
      form.dispatchEvent(submit);
      await drain();

      expect(submit.defaultPrevented).toBe(false);
      expect(fetchMock).not.toHaveBeenCalled();
      expect(assigned).toEqual([]);
      expect(replaced).toEqual([]);
    },
  );

  // #4612: a form submit listener runs before the router's document listener.
  // An invalidated submitter is declined before FormData and preventDefault();
  // a restored one is judged by its current state and still routed.
  it.each([
    { mutation: "removed", routed: false },
    { mutation: "moved to another form", routed: false },
    { mutation: "retyped to button", routed: false },
    { mutation: "removed and reinserted", routed: true },
    { mutation: "retyped and restored", routed: true },
    { mutation: "disabled", routed: true },
  ])("submitter $mutation in a form submit listener: routed=$routed", async (config) => {
    const fetchMock = vi.fn(async (_url: RequestInfo, _init?: RequestInit) =>
      htmlResponse(pageHtml("Results", "done")),
    );
    vi.stubGlobal("fetch", fetchMock);
    const form = createForm({ action: "/results", fields: { q: "value" } });
    const other = createForm({ action: "/other" });
    const button = document.createElement("button");
    button.setAttribute("name", "go");
    button.setAttribute("value", "search");
    form.append(button);
    form.addEventListener("submit", () => {
      if (config.mutation === "removed") button.remove();
      if (config.mutation === "moved to another form") other.append(button);
      if (config.mutation === "retyped to button") button.setAttribute("type", "button");
      if (config.mutation === "removed and reinserted") {
        button.remove();
        form.append(button);
      }
      if (config.mutation === "retyped and restored") {
        button.setAttribute("type", "button");
        button.removeAttribute("type");
      }
      if (config.mutation === "disabled") button.disabled = true;
    });
    let defaultPrevented: boolean | null = null;
    window.addEventListener("submit", (ev) => (defaultPrevented = ev.defaultPrevented), {
      once: true,
    });
    form.dispatchEvent(
      new SubmitEvent("submit", { bubbles: true, cancelable: true, submitter: button }),
    );
    expect(defaultPrevented).toBe(config.routed);
    await drain();
    expect(fetchMock).toHaveBeenCalledTimes(config.routed ? 1 : 0);
  });

  // #4617: native submission targets the form's current node document, so a
  // form moved into another document is declined without preventDefault() at
  // both checkpoints (before and after the router's own FormData).
  describe("form moved into another document", () => {
    // happy-dom 15 never updates a node's document on a cross-document insert
    // (and adoptNode only defines an own property), so model the browser's node
    // document on the Node.prototype getter the router reads. Keyed by
    // isSameNode: happy-dom dispatches with a form's raw target, not its Proxy.
    let nodeDocuments: [Node, Document][] = [];
    const nativeOwnerDocument = Object.getOwnPropertyDescriptor(Node.prototype, "ownerDocument")!;
    beforeEach(() => {
      Object.defineProperty(Node.prototype, "ownerDocument", {
        ...nativeOwnerDocument,
        get(this: Node) {
          const entry = nodeDocuments.find(([node]) => node.isSameNode(this));
          return entry ? entry[1] : nativeOwnerDocument.get!.call(this);
        },
      });
    });
    afterEach(() => {
      Object.defineProperty(Node.prototype, "ownerDocument", nativeOwnerDocument);
      nodeDocuments = [];
    });
    function moveTo(other: Document, form: HTMLFormElement): void {
      other.body.append(form);
      nodeDocuments.push([form, other]);
    }

    // A target-phase form listener runs before the router's document listener,
    // whose place in the dispatch path was fixed when the event started.
    function submitMovedBy(move: (form: HTMLFormElement) => void): {
      form: HTMLFormElement;
      event: SubmitEvent;
      routerSaw: () => boolean;
    } {
      const form = createForm({ action: "/results", method: "post", fields: { q: "value" } });
      form.addEventListener("submit", () => move(form), { once: true });
      let reached = false;
      document.addEventListener("submit", () => (reached = true), { once: true });
      const event = new SubmitEvent("submit", { bubbles: true, cancelable: true });
      form.dispatchEvent(event);
      return { form, event, routerSaw: () => reached };
    }

    it("declines before FormData when a submit listener moved the form", async () => {
      const fetchMock = vi.fn();
      vi.stubGlobal("fetch", fetchMock);
      const formDataSpy = vi.spyOn(globalThis, "FormData");
      const other = document.implementation.createHTMLDocument("other");
      const { form, event, routerSaw } = submitMovedBy((form) => moveTo(other, form));
      await drain();
      expect(routerSaw()).toBe(true);
      expect(form.isConnected).toBe(true);
      expect(event.defaultPrevented).toBe(false);
      expect(formDataSpy).not.toHaveBeenCalled();
      expect(fetchMock).not.toHaveBeenCalled();
      formDataSpy.mockRestore();
    });

    it("declines after FormData when entry-list construction moved the form", async () => {
      const fetchMock = vi.fn();
      vi.stubGlobal("fetch", fetchMock);
      const other = document.implementation.createHTMLDocument("other");
      const form = createForm({ action: "/results", method: "post", fields: { q: "value" } });
      const Original = FormData;
      let constructed = 0;
      // Stands in for a formdata listener: happy-dom fires no formdata event.
      // Moves the form's Proxy; the router holds the raw event target.
      vi.stubGlobal(
        "FormData",
        class extends Original {
          constructor(target?: HTMLFormElement, submitter?: HTMLElement | null) {
            super(target, submitter);
            constructed += 1;
            moveTo(other, form);
          }
        },
      );
      const event = new SubmitEvent("submit", { bubbles: true, cancelable: true });
      form.dispatchEvent(event);
      await drain();
      expect(constructed).toBe(1);
      expect(form.isConnected).toBe(true);
      expect(event.defaultPrevented).toBe(false);
      expect(fetchMock).not.toHaveBeenCalled();
    });

    it("declines a moved form whose ownerDocument control claims this document", async () => {
      const fetchMock = vi.fn();
      vi.stubGlobal("fetch", fetchMock);
      const formDataSpy = vi.spyOn(globalThis, "FormData");
      const other = document.implementation.createHTMLDocument("other");
      const { form, event, routerSaw } = submitMovedBy((form) => {
        moveTo(other, form);
        Object.defineProperty(form, "ownerDocument", { value: document, configurable: true });
      });
      await drain();
      expect(routerSaw()).toBe(true);
      expect(form.ownerDocument).toBe(document);
      expect(event.defaultPrevented).toBe(false);
      expect(formDataSpy).not.toHaveBeenCalled();
      expect(fetchMock).not.toHaveBeenCalled();
      formDataSpy.mockRestore();
    });

    it("routes an in-document form whose ownerDocument control claims another document", async () => {
      const fetchMock = vi.fn(async (_url: RequestInfo, _init?: RequestInit) =>
        htmlResponse(pageHtml("Results", "done")),
      );
      vi.stubGlobal("fetch", fetchMock);
      const other = document.implementation.createHTMLDocument("other");
      const form = createForm({ action: "/results", method: "post", fields: { q: "value" } });
      Object.defineProperty(form, "ownerDocument", { value: other, configurable: true });
      const event = new SubmitEvent("submit", { bubbles: true, cancelable: true });
      form.dispatchEvent(event);
      expect(event.defaultPrevented).toBe(true);
      await drain();
      expect(fetchMock).toHaveBeenCalledOnce();
      expect((fetchMock.mock.calls[0]![1]!.body as FormData).get("q")).toBe("value");
    });

    it("routes a form moved into another document and back before submission", async () => {
      const fetchMock = vi.fn(async (_url: RequestInfo, _init?: RequestInit) =>
        htmlResponse(pageHtml("Results", "done")),
      );
      vi.stubGlobal("fetch", fetchMock);
      const other = document.implementation.createHTMLDocument("other");
      const { event } = submitMovedBy((form) => {
        moveTo(other, form);
        document.body.append(form);
        nodeDocuments = [];
      });
      expect(event.defaultPrevented).toBe(true);
      await drain();
      expect(fetchMock).toHaveBeenCalledOnce();
    });
  });

  it("routes a plain Event('submit') that carries no submitter property", async () => {
    const fetchMock = vi.fn(async (_url: RequestInfo, _init?: RequestInit) =>
      htmlResponse(pageHtml("Results", "done")),
    );
    vi.stubGlobal("fetch", fetchMock);
    const form = createForm({ action: "/results", fields: { q: "value" } });
    const event = new Event("submit", { bubbles: true, cancelable: true });
    form.dispatchEvent(event);
    expect(event.defaultPrevented).toBe(true);
    await drain();
    expect(fetchMock).toHaveBeenCalledOnce();
    expect(new URL(String(fetchMock.mock.calls[0]![0])).search).toBe("?q=value");
  });

  it("declines a SubmitEvent whose submitter is a different form, without throwing", async () => {
    const fetchMock = vi.fn();
    vi.stubGlobal("fetch", fetchMock);
    const form = createForm({ action: "/results", fields: { q: "value" } });
    const other = createForm({ action: "/other" });
    const event = new SubmitEvent("submit", { bubbles: true, cancelable: true, submitter: other });
    expect(() => form.dispatchEvent(event)).not.toThrow();
    expect(event.defaultPrevented).toBe(false);
    await drain();
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it("leaves a relative override under a cross-origin base to the browser", async () => {
    const base = document.createElement("base");
    base.href = "https://other.example/base/";
    document.head.append(base);
    const fetchMock = vi.fn();
    vi.stubGlobal("fetch", fetchMock);
    const form = createForm({ action: "/fallback" });
    const button = document.createElement("button");
    button.setAttribute("formaction", "save");
    form.append(button);
    const event = new SubmitEvent("submit", { bubbles: true, cancelable: true, submitter: button });
    form.dispatchEvent(event);
    expect(event.defaultPrevented).toBe(false);
    await drain();
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it.each([
    [undefined, undefined, undefined, true],
    ["_self", undefined, undefined, true],
    ["_SeLf", undefined, undefined, true],
    ["_blank", undefined, undefined, false],
    ["_BLANK", undefined, undefined, false],
    ["results", undefined, undefined, false],
    ["_parent", undefined, undefined, false],
    ["_top", undefined, undefined, false],
    ["_blank", "_self", undefined, true],
    ["_self", "_blank", undefined, false],
    ["_blank", "", "_blank", false],
    [undefined, undefined, "_blank", false],
    ["", undefined, "_blank", false],
    [undefined, "", "_blank", false],
    ["_blank", "", undefined, true],
    [undefined, undefined, "_SELF", true],
    [undefined, undefined, "", true],
    [undefined, undefined, "results", false],
  ])(
    "target=%s submitter=%s base=%s intercept=%s",
    async (target, override, baseTarget, intercept) => {
      const fetchMock = vi.fn(async () => htmlResponse(pageHtml("Results", "done")));
      vi.stubGlobal("fetch", fetchMock);
      const form = createForm({ action: "/target-intent", fields: { q: "value" } });
      if (target !== undefined) form.setAttribute("target", target);
      const button = document.createElement("button");
      if (override !== undefined) button.setAttribute("formtarget", override);
      form.append(button);
      if (baseTarget !== undefined) {
        const base = document.createElement("base");
        base.setAttribute("target", baseTarget);
        document.head.append(base);
      }
      const formDataSpy = vi.spyOn(globalThis, "FormData");
      const event = new SubmitEvent("submit", {
        bubbles: true,
        cancelable: true,
        submitter: button,
      });
      form.dispatchEvent(event);
      const formDataCalls = formDataSpy.mock.calls.length;
      formDataSpy.mockRestore();
      expect(event.defaultPrevented).toBe(intercept);
      if (!intercept) expect(formDataCalls).toBe(0);
      await drain();
      expect(fetchMock).toHaveBeenCalledTimes(intercept ? 1 : 0);
    },
  );

  it.each([
    ["post", "GET", "get"],
    ["post", "gEt", "get"],
    ["get", "POST", "post"],
    ["get", "pOsT", "post"],
    ["post", "DIALOG", "dialog"],
    ["post", "dIaLoG", "dialog"],
    ["post", "invalid", "get"],
    ["post", "", "get"],
    ["post", " post ", "get"],
    ["POST", undefined, "post"],
    ["invalid", undefined, "get"],
    ["", undefined, "get"],
  ])("method=%s override=%s resolves to %s", async (method, override, expected) => {
    const fetchMock = vi.fn(async (_url: RequestInfo, _init?: RequestInit) =>
      htmlResponse(pageHtml("Results", "done")),
    );
    vi.stubGlobal("fetch", fetchMock);
    const form = createForm({ action: "/method-intent", method, fields: { q: "value" } });
    // Named controls can shadow these properties in browsers.
    Object.defineProperty(form, "method", {
      value: document.createElement("input"),
      configurable: true,
    });
    Object.defineProperty(form, "action", {
      value: document.createElement("input"),
      configurable: true,
    });
    const button = document.createElement("button");
    if (override !== undefined) button.setAttribute("formmethod", override);
    form.append(button);
    const event = new SubmitEvent("submit", { bubbles: true, cancelable: true, submitter: button });
    form.dispatchEvent(event);
    expect(event.defaultPrevented).toBe(expected !== "dialog");
    await drain();
    if (expected === "dialog") {
      expect(fetchMock).not.toHaveBeenCalled();
    } else {
      expect(fetchMock).toHaveBeenCalledOnce();
      const [url, init] = fetchMock.mock.calls[0]!;
      expect(init?.method).toBe(expected === "post" ? "POST" : undefined);
      if (expected === "get") expect(new URL(String(url)).searchParams.get("q")).toBe("value");
      else expect((init!.body as FormData).get("q")).toBe("value");
    }
  });

  it("GET: serializes form fields into the URL's query string via URLSearchParams", async () => {
    const fetchMock = vi.fn(async (_url: RequestInfo, _init?: RequestInit) =>
      htmlResponse(pageHtml("Results", "results content")),
    );
    vi.stubGlobal("fetch", fetchMock);

    const form = createForm({
      action: "/search-target",
      method: "get",
      fields: { q: "hello world", page: "2" },
    });
    form.requestSubmit();
    await drain();

    expect(fetchMock).toHaveBeenCalledOnce();
    const [calledUrl, calledInit] = fetchMock.mock.calls[0]!;
    const url = new URL(String(calledUrl));
    expect(url.pathname).toBe("/search-target");
    expect(url.searchParams.get("q")).toBe("hello world");
    expect(url.searchParams.get("page")).toBe("2");
    // GET never sets a body or an explicit method — fetchHTML's init object
    // only gains `method`/`body` when handleSubmit resolves to POST.
    expect(calledInit?.method).toBeUndefined();
    expect(calledInit?.body).toBeUndefined();
    expect(document.querySelector("main")?.textContent).toBe("results content");
  });

  it("POST: passes a FormData body to fetch (no query-string rewrite)", async () => {
    const fetchMock = vi.fn(async (_url: RequestInfo, _init?: RequestInit) =>
      htmlResponse(pageHtml("Submitted", "posted content")),
    );
    vi.stubGlobal("fetch", fetchMock);

    const form = createForm({ action: "/submit-target", method: "post", fields: { k: "v" } });
    form.requestSubmit();
    await drain();

    expect(fetchMock).toHaveBeenCalledOnce();
    const [calledUrl, calledInit] = fetchMock.mock.calls[0]!;
    const url = new URL(String(calledUrl));
    expect(url.pathname).toBe("/submit-target");
    expect(url.search).toBe(""); // untouched — the GET query-rewrite branch never runs
    expect(calledInit?.method).toBe("POST");
    expect(calledInit?.body).toBeInstanceOf(FormData);
    expect((calledInit!.body as FormData).get("k")).toBe("v");
    expect(document.querySelector("main")?.textContent).toBe("posted content");
  });

  it("a submitter's formaction/formmethod attributes override the form's own action/method", async () => {
    const fetchMock = vi.fn(async (_url: RequestInfo, _init?: RequestInit) =>
      htmlResponse(pageHtml("Overridden", "override content")),
    );
    vi.stubGlobal("fetch", fetchMock);

    // The form itself is POST to /form-default; the submitter overrides both
    // to a GET at a different URL.
    const form = createForm({ action: "/form-default", method: "post", fields: { q: "x" } });
    const submitter = document.createElement("button");
    submitter.setAttribute("type", "submit");
    submitter.setAttribute("formaction", "/override-target");
    submitter.setAttribute("formmethod", "get");
    form.appendChild(submitter);

    form.requestSubmit(submitter);
    await drain();

    expect(fetchMock).toHaveBeenCalledOnce();
    const [calledUrl, calledInit] = fetchMock.mock.calls[0]!;
    const url = new URL(String(calledUrl));
    // formaction won over the form's own action ...
    expect(url.pathname).toBe("/override-target");
    // ... and formmethod's "get" won over the form's own "post", so the field
    // was serialized into the query string rather than sent as a body.
    expect(url.searchParams.get("q")).toBe("x");
    expect(calledInit?.method).toBeUndefined();
    expect(calledInit?.body).toBeUndefined();
  });

  it("does not parse a malformed action for a dialog submission", async () => {
    const fetchMock = vi.fn();
    vi.stubGlobal("fetch", fetchMock);
    const form = createForm({ action: "http://[", method: "dialog" });
    const button = document.createElement("button");
    button.setAttribute("formaction", "http://[");
    form.append(button);
    const event = new SubmitEvent("submit", { bubbles: true, cancelable: true, submitter: button });
    expect(() => form.dispatchEvent(event)).not.toThrow();
    expect(event.defaultPrevented).toBe(false);
    await drain();
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it('method="dialog" is not intercepted — the SPA transition is skipped', async () => {
    const fetchMock = vi.fn(async () => htmlResponse(pageHtml("Should not load", "n/a")));
    vi.stubGlobal("fetch", fetchMock);

    const form = createForm({ action: "/dialog-target", method: "dialog", fields: { x: "1" } });
    form.requestSubmit();
    await drain();

    expect(fetchMock).not.toHaveBeenCalled();
  });

  it("a modifier-key click on the submit button lets the browser handle the submit natively", async () => {
    const fetchMock = vi.fn(async () => htmlResponse(pageHtml("Should not load", "n/a")));
    vi.stubGlobal("fetch", fetchMock);

    const form = createForm({ action: "/should-not-navigate", method: "get", fields: { x: "1" } });
    const submitter = document.createElement("button");
    submitter.setAttribute("type", "submit");
    form.appendChild(submitter);

    // Dispatching a "click" on a type=submit button is enough on its own:
    // happy-dom's HTMLButtonElement (mirroring real browser activation
    // behavior) triggers `form.requestSubmit(this)` itself once the click
    // isn't defaultPrevented — so this one dispatch reproduces the real
    // sequence (click on document, THEN the resulting submit) without an
    // extra manual requestSubmit() call, which would fire a second,
    // unflagged submit and defeat the test. handleClick flags the clicked
    // element during the click's bubble phase (synchronously before the
    // button's own post-click activation fires requestSubmit), so
    // handleSubmit sees the flagged submitter and steps aside for the
    // browser's native new-tab handling.
    submitter.dispatchEvent(
      new MouseEvent("click", { bubbles: true, cancelable: true, ctrlKey: true, button: 0 }),
    );
    await drain();

    expect(fetchMock).not.toHaveBeenCalled();
  });

  it.each(["span", "svg", "external"])(
    "a modified %s descendant activation stays native and is consumed once",
    async (kind) => {
      const fetchMock = vi.fn(async () => htmlResponse(pageHtml("Later", "ordinary")));
      vi.stubGlobal("fetch", fetchMock);
      const form = createForm({ action: "/later", method: "get", fields: { x: "1" } });
      const button = document.createElement("button");
      button.type = "button";
      if (kind === "external") {
        form.id = "modifier-owner";
        button.setAttribute("form", form.id);
        document.body.append(button);
      } else form.append(button);
      const child =
        kind === "svg"
          ? document.createElementNS("http://www.w3.org/2000/svg", "svg")
          : document.createElement("span");
      button.append(child);
      child.dispatchEvent(
        new MouseEvent("click", {
          bubbles: true,
          composed: true,
          cancelable: true,
          ctrlKey: true,
        }),
      );
      expect(fetchMock).not.toHaveBeenCalled();
      // This supplementary DOM test isolates matching after click dispatch;
      // trusted submit-button activation is covered by the browser oracle.
      button.type = "submit";
      const first = new SubmitEvent("submit", {
        bubbles: true,
        cancelable: true,
        submitter: button,
      });
      form.dispatchEvent(first);
      expect(first.defaultPrevented).toBe(false);
      expect(fetchMock).not.toHaveBeenCalled();
      form.requestSubmit(button);
      await drain();
      expect(fetchMock).toHaveBeenCalledTimes(1);
    },
  );

  it("a modified click canceled after the document listener cannot suppress requestSubmit", async () => {
    const fetchMock = vi.fn(async () => htmlResponse(pageHtml("Later", "ordinary")));
    vi.stubGlobal("fetch", fetchMock);
    const form = createForm({ action: "/later", method: "get" });
    const button = document.createElement("button");
    form.append(button);
    window.addEventListener("click", (event) => event.preventDefault(), { once: true });
    button.dispatchEvent(
      new MouseEvent("click", { bubbles: true, cancelable: true, ctrlKey: true }),
    );
    form.requestSubmit(button);
    await drain();
    expect(fetchMock).toHaveBeenCalledTimes(1);
  });

  it("a blocked modified activation expires before a later requestSubmit without a click", async () => {
    const fetchMock = vi.fn(async () => htmlResponse(pageHtml("Later", "ordinary")));
    vi.stubGlobal("fetch", fetchMock);
    const form = createForm({ action: "/later", method: "get" });
    const button = document.createElement("button");
    form.append(button);
    button.addEventListener("click", (event) => event.preventDefault(), { once: true });
    button.dispatchEvent(
      new MouseEvent("click", { bubbles: true, cancelable: true, metaKey: true }),
    );
    await new Promise((resolve) => setTimeout(resolve, 0));
    form.requestSubmit(button);
    await drain();
    expect(fetchMock).toHaveBeenCalledTimes(1);
  });

  // --- Bonus: the remaining branches of handleSubmit's single early-return
  // guard (not explicitly listed in #1400, but free to cover from the same
  // harness since they sit in the identical `if` as the dialog-method skip).
  it("bonus: data-zfb-reload on the form skips the SPA intercept", async () => {
    const fetchMock = vi.fn(async () => htmlResponse(pageHtml("Should not load", "n/a")));
    vi.stubGlobal("fetch", fetchMock);

    const form = createForm({ action: "/reload-target", method: "get", fields: { x: "1" } });
    form.dataset["zfbReload"] = "";
    form.requestSubmit();
    await drain();

    expect(fetchMock).not.toHaveBeenCalled();
  });

  it("bonus: an earlier submit listener calling preventDefault() also skips the SPA intercept", async () => {
    const fetchMock = vi.fn(async () => htmlResponse(pageHtml("Should not load", "n/a")));
    vi.stubGlobal("fetch", fetchMock);

    const form = createForm({ action: "/prevented-target", method: "get", fields: { x: "1" } });
    // A target-phase listener runs before document's bubble-phase handleSubmit.
    form.addEventListener("submit", (e) => e.preventDefault());
    form.requestSubmit();
    await drain();

    expect(fetchMock).not.toHaveBeenCalled();
  });

  it("bonus: a cross-origin form action skips the SPA intercept", async () => {
    const fetchMock = vi.fn(async () => htmlResponse(pageHtml("Should not load", "n/a")));
    vi.stubGlobal("fetch", fetchMock);

    const form = createForm({
      action: "https://external.example.com/target",
      method: "get",
      fields: { x: "1" },
    });
    form.requestSubmit();
    await drain();

    expect(fetchMock).not.toHaveBeenCalled();
  });

  // Real named-property shadowing (including getAttribute, which happy-dom's own
  // submit path calls) is covered in Chromium by
  // tests/router-chromium/form-metadata.chromium.spec.mjs; these pin the branch logic.
  function shadow(form: HTMLFormElement, names: string[]): void {
    for (const name of names) {
      Object.defineProperty(form, name, {
        value: document.createElement("input"),
        configurable: true,
      });
    }
  }

  it("routes a form whose tagName, dataset and attributes are shadowed", async () => {
    const fetchMock = vi.fn(async (_url: RequestInfo, _init?: RequestInit) =>
      htmlResponse(pageHtml("Results", "done")),
    );
    vi.stubGlobal("fetch", fetchMock);
    const form = createForm({ action: "/shadowed", method: "post", fields: { q: "value" } });
    form.setAttribute("target", "_self");
    shadow(form, ["tagName", "dataset", "attributes"]);
    form.requestSubmit();
    await drain();

    expect(fetchMock).toHaveBeenCalledOnce();
    const [url, init] = fetchMock.mock.calls[0]!;
    expect(new URL(String(url)).pathname).toBe("/shadowed");
    expect(init?.method).toBe("POST");
    expect((init!.body as FormData).get("q")).toBe("value");
  });

  it("honors data-zfb-reload when dataset is shadowed", async () => {
    const fetchMock = vi.fn();
    vi.stubGlobal("fetch", fetchMock);
    const form = createForm({ action: "/reload-target", method: "get", fields: { x: "1" } });
    form.setAttribute("data-zfb-reload", "");
    shadow(form, ["dataset"]);
    const event = new SubmitEvent("submit", { bubbles: true, cancelable: true });
    form.dispatchEvent(event);
    await drain();

    expect(fetchMock).not.toHaveBeenCalled();
    expect(event.defaultPrevented).toBe(false);
  });

  it("ignores a submit event whose target is not a form", async () => {
    const fetchMock = vi.fn();
    vi.stubGlobal("fetch", fetchMock);
    // happy-dom swallows listener errors, so prove the early return directly.
    const formDataMock = vi.fn();
    vi.stubGlobal("FormData", formDataMock);
    const div = document.createElement("div");
    Object.defineProperty(div, "tagName", { value: "FORM", configurable: true });
    document.body.append(div);
    const event = new SubmitEvent("submit", { bubbles: true, cancelable: true });
    div.dispatchEvent(event);
    await drain();

    expect(formDataMock).not.toHaveBeenCalled();
    expect(fetchMock).not.toHaveBeenCalled();
    expect(event.defaultPrevented).toBe(false);
  });
});

// ---------------------------------------------------------------------------
// transition() defaultLoader — form body consumption (#1400, router.ts ~:628-653)
// ---------------------------------------------------------------------------
//
// defaultLoader is not exported — it is a closure inside transition() — so
// these tests reach it the way the rest of this file reaches internal loader
// behavior: call the exported navigate() directly with `options.formData` set
// and observe the RequestInit handed to the mocked global fetch.
describe("transition() defaultLoader — form body consumption (#1400)", () => {
  it("reads enctype from the real HTML attribute — not a shadowed .enctype property", async () => {
    const fetchMock = vi.fn(async (_url: RequestInfo, _init?: RequestInit) =>
      htmlResponse(pageHtml("Posted", "posted content")),
    );
    vi.stubGlobal("fetch", fetchMock);

    const form = document.createElement("form");
    form.setAttribute("method", "post");
    form.setAttribute("enctype", "application/x-www-form-urlencoded");
    document.body.appendChild(form);

    // happy-dom's HTMLFormElement proxy always resolves `.enctype` to its own
    // IDL getter (it doesn't implement the real-browser [OverrideBuiltins]
    // quirk that lets a same-named `<input name="enctype">` control shadow
    // the property) — so we monkeypatch an own property directly to simulate
    // that shadow. defaultLoader reads the enctype content attribute through
    // the prototype NamedNodeMap rather than `form.enctype`, so a shadowed
    // property like this cannot fool it; this proves that.
    Object.defineProperty(form, "enctype", {
      configurable: true,
      value: "multipart/form-data",
    });
    expect(form.enctype).toBe("multipart/form-data"); // the shadow is in effect

    const formData = new FormData();
    formData.append("k", "v");

    await navigate("/submit-target", { formData, sourceElement: form });

    expect(fetchMock).toHaveBeenCalledOnce();
    const [, init] = fetchMock.mock.calls[0]!;
    expect(init?.body).toBeInstanceOf(URLSearchParams);
    expect((init!.body as URLSearchParams).get("k")).toBe("v");
  });

  it("keeps the raw FormData body when no enctype attribute is present (Astro-compat default)", async () => {
    const fetchMock = vi.fn(async (_url: RequestInfo, _init?: RequestInit) =>
      htmlResponse(pageHtml("Posted", "posted content")),
    );
    vi.stubGlobal("fetch", fetchMock);

    const form = document.createElement("form");
    form.setAttribute("method", "post");
    document.body.appendChild(form);

    const formData = new FormData();
    formData.append("k", "v");

    await navigate("/submit-target", { formData, sourceElement: form });

    expect(fetchMock).toHaveBeenCalledOnce();
    const [, init] = fetchMock.mock.calls[0]!;
    // Untouched — only an EXPLICIT url-encoded enctype triggers the
    // URLSearchParams conversion; a default/absent enctype (and any other
    // enctype, e.g. multipart/form-data) leaves the raw FormData in place.
    expect(init?.body).toBe(formData);
  });

  it("resolves the form via a submitter's `.form` reference, not just a direct form sourceElement", async () => {
    const fetchMock = vi.fn(async (_url: RequestInfo, _init?: RequestInit) =>
      htmlResponse(pageHtml("Posted", "posted content")),
    );
    vi.stubGlobal("fetch", fetchMock);

    const form = document.createElement("form");
    form.setAttribute("method", "post");
    form.setAttribute("enctype", "application/x-www-form-urlencoded");
    const submitter = document.createElement("button");
    submitter.setAttribute("type", "submit");
    form.appendChild(submitter);
    document.body.appendChild(form);

    const formData = new FormData();
    formData.append("k", "v");

    // handleSubmit passes `submitter ?? form` as sourceElement. This drives
    // defaultLoader's form-owner resolution rather than a direct form source.
    await navigate("/submit-target", { formData, sourceElement: submitter });

    expect(fetchMock).toHaveBeenCalledOnce();
    const [, init] = fetchMock.mock.calls[0]!;
    expect(init?.body).toBeInstanceOf(URLSearchParams);
  });

  it.each(["select", "textarea"] as const)(
    "reads the owner enctype from a %s source",
    async (tag) => {
      const fetchMock = vi.fn(async (_url: RequestInfo, _init?: RequestInit) =>
        htmlResponse(pageHtml("Posted", "posted content")),
      );
      vi.stubGlobal("fetch", fetchMock);
      const form = document.createElement("form");
      form.setAttribute("method", "post");
      form.setAttribute("enctype", "application/x-www-form-urlencoded");
      const control = document.createElement(tag);
      form.append(control);
      document.body.append(form);
      const formData = new FormData();
      formData.append("k", "v");

      await navigate("/submit-target", { formData, sourceElement: control });

      expect(fetchMock.mock.calls[0]?.[1]?.body).toBeInstanceOf(URLSearchParams);
    },
  );

  it("uses the ancestor form when the source has no form-owner API", async () => {
    const fetchMock = vi.fn(async (_url: RequestInfo, _init?: RequestInit) =>
      htmlResponse(pageHtml("Posted", "posted content")),
    );
    vi.stubGlobal("fetch", fetchMock);
    const form = document.createElement("form");
    form.setAttribute("method", "post");
    form.setAttribute("enctype", "application/x-www-form-urlencoded");
    const source = document.createElement("div");
    form.append(source);
    document.body.append(form);
    const formData = new FormData();
    formData.append("k", "v");

    await navigate("/submit-target", { formData, sourceElement: source });

    expect(fetchMock.mock.calls[0]?.[1]?.body).toBeInstanceOf(URLSearchParams);
  });

  it("keeps FormData when a non-associated source has no ancestor form", async () => {
    const fetchMock = vi.fn(async (_url: RequestInfo, _init?: RequestInit) =>
      htmlResponse(pageHtml("Posted", "posted content")),
    );
    vi.stubGlobal("fetch", fetchMock);
    const source = document.createElement("div");
    document.body.append(source);
    const formData = new FormData();
    formData.append("k", "v");

    await navigate("/submit-target", { formData, sourceElement: source });

    expect(fetchMock.mock.calls[0]?.[1]?.body).toBe(formData);
  });
});

describe("effective HTML hyperlink targets", () => {
  for (const tag of ["a", "area"] as const) {
    it.each([
      [undefined, "_blank", false],
      [undefined, "results", false],
      ["_self", "_blank", true],
      ["_SeLf", "_blank", true],
      ["", "_blank", false],
      [undefined, "", true],
    ])(`${tag} target=%s base=%s intercept=%s`, async (target, baseTarget, intercept) => {
      const base = document.createElement("base");
      base.setAttribute("target", baseTarget!);
      document.head.append(base);
      const second = document.createElement("base");
      second.target = "_blank";
      document.head.append(second);
      const link = document.createElement(tag);
      link.href = "/link-intent";
      if (target !== undefined) link.setAttribute("target", target);
      document.body.append(link);
      const fetchMock = vi.fn(async () => htmlResponse(pageHtml("Results", "done")));
      vi.stubGlobal("fetch", fetchMock);
      const event = new MouseEvent("click", { bubbles: true, cancelable: true });
      link.dispatchEvent(event);
      expect(event.defaultPrevented).toBe(intercept);
      await new Promise<void>((resolve) => setTimeout(resolve, 0));
      expect(fetchMock).toHaveBeenCalledTimes(intercept ? 1 : 0);
    });
  }
});

describe("form encoding selection", () => {
  const drain = () => new Promise<void>((r) => setTimeout(r, 0));

  function dispatchEncoding(opts: {
    enctype?: string;
    formenctype?: string;
    method?: string;
    submitter?: "button" | "input" | "external" | "none";
  }): { event: SubmitEvent; fetchMock: ReturnType<typeof vi.fn> } {
    const fetchMock = vi.fn(async () => htmlResponse(pageHtml("Posted", "posted")));
    vi.stubGlobal("fetch", fetchMock);
    const form = document.createElement("form");
    form.setAttribute("method", opts.method ?? "post");
    form.setAttribute("action", "/encoding-target");
    if (opts.enctype !== undefined) form.setAttribute("enctype", opts.enctype);
    const field = document.createElement("input");
    field.setAttribute("name", "q");
    field.setAttribute("value", "value");
    form.append(field);
    document.body.append(form);

    let submitter: HTMLElement | null = null;
    if (opts.submitter !== "none") {
      if (opts.submitter === "input") {
        const control = document.createElement("input");
        control.type = "submit";
        control.name = "go";
        control.value = "send";
        submitter = control;
      } else {
        const control = document.createElement("button");
        control.type = "submit";
        control.name = "go";
        control.value = "send";
        submitter = control;
      }
      if (opts.formenctype !== undefined) submitter.setAttribute("formenctype", opts.formenctype);
      if (opts.submitter === "external") {
        form.id = "encoding-form";
        submitter.setAttribute("form", form.id);
        document.body.append(submitter);
      } else {
        form.append(submitter);
      }
    }

    const event = new SubmitEvent("submit", {
      bubbles: true,
      cancelable: true,
      ...(submitter ? { submitter } : {}),
    });
    form.dispatchEvent(event);
    return { event, fetchMock };
  }

  async function bodyOf(
    opts: Parameters<typeof dispatchEncoding>[0],
  ): Promise<BodyInit | null | undefined> {
    const { event, fetchMock } = dispatchEncoding(opts);
    expect(event.defaultPrevented).toBe(true);
    await drain();
    expect(fetchMock).toHaveBeenCalledOnce();
    return fetchMock.mock.calls[0]?.[1]?.body;
  }

  it("lets an explicit submitter formenctype override the form in both directions", async () => {
    await expect(
      bodyOf({ enctype: "multipart/form-data", formenctype: "application/x-www-form-urlencoded" }),
    ).resolves.toBeInstanceOf(URLSearchParams);
    document.body.replaceChildren();
    await expect(
      bodyOf({ enctype: "application/x-www-form-urlencoded", formenctype: "multipart/form-data" }),
    ).resolves.toBeInstanceOf(FormData);
  });

  it.each([
    ["", undefined, URLSearchParams],
    ["bogus", undefined, URLSearchParams],
    ["Multipart/Form-Data", undefined, FormData],
    ["APPLICATION/X-WWW-FORM-URLENCODED", undefined, URLSearchParams],
    [" multipart/form-data", undefined, URLSearchParams],
    ["multipart/form-data ", undefined, URLSearchParams],
    ["multipart/form-data", "", URLSearchParams],
    ["multipart/form-data", "nope", URLSearchParams],
    ["application/x-www-form-urlencoded", " multipart/form-data", URLSearchParams],
    ["text/plain", "application/x-www-form-urlencoded", URLSearchParams],
  ] as const)(
    "form enctype %j submitter formenctype %j selects %s",
    async (enctype, formenctype, bodyType) => {
      const body = await bodyOf({
        enctype,
        ...(formenctype !== undefined ? { formenctype } : {}),
      });
      expect(body).toBeInstanceOf(bodyType);
    },
  );

  it("reads formenctype from input[type=submit]", async () => {
    const body = await bodyOf({
      enctype: "multipart/form-data",
      formenctype: "application/x-www-form-urlencoded",
      submitter: "input",
    });
    expect(body).toBeInstanceOf(URLSearchParams);
  });

  it("reads formenctype from an external associated submitter", async () => {
    const body = await bodyOf({
      enctype: "multipart/form-data",
      formenctype: "application/x-www-form-urlencoded",
      submitter: "external",
    });
    expect(body).toBeInstanceOf(URLSearchParams);
  });

  it("uses the form enctype when the submit event has no submitter", async () => {
    const body = await bodyOf({
      enctype: "application/x-www-form-urlencoded",
      submitter: "none",
    });
    expect(body).toBeInstanceOf(URLSearchParams);
  });

  it("keeps multipart when neither encoding attribute exists on a real submit", async () => {
    const body = await bodyOf({ submitter: "none" });
    expect(body).toBeInstanceOf(FormData);
  });

  it.each(["text/plain", "Text/Plain"])(
    "POST %s does not preventDefault, build FormData, or fetch",
    async (enctype) => {
      const spy = vi.spyOn(globalThis, "FormData");
      const { event, fetchMock } = dispatchEncoding({ enctype });
      expect(event.defaultPrevented).toBe(false);
      expect(spy).not.toHaveBeenCalled();
      spy.mockRestore();
      await drain();
      expect(fetchMock).not.toHaveBeenCalled();
    },
  );

  it("POST text/plain selected only by the submitter stays native", async () => {
    const spy = vi.spyOn(globalThis, "FormData");
    const { event, fetchMock } = dispatchEncoding({
      enctype: "multipart/form-data",
      formenctype: "Text/Plain",
    });
    expect(event.defaultPrevented).toBe(false);
    expect(spy).not.toHaveBeenCalled();
    spy.mockRestore();
    await drain();
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it("GET ignores a text/plain encoding and keeps the query-string navigation", async () => {
    const { event, fetchMock } = dispatchEncoding({ method: "get", enctype: "text/plain" });
    expect(event.defaultPrevented).toBe(true);
    await drain();
    expect(fetchMock).toHaveBeenCalledOnce();
    const [url, init] = fetchMock.mock.calls[0]!;
    expect(init?.method).toBeUndefined();
    expect(init?.body).toBeUndefined();
    expect(new URL(String(url)).searchParams.get("q")).toBe("value");
  });

  it("imperative navigate() keeps FormData for text/plain and for a formless source", async () => {
    const fetchMock = vi.fn(async () => htmlResponse(pageHtml("Posted", "posted")));
    vi.stubGlobal("fetch", fetchMock);
    const form = document.createElement("form");
    form.setAttribute("method", "post");
    form.setAttribute("enctype", "text/plain");
    document.body.append(form);
    const formData = new FormData();
    formData.append("k", "v");
    await navigate("/submit-target", { formData, sourceElement: form });
    expect(fetchMock.mock.calls[0]?.[1]?.body).toBe(formData);

    fetchMock.mockClear();
    const button = document.createElement("button");
    button.setAttribute("formenctype", "application/x-www-form-urlencoded");
    document.body.append(button);
    const loose = new FormData();
    loose.append("k", "v");
    await navigate("/submit-target", { formData: loose, sourceElement: button });
    expect(fetchMock.mock.calls[0]?.[1]?.body).toBe(loose);

    fetchMock.mockClear();
    const absent = new FormData();
    absent.append("k", "v");
    await navigate("/submit-target", { formData: absent });
    expect(fetchMock.mock.calls[0]?.[1]?.body).toBe(absent);
  });

  // #4616: browsers select the encoding before firing `formdata`, so the POST
  // body keeps the encoding selected when handleSubmit decided to route.
  describe("decision-time encoding", () => {
    // Stands in for a formdata listener: happy-dom fires no formdata event.
    function mutateDuringFormData(mutate: () => void): () => number {
      const Original = FormData;
      let constructed = 0;
      vi.stubGlobal(
        "FormData",
        class extends Original {
          constructor(form?: HTMLFormElement, submitter?: HTMLElement | null) {
            super(form, submitter);
            constructed += 1;
            if (constructed === 1) mutate();
          }
        },
      );
      return () => constructed;
    }

    function setAttr(selector: string, name: string, value: string): () => void {
      return () => document.querySelector(selector)!.setAttribute(name, value);
    }

    it.each([
      ["application/x-www-form-urlencoded", undefined, "multipart/form-data", "URLSearchParams"],
      ["multipart/form-data", undefined, "application/x-www-form-urlencoded", "FormData"],
      ["application/x-www-form-urlencoded", undefined, "text/plain", "URLSearchParams"],
      // undefined: the submitter's formenctype changes to multipart instead.
      ["multipart/form-data", "application/x-www-form-urlencoded", undefined, "URLSearchParams"],
    ] as const)(
      "form enctype %j, formenctype %j, enctype changed to %j during formdata: %s",
      async (enctype, formenctype, changedEnctype, bodyName) => {
        const bodyType = bodyName === "FormData" ? FormData : URLSearchParams;
        const constructed = mutateDuringFormData(() => {
          if (changedEnctype !== undefined) setAttr("form", "enctype", changedEnctype)();
          else setAttr("button", "formenctype", "multipart/form-data")();
        });
        const { event, fetchMock } = dispatchEncoding({
          enctype,
          ...(formenctype !== undefined ? { formenctype } : {}),
        });
        expect(event.defaultPrevented).toBe(true);
        await drain();
        expect(constructed()).toBe(1);
        expect(fetchMock).toHaveBeenCalledOnce();
        const body = fetchMock.mock.calls[0]?.[1]?.body;
        expect(body).toBeInstanceOf(bodyType);
        expect((body as URLSearchParams | FormData).get("q")).toBe("value");
      },
    );

    it("keeps the selected encoding when a before-preparation listener replaces formData", async () => {
      const replacement = new FormData();
      replacement.append("replaced", "yes");
      const onPrep = (ev: Event) => {
        const prep = ev as TransitionBeforePreparationEvent;
        prep.formData = replacement;
        // A live re-derivation from the source would now select multipart.
        document.querySelector("form")!.setAttribute("enctype", "multipart/form-data");
      };
      document.addEventListener("zfb:before-preparation", onPrep);
      try {
        const { event, fetchMock } = dispatchEncoding({
          enctype: "application/x-www-form-urlencoded",
        });
        expect(event.defaultPrevented).toBe(true);
        await drain();
        expect(fetchMock).toHaveBeenCalledOnce();
        const body = fetchMock.mock.calls[0]?.[1]?.body;
        expect(body).toBeInstanceOf(URLSearchParams);
        expect(String(body)).toBe("replaced=yes");
      } finally {
        document.removeEventListener("zfb:before-preparation", onPrep);
      }
    });

    it("keeps multipart when a before-preparation listener replaces formData", async () => {
      const replacement = new FormData();
      replacement.append("replaced", "yes");
      const onPrep = (ev: Event) => {
        (ev as TransitionBeforePreparationEvent).formData = replacement;
        document
          .querySelector("form")!
          .setAttribute("enctype", "application/x-www-form-urlencoded");
      };
      document.addEventListener("zfb:before-preparation", onPrep);
      try {
        const { fetchMock } = dispatchEncoding({ enctype: "multipart/form-data" });
        await drain();
        expect(fetchMock.mock.calls[0]?.[1]?.body).toBe(replacement);
      } finally {
        document.removeEventListener("zfb:before-preparation", onPrep);
      }
    });

    it("imperative navigate() with formData still derives the encoding at load time", async () => {
      const fetchMock = vi.fn(async () => htmlResponse(pageHtml("Posted", "posted")));
      vi.stubGlobal("fetch", fetchMock);
      const form = document.createElement("form");
      form.setAttribute("method", "post");
      form.setAttribute("enctype", "multipart/form-data");
      document.body.append(form);
      const onPrep = () => form.setAttribute("enctype", "application/x-www-form-urlencoded");
      document.addEventListener("zfb:before-preparation", onPrep);
      try {
        const formData = new FormData();
        formData.append("k", "v");
        await navigate("/submit-target", { formData, sourceElement: form });
        expect(fetchMock.mock.calls[0]?.[1]?.body).toBeInstanceOf(URLSearchParams);
      } finally {
        document.removeEventListener("zfb:before-preparation", onPrep);
      }
    });
  });
});

describe("URL-encoded form entry conversion", () => {
  const drain = () => new Promise<void>((r) => setTimeout(r, 0));

  function urlEncodedForm(): HTMLFormElement {
    const form = document.createElement("form");
    form.setAttribute("method", "post");
    form.setAttribute("enctype", "application/x-www-form-urlencoded");
    document.body.append(form);
    return form;
  }

  function entryFormData(): FormData {
    const formData = new FormData();
    formData.append("upload", new File(["hello"], "hello.txt", { type: "text/plain" }));
    formData.append("empty", new File([], ""));
    formData.append("tag", "a");
    formData.append("blank", "");
    formData.append("tag", "b");
    formData.append("n\rame", "line1\nline2\rline3\r\nline4\n\r\r\n");
    formData.append("file\nname", new File(["x"], "two\nlines.txt"));
    formData.append("text", "café + a&b=c");
    return formData;
  }

  const EXPECTED =
    "upload=hello.txt&empty=&tag=a&blank=&tag=b" +
    "&n%0D%0Aame=line1%0D%0Aline2%0D%0Aline3%0D%0Aline4%0D%0A%0D%0A%0D%0A" +
    "&file%0D%0Aname=two%0D%0Alines.txt&text=caf%C3%A9+%2B+a%26b%3Dc";

  it("converts files to names and normalizes newlines in the POST body", async () => {
    const fetchMock = vi.fn(async (_url: RequestInfo, _init?: RequestInit) =>
      htmlResponse(pageHtml("Posted", "posted")),
    );
    vi.stubGlobal("fetch", fetchMock);
    const formData = entryFormData();
    const before = [...formData];

    await navigate("/submit-target", {
      formData,
      sourceElement: urlEncodedForm(),
    });

    expect(fetchMock).toHaveBeenCalledOnce();
    const body = fetchMock.mock.calls[0]?.[1]?.body;
    expect(body).toBeInstanceOf(URLSearchParams);
    expect(String(body)).toBe(EXPECTED);
    // The source FormData and its File objects are left untouched.
    const after = [...formData];
    expect(after).toHaveLength(before.length);
    after.forEach(([name, value], i) => {
      expect(name).toBe(before[i]![0]);
      expect(value).toBe(before[i]![1]);
    });
    expect((formData.get("upload") as File).name).toBe("hello.txt");
    expect(formData.get("n\rame")).toBe("line1\nline2\rline3\r\nline4\n\r\r\n");
  });

  it("uses the same conversion for a GET query and replaces the old query", async () => {
    const fetchMock = vi.fn(async (_url: RequestInfo, _init?: RequestInit) =>
      htmlResponse(pageHtml("Results", "results")),
    );
    vi.stubGlobal("fetch", fetchMock);
    const form = document.createElement("form");
    form.setAttribute("method", "get");
    form.setAttribute("action", "/search-target?old=1");
    document.body.append(form);
    const entries = entryFormData();
    const spy = vi.spyOn(globalThis, "FormData").mockImplementationOnce(function () {
      return entries;
    });

    const event = new SubmitEvent("submit", {
      bubbles: true,
      cancelable: true,
    });
    form.dispatchEvent(event);
    spy.mockRestore();

    expect(event.defaultPrevented).toBe(true);
    await drain();
    expect(fetchMock).toHaveBeenCalledOnce();
    const [url, init] = fetchMock.mock.calls[0]!;
    expect(new URL(String(url)).search).toBe(`?${EXPECTED}`);
    expect(init?.method).toBeUndefined();
    expect(init?.body).toBeUndefined();
  });

  it("serializes the formData left by zfb:before-preparation listeners", async () => {
    const fetchMock = vi.fn(async (_url: RequestInfo, _init?: RequestInit) =>
      htmlResponse(pageHtml("Posted", "posted")),
    );
    vi.stubGlobal("fetch", fetchMock);
    const listener = (ev: Event) => {
      const prep = ev as Event & { formData: FormData | undefined };
      prep.formData!.append("added", "x\ny");
      const replacement = new FormData();
      for (const [name, value] of prep.formData!) replacement.append(name, value);
      replacement.append("swapped", new File(["r"], "late.txt"));
      prep.formData = replacement;
    };
    document.addEventListener("zfb:before-preparation", listener);
    const formData = new FormData();
    formData.append("orig", new File(["o"], "orig.txt"));

    try {
      await navigate("/submit-target", {
        formData,
        sourceElement: urlEncodedForm(),
      });
    } finally {
      document.removeEventListener("zfb:before-preparation", listener);
    }

    expect(String(fetchMock.mock.calls[0]?.[1]?.body)).toBe(
      "orig=orig.txt&added=x%0D%0Ay&swapped=late.txt",
    );
  });

  it("keeps a formless imperative navigate() body as the original FormData", async () => {
    const fetchMock = vi.fn(async (_url: RequestInfo, _init?: RequestInit) =>
      htmlResponse(pageHtml("Posted", "posted")),
    );
    vi.stubGlobal("fetch", fetchMock);
    const formData = entryFormData();
    await navigate("/submit-target", { formData });
    expect(fetchMock.mock.calls[0]?.[1]?.body).toBe(formData);
  });
});
