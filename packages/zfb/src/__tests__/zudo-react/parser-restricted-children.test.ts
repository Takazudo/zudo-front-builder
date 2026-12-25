// Directly inside select, table and the like the server writes no region comments and flattens
// arrays. The client has to build the same structure (#5202).
import { beforeEach, describe, expect, it } from "vite-plus/test";
import {
  Fragment,
  computed,
  h,
  signal,
  type Child,
  type Diagnostic,
} from "../../zudo-react/index.js";
import { hydrate, mount } from "../../zudo-react/client.js";
import { islandRoot, renderToString } from "../../zudo-react/server.js";

const identity = { component: "Field", build: "b1" };
let node: Child;
function Field() {
  return node;
}
function host(skipSsr = false): Element {
  const wrapper = document.createElement("div");
  document.body.append(wrapper);
  wrapper.innerHTML = renderToString(islandRoot(h(Field, null), { identity, skipSsr }));
  return wrapper.firstElementChild!;
}

beforeEach(() => document.body.replaceChildren());

describe("arrays and mixed text under parser-restricted parents", () => {
  const list = ["a", "b"];
  const option = (x: string) => h("option", { value: x }, x);
  const table = (...rows: Child[]) => h("table", null, ...rows);
  const body = (...rows: Child[]) => h("tbody", null, ...rows);
  const row = (...cells: Child[]) => h("tr", null, ...cells);
  const cell = (x: string) => h("td", null, x);
  const all = { modelValue: signal("all") };
  const cases: Array<[string, () => Child]> = [
    ["select: option, map", () => h("select", all, option("all"), list.map(option))],
    ["select: map, map", () => h("select", null, list.map(option), ["c"].map(option))],
    [
      "optgroup: option, map",
      () => h("select", null, h("optgroup", { label: "g" }, option("0"), list.map(option))),
    ],
    ["tr: td, map", () => table(body(row(cell("0"), list.map(cell))))],
    [
      "tbody: tr, map",
      () =>
        table(
          body(
            row(cell("0")),
            list.map((x) => row(cell(x))),
          ),
        ),
    ],
    [
      "table: tbody, map",
      () =>
        table(
          body(row(cell("0"))),
          list.map((x) => body(row(cell(x)))),
        ),
    ],
    [
      "colgroup: col, map",
      () =>
        table(
          h(
            "colgroup",
            null,
            h("col", null),
            [1, 2].map(() => h("col", null)),
          ),
          body(row(cell("0"))),
        ),
    ],
    ["option: text, value", () => h("select", null, h("option", { value: "1" }, "Item ", 1))],
    [
      "option: nested arrays, empty values",
      () => h("select", null, h("option", null, ["Item ", [1, null, false]], " of ", undefined, 2)),
    ],
    ["svg title: text, value", () => h("svg", null, h("title", null, "Icon ", "a"))],
  ];

  it.each(cases)("hydrates and mounts %s", (_, build) => {
    node = build();
    const diagnostics: Diagnostic[] = [];
    const options = { identity, report: (item: Diagnostic) => diagnostics.push(item) };

    const server = host();
    const html = server.innerHTML;
    expect(hydrate(h(Field, null), server, options)).not.toBeNull();
    expect(server.innerHTML).toBe(html);

    const client = host(true);
    expect(mount(h(Field, null), client, options)).not.toBeNull();
    expect(client.textContent).toBe(server.textContent);
    expect(diagnostics).toEqual([]);
  });
});

// Region markers are literal text inside these elements, so only static text is legal. Every entry
// point reports the server's explanation (#5295).
describe("non-text children of text-only elements", () => {
  const secret = "do not report me";
  const parents: Array<[string, string, (...kids: Child[]) => Child]> = [
    ["option", "option", (...kids) => h("select", null, h("option", { value: "1" }, ...kids))],
    [
      "option in optgroup",
      "option",
      (...kids) => h("select", null, h("optgroup", { label: "g" }, h("option", null, ...kids))),
    ],
    [
      "mapped option",
      "option",
      (...kids) => h("select", null, [[h("option", null, "ok")], [h("option", null, ...kids)]]),
    ],
    ["title", "title", (...kids) => h("svg", null, h("title", null, ...kids))],
    ["textarea", "textarea", (...kids) => h("textarea", null, ...kids)],
  ];
  function Label() {
    return secret;
  }
  const children: Array<[string, string, () => Child]> = [
    ["a signal", "signal", () => signal(secret)],
    ["a computed", "signal", () => computed(() => secret)],
    ["a component", "component", () => h(Label, null)],
    ["an element", "b", () => h("b", null, secret)],
    ["a fragment", "fragment", () => h(Fragment, null, secret)],
    ["a function", "function", () => (() => secret) as unknown as Child],
    ["an object", "object", () => ({ secret }) as unknown as Child],
  ];
  const cases = parents.flatMap(([name, tag, parent]) =>
    children.flatMap(([label, kind, child]) => [
      [name, label, kind, tag, () => parent("Item ", child())] as const,
      [`${name}, nested array`, label, kind, tag, () => parent(["Item ", [child()]])] as const,
    ]),
  );

  it.each(cases)("%s: %s", (_name, _label, kind, tag, invalid) => {
    const explanation = `${tag} requires static text`;
    const served = (render: () => string) => {
      try {
        render();
      } catch (error) {
        const { message, diagnostic } = error as Error & { diagnostic: { code: string } };
        return { code: diagnostic.code, message };
      }
      return null;
    };
    const rejected = {
      code: "ZR_PARSER_CONTEXT",
      message: expect.stringContaining(`ZR_PARSER_CONTEXT: ${explanation} at `),
    };
    expect(served(() => renderToString(invalid()))).toEqual(rejected);
    node = invalid();
    expect(served(() => renderToString(islandRoot(h(Field, null), { identity })))).toEqual(
      rejected,
    );

    for (const start of [mount, hydrate]) {
      node = h("p", null, "served");
      const container = host(start === mount);
      if (start === mount) container.innerHTML = "<p>previous</p>";
      const html = container.innerHTML;
      const kept = container.querySelector("p");
      node = invalid();
      const diagnostics: Diagnostic[] = [];
      const report = (item: Diagnostic) => diagnostics.push(item);
      expect(start(h(Field, null), container, { identity, report })).toBeNull();
      expect(diagnostics).toMatchObject([
        { code: "ZR_PARSER_CONTEXT", phase: "preflight", expected: explanation, actual: kind },
      ]);
      expect(JSON.stringify(diagnostics)).not.toContain(secret);
      expect(container.innerHTML).toBe(html);
      expect(container.querySelector("p")).toBe(kept);
    }
  });
});
