// mountClient(): client-only roots on a host the caller owns.
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";
import {
  flush,
  getScope,
  h,
  signal,
  ErrorBoundary,
  Fragment,
  Show,
  type Child,
  type Component,
  type Diagnostic,
  type ReadonlySignal,
} from "../../zudo-react/index.js";
import { mount, mountClient, type RootHandle } from "../../zudo-react/client.js";
import { subscriberCount } from "../../zudo-react/reactive.js";

const HTML = "http://www.w3.org/1999/xhtml";
const SVG = "http://www.w3.org/2000/svg";
const live: Array<RootHandle | null> = [];
let diagnostics: Diagnostic[];
const report = (value: Diagnostic) => diagnostics.push(value);
const codes = () => diagnostics.map(({ code, phase }) => `${code} ${phase}`);

function addHost(content = ""): HTMLElement {
  const host = document.createElement("div");
  host.innerHTML = content;
  document.body.append(host);
  return host;
}
function start(node: Parameters<typeof mountClient>[0], host: Element, signal?: AbortSignal) {
  const root = mountClient(node, host, { report, signal });
  live.push(root);
  return root;
}
// The markup without the comments that mark component and block ranges.
function markup(host: Element): string {
  return host.innerHTML.replace(/<!--.*?-->/g, "");
}
function Hello() {
  return h("p", null, "hello");
}

beforeEach(() => {
  diagnostics = [];
  document.body.replaceChildren();
});
afterEach(() => {
  for (const root of live.splice(0)) root?.unmount();
});

describe("mountClient() inputs", () => {
  it("mounts a component with callbacks, live signals and child elements as props", async () => {
    const label = signal("Save");
    const onPick = vi.fn();
    let setups = 0;
    function Picker(props: { label: ReadonlySignal<string>; onPick: () => void; children: Child }) {
      setups++;
      return h(
        "section",
        null,
        h("button", { "on:click": props.onPick }, props.label),
        props.children,
      );
    }
    const host = addHost();
    host.className = "app";
    const root = start(h(Picker, { label, onPick, children: h("strong", null, "slot") }), host);

    const button = host.querySelector("button")!;
    button.click();
    label.value = "Saved";
    await flush();
    expect(onPick).toHaveBeenCalledTimes(1);
    expect(host.querySelector("button")).toBe(button);
    expect(button.textContent).toBe("Saved");
    expect(host.querySelector("strong")?.textContent).toBe("slot");
    expect(setups).toBe(1);
    // Props stay in memory: the host gets no identity, transport or props attribute.
    expect(host.getAttributeNames()).toEqual(["class"]);
    expect(root).toMatchObject({
      protocol: "zudo-react/1",
      identity: { component: "Picker", build: "client" },
      disposed: false,
    });
    expect(diagnostics).toEqual([]);

    root!.unmount();
    expect(host.childNodes).toHaveLength(0);
    expect(subscriberCount(label)).toBe(0);
  });

  it("runs without options and reports to the console by default", () => {
    const error = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      const host = addHost();
      live.push(mountClient(h(Hello, {}), host));
      expect(markup(host)).toBe("<p>hello</p>");
      expect(mountClient(h(Hello, {}), host)).toBeNull();
      expect(error).toHaveBeenCalledTimes(1);
      expect(error.mock.calls[0]![0]).toMatch(/^\[zudo-react\] ZR_DUPLICATE_ROOT preflight Hello /);
    } finally {
      error.mockRestore();
    }
  });

  it.each([
    ["Show", h(Show, { when: signal(true), children: () => h("p", null, "shown") })],
    ["ErrorBoundary", h(ErrorBoundary, { fallback: () => "failed", children: () => h(Hello, {}) })],
  ])("accepts %s as the root component", (_name, node) => {
    const host = addHost();
    const root = start(node, host);
    expect(diagnostics).toEqual([]);
    expect(host.querySelector("p")).not.toBeNull();
    root!.unmount();
    expect(host.childNodes).toHaveLength(0);
  });

  it.each<[string, unknown, string]>([
    ["an intrinsic element", h("p", null, "text"), "p"],
    ["a fragment", h(Fragment, null, h(Hello, {})), "fragment"],
    ["text", "text", "string"],
    ["null", null, "object"],
    ["an array", [h(Hello, {})], "object"],
    ["a component that was not called with h()", Hello, "function"],
    ["a signal", signal("text"), "signal"],
  ])("rejects %s as the root node", (_name, node, actual) => {
    const host = addHost();
    expect(start(node as never, host)).toBeNull();
    expect(diagnostics).toMatchObject([
      { code: "ZR_CHILD", phase: "preflight", expected: "one component element", actual },
    ]);
    expect(host.childNodes).toHaveLength(0);
  });

  it("does not subscribe an effect that mounts a root to the signals its setup reads", async () => {
    const value = signal(1);
    let mounts = 0;
    function Reader() {
      return h("p", null, String(value.value));
    }
    const host = addHost();
    function Owner() {
      getScope().effect(() => {
        mounts++;
        const root = start(h(Reader, {}), host);
        return () => root?.unmount();
      });
      return h("p", null, "owner");
    }
    const owner = start(h(Owner, {}), addHost())!;
    await flush();
    expect(markup(host)).toBe("<p>1</p>");
    value.value = 2;
    await flush();
    expect(mounts).toBe(1);
    expect(subscriberCount(value)).toBe(0);
    owner.unmount();
    expect(host.childNodes).toHaveLength(0);
  });
});

describe("mountClient() host checks", () => {
  const island = (name: string) => {
    const host = addHost();
    host.setAttribute(name, "Hello");
    return host;
  };
  const disposedRoot = () => {
    const host = addHost();
    start(h(Hello, {}), host)!.dispose();
    return host;
  };
  it.each<[string, () => unknown, string, string]>([
    ["an element child", () => addHost("<p>caller</p>"), "ZR_CLIENT_HOST", "p"],
    ["text", () => addHost("caller"), "ZR_CLIENT_HOST", "#text"],
    ["a comment", () => addHost("<!--caller-->"), "ZR_CLIENT_HOST", "#comment"],
    ["an island wrapper", () => island("data-zfb-island"), "ZR_CLIENT_HOST", "data-zfb-island"],
    [
      "a skip-SSR island wrapper",
      () => island("data-zfb-island-skip-ssr"),
      "ZR_CLIENT_HOST",
      "data-zfb-island-skip-ssr",
    ],
    ["DOM a disposed root kept", disposedRoot, "ZR_CLIENT_HOST", "DOM kept by a disposed root"],
    ["no element", () => null, "ZR_CLIENT_HOST", "null"],
    ["a text node", () => document.createTextNode("x"), "ZR_CLIENT_HOST", "#text"],
    ["the document", () => document, "ZR_CLIENT_HOST", "#document"],
    [
      "a disconnected element",
      () => document.createElement("div"),
      "ZR_CANCELLED",
      "aborted or disconnected",
    ],
  ])("rejects %s before setup and leaves it unchanged", (_name, make, code, actual) => {
    const host = make() as Element;
    const before = host instanceof Element ? host.outerHTML : "";
    const setup = vi.fn(Hello);
    expect(start(h(setup as Component, {}), host)).toBeNull();
    expect(diagnostics).toMatchObject([{ code, phase: "preflight", actual }]);
    expect(setup).not.toHaveBeenCalled();
    expect(host instanceof Element ? host.outerHTML : "").toBe(before);
  });

  it("accepts whitespace in the host", () => {
    const host = addHost("\n    ");
    expect(start(h(Hello, {}), host)).not.toBeNull();
    expect(markup(host)).toBe("<p>hello</p>");
  });

  it("rejects a second root on a live host and keeps the first one working", () => {
    const host = addHost();
    const onClick = vi.fn();
    function Button() {
      return h("button", { "on:click": onClick }, "Go");
    }
    const first = start(h(Button, {}), host);
    const html = host.innerHTML;
    expect(start(h(Hello, {}), host)).toBeNull();
    expect(codes()).toEqual(["ZR_DUPLICATE_ROOT preflight"]);
    expect(host.innerHTML).toBe(html);
    host.querySelector("button")!.click();
    expect(onClick).toHaveBeenCalledTimes(1);
    expect(first!.disposed).toBe(false);
  });

  it("rejects a live island root and leaves strict mount() checks unchanged", () => {
    const host = addHost();
    const identity = { component: "Hello", build: "b" };
    expect(mount(h(Hello, {}), host, { identity, report })).toBeNull();
    expect(codes()).toEqual(["ZR_IDENTITY preflight"]);
    host.setAttribute("data-zfb-island-skip-ssr", "Hello");
    host.setAttribute("data-zfb-transport", "json/1");
    host.setAttribute("data-zfb-protocol", "zudo-react/1");
    host.setAttribute("data-zfb-build", "b");
    live.push(mount(h(Hello, {}), host, { identity, report }));
    expect(markup(host)).toBe("<p>hello</p>");
    expect(start(h(Hello, {}), host)).toBeNull();
    expect(codes()).toEqual(["ZR_IDENTITY preflight", "ZR_DUPLICATE_ROOT preflight"]);
  });

  it("keeps a root that setup mounted into the same host", () => {
    const host = addHost();
    let inner: RootHandle | null = null;
    function Outer() {
      inner = start(h(Hello, {}), host);
      return h("p", null, "outer");
    }
    expect(start(h(Outer, {}), host)).toBeNull();
    expect(codes()).toEqual(["ZR_DUPLICATE_ROOT commit"]);
    expect(markup(host)).toBe("<p>hello</p>");
    inner!.unmount();
    expect(host.childNodes).toHaveLength(0);
  });

  it("creates SVG children in an SVG host and HTML children in foreignObject", () => {
    const wrapper = addHost("<svg><g></g><foreignObject></foreignObject></svg>");
    function Dot() {
      return h("circle", { r: 4 });
    }
    start(h(Dot, {}), wrapper.querySelector("g")!);
    start(h(Hello, {}), wrapper.querySelector("foreignObject")!);
    expect(wrapper.querySelector("circle")!.namespaceURI).toBe(SVG);
    expect(wrapper.querySelector("p")!.namespaceURI).toBe(HTML);
    expect(diagnostics).toEqual([]);
  });

  it("mounts into a shadow root and inside another root's element", () => {
    const shadow = addHost().attachShadow({ mode: "open" });
    const shadowHost = document.createElement("div");
    shadow.append(shadowHost);
    expect(start(h(Hello, {}), shadowHost)).not.toBeNull();
    expect(markup(shadowHost)).toBe("<p>hello</p>");

    let inner: RootHandle | null = null;
    function Outer() {
      const slot: { current: HTMLElement | null } = { current: null };
      getScope().onActivate(() => {
        inner = start(h(Hello, {}), slot.current!);
        return () => inner?.unmount();
      });
      return h("section", null, h("div", { ref: slot }));
    }
    const host = addHost();
    const outer = start(h(Outer, {}), host);
    expect(host.querySelector("p")?.textContent).toBe("hello");
    outer!.unmount();
    expect(inner!.disposed).toBe(true);
    expect(diagnostics).toEqual([]);
  });
});

describe("mountClient() component names", () => {
  // A minifier renames functions; displayName is the stable name.
  const minified = (displayName?: string) => {
    const t = () => {
      throw new Error("boom");
    };
    return displayName === undefined ? t : Object.assign(t, { displayName });
  };
  it.each<[string, Component, string]>([
    ["displayName before the function name", minified("App"), "App"],
    ["the function name", minified(), "t"],
    ["the function name when displayName is empty", minified(""), "t"],
    [
      "Anonymous without a name",
      (
        () => () =>
          minified()()
      )(),
      "Anonymous",
    ],
  ])("reports %s", (_name, component, expected) => {
    expect(start(h(component, {}), addHost())).toBeNull();
    expect(diagnostics).toMatchObject([{ component: expected, componentStack: [expected] }]);
  });

  it("names nested components in the same way", async () => {
    const value = signal("ok");
    const Child = Object.assign(
      () => {
        getScope().effect(() => {
          if (value.value === "bad") throw new Error("bad");
        });
        return h("p", null, "child");
      },
      { displayName: "Child.Panel" },
    );
    const Parent = Object.assign(() => h("div", null, h(Child, {})), { displayName: "Parent" });
    start(h(Parent, {}), addHost());
    value.value = "bad";
    await flush();
    expect(diagnostics).toHaveLength(1);
    expect(diagnostics[0]!.component).toBe("Child.Panel");
    expect(diagnostics[0]!.componentStack.at(-2)).toBe("Parent");
  });
});

describe("mountClient() failures leave a host that can be used again", () => {
  type Fail = (host: HTMLElement, abort: AbortController) => Child;
  const throwing = (message: string) => () => {
    throw new Error(message);
  };
  it.each<[string, Fail, string]>([
    ["setup throws", throwing("setup"), "ZR_HYDRATION_MISMATCH setup"],
    ["validation fails", () => h("p", { className: "x" } as object, "x"), "ZR_PROP_DIALECT setup"],
    ["a ref callback is passed", () => h("p", { ref: () => {} } as object, "x"), "ZR_REF setup"],
    [
      "a ref write throws after the commit",
      () =>
        h("p", {
          ref: Object.defineProperty({}, "current", { set: throwing("ref") }) as { current: null },
        }),
      "ZR_HYDRATION_MISMATCH commit",
    ],
    [
      "setup aborts",
      (_host, abort) => {
        abort.abort();
        return h("p", null, "x");
      },
      "ZR_CANCELLED commit",
    ],
    [
      "setup detaches the host",
      (host) => {
        host.remove();
        return h("p", null, "x");
      },
      "ZR_CANCELLED commit",
    ],
    [
      "onActivate throws",
      () => {
        getScope().onActivate(throwing("activate"));
        return h("p", null, "x");
      },
      "ZR_ACTIVATION_ERROR activation",
    ],
  ])("when %s", (_name, run, expected) => {
    const host = addHost();
    const abort = new AbortController();
    const cleanup = vi.fn();
    let fail = true;
    function Screen() {
      getScope().onCleanup(cleanup);
      return fail ? run(host, abort) : h("p", null, "ready");
    }
    expect(start(h(Screen, {}), host, abort.signal)).toBeNull();
    expect(codes()).toEqual([expected]);
    expect(cleanup).toHaveBeenCalledTimes(1);
    expect(host.outerHTML).toBe("<div></div>");

    fail = false;
    document.body.append(host);
    const root = start(h(Screen, {}), host);
    expect(markup(host)).toBe("<p>ready</p>");
    root!.unmount();
    expect(host.outerHTML).toBe("<div></div>");
    expect(cleanup).toHaveBeenCalledTimes(2);
    expect(diagnostics).toHaveLength(1);
  });

  it("reports a cleanup error and still empties the host", () => {
    const host = addHost();
    function Screen() {
      getScope().onCleanup(throwing("cleanup"));
      return h("p", null, "x");
    }
    start(h(Screen, {}), host)!.unmount();
    expect(codes()).toEqual(["ZR_CLEANUP_ERROR cleanup"]);
    expect(host.childNodes).toHaveLength(0);
    expect(start(h(Hello, {}), host)).not.toBeNull();
  });

  it("does not mount when the signal is already aborted, and ignores a later abort", () => {
    const host = addHost();
    const aborted = new AbortController();
    aborted.abort();
    expect(start(h(Hello, {}), host, aborted.signal)).toBeNull();
    expect(codes()).toEqual(["ZR_CANCELLED preflight"]);
    expect(host.childNodes).toHaveLength(0);

    const later = new AbortController();
    const root = start(h(Hello, {}), host, later.signal);
    later.abort();
    expect(root!.disposed).toBe(false);
    expect(markup(host)).toBe("<p>hello</p>");
  });
});

describe("mountClient() lifetime", () => {
  it("disposes and unmounts once, and a stale handle never touches the next root", () => {
    const cleanup = vi.fn();
    const onClick = vi.fn();
    function Button() {
      getScope().onCleanup(cleanup);
      return h("button", { "on:click": onClick }, "Go");
    }
    const host = addHost();
    const first = start(h(Button, {}), host)!;
    const old = host.querySelector("button")!;
    first.dispose();
    first.dispose();
    old.click();
    expect(cleanup).toHaveBeenCalledTimes(1);
    expect(onClick).not.toHaveBeenCalled();
    expect(host.contains(old)).toBe(true);
    first.unmount();
    first.unmount();
    expect(host.childNodes).toHaveLength(0);

    const second = start(h(Button, {}), host)!;
    first.unmount();
    first.dispose();
    host.querySelector("button")!.click();
    expect(onClick).toHaveBeenCalledTimes(1);
    expect(second.disposed).toBe(false);
    expect(cleanup).toHaveBeenCalledTimes(1);
  });

  it("removes only its own nodes on unmount", async () => {
    const host = addHost();
    const open = signal(false);
    function Panel() {
      return h(Show, { when: open, children: () => h("p", null, "open") });
    }
    const root = start(h(Panel, {}), host)!;
    const outside = document.createElement("aside");
    host.append(outside);
    open.value = true;
    await flush();
    expect(host.children).toHaveLength(2);
    root.unmount();
    expect([...host.childNodes]).toEqual([outside]);
  });

  it("keeps sibling roots independent", async () => {
    const shared = signal(0);
    function Value(props: { name: string }) {
      return h("p", null, props.name, shared);
    }
    const [left, right] = [addHost(), addHost()];
    const leftRoot = start(h(Value, { name: "left" }), left)!;
    start(h(Value, { name: "right" }), right);
    expect(subscriberCount(shared)).toBe(2);
    leftRoot.unmount();
    shared.value = 5;
    await flush();
    expect(left.childNodes).toHaveLength(0);
    expect(right.textContent).toBe("right5");
    expect(subscriberCount(shared)).toBe(1);
  });

  it("mounts and unmounts repeatedly without leaking subscriptions", async () => {
    const value = signal(0);
    const cleanup = vi.fn();
    function Value() {
      getScope().onCleanup(cleanup);
      return h("p", { title: value }, value);
    }
    const host = addHost();
    for (let index = 0; index < 25; index++) {
      const root = start(h(Value, {}), host)!;
      value.value++;
      await flush();
      expect(host.textContent).toBe(String(index + 1));
      root.unmount();
      expect(subscriberCount(value)).toBe(0);
    }
    expect(cleanup).toHaveBeenCalledTimes(25);
    expect(diagnostics).toEqual([]);
  });

  it("keeps DOM, typed text and listeners while the caller moves the host", async () => {
    const label = signal("0");
    const counts = { setup: 0, activate: 0, cleanup: 0, click: 0 };
    function Editor() {
      counts.setup++;
      const scope = getScope();
      scope.onActivate(() => void counts.activate++);
      scope.onCleanup(() => void counts.cleanup++);
      return h(
        "form",
        null,
        h("input", { type: "text", defaultValue: "start" }),
        h("button", { type: "button", "on:click": () => void counts.click++ }, label),
      );
    }
    const parents = [addHost(), addHost()];
    const host = addHost();
    const root = start(h(Editor, {}), host)!;
    const input = host.querySelector("input")!;
    const button = host.querySelector("button")!;
    input.value = "typed";
    for (let index = 0; index < 60; index++) {
      parents[index % 2]!.append(host);
      label.value = String(index);
      await flush();
      button.click();
      expect(host.querySelector("input")).toBe(input);
      expect(button.textContent).toBe(String(index));
    }
    expect(input.value).toBe("typed");
    expect(counts).toEqual({ setup: 1, activate: 1, cleanup: 0, click: 60 });
    root.unmount();
    expect(counts.cleanup).toBe(1);
    expect(diagnostics).toEqual([]);
  });

  it("mounts once a delayed host is connected", () => {
    const host = document.createElement("div");
    expect(start(h(Hello, {}), host)).toBeNull();
    expect(codes()).toEqual(["ZR_CANCELLED preflight"]);
    document.body.append(host);
    expect(start(h(Hello, {}), host)).not.toBeNull();
    expect(markup(host)).toBe("<p>hello</p>");
  });
});
