// A package manager that keeps dependency symlinks can load structure.js under two URLs, so an
// island may use a Show/For that the renderer did not import itself (#5322). Only structure.js is
// loaded twice here: two reactive cores cannot share subscriptions and are not supported.
import { beforeEach, describe, expect, it } from "vite-plus/test";
import {
  computed,
  flush,
  getScope,
  h,
  signal,
  type Child,
  type Diagnostic,
} from "../../zudo-react/index.js";
import { hydrate, mount } from "../../zudo-react/client.js";
import { subscribe, subscriberCount } from "../../zudo-react/reactive.js";
import { islandRoot, renderToString } from "../../zudo-react/server.js";
import * as original from "../../zudo-react/structure.js";

type Structure = typeof original;
const url = "../../zudo-react/structure.js?second-copy";
const second = (await import(/* @vite-ignore */ url)) as Structure;
const copies: Array<[string, Structure]> = [
  ["original", original],
  ["second", second],
];
const modes = ["mount", "hydrate"] as const;
const matrix = copies.flatMap(([name, copy]) => modes.map((mode) => [name, mode, copy] as const));

const identity = { component: "Demo", build: "b1" };
let diagnostics: Diagnostic[];
beforeEach(() => {
  document.body.replaceChildren();
  diagnostics = [];
});

// The renderer matches the island by its component name.
const named = (view: () => Child) => ({ Demo: () => view() }).Demo;
function host(view: () => Child, mode: (typeof modes)[number]): Element {
  const Demo = named(view);
  const wrapper = document.createElement("div");
  document.body.append(wrapper);
  wrapper.innerHTML = renderToString(
    islandRoot(h(Demo, null), { identity, skipSsr: mode === "mount" }),
  );
  return wrapper.firstElementChild!;
}
function start(view: () => Child, mode: (typeof modes)[number], root = host(view, mode)) {
  const Demo = named(view);
  const options = { identity, report: (item: Diagnostic) => diagnostics.push(item) };
  return (mode === "mount" ? mount : hydrate)(h(Demo, null), root, options);
}

describe("Show and For from a second copy of structure.js", () => {
  it("uses different functions on one shared reactive core", async () => {
    expect(second.Show).not.toBe(original.Show);
    expect(second.For).not.toBe(original.For);
    const view = second.view(1);
    const values: number[] = [];
    const subscription = subscribe(() => values.push(view.value.value));
    subscription.run();
    // subscriberCount() knows only the signals of its own core.
    expect(subscriberCount(view.value)).toBe(1);
    view.write(2);
    await flush();
    expect(values).toEqual([1, 2]);
    subscription.dispose();
  });

  it.each(matrix)("%s Show: %s, update, unmount", async (_, mode, { Show }) => {
    const when = signal(true);
    const text = signal("one");
    let cleanups = 0;
    function Demo() {
      return Show({
        when,
        fallback: () => h("i", null, "off"),
        children: () => {
          getScope().onCleanup(() => cleanups++);
          return h("b", null, text);
        },
      });
    }
    const root = host(Demo, mode);
    cleanups = 0;
    const served = root.querySelector("b");
    const handle = start(Demo, mode, root)!;
    expect(diagnostics).toEqual([]);
    const shown = root.querySelector("b")!;
    expect(shown.textContent).toBe("one");
    if (mode === "hydrate") expect(shown).toBe(served);
    text.value = "two";
    await flush();
    expect(root.querySelector("b")).toBe(shown);
    expect(shown.textContent).toBe("two");
    when.value = false;
    await flush();
    expect(root.textContent).toBe("off");
    expect(cleanups).toBe(1);
    when.value = true;
    await flush();
    expect(root.textContent).toBe("two");
    handle.unmount();
    expect(cleanups).toBe(2);
    expect([when, text].map(subscriberCount)).toEqual([0, 0]);
    expect(diagnostics).toEqual([]);
  });

  it.each(matrix)("%s For: %s, update, unmount", async (_, mode, { For }) => {
    const each = signal([
      { id: "a", label: "A" },
      { id: "b", label: "B" },
    ]);
    const suffix = signal("!");
    const cleanups: string[] = [];
    function Demo() {
      return For({
        each,
        by: (item) => item.id,
        children: (item) => {
          const id = item.value.id;
          getScope().onCleanup(() => cleanups.push(id));
          return h(
            "b",
            null,
            computed(() => item.value.label + suffix.value),
          );
        },
      });
    }
    const root = host(Demo, mode);
    cleanups.length = 0;
    const served = [...root.querySelectorAll("b")];
    const handle = start(Demo, mode, root)!;
    expect(diagnostics).toEqual([]);
    const shown = [...root.querySelectorAll("b")];
    expect(root.textContent).toBe("A!B!");
    if (mode === "hydrate") expect(shown).toEqual(served);
    suffix.value = "?";
    each.value = [
      { id: "c", label: "C" },
      { id: "b", label: "B2" },
    ];
    await flush();
    expect(root.textContent).toBe("C?B2?");
    expect(root.querySelectorAll("b")[1]).toBe(shown[1]);
    expect(cleanups).toEqual(["a"]);
    handle.unmount();
    expect(cleanups.sort()).toEqual(["a", "b", "c"]);
    expect([each, suffix].map(subscriberCount)).toEqual([0, 0]);
    expect(diagnostics).toEqual([]);
  });

  describe.each(copies)("%s copy", (_, { Show, For }) => {
    const child = () => h("b", null, "x");
    const by = (item: unknown) => item as string;
    // The types forbid these props; plain JavaScript callers can still pass them.
    const show = Show as unknown as (props: Record<string, unknown>) => Child;
    const list = For as unknown as (props: Record<string, unknown>) => Child;

    it.each<[string, () => Child, string]>([
      ["a plain Show.when", () => show({ when: true, children: child }), "Show signal"],
      [
        "Show children without a factory",
        () => show({ when: signal(true), children: "x" }),
        "Show signal",
      ],
      [
        "a non-boolean Show.when",
        () => show({ when: signal("yes"), children: child }),
        "boolean Show.when",
      ],
      ["a plain For.each", () => list({ each: ["a"], by, children: child }), "For signal"],
      ["a missing For.by", () => list({ each: signal(["a"]), children: child }), "For signal"],
      [
        "a non-array For.each",
        () => list({ each: signal("a"), by, children: child }),
        "array For.each",
      ],
    ])("rejects %s", (_, build, expected) => {
      expect(() => renderToString(build())).toThrow("ZR_CHILD");
      expect(start(build, "mount")).toBeNull();
      expect(diagnostics.map((item) => item.code)).toEqual(["ZR_CHILD"]);
      expect(diagnostics[0]!.expected).toContain(expected);
    });

    it.each(["select", "optgroup", "table", "tbody", "tr", "colgroup"])(
      "stays forbidden directly inside %s",
      (parent) => {
        const wrap: Record<string, (node: Child) => Child> = {
          select: (node) => h("select", null, node),
          optgroup: (node) => h("select", null, h("optgroup", { label: "g" }, node)),
          table: (node) => h("table", null, node),
          tbody: (node) => h("table", null, h("tbody", null, node)),
          tr: (node) => h("table", null, h("tbody", null, h("tr", null, node))),
          colgroup: (node) => h("table", null, h("colgroup", null, node)),
        };
        for (const node of [
          Show({ when: signal(true), children: child }),
          For({ each: signal(["a"]), by, children: child }),
        ]) {
          const Demo = () => wrap[parent]!(node);
          expect(() => renderToString(Demo())).toThrow("ZR_PARSER_CONTEXT");
          diagnostics = [];
          expect(start(Demo, "mount")).toBeNull();
          expect(diagnostics).toMatchObject([
            { code: "ZR_UNSUPPORTED_POSITION", expected: "flow region", actual: parent },
          ]);
        }
      },
    );
  });

  it.each(matrix)(
    "treats user components as components next to the %s copy: %s",
    async (_, mode, structure) => {
      const when = signal(true);
      let calls = 0;
      const user = {
        Show: (props: { label: string }) => {
          calls++;
          return h("u", null, props.label);
        },
        Wrapper: () => {
          calls++;
          return structure.Show({ when, children: () => h("b", null, "inner") });
        },
      };
      expect(user.Show.name).toBe("Show");
      function Demo() {
        return h("div", null, h(user.Show, { label: "mine" }), h(user.Wrapper, null));
      }
      const root = host(Demo, mode);
      calls = 0;
      const handle = start(Demo, mode, root)!;
      expect(diagnostics).toEqual([]);
      expect(calls).toBe(2);
      expect(root.textContent).toBe("mineinner");
      when.value = false;
      await flush();
      expect(root.textContent).toBe("mine");
      expect(calls).toBe(2);
      handle.unmount();
      expect(subscriberCount(when)).toBe(0);
    },
  );
});
