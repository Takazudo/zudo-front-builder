import { beforeEach, describe, expect, it } from "vite-plus/test";
import { flush, h, signal } from "../../zudo-react/index.js";
import { hydrate, mount } from "../../zudo-react/client.js";
import { islandRoot, renderToString } from "../../zudo-react/server.js";
import { booleanAttrs } from "../../zudo-react/vocabulary.js";
import type { Diagnostic, Signal } from "../../zudo-react/index.js";

const identity = { component: "Panel", build: "b1" };
const allowedValues = 'requires true, false, or "until-found"';
const invalidValues = ["", "hidden", "true", "until-found ", "UNTIL-FOUND", 1, {}];
const modes = [
  ["hydrate", hydrate],
  ["mount", mount],
] as const;
let diagnostics: Diagnostic[];
let panelHidden: unknown;

function Panel() {
  return h("section", null, h("div", { id: "panel", hidden: panelHidden }, "Answer"));
}

function server(hidden: unknown): Element {
  panelHidden = hidden;
  const host = document.createElement("div");
  document.body.append(host);
  host.innerHTML = renderToString(islandRoot(h(Panel, {}), { identity }));
  return host.firstElementChild!;
}

const options = { identity, report: (item: Diagnostic) => diagnostics.push(item) };
const panel = (container: Element) => container.querySelector("#panel")!;

beforeEach(() => {
  document.body.replaceChildren();
  diagnostics = [];
});

describe('hidden="until-found" (#5298)', () => {
  it.each([
    [true, "<div hidden></div>"],
    ["until-found", '<div hidden="until-found"></div>'],
    [false, "<div></div>"],
    [null, "<div></div>"],
    [undefined, "<div></div>"],
  ])("renders hidden=%s on the server, statically and from a signal", (hidden, html) => {
    expect(renderToString(h("div", { hidden }))).toBe(html);
    expect(renderToString(h("div", { hidden: signal(hidden) }))).toBe(html);
  });

  describe.each(modes)("%s", (mode, attach) => {
    it.each([
      [true, ""],
      ["until-found", "until-found"],
      [false, null],
      [null, null],
      [undefined, null],
    ])("applies hidden=%s", (hidden, attribute) => {
      const container = server(hidden);
      const serverPanel = panel(container);
      const handle = attach(h(Panel, {}), container, options);

      expect(handle).not.toBeNull();
      expect(panel(container).getAttribute("hidden")).toBe(attribute);
      expect(panel(container) === serverPanel).toBe(mode === "hydrate");
      expect(diagnostics).toEqual([]);
      handle?.dispose();
    });

    it("follows a signal through every allowed value on one element", async () => {
      const hidden = signal<boolean | "until-found" | null | undefined>(true);
      const container = server(hidden);
      const handle = attach(h(Panel, {}), container, options);
      const element = panel(container);

      for (const [value, attribute] of [
        ["until-found", "until-found"],
        [false, null],
        [null, null],
        ["until-found", "until-found"],
        [true, ""],
        [undefined, null],
        [true, ""],
        ["until-found", "until-found"],
        [null, null],
      ] as const) {
        hidden.value = value;
        await flush();
        expect(element.getAttribute("hidden"), String(value)).toBe(attribute);
      }
      expect(panel(container)).toBe(element);
      expect(diagnostics).toEqual([]);
      handle?.dispose();
    });

    it("hides again after the browser removed the attribute and a handler updated the signal", async () => {
      const hidden = signal<boolean | "until-found">("until-found");
      const container = server(hidden);
      const handle = attach(h(Panel, {}), container, options);
      const element = panel(container);

      element.removeAttribute("hidden");
      hidden.value = "until-found";
      await flush();
      expect(element.hasAttribute("hidden")).toBe(false);

      hidden.value = false;
      await flush();
      hidden.value = "until-found";
      await flush();
      expect(element.getAttribute("hidden")).toBe("until-found");
      expect(diagnostics).toEqual([]);
      handle?.dispose();
    });

    it.each(invalidValues)("rejects the initial value %j", (hidden) => {
      const container = server(false);
      panelHidden = hidden;
      expect(attach(h(Panel, {}), container, options)).toBeNull();
      expect(diagnostics).toMatchObject([
        { code: "ZR_ATTRIBUTE", expected: allowedValues, actual: "hidden" },
      ]);
    });

    it.each(invalidValues)(
      "reports the reactive value %j and keeps the last valid attribute",
      async (invalid) => {
        const hidden: Signal<unknown> = signal<unknown>("until-found");
        const container = server(hidden);
        const handle = attach(h(Panel, {}), container, options);

        hidden.value = invalid;
        await flush();
        expect(panel(container).getAttribute("hidden")).toBe("until-found");
        expect(diagnostics).toMatchObject([
          { phase: "update", actual: `TypeError: ZR_ATTRIBUTE: hidden ${allowedValues}` },
        ]);

        hidden.value = false;
        await flush();
        expect(panel(container).hasAttribute("hidden")).toBe(false);
        expect(diagnostics).toHaveLength(1);
        handle?.dispose();
      },
    );
  });

  it.each(invalidValues)("rejects %j during static rendering", (hidden) => {
    for (const value of [hidden, signal<unknown>(hidden)])
      expect(() => renderToString(h("div", { hidden: value }))).toThrow(
        `ZR_ATTRIBUTE: div.hidden ${allowedValues}`,
      );
  });

  it("keeps every other boolean attribute boolean-only", () => {
    for (const name of booleanAttrs) {
      if (name === "hidden") continue;
      expect(() => renderToString(h("div", { [name]: "until-found" })), name).toThrow(
        `ZR_ATTRIBUTE: div.${name} requires a boolean`,
      );
    }
  });

  it("keeps the string-only rule on custom elements", () => {
    expect(renderToString(h("site-panel", { hidden: "until-found" }))).toBe(
      '<site-panel hidden="until-found"></site-panel>',
    );
    expect(() => renderToString(h("site-panel", { hidden: true }))).toThrow(
      "ZR_ATTRIBUTE: site-panel.hidden requires a string",
    );
  });

  it("applies the per-name value rule in the SVG namespace, where only the JSX types reject it", () => {
    expect(renderToString(h("svg", null, h("g", { hidden: "until-found" })))).toBe(
      '<svg><g hidden="until-found"></g></svg>',
    );
    expect(() => renderToString(h("svg", { hidden: "hidden" }))).toThrow(allowedValues);
  });
});
