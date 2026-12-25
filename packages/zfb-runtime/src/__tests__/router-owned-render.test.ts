import { describe, expect, it, vi } from "vite-plus/test";
import { createContentRuntime } from "@takazudo/zfb/content";
import { jsx } from "@takazudo/zfb/zudo-react/jsx-runtime";
import { createPageRouter, type PageModule } from "../router.js";

it("renders a branded owned description through the server entry", async () => {
  const router = createPageRouter({
    pages: [
      {
        route: "/",
        module: async () => ({
          default: () => jsx("main", { children: jsx("strong", { children: "owned" }) }),
        }),
      },
    ],
    content: createContentRuntime({ providers: [] }),
  });
  const response = await router(new Request("https://example.test/"));
  expect(response.status).toBe(200);
  expect(await response.text()).toContain("<main><strong>owned</strong></main>");
});

describe("structured render diagnostics", () => {
  const prefix = "[zfb-render-diagnostic] ";
  const diagnosticLine = (body: string) => {
    const line = body.split("\n").find((entry) => entry.startsWith(prefix));
    return line && JSON.parse(line.slice(prefix.length));
  };
  async function renderBody(page: PageModule, includeErrorStack: boolean): Promise<string> {
    const router = createPageRouter({
      pages: [{ route: "/", module: async () => page }],
      content: createContentRuntime({ providers: [] }),
      includeErrorStack,
    });
    const response = await router(new Request("https://example.test/"));
    expect(response.status).toBe(500);
    return response.text();
  }
  function Field() {
    return jsx("input", { name: "q", autoComplete: "off", rawHtml: "<b>secret</b>" });
  }
  const page: PageModule = { default: () => jsx("form", { children: jsx(Field, {}) }) };

  it("replays a failed render to attach the failing element's generated jsx() call site", async () => {
    const body = await renderBody(page, true);
    const diagnostic = diagnosticLine(body);
    expect(diagnostic).toEqual({
      code: "ZR_PROP_DIALECT",
      path: "root",
      component: "static render",
      spelling: { name: "autoComplete", suggestion: "autocomplete" },
      site: {
        kind: "generated",
        specifier: expect.stringMatching(/router-owned-render\.test\.ts$/),
        line: 40,
        column: expect.any(Number),
      },
    });
    expect(body).not.toContain("secret");
    expect(Object.getOwnPropertySymbols(globalThis)).not.toContain(
      Symbol.for("@takazudo/zfb/zudo-react/site-capture-v1"),
    );
  });

  it("emits no structured line or call site outside the debug host", async () => {
    const logged = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      expect(await renderBody(page, false)).toBe("Internal Server Error");
      const report = String(logged.mock.calls[0]?.[0]);
      expect(report).toContain(
        '[zfb-runtime] render threw for "/": ZR_PROP_DIALECT: input.autoComplete (use `autocomplete` instead of `autoComplete`) at root in static render',
      );
      expect(report).not.toContain("[zfb-render-diagnostic]");
    } finally {
      logged.mockRestore();
    }
  });

  it("keeps the structural diagnostic when the replay does not fail identically", async () => {
    let renders = 0;
    const flaky: PageModule = {
      default: () => (renders++ === 0 ? jsx("input", { autoComplete: "off" }) : "ok"),
    };
    expect(diagnosticLine(await renderBody(flaky, true))).toEqual({
      code: "ZR_PROP_DIALECT",
      path: "root",
      component: "static render",
      spelling: { name: "autoComplete", suggestion: "autocomplete" },
    });
  });

  it("keeps capture enabled for a replay that overlaps another one finishing", async () => {
    const gated = () => {
      let release!: () => void;
      const gate = new Promise<void>((resolve) => (release = resolve));
      let calls = 0;
      const page: PageModule = {
        default: async () => {
          if (calls++ > 0) await gate;
          return jsx("input", { autoComplete: "off" });
        },
      };
      return { page, release };
    };
    const first = gated();
    const second = gated();
    const firstBody = renderBody(first.page, true);
    const secondBody = renderBody(second.page, true);
    await new Promise((resolve) => setTimeout(resolve, 0));
    first.release();
    expect(diagnosticLine(await firstBody)).toHaveProperty("site.kind", "generated");
    second.release();
    expect(diagnosticLine(await secondBody)).toHaveProperty("site.kind", "generated");
    expect(Object.getOwnPropertySymbols(globalThis)).not.toContain(
      Symbol.for("@takazudo/zfb/zudo-react/site-capture-v1"),
    );
  });

  it("does not emit a structured line for ordinary errors", async () => {
    const body = await renderBody(
      {
        default: () => {
          throw new Error("boom");
        },
      },
      true,
    );
    expect(diagnosticLine(body)).toBeUndefined();
  });

  it("keeps the original error when a cause or a thrown value has no string form", async () => {
    const body = await renderBody(
      {
        default: () => {
          throw new Error("boom", { cause: Object.create(null) });
        },
      },
      true,
    );
    expect(body).toContain('[zfb-runtime] render threw for "/": boom\nError: boom');
    expect(body).toContain("\nCaused by: [object Object]");

    expect(
      await renderBody(
        {
          default: () => {
            throw Object.create(null);
          },
        },
        true,
      ),
    ).toContain('[zfb-runtime] render threw for "/": [object Object]');
  });
});
