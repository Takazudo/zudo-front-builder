import { afterEach, describe, expect, it, vi } from "vite-plus/test";
import { Island } from "../../island.js";
import { getScope, h, signal } from "../../zudo-react/index.js";
import { createIslandTest, renderClient, withIslandTestContext } from "../../zudo-react/testing.js";
import { renderToString } from "../../zudo-react/server.js";
import { subscriberCount } from "../../zudo-react/reactive.js";

const tests: Array<ReturnType<typeof createIslandTest>> = [];
afterEach(() => {
  for (const test of tests) test.dispose();
  tests.length = 0;
  document.body.replaceChildren();
});

describe("createIslandTest", () => {
  it("renders transport HTML, hydrates without replacing nodes, flushes, and disposes", async () => {
    const value = signal("first");
    let clicks = 0;
    function Counter(props: { label: string }) {
      return h(
        "button",
        {
          "on:click": () => {
            clicks++;
          },
        },
        props.label,
        value,
      );
    }
    const test = createIslandTest(Counter, { label: "go" }, { document });
    tests.push(test);
    expect(test.html).toContain('data-zfb-island="Counter"');
    const button = test.host.querySelector("button")!;
    const root = test.hydrate();
    expect(root).not.toBeNull();
    expect(test.host.querySelector("button")).toBe(button);
    expect(test.diagnostics).toEqual([]);
    button.dispatchEvent(new Event("click", { bubbles: true }));
    expect(clicks).toBe(1);
    value.value = "second";
    await test.flush();
    expect(button.textContent).toBe("gosecond");
    expect(subscriberCount(value)).toBe(1);
    test.dispose();
    test.dispose();
    expect(root?.disposed).toBe(true);
    expect(test.host.isConnected).toBe(false);
    expect(subscriberCount(value)).toBe(0);
    button.dispatchEvent(new Event("click", { bubbles: true }));
    value.value = "after-dispose";
    await test.flush();
    expect(button.textContent).toBe("gosecond");
    expect(clicks).toBe(1);
  });

  it("fails hydration after host mutation without mounting and allows explicit identity override", () => {
    function Card() {
      return h("p", null, "server");
    }
    const test = createIslandTest(Card, {}, { document });
    tests.push(test);
    test.host.querySelector("p")!.textContent = "changed";
    const before = test.host.innerHTML;
    expect(test.hydrate()).toBeNull();
    expect(test.host.innerHTML).toBe(before);
    expect(test.diagnostics.at(-1)?.code).toBe("ZR_HYDRATION_MISMATCH");
    test.identity = { component: "Wrong", build: "test" };
    expect(test.mount()).toBeNull();
    expect(test.diagnostics.at(-1)?.code).toBe("ZR_IDENTITY");
    test.dispose();
    expect(test.host.isConnected).toBe(false);
  });

  it("uses an explicit client identity override for negative tests", () => {
    function Card() {
      return h("p", null, "server");
    }
    const test = createIslandTest(
      Card,
      {},
      {
        document,
        identity: { component: "Card", build: "wrong-build" },
      },
    );
    tests.push(test);
    expect(test.host.getAttribute("data-zfb-build")).toBe("test");
    expect(test.hydrate()).toBeNull();
    expect(test.diagnostics.at(-1)?.code).toBe("ZR_IDENTITY");
  });

  it("mount replaces parsed host children and disposal removes a moved host", () => {
    function Card() {
      return h("p", null, "client");
    }
    const test = createIslandTest(Card, {}, { document });
    tests.push(test);
    const original = test.host.querySelector("p");
    const root = test.mount();
    expect(root).not.toBeNull();
    expect(test.host.querySelector("p")).not.toBe(original);
    expect(test.diagnostics).toEqual([]);
    document.body.append(test.host);
    test.dispose();
    expect(test.host.isConnected).toBe(false);
  });

  it("reports malformed serialized props without activating", () => {
    function Card() {
      return h("p", null, "client");
    }
    const test = createIslandTest(Card, {}, { document });
    tests.push(test);
    test.host.setAttribute("data-props", "{");
    expect(test.hydrate()).toBeNull();
    expect(test.diagnostics.at(-1)).toMatchObject({ code: "ZR_PROPS", phase: "preflight" });
    expect(test.host.querySelector("p")?.textContent).toBe("client");
  });

  it("removes its host even if a test moves it before disposal", () => {
    function Card() {
      return h("p", null, "client");
    }
    const test = createIslandTest(Card, {}, { document });
    tests.push(test);
    document.body.append(test.host);
    test.dispose();
    expect(test.host.isConnected).toBe(false);
  });
});

describe("renderClient", () => {
  it("mounts with callback and signal props, flushes, and disposes once", async () => {
    const value = signal(1);
    const cleanup = vi.fn();
    const onPick = vi.fn();
    function Picker(props: { onPick(): void }) {
      getScope().onCleanup(cleanup);
      return h("button", { "on:click": () => props.onPick() }, value);
    }
    const test = renderClient(h(Picker, { onPick }), { document });
    const button = test.host.querySelector("button")!;
    expect(test.host.parentNode).toBe(document.body);
    expect(test.root?.identity).toEqual({ component: "Picker", build: "client" });
    button.click();
    value.value = 2;
    await test.flush();
    expect(onPick).toHaveBeenCalledTimes(1);
    expect(button.textContent).toBe("2");
    expect(test.diagnostics).toEqual([]);

    test.dispose();
    test.dispose();
    expect(test.root?.disposed).toBe(true);
    expect(cleanup).toHaveBeenCalledTimes(1);
    expect(subscriberCount(value)).toBe(0);
    expect(document.body.childNodes).toHaveLength(0);
  });

  it("returns the failure instead of throwing", () => {
    function Broken(): never {
      throw new Error("broken");
    }
    const test = renderClient(h(Broken, {}), { document });
    expect(test.root).toBeNull();
    expect(test.diagnostics).toMatchObject([{ component: "Broken", phase: "setup" }]);
    expect(test.host.isConnected).toBe(true);
    expect(test.host.childNodes).toHaveLength(0);
    test.dispose();
    expect(document.body.childNodes).toHaveLength(0);
  });

  it("collects diagnostics that arrive after the mount", async () => {
    const value = signal("ok");
    function Panel() {
      getScope().effect(() => {
        if (value.value === "bad") throw new Error("bad value");
      });
      getScope().onCleanup(() => {
        throw new Error("bad cleanup");
      });
      return h("p", null, value);
    }
    const test = renderClient(h(Panel, {}), { document });
    await test.flush();
    expect(test.diagnostics).toEqual([]);
    value.value = "bad";
    await test.flush();
    expect(test.diagnostics.map(({ phase }) => phase)).toEqual(["update"]);
    test.dispose();
    expect(test.diagnostics.map(({ phase }) => phase)).toEqual(["update", "cleanup"]);
  });

  it("passes the event and reads the latest state in a callback", async () => {
    const step = signal(1);
    const calls: Array<[string, number]> = [];
    function Field(props: { onType(text: string): void }) {
      return h("input", {
        type: "text",
        "on:input": (event) => props.onType((event.currentTarget as HTMLInputElement).value),
      });
    }
    const onType = (text: string) => calls.push([text, step.value]);
    const test = renderClient(h(Field, { onType }), { document });
    const input = test.host.querySelector("input")!;
    const type = (text: string) => {
      input.value = text;
      input.dispatchEvent(new Event("input", { bubbles: true }));
    };
    type("a");
    step.value = 2;
    await test.flush();
    type("ab");
    expect(calls).toEqual([
      ["a", 1],
      ["ab", 2],
    ]);
    test.dispose();
  });

  it("keeps roots in two documents independent", async () => {
    const other = document.implementation.createHTMLDocument();
    const value = signal("one");
    function Card() {
      return h("p", null, value);
    }
    const first = renderClient(h(Card, {}), { document });
    const second = renderClient(h(Card, {}), { document: other });
    expect(second.host.ownerDocument).toBe(other);
    expect(second.host.querySelector("p")!.ownerDocument).toBe(other);
    first.dispose();
    value.value = "two";
    await second.flush();
    expect(second.host.textContent).toBe("two");
    expect(document.body.childNodes).toHaveLength(0);
    second.dispose();
    expect(other.body.childNodes).toHaveLength(0);
    expect(subscriberCount(value)).toBe(0);
  });

  it("removes only its own host, wherever the test moved it", () => {
    function Card() {
      return h("p", null, "card");
    }
    const other = document.createElement("main");
    document.body.append(other);
    const first = renderClient(h(Card, {}), { document });
    const second = renderClient(h(Card, {}), { document });
    other.append(first.host);
    first.dispose();
    expect(other.childNodes).toHaveLength(0);
    expect(other.isConnected).toBe(true);
    expect(second.host.textContent).toBe("card");
    second.dispose();
    expect([...document.body.childNodes]).toEqual([other]);
  });
});

describe("withIslandTestContext", () => {
  it("registers actual component names for a full page and restores other site fields", () => {
    function Card() {
      return h("p", null, "card");
    }
    const scope = globalThis as typeof globalThis & { __zfb?: Record<string, unknown> };
    const previous = scope.__zfb;
    scope.__zfb = { site: "https://example.test", base: "/docs" };
    const installed = scope.__zfb;
    try {
      const html = withIslandTestContext(
        { components: { unrelatedKey: Card }, build: "b2" },
        () => {
          expect(scope.__zfb).toMatchObject({
            site: "https://example.test",
            base: "/docs",
            zudoReactBuild: "b2",
            zudoReactIslands: ["Card"],
          });
          return renderToString(h("main", null, h(Island, { children: h(Card, {}) })));
        },
      );
      expect(html).toContain('data-zfb-island="Card"');
      expect(html).toContain('data-zfb-build="b2"');
      expect(scope.__zfb).toBe(installed);
    } finally {
      if (previous === undefined) delete scope.__zfb;
      else scope.__zfb = previous;
    }
  });

  it("restores metadata after throws and rejects async callbacks", () => {
    function Card() {
      return h("p", null, "card");
    }
    const scope = globalThis as typeof globalThis & { __zfb?: Record<string, unknown> };
    const previous = scope.__zfb;
    delete scope.__zfb;
    try {
      expect(() =>
        withIslandTestContext({ components: [Card] }, () => {
          throw new Error("failed");
        }),
      ).toThrow("failed");
      expect(Object.hasOwn(scope, "__zfb")).toBe(false);
      const callback = vi.fn(() => Promise.resolve("later"));
      expect(() => withIslandTestContext({ components: [Card] }, callback)).toThrow("synchronous");
      expect(Object.hasOwn(scope, "__zfb")).toBe(false);
    } finally {
      if (previous === undefined) delete scope.__zfb;
      else scope.__zfb = previous;
    }
  });

  it("restores the original site metadata object when the callback throws", () => {
    function Card() {
      return h("p", null, "card");
    }
    const scope = globalThis as typeof globalThis & { __zfb?: Record<string, unknown> };
    const previous = scope.__zfb;
    const installed = { site: "https://example.test", base: "/docs" };
    scope.__zfb = installed;
    try {
      expect(() =>
        withIslandTestContext({ components: [Card] }, () => {
          expect(scope.__zfb).toMatchObject({ zudoReactIslands: ["Card"] });
          throw new Error("render failed");
        }),
      ).toThrow("render failed");
      expect(scope.__zfb).toBe(installed);
      expect(scope.__zfb).toEqual({ site: "https://example.test", base: "/docs" });
    } finally {
      if (previous === undefined) delete scope.__zfb;
      else scope.__zfb = previous;
    }
  });
});
