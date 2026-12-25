/**
 * @vitest-environment happy-dom
 */
// Unit tests for client-router/prefetch.
//
// happy-dom sets location.origin to http://localhost:3000 — all same-origin
// test URLs must use that origin. Cross-origin tests use https://external.example.com.
//
// Coverage:
//   1. hover trigger: pointerenter issues a prefetch after idle delay
//   2. hover cancel: pointerleave within the delay cancels the prefetch
//   3. viewport trigger: IntersectionObserver fires isIntersecting:true → prefetch issued
//   4. load trigger: requestIdleCallback queues prefetch for data-zfb-prefetch="load" links
//   5. tap trigger: mousedown on a link issues a prefetch immediately
//   6. cross-origin skip: cross-origin hrefs are never prefetched
//   7. in-flight dedup: two concurrent triggers for the same href produce one network call
//   8. per-link disable: data-zfb-prefetch="false" is never prefetched
//   9. disabled-flag: meta[name="zfb-prefetch-disabled"][content="true"] makes init() a no-op
//   10. post-swap re-scan: zfb:after-swap causes newly-inserted viewport links to be observed
//   11. prefetchAll multi-mount: calling init twice doesn't double-register listeners
//   12. ClientRouter without prefetchAll does NOT call prefetchInit
//   13. link method: <link rel=prefetch> used when supported

import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";
import { drainHappyDom, installHappyDomShim, resetDocument } from "./_helpers.js";

installHappyDomShim();

// ---------------------------------------------------------------------------
// Stubs — installed BEFORE module import so module evaluates with them in scope
// ---------------------------------------------------------------------------

// requestIdleCallback stub — fires synchronously for deterministic tests.
type IdleCallback = (deadline: { didTimeout: boolean; timeRemaining: () => number }) => void;

// Use deferred mode by default; tests that need synchronous firing override per-test.
const deferredCallbacks = new Map<number, IdleCallback>();
let idleHandle = 0;

globalThis.requestIdleCallback = (cb: IdleCallback): number => {
  const h = ++idleHandle;
  // Fire synchronously by default.
  cb({ didTimeout: false, timeRemaining: () => 50 });
  return h;
};
globalThis.cancelIdleCallback = (_h: number): void => {
  deferredCallbacks.delete(_h);
};

// IntersectionObserver stub — exposes `fire(el, isIntersecting)` helper.
type IoCallback = (entries: IntersectionObserverEntry[]) => void;

interface StubIo extends IntersectionObserver {
  fire(el: Element, isIntersecting: boolean): void;
}

let lastIo: StubIo | null = null;

class StubIntersectionObserver implements StubIo {
  readonly root = null;
  readonly rootMargin = "";
  readonly thresholds: readonly number[] = [0];

  private _callback: IoCallback;
  private _observed = new Set<Element>();

  constructor(cb: IoCallback) {
    this._callback = cb;
    // oxlint-disable-next-line typescript/no-this-alias -- records the constructed instance
    lastIo = this;
  }

  observe(el: Element): void {
    this._observed.add(el);
  }

  unobserve(el: Element): void {
    this._observed.delete(el);
  }

  disconnect(): void {
    this._observed.clear();
    if (lastIo === this) lastIo = null;
  }

  takeRecords(): IntersectionObserverEntry[] {
    return [];
  }

  fire(el: Element, isIntersecting: boolean): void {
    this._callback([
      {
        isIntersecting,
        target: el,
        intersectionRatio: isIntersecting ? 1 : 0,
        boundingClientRect: {} as DOMRectReadOnly,
        intersectionRect: {} as DOMRectReadOnly,
        rootBounds: null,
        time: 0,
      } as unknown as IntersectionObserverEntry,
    ]);
  }

  hasObserved(el: Element): boolean {
    return this._observed.has(el);
  }
}

(
  globalThis as unknown as { IntersectionObserver: typeof StubIntersectionObserver }
).IntersectionObserver = StubIntersectionObserver;

// fetch stub — installed before import so the module captures it from globalThis at call time.
const fetchMock = vi.fn().mockResolvedValue(new Response());
(globalThis as unknown as { fetch: typeof fetch }).fetch = fetchMock;

// ---------------------------------------------------------------------------
// Import SUT after stubs
// ---------------------------------------------------------------------------

import { __resetForTests, init, prefetch } from "../../client-router/prefetch.js";

// ---------------------------------------------------------------------------
// Test setup / helpers
// ---------------------------------------------------------------------------

// happy-dom default origin — must match location.origin in the test environment.
const ORIGIN = "http://localhost:3000";

function sameOriginUrl(path: string): string {
  return `${ORIGIN}${path}`;
}

beforeEach(() => {
  resetDocument();
  __resetForTests();
  lastIo = null;
  fetchMock.mockClear();
  // Restore synchronous requestIdleCallback (some tests override it).
  globalThis.requestIdleCallback = (cb: IdleCallback): number => {
    const h = ++idleHandle;
    cb({ didTimeout: false, timeRemaining: () => 50 });
    return h;
  };
  globalThis.cancelIdleCallback = (_h: number): void => {};
  // Default: <link rel="prefetch"> NOT supported → force fetch() path.
  stubLinkPrefetchSupport(false);
});

afterEach(drainHappyDom);

/** Control whether browser reports support for <link rel=prefetch>. */
function stubLinkPrefetchSupport(supported: boolean): void {
  Object.defineProperty(HTMLLinkElement.prototype, "relList", {
    configurable: true,
    get() {
      return { supports: (_feature: string) => supported };
    },
  });
}

/** Create an <a> link in document.body. */
function createLink(href: string, attr?: string): HTMLAnchorElement {
  const a = document.createElement("a");
  a.href = href;
  if (attr !== undefined) a.setAttribute("data-zfb-prefetch", attr);
  document.body.appendChild(a);
  return a;
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

describe("hover trigger", () => {
  it("1. pointerenter on a same-origin link issues a prefetch after idle delay", async () => {
    init();
    // Explicit data-zfb-prefetch="hover" opts this link into the hover strategy.
    const link = createLink(sameOriginUrl("/page-a"), "hover");

    link.dispatchEvent(new Event("pointerenter", { bubbles: true }));

    // requestIdleCallback fires synchronously in our stub, so the prefetch
    // function was called synchronously. Await the async fetch resolution.
    await Promise.resolve();

    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(fetchMock.mock.calls[0]![0]).toBe(sameOriginUrl("/page-a"));
  });

  it("2. pointerleave within the delay cancels the prefetch", () => {
    // Switch to a deferred requestIdleCallback so we can cancel before it fires.
    const deferred = new Map<number, IdleCallback>();
    let h = 0;
    globalThis.requestIdleCallback = (cb: IdleCallback): number => {
      const id = ++h;
      deferred.set(id, cb);
      return id; // NOT fired yet
    };
    globalThis.cancelIdleCallback = (id: number): void => {
      deferred.delete(id);
    };

    init();
    // Explicit data-zfb-prefetch="hover" opts this link into the hover strategy.
    const link = createLink(sameOriginUrl("/page-b"), "hover");

    link.dispatchEvent(new Event("pointerenter", { bubbles: true }));
    expect(deferred.size).toBe(1);

    // Simulate pointerleave before idle fires.
    link.dispatchEvent(new Event("pointerleave", { bubbles: true }));
    expect(deferred.size).toBe(0);

    // Drain deferred — nothing should fire a prefetch now.
    deferred.forEach((cb) => cb({ didTimeout: false, timeRemaining: () => 50 }));
    expect(fetchMock).not.toHaveBeenCalled();
  });
});

describe("viewport trigger", () => {
  it("3. IntersectionObserver isIntersecting:true → prefetch issued", async () => {
    const link = createLink(sameOriginUrl("/page-viewport"), "viewport");
    init();

    expect(lastIo).not.toBeNull();
    lastIo!.fire(link, true);

    await Promise.resolve();

    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(fetchMock.mock.calls[0]![0]).toBe(sameOriginUrl("/page-viewport"));
  });
});

describe("load trigger", () => {
  it("4. requestIdleCallback queues prefetch for data-zfb-prefetch=load links", async () => {
    // Create the link BEFORE init so the initial scan finds it.
    createLink(sameOriginUrl("/page-load"), "load");
    init();

    // requestIdleCallback stub fires synchronously → prefetch() called.
    // Await the async fetch resolution.
    await Promise.resolve();

    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(fetchMock.mock.calls[0]![0]).toBe(sameOriginUrl("/page-load"));
  });
});

describe("tap trigger", () => {
  it("5. mousedown on a link with data-zfb-prefetch=tap issues a prefetch", async () => {
    init();
    const link = createLink(sameOriginUrl("/page-tap"), "tap");

    link.dispatchEvent(new Event("mousedown", { bubbles: true }));

    await Promise.resolve();

    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(fetchMock.mock.calls[0]![0]).toBe(sameOriginUrl("/page-tap"));
  });
});

describe("delegated event targets", () => {
  it("ignores Document and text-node targets across hover, focus, and tap delegates", async () => {
    init();
    const link = createLink(sameOriginUrl("/target-guard"), "hover");
    const text = document.createTextNode("inside link");
    link.appendChild(text);

    for (const name of [
      "pointerenter",
      "pointerleave",
      "focusin",
      "focusout",
      "mousedown",
      "touchstart",
    ]) {
      expect(() => document.dispatchEvent(new Event(name, { bubbles: true }))).not.toThrow();
      expect(() => text.dispatchEvent(new Event(name, { bubbles: true }))).not.toThrow();
    }
    await Promise.resolve();

    expect(fetchMock).not.toHaveBeenCalled();
  });

  it("still finds links from nested element targets for hover, focus, and tap", async () => {
    init();
    for (const [name, strategy] of [
      ["pointerenter", "hover"],
      ["focusin", "hover"],
      ["mousedown", "tap"],
      ["touchstart", "tap"],
    ] as const) {
      const link = createLink(sameOriginUrl(`/nested-${name}`), strategy);
      const child = document.createElement("span");
      link.appendChild(child);
      child.dispatchEvent(new Event(name, { bubbles: true }));
    }
    await Promise.resolve();

    expect(fetchMock.mock.calls.map(([url]) => url)).toEqual([
      sameOriginUrl("/nested-pointerenter"),
      sameOriginUrl("/nested-focusin"),
      sameOriginUrl("/nested-mousedown"),
      sameOriginUrl("/nested-touchstart"),
    ]);
  });
});

describe("cross-origin skip", () => {
  it("6. cross-origin hrefs are never prefetched", async () => {
    init();
    prefetch("https://external.example.com/page");
    await Promise.resolve();
    expect(fetchMock).not.toHaveBeenCalled();
  });
});

describe("in-flight dedup", () => {
  it("7. two calls for the same href produce one network request", async () => {
    init();
    prefetch(sameOriginUrl("/dedup-page"));
    prefetch(sameOriginUrl("/dedup-page"));
    await Promise.resolve();
    expect(fetchMock).toHaveBeenCalledTimes(1);
  });
});

describe("per-link disable", () => {
  it("8. data-zfb-prefetch=false is never prefetched even when prefetchAll is true", async () => {
    init({ prefetchAll: true });
    const link = createLink(sameOriginUrl("/disabled-link"), "false");

    link.dispatchEvent(new Event("pointerenter", { bubbles: true }));
    await Promise.resolve();

    expect(fetchMock).not.toHaveBeenCalled();
  });
});

describe("disabled-flag", () => {
  it("9. meta[name=zfb-prefetch-disabled][content=true] makes init() a no-op", async () => {
    // Insert the disabled meta tag with the exact locked selector.
    const meta = document.createElement("meta");
    meta.setAttribute("name", "zfb-prefetch-disabled");
    meta.setAttribute("content", "true");
    document.head.appendChild(meta);

    init({ prefetchAll: true });

    // No listeners should be registered.
    const link = createLink(sameOriginUrl("/some-link"));
    link.dispatchEvent(new Event("pointerenter", { bubbles: true }));
    await Promise.resolve();

    expect(fetchMock).not.toHaveBeenCalled();
  });
});

describe("post-swap re-scan", () => {
  it("10. zfb:after-swap causes newly-inserted viewport links to be observed and prefetched", async () => {
    init();
    expect(lastIo).not.toBeNull();

    // Insert a link AFTER init — missed by the initial scan.
    const newLink = createLink(sameOriginUrl("/post-swap-page"), "viewport");

    // Dispatch after-swap: the handler re-walks and observes the new link.
    document.dispatchEvent(new Event("zfb:after-swap"));

    // The new link should now be observed.
    expect((lastIo as StubIntersectionObserver).hasObserved(newLink)).toBe(true);

    // Simulate observer firing for the new link.
    lastIo!.fire(newLink, true);
    await Promise.resolve();

    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(fetchMock.mock.calls[0]![0]).toBe(sameOriginUrl("/post-swap-page"));
  });
});

describe("idempotency", () => {
  it("11. calling init() twice does not double-register listeners (one prefetch issued)", async () => {
    init({ prefetchAll: true });
    init({ prefetchAll: true }); // second call is a no-op

    const link = createLink(sameOriginUrl("/pa-link"));
    link.dispatchEvent(new Event("pointerenter", { bubbles: true }));
    await Promise.resolve();

    // If listeners were double-registered, the prefetch would fire twice.
    expect(fetchMock).toHaveBeenCalledTimes(1);
  });

  it("12. hover prefetch not issued when link has no data-zfb-prefetch and prefetchAll is false", async () => {
    init(); // prefetchAll defaults to false
    const link = createLink(sameOriginUrl("/no-attr-link")); // no data-zfb-prefetch

    link.dispatchEvent(new Event("pointerenter", { bubbles: true }));
    await Promise.resolve();

    expect(fetchMock).not.toHaveBeenCalled();
  });
});

describe("link prefetch method", () => {
  it("13. uses <link rel=prefetch> when feature is supported", async () => {
    stubLinkPrefetchSupport(true);
    init();
    prefetch(sameOriginUrl("/link-method"));
    await Promise.resolve();

    const links = document.head.querySelectorAll('link[rel="prefetch"]');
    expect(links.length).toBe(1);
    expect((links[0] as HTMLLinkElement).href).toBe(sameOriginUrl("/link-method"));
    expect(fetchMock).not.toHaveBeenCalled();
  });
});

describe("fetch failure handling", () => {
  it("14. fetch failure does not permanently mark href as prefetched (retry is possible)", async () => {
    init();
    const url = sameOriginUrl("/retry-page");

    // First call: fetch rejects.
    fetchMock.mockRejectedValueOnce(new Error("network error"));
    prefetch(url);
    // Flush until the rejection settles and inFlight.delete runs.
    await new Promise((r) => setTimeout(r, 0));

    // Second call: fetch resolves.
    fetchMock.mockResolvedValueOnce(new Response());
    prefetch(url);
    await new Promise((r) => setTimeout(r, 0));

    // Both calls should have reached the network.
    expect(fetchMock).toHaveBeenCalledTimes(2);
  });

  it("15. fetch failure: no unhandled rejection leaks (call site catch suppresses)", async () => {
    init();
    const url = sameOriginUrl("/no-leak-page");

    const unhandledSpy = vi.fn();
    process.on("unhandledRejection", unhandledSpy);
    try {
      fetchMock.mockRejectedValueOnce(new Error("network error"));
      prefetch(url);
      // Use a macrotask wait so that any unhandled rejection event would have fired.
      await new Promise((r) => setTimeout(r, 0));
      expect(unhandledSpy).not.toHaveBeenCalled();
    } finally {
      process.off("unhandledRejection", unhandledSpy);
    }
  });
});

describe("focusout cancel", () => {
  it("16. focusin queues a prefetch but focusout before idle fires cancels it", () => {
    // Deferred requestIdleCallback so the callback doesn't fire immediately.
    const deferred = new Map<number, IdleCallback>();
    let h = 0;
    globalThis.requestIdleCallback = (cb: IdleCallback): number => {
      const id = ++h;
      deferred.set(id, cb);
      return id; // NOT fired yet
    };
    globalThis.cancelIdleCallback = (id: number): void => {
      deferred.delete(id);
    };

    init();
    const link = createLink(sameOriginUrl("/focus-page"), "hover");

    link.dispatchEvent(new Event("focusin", { bubbles: true }));
    expect(deferred.size).toBe(1);

    // Simulate focusout before idle fires — should cancel the pending prefetch.
    link.dispatchEvent(new Event("focusout", { bubbles: true }));
    expect(deferred.size).toBe(0);

    // Manually drain any remaining deferred callbacks — none should trigger a fetch.
    deferred.forEach((cb) => cb({ didTimeout: false, timeRemaining: () => 50 }));
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it("17. focusin without focusout still issues the prefetch (sanity check)", async () => {
    init();
    const link = createLink(sameOriginUrl("/focus-ok"), "hover");

    link.dispatchEvent(new Event("focusin", { bubbles: true }));
    // requestIdleCallback fires synchronously in our default stub.
    await Promise.resolve();

    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(fetchMock.mock.calls[0]![0]).toBe(sameOriginUrl("/focus-ok"));
  });
});

describe("link method retry after error", () => {
  it("18. link error event does not mark href as prefetched, allowing a retry", async () => {
    stubLinkPrefetchSupport(true);
    init();
    const url = sameOriginUrl("/link-retry");

    // Intercept appendChild to capture the link element and fire error instead of load.
    const origAppendChild = document.head.appendChild.bind(document.head);
    let appendCount = 0;
    vi.spyOn(document.head, "appendChild").mockImplementation((node) => {
      const result = origAppendChild(node);
      appendCount++;
      if (appendCount === 1) {
        // First append: fire error to simulate a failed prefetch link.
        (node as HTMLLinkElement).dispatchEvent(new Event("error"));
      } else {
        // Second append: fire load to simulate success.
        (node as HTMLLinkElement).dispatchEvent(new Event("load"));
      }
      return result;
    });

    try {
      // First call: link fires error → prefetch fails, href NOT added to prefetched.
      prefetch(url);
      await new Promise((r) => setTimeout(r, 0));
      expect(appendCount).toBe(1);

      // Second call: should reach the network (href not in prefetched).
      prefetch(url);
      await new Promise((r) => setTimeout(r, 0));
      expect(appendCount).toBe(2);
    } finally {
      vi.restoreAllMocks();
    }
  });
});

describe("link method settle timeout", () => {
  it("20. a link that never fires load/error settles via the timeout instead of hanging in-flight", async () => {
    stubLinkPrefetchSupport(true);
    vi.useFakeTimers();
    init();
    const url = sameOriginUrl("/link-silent");

    // appendChild stub that fires NEITHER load NOR error — Safari-style
    // rel=prefetch silence.
    const origAppendChild = document.head.appendChild.bind(document.head);
    let appendCount = 0;
    vi.spyOn(document.head, "appendChild").mockImplementation((node) => {
      appendCount++;
      return origAppendChild(node);
    });

    try {
      prefetch(url);
      expect(appendCount).toBe(1);

      // Re-prefetch while still in flight: deduped, no second append.
      prefetch(url);
      expect(appendCount).toBe(1);

      // Advance past the settle timeout — the promise resolves, the href
      // leaves inFlight and is marked prefetched (counts as success).
      await vi.advanceTimersByTimeAsync(15_000);

      // A later prefetch must not hang or re-append: href is settled.
      prefetch(url);
      await vi.advanceTimersByTimeAsync(0);
      expect(appendCount).toBe(1);
    } finally {
      vi.useRealTimers();
      vi.restoreAllMocks();
    }
  });
});

describe("nested-child intra-link pointer moves", () => {
  it("21. moving between nested children of the SAME link does not cancel or re-queue the pending prefetch (#1398)", () => {
    // Deferred requestIdleCallback so the handle stays observably pending
    // (mirrors tests #2 and #16 above).
    const deferred = new Map<number, IdleCallback>();
    let h = 0;
    globalThis.requestIdleCallback = (cb: IdleCallback): number => {
      const id = ++h;
      deferred.set(id, cb);
      return id; // NOT fired yet
    };
    globalThis.cancelIdleCallback = (id: number): void => {
      deferred.delete(id);
    };

    init();
    const link = createLink(sameOriginUrl("/nested-page"), "hover");
    // <a><span>icon</span><span>label</span></a>
    const iconSpan = document.createElement("span");
    iconSpan.textContent = "icon";
    const labelSpan = document.createElement("span");
    labelSpan.textContent = "label";
    link.append(iconSpan, labelSpan);

    function pointerLeaveTo(relatedTarget: EventTarget | null): Event {
      const ev = new Event("pointerleave", { bubbles: true });
      Object.defineProperty(ev, "relatedTarget", { value: relatedTarget, configurable: true });
      return ev;
    }

    // Enter via the first inner child — queues a handle for the LINK.
    iconSpan.dispatchEvent(new Event("pointerenter", { bubbles: true }));
    expect(deferred.size).toBe(1);

    // Moving off iconSpan toward labelSpan fires pointerleave(target=iconSpan)
    // with relatedTarget=labelSpan — still inside the same link. Must NOT
    // cancel: the pointer never left the link.
    iconSpan.dispatchEvent(pointerLeaveTo(labelSpan));
    expect(deferred.size).toBe(1);

    // pointerenter re-fires on labelSpan (the enter side). A handle already
    // exists for this link — must NOT overwrite it with a fresh debounce.
    labelSpan.dispatchEvent(new Event("pointerenter", { bubbles: true }));
    expect(deferred.size).toBe(1);

    // A REAL leave — relatedTarget outside the link entirely — still cancels.
    labelSpan.dispatchEvent(pointerLeaveTo(document.body));
    expect(deferred.size).toBe(0);

    // Draining now fires nothing: the pending prefetch was genuinely canceled.
    deferred.forEach((cb) => cb({ didTimeout: false, timeRemaining: () => 50 }));
    expect(fetchMock).not.toHaveBeenCalled();
  });
});

describe("viewport observer reset on SPA swap", () => {
  it("19. zfb:after-swap disconnects old observer and creates a fresh one for the new body", () => {
    // Create an old-body link and observe it.
    const oldLink = createLink(sameOriginUrl("/old-page"), "viewport");
    init();

    const firstIo = lastIo as StubIntersectionObserver;
    expect(firstIo).not.toBeNull();
    expect(firstIo.hasObserved(oldLink)).toBe(true);

    // Simulate SPA swap: replace body, insert a new link in the new body.
    const newBody = document.createElement("body");
    document.documentElement.replaceChild(newBody, document.body);
    const newLink = createLink(sameOriginUrl("/new-page"), "viewport");

    // Dispatch after-swap — should disconnect old observer and create a new one.
    document.dispatchEvent(new Event("zfb:after-swap"));

    // A new observer should have been created (lastIo changes after disconnect+reinit).
    const secondIo = lastIo as StubIntersectionObserver;
    expect(secondIo).not.toBeNull();
    expect(secondIo).not.toBe(firstIo);

    // Old observer no longer tracks the old link (it was disconnected).
    expect(firstIo.hasObserved(oldLink)).toBe(false);

    // New observer tracks the new link.
    expect(secondIo.hasObserved(newLink)).toBe(true);
  });
});

describe("fetch HTTP recovery", () => {
  beforeEach(() => fetchMock.mockReset().mockResolvedValue(new Response()));
  it.each([404, 500, 503])(
    "retries HTTP %s, coalesces in flight, then deduplicates success",
    async (status) => {
      const url = sameOriginUrl(`/retry-${status}`);
      fetchMock.mockResolvedValueOnce(new Response(null, { status }));
      prefetch(url, { with: "fetch" });
      prefetch(url, { with: "fetch" });
      expect(fetchMock).toHaveBeenCalledTimes(1);
      await drainHappyDom();
      fetchMock.mockResolvedValueOnce(new Response(null, { status: 200 }));
      prefetch(url, { with: "fetch" });
      prefetch(url, { with: "fetch" });
      expect(fetchMock).toHaveBeenCalledTimes(2);
      await drainHappyDom();
      prefetch(url, { with: "fetch" });
      expect(fetchMock).toHaveBeenCalledTimes(2);
    },
  );

  it("keeps network rejections retryable through the void API", async () => {
    const url = sameOriginUrl("/retry-network");
    fetchMock.mockRejectedValueOnce(new TypeError("network failed"));
    expect(prefetch(url, { with: "fetch" })).toBeUndefined();
    await drainHappyDom();
    fetchMock.mockResolvedValueOnce(new Response());
    prefetch(url, { with: "fetch" });
    await drainHappyDom();
    prefetch(url, { with: "fetch" });
    expect(fetchMock).toHaveBeenCalledTimes(2);
  });
});

describe("explicit per-link strategy precedence in load/viewport scans", () => {
  const ATTRS = [undefined, "", "hover", "tap", "viewport", "load", "false"] as const;
  type Attr = (typeof ATTRS)[number];

  function label(attr: Attr): string {
    return attr === undefined ? "absent" : attr === "" ? "empty" : attr;
  }

  function admitted(
    trigger: "load" | "viewport",
    attr: Attr,
    prefetchAll: boolean,
    defaultStrategy: "load" | "viewport",
  ): boolean {
    if (attr === undefined || attr === "") return prefetchAll && defaultStrategy === trigger;
    return attr === trigger;
  }

  function createMatrixLinks(prefix: string): Map<Attr, HTMLAnchorElement> {
    const links = new Map<Attr, HTMLAnchorElement>();
    for (const attr of ATTRS) {
      links.set(attr, createLink(sameOriginUrl(`/${prefix}-${label(attr)}`), attr));
    }
    return links;
  }

  function assertScans(
    links: Map<Attr, HTMLAnchorElement>,
    prefetchAll: boolean,
    defaultStrategy: "load" | "viewport",
  ): void {
    const fetched = new Set(fetchMock.mock.calls.map((call) => call[0] as string));
    for (const [attr, link] of links) {
      expect(
        fetched.has(link.href),
        `load scan for ${label(attr)} (prefetchAll=${prefetchAll}, default=${defaultStrategy})`,
      ).toBe(admitted("load", attr, prefetchAll, defaultStrategy));
      expect(
        (lastIo as StubIntersectionObserver).hasObserved(link),
        `viewport scan for ${label(attr)} (prefetchAll=${prefetchAll}, default=${defaultStrategy})`,
      ).toBe(admitted("viewport", attr, prefetchAll, defaultStrategy));
    }
  }

  for (const defaultStrategy of ["load", "viewport"] as const) {
    for (const prefetchAll of [true, false]) {
      it(`default=${defaultStrategy}, prefetchAll=${prefetchAll}: initial scan and after zfb:after-swap`, async () => {
        const initial = createMatrixLinks("initial");
        init({ prefetchAll, defaultStrategy });
        await Promise.resolve();
        assertScans(initial, prefetchAll, defaultStrategy);

        resetDocument();
        fetchMock.mockClear();
        const swapped = createMatrixLinks("swapped");
        document.dispatchEvent(new Event("zfb:after-swap"));
        await Promise.resolve();
        assertScans(swapped, prefetchAll, defaultStrategy);
      });
    }
  }

  it("explicit hover/tap/viewport links still prefetch on their own trigger under a load default", async () => {
    const hover = createLink(sameOriginUrl("/own-hover"), "hover");
    const tap = createLink(sameOriginUrl("/own-tap"), "tap");
    const viewport = createLink(sameOriginUrl("/own-viewport"), "viewport");
    init({ prefetchAll: true, defaultStrategy: "load" });
    await Promise.resolve();
    expect(fetchMock).not.toHaveBeenCalled();

    hover.dispatchEvent(new Event("pointerenter", { bubbles: true }));
    tap.dispatchEvent(new Event("mousedown", { bubbles: true }));
    lastIo!.fire(viewport, true);
    await Promise.resolve();

    expect(fetchMock.mock.calls.map((call) => call[0])).toEqual([
      hover.href,
      tap.href,
      viewport.href,
    ]);
  });

  it("an explicit load link still prefetches under a viewport default", async () => {
    const load = createLink(sameOriginUrl("/own-load"), "load");
    const hover = createLink(sameOriginUrl("/own-hover-2"), "hover");
    init({ prefetchAll: true, defaultStrategy: "viewport" });
    await Promise.resolve();

    expect(fetchMock.mock.calls.map((call) => call[0])).toEqual([load.href]);
    expect((lastIo as StubIntersectionObserver).hasObserved(hover)).toBe(false);
  });
});
