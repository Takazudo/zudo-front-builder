// The code blocks of the application recipes in the docs: they are the files tested here.
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";
import { flush, getScope, h, signal, type Signal } from "../../zudo-react/index.js";
import { createIslandTest, renderClient } from "../../zudo-react/testing.js";
import { subscriberCount } from "../../zudo-react/reactive.js";
import { startApp } from "../../../type-tests-zudo-react/recipes/client-app.js";
import { CountrySelect } from "../../../type-tests-zudo-react/recipes/country-select.js";
import {
  CustomerPage,
  type Customer,
} from "../../../type-tests-zudo-react/recipes/customer-page.js";
import { CartBadge, fromStore } from "../../../type-tests-zudo-react/recipes/external-store.js";
import { Keyed } from "../../../type-tests-zudo-react/recipes/keyed.js";
import { LongList, type Row } from "../../../type-tests-zudo-react/recipes/long-list.js";
import { createPanel, createWorkspace } from "../../../type-tests-zudo-react/recipes/panels.js";

const views: Array<{ dispose(): void }> = [];
function render(node: Parameters<typeof renderClient>[0]) {
  const view = renderClient(node, { document });
  views.push(view);
  expect(view.diagnostics).toEqual([]);
  return view;
}
beforeEach(() => document.body.replaceChildren());
afterEach(() => {
  for (const view of views.splice(0)) view.dispose();
});

describe("the docs show the tested files", () => {
  it.each([
    ["client-app", "client-rendering"],
    ["panels", "client-rendering"],
    ["keyed", "application-patterns"],
    ["customer-page", "application-patterns"],
    ["external-store", "application-patterns"],
    ["country-select", "conditionals-and-lists"],
    ["long-list", "conditionals-and-lists"],
  ])("%s.tsx in %s.mdx", (recipe, page) => {
    const code = readFileSync(resolve(`type-tests-zudo-react/recipes/${recipe}.tsx`), "utf8");
    const missing = ["docs", "docs-ja"].filter((locale) => {
      const file = resolve(`../../docs/src/content/${locale}/zudo-react/${page}.mdx`);
      return !readFileSync(file, "utf8").includes(`~~~tsx\n${code}~~~\n`);
    });
    expect(missing).toEqual([]);
  });
});

describe("client-app", () => {
  it("starts, updates and stops", async () => {
    const host = document.body.appendChild(document.createElement("div"));
    const root = startApp(host)!;
    const button = host.querySelector("button")!;
    expect(host.querySelector("output")?.textContent).toBe("0 items");
    button.click();
    await vi.waitFor(() => expect(host.querySelector("output")?.textContent).toBe("1 item"));
    expect(host.querySelector("button")).toBe(button);
    root.unmount();
    expect(host.childNodes).toHaveLength(0);
  });
});

describe("panels", () => {
  it("keeps a panel while other code moves, hides and removes its containers", async () => {
    const [left, right] = [document.createElement("section"), document.createElement("section")];
    const workspace = createWorkspace();
    const { inspector, status, selected } = workspace;
    const error = vi.spyOn(console, "error");
    // The container is not in the document yet.
    expect(inspector.showIn(left)).toBe(false);
    expect(error).not.toHaveBeenCalled();
    error.mockRestore();
    document.body.append(left, right);
    expect(inspector.showIn(left)).toBe(true);
    expect(status.showIn(right)).toBe(true);
    expect(subscriberCount(selected)).toBe(2);

    const input = left.querySelector("input")!;
    input.value = "typed";
    inspector.showIn(right);
    expect(right.querySelector("input")).toBe(input);
    input.focus();
    inspector.showIn(right);
    expect(document.activeElement).toBe(input);
    left.remove();

    inspector.hide();
    selected.value = "node 4";
    await flush();
    inspector.showIn(right);
    expect(right.textContent).toContain("Note for node 4");
    expect(right.textContent).toContain("Selected: node 4");
    expect(right.querySelector("input")!.value).toBe("typed");
    right.querySelector("button")!.click();
    expect(selected.value).toBe("nothing");

    inspector.close();
    inspector.close();
    expect(subscriberCount(selected)).toBe(1);
    expect(right.textContent).toContain("Selected:");
    workspace.close();
    expect(subscriberCount(selected)).toBe(0);
    expect(right.childNodes).toHaveLength(0);
  });

  it("starts over after close()", () => {
    const setup = vi.fn(() => h("p", null, "panel"));
    const panel = createPanel(h(setup, {}));
    panel.showIn(document.body);
    panel.showIn(document.body);
    expect(setup).toHaveBeenCalledTimes(1);
    panel.close();
    expect(panel.showIn(document.body)).toBe(true);
    expect(setup).toHaveBeenCalledTimes(2);
    panel.close();
    expect(document.body.childNodes).toHaveLength(0);
  });
});

describe("keyed", () => {
  type Item = { id: number | string; name: string };
  function keyedView(first: Item | null | undefined) {
    const of: Signal<Item | null | undefined> = signal(first);
    const setup = vi.fn();
    const cleanup = vi.fn();
    function Page() {
      return h(Keyed<Item>, {
        of,
        by: (item) => item.id,
        children: (item) => {
          setup(item.value.id);
          getScope().onCleanup(() => cleanup(item.value.id));
          return h("input", { type: "text", defaultValue: item.value.name });
        },
      });
    }
    return { of, setup, cleanup, view: render(h(Page, {})) };
  }

  it("keeps the child for the same key and replaces it for another key", async () => {
    const { of, setup, cleanup, view } = keyedView({ id: 1, name: "one" });
    const input = view.host.querySelector("input")!;
    of.value = { id: 1, name: "renamed" };
    await view.flush();
    expect(view.host.querySelector("input")).toBe(input);
    expect(setup).toHaveBeenCalledTimes(1);

    of.value = { id: 2, name: "two" };
    await view.flush();
    expect(view.host.querySelectorAll("input")).toHaveLength(1);
    expect(view.host.querySelector("input")).not.toBe(input);
    expect(setup.mock.calls).toEqual([[1], [2]]);
    expect(cleanup.mock.calls).toEqual([[1]]);

    view.dispose();
    expect(cleanup.mock.calls).toEqual([[1], [2]]);
    expect(subscriberCount(of)).toBe(0);
  });

  it.each([null, undefined])("renders nothing for %s and starts over afterwards", async (empty) => {
    const { of, setup, cleanup, view } = keyedView(empty);
    expect(view.host.querySelector("input")).toBeNull();
    of.value = { id: 1, name: "one" };
    await view.flush();
    of.value = empty;
    await view.flush();
    expect(view.host.querySelector("input")).toBeNull();
    of.value = { id: 1, name: "one" };
    await view.flush();
    expect(view.host.querySelector("input")).not.toBeNull();
    expect(setup).toHaveBeenCalledTimes(2);
    expect(cleanup).toHaveBeenCalledTimes(1);
    expect(view.diagnostics).toEqual([]);
  });

  it("accepts 0 and an empty string as values and keys", async () => {
    const of = signal<number | string | null>(0);
    function Page() {
      return h(Keyed<number | string>, {
        of,
        by: (value) => value,
        children: (value) => h("p", null, "[", value, "]"),
      });
    }
    const view = render(h(Page, {}));
    expect(view.host.textContent).toBe("[0]");
    of.value = "";
    await view.flush();
    expect(view.host.textContent).toBe("[]");
    of.value = null;
    await view.flush();
    expect(view.host.textContent).toBe("");
  });

  it("updates live bindings and keeps a draft for the same customer", async () => {
    const selected = signal<Customer | null>(null);
    const view = render(h(CustomerPage, { selected }));
    expect(view.host.textContent).toBe("Select a customer.");
    selected.value = { id: 1, name: "Ada" };
    await view.flush();
    const input = view.host.querySelector("input")!;
    expect(view.host.textContent).toBe("Ada");
    input.value = "Ada L.";
    input.dispatchEvent(new Event("input", { bubbles: true }));
    selected.value = { id: 1, name: "Ada (updated)" };
    await view.flush();
    expect(view.host.querySelector("h2")?.textContent).toBe("Ada (updated)");
    expect(view.host.querySelector("input")).toBe(input);
    expect(input.value).toBe("Ada L.");
    selected.value = { id: 2, name: "Grace" };
    await view.flush();
    expect(view.host.querySelector("input")!.value).toBe("Grace");
  });

  it("renders on the server, hydrates in place and updates", async () => {
    const selected = signal<Customer | null>(null);
    function CustomerIsland(props: { customer: Customer }) {
      selected.value = props.customer;
      return h(CustomerPage, { selected });
    }
    const test = createIslandTest(
      CustomerIsland,
      { customer: { id: 1, name: "Ada" } },
      { document },
    );
    views.push(test);
    expect(test.html).toContain("<h2>");
    const heading = test.host.querySelector("h2")!;
    expect(test.hydrate()).not.toBeNull();
    expect(test.host.querySelector("h2")).toBe(heading);
    selected.value = { id: 1, name: "Ada L." };
    await test.flush();
    expect(heading.textContent).toBe("Ada L.");
    selected.value = { id: 2, name: "Grace" };
    await test.flush();
    expect(test.host.querySelector("h2")).not.toBe(heading);
    expect(test.host.querySelector("h2")?.textContent).toBe("Grace");
    expect(test.diagnostics).toEqual([]);
  });
});

describe("external-store", () => {
  function createStore<T>(value: T) {
    const listeners = new Set<() => void>();
    return {
      listeners,
      get: vi.fn(() => value),
      set(next: T) {
        value = next;
        for (const listener of listeners) listener();
      },
      subscribe(listener: () => void) {
        listeners.add(listener);
        return () => void listeners.delete(listener);
      },
    };
  }

  it("does not read the store during setup, then follows it until disposal", async () => {
    const store = createStore(3);
    const test = createIslandTest(
      function Badge() {
        return h(CartBadge, { store });
      },
      {},
      { document },
    );
    views.push(test);
    expect(store.get).not.toHaveBeenCalled();
    expect(test.host.textContent).toBe("0");
    expect(test.hydrate()).not.toBeNull();
    await test.flush();
    expect(test.host.textContent).toBe("3");
    store.set(4);
    await test.flush();
    expect(test.host.textContent).toBe("4");
    test.dispose();
    test.dispose();
    expect(store.listeners.size).toBe(0);
  });

  it("sees a child that writes to the store while the tree activates", async () => {
    const store = createStore(0);
    function Writer() {
      getScope().onActivate(() => store.set(7));
      return null;
    }
    function Parent() {
      const count = fromStore(getScope(), store, 0);
      return h("p", null, count, h(Writer, {}));
    }
    const view = render(h(Parent, {}));
    await view.flush();
    expect(view.host.textContent).toBe("7");
  });

  it("sees a store that changes or notifies inside subscribe()", async () => {
    for (const notify of [true, false]) {
      let value = 1;
      const store = {
        get: () => value,
        subscribe(listener: () => void) {
          value = 2;
          if (notify) listener();
          return () => {};
        },
      };
      const view = render(h(CartBadge, { store }));
      await view.flush();
      expect(view.host.textContent).toBe("2");
    }
  });

  it("unsubscribes when the first read fails", () => {
    const store = createStore(0);
    store.get.mockImplementation(() => {
      throw new Error("read failed");
    });
    const view = renderClient(h(CartBadge, { store }), { document });
    views.push(view);
    expect(view.root).toBeNull();
    expect(view.diagnostics).toMatchObject([{ code: "ZR_ACTIVATION_ERROR" }]);
    expect(store.listeners.size).toBe(0);
  });

  it("serves several roots and does not update for an unchanged snapshot", async () => {
    const snapshot = { count: 1 };
    const store = createStore(snapshot);
    let runs = 0;
    function Reader() {
      const value = fromStore(getScope(), store, snapshot);
      getScope().effect(() => {
        void value.value;
        runs++;
      });
      return h("p", null, "reader");
    }
    const [first, second] = [render(h(Reader, {})), render(h(Reader, {}))];
    await first.flush();
    expect(store.listeners.size).toBe(2);
    expect(runs).toBe(2);
    store.set(snapshot);
    await first.flush();
    expect(runs).toBe(2);
    first.dispose();
    store.set({ count: 2 });
    await second.flush();
    expect(runs).toBe(3);
    expect(store.listeners.size).toBe(1);
  });
});

describe("country-select", () => {
  it("hydrates server options", () => {
    function Page() {
      const countries = signal([{ code: "jp", name: "Japan" }]);
      return h(CountrySelect, { countries, value: signal("jp") });
    }
    const test = createIslandTest(Page, {}, { document });
    views.push(test);
    const select = test.host.querySelector("select");
    expect(test.hydrate()).not.toBeNull();
    expect(test.host.querySelector("select")).toBe(select);
    expect(select!.value).toBe("jp");
  });

  it("rebuilds the options from an array and keeps the chosen value", async () => {
    const countries = signal([
      { code: "jp", name: "Japan" },
      { code: "nz", name: "New Zealand" },
    ]);
    const value = signal("nz");
    const view = render(h(CountrySelect, { countries, value }));
    const select = view.host.querySelector("select")!;
    expect(select.value).toBe("nz");
    countries.value = [...countries.value];
    await view.flush();
    expect(view.host.querySelector("select")).toBe(select);

    countries.value = [{ code: "fr", name: "France" }, ...countries.value];
    await view.flush();
    const next = view.host.querySelector("select")!;
    expect([...next.options].map((option) => option.textContent)).toEqual([
      "Choose a country",
      "France",
      "Japan",
      "New Zealand",
    ]);
    expect(next.value).toBe("nz");
    next.value = "fr";
    next.dispatchEvent(new Event("change", { bubbles: true }));
    expect(value.value).toBe("fr");

    countries.value = [{ code: "it", name: "Italy" }];
    value.value = "";
    await view.flush();
    expect(view.host.querySelector("select")!.value).toBe("");
    expect(view.host.querySelectorAll("option")).toHaveLength(2);
    expect(view.diagnostics).toEqual([]);
  });
});

describe("long-list", () => {
  it("adds one step for each frame, keeps earlier rows and stops with the component", async () => {
    const frames: Array<() => void> = [];
    const cancel = vi.fn();
    vi.stubGlobal("requestAnimationFrame", (callback: () => void) => frames.push(callback));
    vi.stubGlobal("cancelAnimationFrame", cancel);
    try {
      const rows = signal<Row[]>(
        Array.from({ length: 250 }, (_, index) => ({ id: `r${index}`, title: `Row ${index}` })),
      );
      const view = render(h(LongList, { rows }));
      const count = () => view.host.querySelectorAll("li").length;
      const first = view.host.querySelector("li");
      await view.flush();
      const seen = [count()];
      while (frames.length > 0) {
        frames.shift()!();
        await view.flush();
        seen.push(count());
      }
      expect(seen).toEqual([100, 200, 250]);
      expect(view.host.querySelector("li")).toBe(first);
      rows.value = [...rows.value, ...rows.value.map((row) => ({ ...row, id: `${row.id}b` }))];
      await view.flush();
      expect(frames).toHaveLength(1);
      cancel.mockClear();
      view.dispose();
      expect(cancel).toHaveBeenCalledTimes(1);
    } finally {
      vi.unstubAllGlobals();
    }
  });
});
