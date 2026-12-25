// <textarea> content is RCDATA: the HTML parser keeps island region comments
// inside it as literal text, so a reactive or element child cannot be adopted.
// textarea children follow the title/option static-text contract (#5133).
import { beforeEach, describe, expect, it } from "vite-plus/test";
import { h, signal } from "../../zudo-react/index.js";
import { hydrate, mount } from "../../zudo-react/client.js";
import { islandRoot, renderToString } from "../../zudo-react/server.js";
import type { Diagnostic } from "../../zudo-react/index.js";

const identity = { component: "Field", build: "b1" };
let currentNode: ReturnType<typeof h>;
function Field() {
  return currentNode;
}
function island(node: ReturnType<typeof h>, skipSsr = false): string {
  currentNode = node;
  return renderToString(islandRoot(h(Field), { identity, skipSsr }));
}
function host(node: ReturnType<typeof h>, skipSsr = false): Element {
  const wrapper = document.createElement("div");
  document.body.append(wrapper);
  wrapper.innerHTML = island(node, skipSsr);
  return wrapper.firstElementChild!;
}

beforeEach(() => document.body.replaceChildren());

describe("textarea children in an island", () => {
  const cases: Array<[string, () => ReturnType<typeof h>]> = [
    ["a signal", () => h("textarea", null, "Hello ", signal("World"))],
    ["an element", () => h("textarea", null, h("b", null, "bold"))],
  ];

  it.each(cases)("the server rejects %s with ZR_PARSER_CONTEXT, as for title", (_, make) => {
    expect(() => island(make())).toThrow("ZR_PARSER_CONTEXT");
    expect(() => island(h("title", null, "Hello ", signal("World")))).toThrow("ZR_PARSER_CONTEXT");
  });

  it.each(cases)("the client rejects %s with the title/option diagnostic", (_, make) => {
    const node = make();
    const diagnostics: Diagnostic[] = [];
    expect(
      mount(h(Field), host(node, true), {
        identity,
        report: (item) => diagnostics.push(item),
      }),
    ).toBeNull();
    expect(diagnostics.at(-1)?.code).toBe("ZR_PARSER_CONTEXT");
    expect(diagnostics.at(-1)?.expected).toBe("textarea requires static text");
  });

  it("renders static text children without region markers and hydrates them", () => {
    const node = h("textarea", null, "Hello ", "World", 1);
    expect(island(node)).toContain("<textarea>Hello World1</textarea>");
    const root = host(node);
    const textarea = root.querySelector("textarea")!;
    const diagnostics: Diagnostic[] = [];
    expect(
      hydrate(h(Field), root, { identity, report: (item) => diagnostics.push(item) }),
    ).not.toBeNull();
    expect(diagnostics).toEqual([]);
    expect(root.querySelector("textarea")).toBe(textarea);
    expect(textarea.value).toBe("Hello World1");
  });
});
