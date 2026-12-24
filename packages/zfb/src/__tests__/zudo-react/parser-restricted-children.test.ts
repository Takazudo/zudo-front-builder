// Directly inside select, table and the like the server writes no region comments and flattens
// arrays. The client has to build the same structure (#5202).
import { beforeEach, describe, expect, it } from "vite-plus/test";
import { h, signal, type Child, type Diagnostic } from "../../zudo-react/index.js";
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

  it("still rejects reactive text inside option", () => {
    node = h("select", null, h("option", { value: "1" }, "Item ", signal("1")));
    const diagnostics: Diagnostic[] = [];
    expect(
      mount(h(Field, null), host(true), { identity, report: (d) => diagnostics.push(d) }),
    ).toBeNull();
    expect(diagnostics.map((item) => item.code)).toEqual(["ZR_UNSUPPORTED_POSITION"]);
  });
});
