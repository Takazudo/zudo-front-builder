// Updates of a live <For> (#5270): which rows are kept, created and disposed, what survives a
// rejected update, and how much list scanning one update does. Focus and selection are checked
// only as far as the simulated DOM implements them.
import { beforeEach, describe, expect, it, vi } from "vite-plus/test";
import {
  ErrorBoundary,
  For,
  computed,
  flush,
  getScope,
  h,
  signal,
  type Child,
  type Diagnostic,
  type Signal,
} from "../../zudo-react/index.js";
import { hydrate, mount } from "../../zudo-react/client.js";
import { subscriberCount } from "../../zudo-react/reactive.js";
import { islandRoot, renderToString } from "../../zudo-react/server.js";

type Key = string | number;
type Row = { key: Key; label: string };
const identity = { component: "Demo", build: "b1" };
let diagnostics: Diagnostic[];

beforeEach(() => {
  document.body.replaceChildren();
  diagnostics = [];
});

function start(view: () => Child, mode: "hydrate" | "mount" = "mount") {
  function Demo() {
    return view();
  }
  const wrapper = document.createElement("div");
  document.body.append(wrapper);
  wrapper.innerHTML = renderToString(
    islandRoot(h(Demo, null), { identity, skipSsr: mode === "mount" }),
  );
  const root = wrapper.firstElementChild!;
  const options = { identity, report: (item: Diagnostic) => diagnostics.push(item) };
  const handle = (mode === "mount" ? mount : hydrate)(h(Demo, null), root, options);
  expect(diagnostics).toEqual([]);
  return { root, handle: handle! };
}

const row = (key: Key, label = `label ${key}`): Row => ({ key, label });
const rows = (...keys: Key[]): Row[] => keys.map((key) => row(key));

// Every update is compared with a fresh server render of the same rows (without region ids) and
// with the key sets before and after it.
function trackedList(initial: Row[], mode: "hydrate" | "mount" = "mount") {
  const each = signal(initial);
  let setups: Key[] = [];
  let cleanups: Key[] = [];
  function Demo() {
    return h(
      "ul",
      null,
      For({
        each,
        by: (item) => item.key,
        children: (item, index) => {
          const key = item.value.key;
          setups.push(key);
          getScope().onCleanup(() => cleanups.push(key));
          return h(
            "li",
            null,
            index,
            ":",
            computed(() => item.value.label),
          );
        },
      }),
    );
  }
  const { root, handle } = start(Demo, mode);
  const items = () => [...root.querySelectorAll("li")];
  const shape = (html: string) => html.replace(/zr:1:\d+/g, "zr");
  const seen = new Set<Node>(items());
  return {
    each,
    root,
    handle,
    items,
    taken() {
      const taken = { setups, cleanups };
      setups = [];
      cleanups = [];
      return taken;
    },
    async update(next: Row[]) {
      const before = new Map(each.value.map((item, index) => [item.key, items()[index]!]));
      this.taken();
      each.value = next;
      await flush();
      const kept = new Set(next.map((item) => item.key));
      expect(this.taken()).toEqual({
        setups: next.map((item) => item.key).filter((key) => !before.has(key)),
        cleanups: [...before.keys()].filter((key) => !kept.has(key)),
      });
      const after = items();
      next.forEach((item, index) => {
        const node = after[index]!;
        if (before.has(item.key)) expect(node).toBe(before.get(item.key));
        else expect(seen.has(node)).toBe(false);
        seen.add(node);
      });
      const live = root.innerHTML;
      const fresh = document.createElement("div");
      fresh.innerHTML = renderToString(islandRoot(h(Demo, null), { identity }));
      this.taken();
      expect(shape(live)).toBe(shape(fresh.firstElementChild!.innerHTML));
      expect(diagnostics).toEqual([]);
    },
  };
}

describe("For update: kept, created and removed rows", () => {
  const cases: Array<[string, Row[], Row[]]> = [
    ["fills an empty list", [], rows("a", "b", "c")],
    ["appends", rows("a", "b"), rows("a", "b", "c", "d")],
    ["prepends", rows("a", "b"), rows("c", "d", "a", "b")],
    ["inserts in the middle", rows("a", "b"), rows("a", "c", "d", "b")],
    ["deletes from the middle", rows("a", "b", "c", "d"), rows("a", "d")],
    ["reverses", rows("a", "b", "c", "d"), rows("d", "c", "b", "a")],
    ["replaces every row", rows("a", "b"), rows("c", "d", "e")],
    ["empties", rows("a", "b"), []],
    ["keeps 1 and '1' apart", rows(1, "1", 2), rows("1", "2", 1)],
    ["replaces the values of kept keys", rows("a", "b"), [row("b", "B2"), row("a", "A2")]],
  ];
  it.each(cases)("%s", async (_, from, to) => {
    const list = trackedList(from);
    await list.update(to);
    await list.update(from);
    list.handle.unmount();
  });

  it.each(["mount", "hydrate"] as const)(
    "matches a fresh render over random edits: %s",
    async (mode) => {
      // mulberry32: a fixed sequence, so a failure repeats.
      let state = 5270;
      const random = (limit: number) => {
        state = (state + 0x6d2b79f5) | 0;
        let t = Math.imul(state ^ (state >>> 15), 1 | state);
        t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
        return ((t ^ (t >>> 14)) >>> 0) % limit;
      };
      const pool: Key[] = Array.from({ length: 12 }, (_, i) => (i % 2 ? i >> 1 : String(i >> 1)));
      const list = trackedList(rows(...pool.slice(0, 6)), mode);
      for (let step = 0; step < 150; step++) {
        const next = list.each.value.filter(() => random(4) > 0);
        for (const key of pool)
          if (random(4) === 0 && !next.some((item) => item.key === key))
            next.splice(random(next.length + 1), 0, row(key));
        for (let swaps = random(4) * random(4); swaps > 0; swaps--)
          next.splice(random(next.length + 1), 0, ...next.splice(random(next.length + 1), 1));
        await list.update(
          next.map((item) => (random(3) === 0 ? row(item.key, `step ${step}`) : item)),
        );
      }
      list.handle.unmount();
      const names = (keys: Key[]) => keys.map((key) => JSON.stringify(key)).sort();
      expect(names(list.taken().cleanups)).toEqual(names(list.each.value.map((item) => item.key)));
    },
  );

  it("creates a removed key again from scratch", async () => {
    const list = trackedList(rows("a", "b"));
    const removed = list.items()[1]!;
    await list.update(rows("a"));
    await list.update(rows("a", "b"));
    expect(list.items()[1]).not.toBe(removed);
    expect(removed.isConnected).toBe(false);
  });

  it("keeps a setup-time read as a snapshot while a computed follows the item", async () => {
    const each = signal([row("a", "one")]);
    const { root } = start(() =>
      For({
        each,
        by: (item) => item.key,
        children: (item) => {
          const snapshot = item.value.label;
          return h(
            "p",
            null,
            snapshot,
            " / ",
            computed(() => item.value.label),
          );
        },
      }),
    );
    each.value = [row("a", "two")];
    await flush();
    expect(root.textContent).toBe("one / two");
  });
});

describe("For update: DOM state of kept rows", () => {
  function inputs(keys: string[]) {
    const each = signal(keys);
    const { root } = start(() =>
      h(
        "div",
        null,
        h("button", { type: "button" }, "outside"),
        For({
          each,
          by: (key) => key,
          children: (key) => h("input", { type: "text", name: key.value }),
        }),
      ),
    );
    const input = (name: string) => root.querySelector<HTMLInputElement>(`[name="${name}"]`)!;
    const order = () => [...root.querySelectorAll("input")].map((node) => node.name).join("");
    return { each, root, input, order };
  }

  it("keeps a typed value, the focus and the selection through reorders around the row", async () => {
    const { each, input, order } = inputs(["a", "b", "c", "d"]);
    const typed = input("b");
    typed.value = "typed text";
    typed.focus();
    typed.setSelectionRange(2, 5);
    const removals: Node[] = [];
    const observer = new MutationObserver((records) => {
      for (const record of records) removals.push(...record.removedNodes);
    });
    observer.observe(typed.parentNode!, { childList: true });
    for (const next of ["dcba", "xbd", "bdx", "dxyb"]) {
      each.value = next.split("");
      await flush();
      expect(order()).toBe(next);
      expect(input("b")).toBe(typed);
      expect(typed.value).toBe("typed text");
      expect(document.activeElement).toBe(typed);
      expect([typed.selectionStart, typed.selectionEnd]).toEqual([2, 5]);
    }
    for (const record of observer.takeRecords()) removals.push(...record.removedNodes);
    observer.disconnect();
    expect(removals.length).toBeGreaterThan(0);
    expect(removals).not.toContain(typed);
    expect(diagnostics).toEqual([]);
  });

  it("leaves focus outside the list alone", async () => {
    const { each, root, order } = inputs(["a", "b", "c"]);
    const button = root.querySelector("button")!;
    button.focus();
    each.value = ["c", "x", "a"];
    await flush();
    expect(order()).toBe("cxa");
    expect(document.activeElement).toBe(button);
  });
});

describe("For update: rejected updates keep the old list alive", () => {
  it.each<[string, unknown[], string]>([
    ["NaN", [Number.NaN], "ZR_KEY_TYPE"],
    ["an object", [{}], "ZR_KEY_TYPE"],
    ["null", [null], "ZR_KEY_TYPE"],
    ["a duplicate", ["new", "a", "a"], "ZR_DUPLICATE_KEY"],
    ["a duplicate new", ["new", "new"], "ZR_DUPLICATE_KEY"],
  ])("rejects %s key", async (_, keys, code) => {
    const list = trackedList(rows("a", "b"));
    const html = list.root.innerHTML;
    list.taken();
    list.each.value = keys.map((key) => row(key as Key));
    await flush();
    expect(diagnostics.map((item) => item.code)).toEqual([code]);
    expect(list.root.innerHTML).toBe(html);
    expect(list.taken()).toEqual({ setups: [], cleanups: [] });
    diagnostics = [];
    list.each.value = [row("b", "still live"), row("a")];
    await flush();
    expect(list.root.textContent).toBe("0:still live1:label a");
  });

  // Each rejected update also removes "a" and creates a valid row before the failing one.
  const failures: Array<[string, () => Child, string]> = [
    [
      "setup",
      () => {
        throw new Error("setup failed");
      },
      "setup failed",
    ],
    [
      "form preflight",
      () => h("input", { modelValue: computed(() => "x") as unknown as Signal<string> }),
      "ZR_MODEL_READONLY",
    ],
  ];
  it.each(
    failures.flatMap(([name, bad, detail]) =>
      [false, true].map((boundary) => [name, boundary, bad, detail] as const),
    ),
  )(
    "does not touch the rows when %s fails (boundary on the page: %s)",
    async (_, boundary, bad, detail) => {
      const each = signal(["a", "b"]);
      const models = new Map(["a", "b", "good", "later"].map((key) => [key, signal(key)]));
      const cleanups: string[] = [];
      const { root, handle } = start(() =>
        h(
          "div",
          null,
          boundary
            ? ErrorBoundary({ children: () => h("i", null, "x"), fallback: () => "fallback" })
            : null,
          For({
            each,
            by: (key) => key,
            children: (item) => {
              const key = item.value;
              getScope().onCleanup(() => cleanups.push(key));
              return key === "bad" ? bad() : h("input", { modelValue: models.get(key)! });
            },
          }),
        ),
      );
      const html = root.innerHTML;
      const before = [...root.querySelectorAll("input")];
      each.value = ["b", "good", "bad"];
      await flush();
      expect(diagnostics).toHaveLength(1);
      expect(diagnostics[0]!.actual).toContain(detail);
      expect(root.innerHTML).toBe(html);
      expect([...root.querySelectorAll("input")]).toEqual(before);
      expect(cleanups.sort()).toEqual(["bad", "good"]);
      before[0]!.value = "typed";
      before[0]!.dispatchEvent(new Event("input", { bubbles: true }));
      expect(models.get("a")!.value).toBe("typed");

      each.value = ["later", "b"];
      await flush();
      expect(root.querySelectorAll("input")[1]).toBe(before[1]);
      expect(cleanups.sort()).toEqual(["a", "bad", "good"]);
      expect(diagnostics).toHaveLength(1);
      handle.unmount();
      expect(cleanups.sort()).toEqual(["a", "b", "bad", "good", "later"]);
      for (const model of models.values()) expect(subscriberCount(model)).toBe(0);
    },
  );

  it("retries a row whose activation failed on the next update that still lists it", async () => {
    const each = signal(["a", "z"]);
    let failing = true;
    const { root } = start(() =>
      For({
        each,
        by: (key) => key,
        children: (item) => {
          const key = item.value;
          getScope().onActivate(() => {
            if (key === "b" && failing) throw new Error("activation failed");
          });
          return h("b", null, key);
        },
      }),
    );
    const kept = root.querySelector("b");
    each.value = ["b", "c", "a"];
    await flush();
    expect(root.textContent).toBe("ca");
    expect(diagnostics.some((item) => item.code === "ZR_ACTIVATION_ERROR")).toBe(true);
    failing = false;
    each.value = ["b", "a", "c"];
    await flush();
    expect(root.textContent).toBe("bac");
    expect(root.querySelectorAll("b")[1]).toBe(kept);
  });
});

describe("For update: writes to the list from its own rows", () => {
  it.each(["activation", "effect", "cleanup"] as const)(
    "applies a write from a row's %s",
    async (from) => {
      const each = signal(["a", "b"]);
      const setups: string[] = [];
      const { root } = start(() =>
        For({
          each,
          by: (key) => key,
          children: (item) => {
            const key = item.value;
            setups.push(key);
            const scope = getScope();
            const write = () => {
              if (!each.value.includes("late")) each.value = ["late", ...each.value];
            };
            if (from === "activation" && key === "c") scope.onActivate(write);
            if (from === "effect" && key === "c") scope.effect(write);
            if (from === "cleanup" && key === "a") scope.onCleanup(write);
            return h("b", null, key);
          },
        }),
      );
      each.value = ["c", "b"];
      await flush();
      expect(root.textContent).toBe("latecb");
      expect(setups).toEqual(["a", "b", "c", "late"]);
      expect(diagnostics).toEqual([]);
    },
  );

  it("removes a row from its own event handler", async () => {
    const each = signal(["a", "b", "c"]);
    const { root } = start(() =>
      For({
        each,
        by: (key) => key,
        children: (item) =>
          h(
            "button",
            {
              type: "button",
              "on:click": () => (each.value = each.value.filter((key) => key !== item.value)),
            },
            item,
          ),
      }),
    );
    const [first, middle] = root.querySelectorAll("button");
    middle!.click();
    first!.click();
    middle!.click();
    await flush();
    expect(root.textContent).toBe("c");
    expect(diagnostics).toEqual([]);
  });
});

describe("For update: model-bound controls", () => {
  it("binds created controls and releases everything on unmount", async () => {
    const each = signal(["a", "b"]);
    const models = new Map(["a", "b", "c", "d"].map((key) => [key, signal(key)]));
    const cleanups: string[] = [];
    const { root, handle } = start(() =>
      For({
        each,
        by: (key) => key,
        children: (item) => {
          const key = item.value;
          getScope().onCleanup(() => cleanups.push(key));
          return h("input", { type: "text", modelValue: models.get(key)! });
        },
      }),
    );
    each.value = ["c", "b", "d"];
    await flush();
    const [created, kept] = root.querySelectorAll("input");
    created!.value = "typed";
    created!.dispatchEvent(new Event("input", { bubbles: true }));
    expect(models.get("c")!.value).toBe("typed");
    models.get("b")!.value = "written";
    await flush();
    expect(kept!.value).toBe("written");
    expect([...models.values()].map(subscriberCount)).toEqual([0, 1, 1, 1]);
    handle.unmount();
    expect(cleanups.sort()).toEqual(["a", "b", "c", "d"]);
    expect([...models.values()].map(subscriberCount)).toEqual([0, 0, 0, 0]);
    expect(subscriberCount(each)).toBe(0);
    expect(root.childNodes).toHaveLength(0);
    expect(diagnostics).toEqual([]);
  });

  function radioGroups(boundary: boolean) {
    const each = signal([{ key: "one", name: "group" }]);
    const model = signal<string | null>("x");
    const cleanups: string[] = [];
    const { root, handle } = start(() =>
      h(
        "form",
        null,
        boundary
          ? ErrorBoundary({ children: () => h("i", null, "x"), fallback: () => "fallback" })
          : null,
        For({
          each,
          by: (item) => item.key,
          children: (item) => {
            const { key, name } = item.value;
            getScope().onCleanup(() => cleanups.push(key));
            return ["x", "y"].map((value) =>
              h("input", { type: "radio", name, value, modelValue: model }),
            );
          },
        }),
      ),
    );
    const radios = () => [...root.querySelectorAll("input")];
    return { each, model, cleanups, handle, radios };
  }

  it.each([false, true])(
    "replaces a radio group by one with the same name, model and values (boundary on the page: %s)",
    async (boundary) => {
      const { each, model, cleanups, handle, radios } = radioGroups(boundary);
      const old = radios();
      each.value = [{ key: "two", name: "group" }];
      await flush();
      expect(diagnostics).toEqual([]);
      expect(cleanups).toEqual(["one"]);
      expect(radios().map((radio) => radio.checked)).toEqual([true, false]);
      expect(radios().some((radio) => old.includes(radio))).toBe(false);
      radios()[1]!.checked = true;
      radios()[1]!.dispatchEvent(new Event("change", { bubbles: true }));
      await flush();
      expect(model.value).toBe("y");
      expect(subscriberCount(model)).toBe(2);
      handle.unmount();
      expect(subscriberCount(model)).toBe(0);
    },
  );

  it("still compares a created radio group with the rows that stay", async () => {
    const { each, model, cleanups, radios } = radioGroups(true);
    const old = radios();
    each.value = [
      { key: "one", name: "group" },
      { key: "two", name: "group" },
    ];
    await flush();
    expect(diagnostics.map((item) => item.actual)).toEqual([
      expect.stringContaining("ZR_MODEL_CONFLICT"),
    ]);
    expect(radios()).toEqual(old);
    expect(cleanups).toEqual(["two"]);
    model.value = "y";
    await flush();
    expect(old.map((radio) => radio.checked)).toEqual([false, true]);
  });

  // #5328: created rows are checked against each other before any row is removed.
  it("rejects created rows that conflict only with each other before the DOM changes", async () => {
    const each = signal(["a"]);
    const models: Record<string, Signal<string | null>> = {
      a: signal<string | null>(null),
      b: signal<string | null>(null),
      c: signal<string | null>(null),
    };
    const cleanups: string[] = [];
    const { root } = start(() =>
      h(
        "form",
        null,
        ErrorBoundary({ children: () => h("p", null, "ok"), fallback: () => "failed" }),
        For({
          each,
          by: (key) => key,
          children: (item) => {
            const id = item.value;
            getScope().onCleanup(() => cleanups.push(id));
            return h(
              "label",
              null,
              id,
              h("input", {
                type: "radio",
                name: id === "a" ? "a" : "same",
                value: "x",
                modelValue: models[id]!,
              }),
            );
          },
        }),
      ),
    );
    const labels = () => [...root.querySelectorAll("label")].map((label) => label.textContent);
    const kept = root.querySelector("input")!;
    each.value = ["b", "c"];
    await flush();
    expect(diagnostics.map((item) => item.actual)).toEqual([
      expect.stringContaining("ZR_MODEL_CONFLICT"),
    ]);
    expect(labels()).toEqual(["a"]);
    expect(root.querySelector("input")).toBe(kept);
    expect(cleanups.sort()).toEqual(["b", "c"]);
    diagnostics = [];
    each.value = ["a"];
    await flush();
    expect(diagnostics).toEqual([]);
    expect(labels()).toEqual(["a"]);
    each.value = ["a", "d"];
    models.d = signal<string | null>(null);
    await flush();
    expect(diagnostics).toEqual([]);
    expect(labels()).toEqual(["a", "d"]);
    kept.checked = true;
    kept.dispatchEvent(new Event("change", { bubbles: true }));
    await flush();
    expect(models.a!.value).toBe("x");
  });

  type RadioRow = { key: string; value: string };
  function splitGroup(initial: RadioRow[]) {
    const each = signal(initial);
    const model = signal<string | null>(null);
    const { root, handle } = start(() =>
      h(
        "form",
        null,
        ErrorBoundary({ children: () => h("i", null, "x"), fallback: () => "fallback" }),
        For({
          each,
          by: (item) => item.key,
          children: (item) =>
            h("input", {
              type: "radio",
              name: "group",
              value: item.value.value,
              modelValue: model,
            }),
        }),
      ),
    );
    const radios = () => [...root.querySelectorAll("input")];
    return { each, model, handle, radios };
  }

  it("accepts one radio group split over several created rows", async () => {
    const { each, model, handle, radios } = splitGroup([{ key: "one", value: "w" }]);
    each.value = [
      { key: "two", value: "x" },
      { key: "three", value: "y" },
    ];
    await flush();
    expect(diagnostics).toEqual([]);
    expect(radios().map((radio) => radio.value)).toEqual(["x", "y"]);
    model.value = "y";
    await flush();
    expect(radios().map((radio) => radio.checked)).toEqual([false, true]);
    radios()[0]!.checked = true;
    radios()[0]!.dispatchEvent(new Event("change", { bubbles: true }));
    await flush();
    expect(model.value).toBe("x");
    handle.unmount();
    expect(subscriberCount(model)).toBe(0);
  });

  it("rejects a duplicate radio value split over created rows before the DOM changes", async () => {
    const { each, radios } = splitGroup([{ key: "one", value: "w" }]);
    const old = radios();
    each.value = [
      { key: "two", value: "x" },
      { key: "three", value: "x" },
    ];
    await flush();
    expect(diagnostics.map((item) => item.actual)).toEqual([
      expect.stringContaining("ZR_MODEL_CONFLICT"),
    ]);
    expect(radios()).toEqual(old);
    diagnostics = [];
    each.value = [{ key: "one", value: "w" }];
    await flush();
    expect(diagnostics).toEqual([]);
    expect(radios()).toEqual(old);
  });

  it("accepts a radio group shared between a kept row and created rows", async () => {
    const { each, model, radios } = splitGroup([{ key: "one", value: "w" }]);
    const [kept] = radios();
    each.value = [
      { key: "one", value: "w" },
      { key: "two", value: "x" },
      { key: "three", value: "y" },
    ];
    await flush();
    expect(diagnostics).toEqual([]);
    expect(radios()[0]).toBe(kept);
    model.value = "y";
    await flush();
    expect(radios().map((radio) => radio.checked)).toEqual([false, false, true]);
    kept!.checked = true;
    kept!.dispatchEvent(new Event("change", { bubbles: true }));
    await flush();
    expect(model.value).toBe("w");
  });
});

describe("For update: list scans per update", () => {
  const scans = [
    "every",
    "filter",
    "find",
    "findIndex",
    "forEach",
    "includes",
    "indexOf",
    "map",
    "some",
  ] as const;
  // The elements visited by array scans. Arrays of nodes belong to the simulated DOM, which
  // searches its child list for every insertion and sibling lookup.
  async function scanned(run: () => Promise<void>): Promise<number> {
    const prototype = Array.prototype as unknown as Record<string, (...args: unknown[]) => unknown>;
    const originals = scans.map((name) => prototype[name]!);
    let visited = 0;
    scans.forEach((name, index) => {
      const original = originals[index]!;
      prototype[name] = function (this: unknown[], ...args) {
        if (!(this[0] instanceof Node)) visited += this.length;
        return original.apply(this, args);
      };
    });
    try {
      await run();
    } finally {
      for (let index = 0; index < scans.length; index++)
        prototype[scans[index]!] = originals[index]!;
    }
    return visited;
  }
  const keys = (from: number, count: number) =>
    Array.from({ length: count }, (_, index) => `key ${from + index}`);
  function list(count: number, bound: boolean) {
    const each = signal(keys(0, count));
    const { root, handle } = start(() =>
      h(
        "div",
        null,
        h("button", { type: "button" }, "outside"),
        bound
          ? ErrorBoundary({ children: () => h("i", null, "x"), fallback: () => "fallback" })
          : null,
        For({
          each,
          by: (key) => key,
          children: (item) =>
            bound
              ? h("input", { type: "text", modelValue: signal(item.value) })
              : h("p", null, item),
        }),
      ),
    );
    return { each, root, handle };
  }

  const added = 10;
  it.each<[string, boolean, (count: number) => { from: number; to: string[] }]>([
    ["appending a few rows", false, (n) => ({ from: n, to: keys(0, n + added) })],
    ["filling an empty list", false, (n) => ({ from: 0, to: keys(0, n) })],
    ["replacing every row", false, (n) => ({ from: n, to: keys(n, n) })],
    ["appending a few controls", true, (n) => ({ from: n, to: keys(0, n + added) })],
    ["replacing all controls by a few", true, (n) => ({ from: n, to: keys(n, added) })],
  ])("doubling the list at most doubles the scans when %s", async (_, bound, plan) => {
    const measure = async (count: number) => {
      const { from, to } = plan(count);
      const { each, root, handle } = list(from, bound);
      const visited = await scanned(async () => {
        each.value = to;
        await flush();
      });
      expect(diagnostics).toEqual([]);
      expect(root.querySelectorAll("p, input")).toHaveLength(to.length);
      handle.unmount();
      return visited;
    };
    const small = await measure(60);
    expect(small).toBeGreaterThanOrEqual(60);
    expect(await measure(120)).toBeLessThanOrEqual(2 * small);
  });

  it("does not search the rows for a focus that is outside the list's parent", async () => {
    const measure = async (count: number) => {
      document.body.replaceChildren();
      const { each } = list(count, false);
      const contains = vi.spyOn(Node.prototype, "contains");
      try {
        each.value = keys(0, count + 1);
        await flush();
        return contains.mock.calls.length;
      } finally {
        contains.mockRestore();
      }
    };
    expect(await measure(40)).toBe(await measure(20));
  });
});
