// What the container holds after mount() returns null (#5197): the previous children after a
// setup failure, nothing after an activation failure, and each failure is reported once.
import { beforeEach, describe, expect, it } from "vite-plus/test";
import { getScope, h, type Diagnostic } from "../../zudo-react/index.js";
import { hydrate, mount } from "../../zudo-react/client.js";
import { islandRoot, renderToString } from "../../zudo-react/server.js";

const identity = { component: "Screen", build: "b" };
let failIn: "setup" | "ref" | "activate" | "none" = "none";

function Screen() {
  if (failIn === "setup") throw new Error("setup");
  if (failIn === "activate")
    getScope().onActivate(() => {
      throw new Error("activate");
    });
  // A callback ref is not supported, so the renderer rejects it before anything commits.
  const props = failIn === "ref" ? { type: "button", ref: () => {} } : { type: "button" };
  return h("button", props as { type: "button" }, "Save");
}

function callerOwnedHost(): HTMLDivElement {
  const host = document.createElement("div");
  host.innerHTML = "<p>previous</p>";
  host.setAttribute("data-zfb-island-skip-ssr", identity.component);
  host.setAttribute("data-zfb-build", identity.build);
  host.setAttribute("data-zfb-protocol", "zudo-react/1");
  host.setAttribute("data-zfb-transport", "json/1");
  document.body.append(host);
  return host;
}

function run(which: typeof failIn) {
  failIn = which;
  const host = callerOwnedHost();
  const reports: Array<[string, string, string]> = [];
  const root = mount(h(Screen, {}), host, {
    identity,
    report: (d: Diagnostic) => reports.push([d.code, d.phase, d.actual]),
  });
  return { host, root, reports };
}

beforeEach(() => {
  document.body.replaceChildren();
  failIn = "none";
});

describe("mount() failure leaves a defined container (#5197)", () => {
  it("keeps the previous children when setup throws", () => {
    const { host, root, reports } = run("setup");
    expect(root).toBeNull();
    expect(reports).toEqual([["ZR_HYDRATION_MISMATCH", "setup", "Error: setup"]]);
    expect(host.innerHTML).toBe("<p>previous</p>");
  });

  it("keeps the previous children when a ref callback is rejected", () => {
    const { host, root, reports } = run("ref");
    expect(root).toBeNull();
    expect(reports).toEqual([["ZR_REF", "setup", "function"]]);
    expect(host.innerHTML).toBe("<p>previous</p>");
  });

  it("empties the container and reports once when onActivate throws", () => {
    const { host, root, reports } = run("activate");
    expect(root).toBeNull();
    expect(reports).toEqual([["ZR_ACTIVATION_ERROR", "activation", "Error: activate"]]);
    expect(host.innerHTML).toBe("");
  });

  it("can mount again on the same container after an activation failure", () => {
    const { host } = run("activate");
    failIn = "none";
    const reports: Diagnostic[] = [];
    const root = mount(h(Screen, {}), host, { identity, report: (d) => reports.push(d) });
    expect(root).not.toBeNull();
    expect(host.querySelector("button")?.textContent).toBe("Save");
    expect(reports).toEqual([]);
  });

  it("empties the container when the commit fails, unless a cleanup mounted the next root", () => {
    const failing = Object.defineProperty({}, "current", {
      set() {
        throw new Error("ref");
      },
    }) as { current: null };
    for (const remount of [false, true]) {
      const host = callerOwnedHost();
      const start = (component: () => ReturnType<typeof h>) =>
        mount(h(Object.assign(component, { displayName: "Screen" }), {}), host, {
          identity,
          report: () => {},
        });
      const root = start(() => {
        if (remount) getScope().onCleanup(() => void start(() => h("p", null, "next")));
        return h("p", { ref: failing });
      });
      expect(root).toBeNull();
      expect(host.textContent).toBe(remount ? "next" : "");
      expect(host.children).toHaveLength(remount ? 1 : 0);
    }
  });

  it("keeps the server HTML after a hydrate() activation failure and reports once", () => {
    failIn = "none";
    const wrapper = document.createElement("div");
    document.body.append(wrapper);
    wrapper.innerHTML = renderToString(islandRoot(h(Screen, {}), { identity }));
    const host = wrapper.firstElementChild!;
    const html = host.innerHTML;
    failIn = "activate";
    const reports: Array<[string, string]> = [];
    const root = hydrate(h(Screen, {}), host, {
      identity,
      report: (d) => reports.push([d.code, d.phase]),
    });
    expect(root).toBeNull();
    expect(reports).toEqual([["ZR_ACTIVATION_ERROR", "activation"]]);
    expect(host.innerHTML).toBe(html);
  });
});
