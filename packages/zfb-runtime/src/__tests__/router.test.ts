import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

import { createContentRuntime, createMemoryProvider } from "@takazudo/zfb/content";
import { jsx } from "@takazudo/zfb/zudo-react/jsx-runtime";
import type {
  ContentProvider,
  ContentRuntime,
  ContentView,
  EntryMeta,
  PreparedDocument,
} from "@takazudo/zfb/content";

import { createPageRouter } from "../router.js";
import type {
  PageContext,
  PageDefinition,
  PageModule,
  PathsContext,
  StaticPropsContext,
} from "../router.js";

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

const rendererStub = vi.hoisted(() => ({
  override: undefined as undefined | ((node: unknown) => string),
}));
vi.mock("@takazudo/zfb/zudo-react/server", () => ({
  renderToString(node: unknown): string {
    return rendererStub.override ? rendererStub.override(node) : serializeVnode(node);
  },
}));
afterEach(() => {
  rendererStub.override = undefined;
});

function serializeVnode(node: unknown): string {
  if (node === null || node === undefined || node === false) return "";
  if (typeof node === "string") return escapeHtml(node);
  if (typeof node === "number" || typeof node === "boolean") return String(node);
  if (Array.isArray(node)) return node.map(serializeVnode).join("");
  if (typeof node === "object") {
    const v = node as { type?: unknown; props?: Record<string, unknown> };
    if (typeof v.type !== "string") return "";
    const props = v.props ?? {};
    const children = "children" in props ? props["children"] : undefined;
    const attrs = Object.keys(props)
      .filter((k) => k !== "children")
      .sort() // stable for determinism
      .map((k) => ` ${k}="${escapeHtml(String(props[k] ?? ""))}"`)
      .join("");
    return `<${v.type}${attrs}>${serializeVnode(children)}</${v.type}>`;
  }
  return "";
}

function escapeHtml(s: string): string {
  return s
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

/** A content runtime with no sources, for pages that read no content. */
function emptyContent(): ContentRuntime {
  return createContentRuntime({ providers: [] });
}

/**
 * Fixture: two pages + one collection + one MDX-with-headings module.
 *
 * Mirrors the acceptance criteria: the sub-task's contract is "a fixture
 * with two pages + one collection + one MDX-with-headings module". The
 * collection is an in-memory provider; the MDX-with-headings shape
 * exercises the `headings` export contract that T4 emits.
 */
function buildFixture(): {
  pages: PageDefinition[];
  content: ContentRuntime;
} {
  const blogIndex: PageModule = {
    default: () => ({
      type: "main",
      props: {
        children: [
          { type: "h1", props: { children: "Blog" }, key: null },
          { type: "p", props: { children: "Two posts." }, key: null },
        ],
      },
      key: null,
    }),
  };

  const postModule: PageModule = {
    default: () => ({
      type: "article",
      props: {
        children: [
          { type: "h2", props: { children: "Hello, world" }, key: null },
          { type: "h3", props: { children: "Sub-section" }, key: null },
        ],
      },
      key: null,
    }),
    headings: [
      { depth: 2, slug: "hello-world", text: "Hello, world" },
      { depth: 3, slug: "sub-section", text: "Sub-section" },
    ],
  };

  const pages: PageDefinition[] = [
    { route: "/", module: () => Promise.resolve(blogIndex) },
    { route: "/blog/hello", module: () => Promise.resolve(postModule) },
  ];

  const content = createContentRuntime({
    providers: [
      createMemoryProvider({
        collections: {
          blog: [
            {
              id: "hello",
              data: { title: "Hello, world", date: "2026-04-20" },
              format: "mdx",
              raw: "First post body.\n",
            },
          ],
        },
      }),
    ],
  });

  return { pages, content };
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

describe("createPageRouter", () => {
  it("returns a function that takes a Request and returns a Promise<Response>", () => {
    const { pages, content } = buildFixture();
    const router = createPageRouter({ pages, content });
    expect(typeof router).toBe("function");
    expect(router.length).toBe(1);
  });

  it("routes a GET to a registered page and returns 200 + text/html with the rendered body", async () => {
    const { pages, content } = buildFixture();
    const router = createPageRouter({ pages, content });

    const res = await router(new Request("http://test.local/"));
    expect(res.status).toBe(200);
    expect(res.headers.get("Content-Type")).toBe("text/html; charset=utf-8");
    const body = await res.text();
    expect(body).toContain("<h1>Blog</h1>");
    expect(body).toContain("<p>Two posts.</p>");
  });

  it("routes a second registered path independently", async () => {
    const { pages, content } = buildFixture();
    const router = createPageRouter({ pages, content });

    const res = await router(new Request("http://test.local/blog/hello"));
    expect(res.status).toBe(200);
    const body = await res.text();
    expect(body).toContain("<h2>Hello, world</h2>");
    expect(body).toContain("<h3>Sub-section</h3>");
  });

  it("returns 404 for an unregistered route", async () => {
    const { pages, content } = buildFixture();
    const router = createPageRouter({ pages, content });
    const res = await router(new Request("http://test.local/missing"));
    expect(res.status).toBe(404);
  });

  it("short-circuits when the page module returns a Response (API-route shape)", async () => {
    // Pages that handle non-HTML responses (e.g. `pages/api/*.tsx`) can
    // return a Response directly. The router must surface that Response
    // verbatim rather than running it through `framework.renderToString`.
    const apiPage: PageModule = {
      default: async () =>
        new Response(JSON.stringify({ ok: false, error: "bad request" }), {
          status: 400,
          headers: { "content-type": "application/json" },
        }),
    };
    const router = createPageRouter({
      pages: [{ route: "/api/echo", module: () => Promise.resolve(apiPage) }],
      content: emptyContent(),
    });
    const res = await router(
      new Request("http://test.local/api/echo", { method: "POST", body: "{}" }),
    );
    expect(res.status).toBe(400);
    expect(res.headers.get("Content-Type")).toBe("application/json");
    expect(await res.json()).toEqual({ ok: false, error: "bad request" });
  });

  it("dispatches non-GET methods to the page handler (app.all semantics)", async () => {
    // A page module that inspects request.method and returns different
    // bodies must receive the method-correct request. Before the
    // `app.get` → `app.all` switch, POST never reached the handler.
    const methodPage: PageModule = {
      default: async () => {
        // The handler doesn't have `request` in `componentInput`; the
        // contract for API routes is `getCloudflareContext()` from the CF
        // adapter. For this unit test we just assert the handler runs at
        // all when the request method is POST — see the integration test
        // in zfb-adapter-cloudflare for the env/ctx threading.
        return new Response("post-handled", { status: 201 });
      },
    };
    const router = createPageRouter({
      pages: [{ route: "/api/post-only", module: () => Promise.resolve(methodPage) }],
      content: emptyContent(),
    });
    const res = await router(new Request("http://test.local/api/post-only", { method: "POST" }));
    expect(res.status).toBe(201);
    expect(await res.text()).toBe("post-handled");
  });

  it("respects a page module's contentType override", async () => {
    const xmlPage: PageModule = {
      default: () => ({
        type: "rss",
        props: { children: { type: "channel", props: { children: "..." }, key: null } },
        key: null,
      }),
      contentType: "application/xml; charset=utf-8",
    };
    const router = createPageRouter({
      pages: [{ route: "/feed.xml", module: () => Promise.resolve(xmlPage) }],
      content: emptyContent(),
    });
    const res = await router(new Request("http://test.local/feed.xml"));
    expect(res.status).toBe(200);
    expect(res.headers.get("Content-Type")).toBe("application/xml; charset=utf-8");
  });

  it("hands the supplied content runtime's view to the page as ctx.content", async () => {
    const { pages, content } = buildFixture();
    let seen: ContentView | undefined;
    const listing: PageModule = {
      default: async (_props, ctx) => {
        seen = ctx.content;
        const posts = await ctx.content.list<"blog", { title: string }>("blog");
        return posts.map((post) => `${post.id}:${post.data.title}`).join(",");
      },
    };
    const router = createPageRouter({
      pages: [...pages, { route: "/list", module: () => Promise.resolve(listing) }],
      content,
    });
    const res = await router(new Request("http://test.local/list"));
    expect(res.status).toBe(200);
    expect(await res.text()).toBe("hello:Hello, world");
    expect(seen?.sources().map((source) => source.name)).toEqual(["memory"]);
  });

  it("spreads paths() props to top-level when paths() finds a match", async () => {
    // Capture whatever the router invokes default() with so the
    // assertion can verify the input shape matches the
    // ADR-002 / Astro paths() contract: props are spread at top level
    // alongside `params`, not nested under a `props` key.
    let received: unknown = null;
    const dynamicPage: PageModule & { paths: () => unknown[] } = {
      default: (input) => {
        received = input;
        return "";
      },
      paths: () => [
        { params: { slug: "hello" }, props: { title: "Hello" } },
        { params: { slug: "world" }, props: { title: "World" } },
      ],
    };
    const router = createPageRouter({
      pages: [{ route: "/blog/:slug", module: () => Promise.resolve(dynamicPage) }],
      content: emptyContent(),
    });

    const res = await router(new Request("http://test.local/blog/hello"));
    expect(res.status).toBe(200);
    expect(received).toEqual({
      params: { slug: "hello" },
      title: "Hello",
    });
  });

  it("passes only params when paths() finds a match without props", async () => {
    // When paths() returns an entry with no `props`, the component receives
    // only `{ params }` — no `props` key — because spreading an empty/absent
    // props object adds nothing. Components destructure params directly.
    let received: unknown = null;
    const dynamicPage: PageModule & { paths: () => unknown[] } = {
      default: (input) => {
        received = input;
        return "";
      },
      paths: () => [{ params: { slug: "hello" } }],
    };
    const router = createPageRouter({
      pages: [{ route: "/blog/:slug", module: () => Promise.resolve(dynamicPage) }],
      content: emptyContent(),
    });

    const res = await router(new Request("http://test.local/blog/hello"));
    expect(res.status).toBe(200);
    expect(received).toEqual({
      params: { slug: "hello" },
    });
  });

  it("passes URL params through for a dynamic route with no paths() export (issue #1397)", async () => {
    // A dynamic route with no `paths()` export is the natural shape for a
    // per-request SSR page whose slugs can't be enumerated ahead of time
    // (e.g. slugs sourced from an external API at request time). Before
    // this fix, neither the paths() branch nor the getStaticProps branch
    // applied — the component was invoked with `{}`, leaving it with no
    // way to know which slug it was serving.
    let received: unknown = null;
    const ssrPage: PageModule = {
      default: (input) => {
        received = input;
        return "";
      },
    };
    const router = createPageRouter({
      pages: [{ route: "/blog/:slug", module: () => Promise.resolve(ssrPage) }],
      content: emptyContent(),
    });

    const res = await router(new Request("http://test.local/blog/hello"));
    expect(res.status).toBe(200);
    expect(received).toEqual({ params: { slug: "hello" } });
  });

  it("returns 404 when paths() exists but the URL does not match any entry", async () => {
    const dynamicPage: PageModule & { paths: () => unknown[] } = {
      default: () => "",
      paths: () => [{ params: { slug: "hello" } }],
    };
    const router = createPageRouter({
      pages: [{ route: "/blog/:slug", module: () => Promise.resolve(dynamicPage) }],
      content: emptyContent(),
    });

    const res = await router(new Request("http://test.local/blog/missing"));
    expect(res.status).toBe(404);
  });

  it("returns 500 when paths() returns an entry whose params is not an object", async () => {
    const brokenPage: PageModule & { paths: () => unknown[] } = {
      default: () => "",
      paths: () => [{ params: "not-an-object" } as unknown],
    };
    const router = createPageRouter({
      pages: [{ route: "/blog/:slug", module: () => Promise.resolve(brokenPage) }],
      content: emptyContent(),
    });

    const res = await router(new Request("http://test.local/blog/hello"));
    expect(res.status).toBe(500);
    const body = await res.text();
    expect(body).toContain("valid params object");
  });

  it("returns 500 with a diagnostic body when a page module lacks a default export", async () => {
    const broken = { default: undefined as unknown as PageModule["default"] };
    const router = createPageRouter({
      pages: [{ route: "/x", module: () => Promise.resolve(broken as unknown as PageModule) }],
      content: emptyContent(),
    });
    const res = await router(new Request("http://test.local/x"));
    expect(res.status).toBe(500);
    const body = await res.text();
    expect(body).toContain("did not export a default component");
    expect(body).toContain('"/x"');
  });

  // #5280: zfb 10.1.0 wrote an empty file for these, with exit 0.
  it.each([null, undefined])(
    "returns 500 naming the page when a prerendered page returns %s",
    async (value) => {
      const page: PageModule = { default: () => value as never };
      const router = createPageRouter({
        pages: [{ route: "/empty", module: () => Promise.resolve(page) }],
        content: emptyContent(),
      });
      const res = await router(new Request("http://test.local/empty"));
      expect(res.status).toBe(500);
      const body = await res.text();
      expect(body).toContain('render threw for "/empty"');
      expect(body).toContain(`returned ${String(value)}`);
      expect(body).toContain('"" for an intentionally empty file');
    },
  );

  it("still writes an empty string and leaves request-time pages alone", async () => {
    const emptyString: PageModule = { default: () => "" as never };
    const requestTime: PageModule = { default: () => null as never, prerender: false };
    const nested: PageModule = {
      default: () => jsx("html", { children: jsx(() => null, {}) }) as never,
    };
    const router = createPageRouter({
      pages: [
        { route: "/blank", module: () => Promise.resolve(emptyString) },
        { route: "/ssr", module: () => Promise.resolve(requestTime) },
        { route: "/nested", module: () => Promise.resolve(nested) },
      ],
      content: emptyContent(),
    });
    const blank = await router(new Request("http://test.local/blank"));
    expect(blank.status).toBe(200);
    expect(await blank.text()).toBe("");
    const ssr = await router(new Request("http://test.local/ssr"));
    expect(await ssr.text()).not.toContain("nothing to write");
    const nestedRes = await router(new Request("http://test.local/nested"));
    expect(nestedRes.status).toBe(200);
  });

  // -------------------------------------------------------------------------
  // Issue #604 — SSR render errors must surface the real JS error message
  // -------------------------------------------------------------------------

  it("returns 500 with the real error message when the page component throws during render", async () => {
    // Regression test for #604: previously a thrown ReferenceError escaped
    // to Hono's default error handler, which returned a generic 500
    // "Internal Server Error" body that discarded the real message.
    const throwingPage: PageModule = {
      default: () => {
        throw new ReferenceError("someUndefinedVar is not defined");
      },
    };
    const router = createPageRouter({
      pages: [{ route: "/throws", module: () => Promise.resolve(throwingPage) }],
      content: emptyContent(),
      includeErrorStack: true,
    });
    const res = await router(new Request("http://test.local/throws"));
    expect(res.status).toBe(500);
    expect(res.headers.get("Content-Type")).toBe("text/plain; charset=utf-8");
    const body = await res.text();
    // Must contain the real JS error message — not the opaque generic phrase.
    expect(body).toContain("someUndefinedVar is not defined");
    // Must contain the route so the build pipeline can identify the failing page.
    expect(body).toContain('"/throws"');
  });

  it("returns 500 with the real error message when renderToString throws during SSR", async () => {
    // Covers the second half of the guarded path: errors thrown inside
    // opts.framework.renderToString (e.g. an SSR renderer choking
    // on malformed markup like the ruby <rt>/<rb> shape from #600) must
    // also surface rather than being swallowed.
    const page: PageModule = {
      default: () => ({ type: "ruby", props: { children: "broken" }, key: null }),
    };
    rendererStub.override = () => {
      throw new Error("renderToString: unexpected element shape");
    };
    const router = createPageRouter({
      pages: [{ route: "/ruby-page", module: () => Promise.resolve(page) }],
      content: emptyContent(),
      includeErrorStack: true,
    });
    const res = await router(new Request("http://test.local/ruby-page"));
    expect(res.status).toBe(500);
    expect(res.headers.get("Content-Type")).toBe("text/plain; charset=utf-8");
    const body = await res.text();
    expect(body).toContain("renderToString: unexpected element shape");
    expect(body).toContain('"/ruby-page"');
  });

  // -------------------------------------------------------------------------
  // Issue #607 — env-gate: stack absent in production, present with flag
  // -------------------------------------------------------------------------

  it("hides the message and stack by default (production Workers path — no globalThis.__zfb.ssrDebug)", async () => {
    // #5371: a thrown message can carry internal details, so a deployed
    // router answers with a generic body and logs the report instead.
    // includeErrorStack: false keeps the test hermetic against any
    // globalThis.__zfb mutation by other suites.
    const logged = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      const throwingPage: PageModule = {
        default: () => {
          throw new Error("boom /srv/secret.sql");
        },
      };
      const router = createPageRouter({
        pages: [{ route: "/throws", module: () => Promise.resolve(throwingPage) }],
        content: emptyContent(),
        includeErrorStack: false,
      });
      const res = await router(new Request("http://test.local/throws"));
      expect(res.status).toBe(500);
      expect(res.headers.get("Content-Type")).toBe("text/plain; charset=utf-8");
      expect(await res.text()).toBe("Internal Server Error");
      expect(logged).toHaveBeenCalledTimes(1);
      const report = String(logged.mock.calls[0]?.[0]);
      expect(
        report.startsWith('[zfb-runtime] render threw for "/throws": boom /srv/secret.sql'),
      ).toBe(true);
      expect(report).toContain("\n    at ");
    } finally {
      logged.mockRestore();
    }
  });

  it("hides thrown messages from paths(), getStaticProps(), the content view and the paths endpoint by default", async () => {
    const logged = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      const fail = () => {
        throw new Error("secret detail");
      };
      const router = createPageRouter({
        pages: [
          {
            route: "/props",
            module: () => Promise.resolve({ getStaticProps: fail, default: () => "x" }),
          },
          { route: "/p/:slug", module: () => Promise.resolve({ paths: fail, default: () => "x" }) },
        ],
        content: emptyContent(),
        includeErrorStack: false,
      });
      const offline = createPageRouter({
        pages: [{ route: "/", module: () => Promise.resolve({ default: () => "ok" }) }],
        content: { providers: [], view: () => Promise.reject(new Error("secret detail")) },
        includeErrorStack: false,
      });
      const requests: Array<[typeof router, string]> = [
        [router, "http://test.local/props"],
        [router, "http://test.local/p/a"],
        [router, `http://test.local/__paths__/${encodeURIComponent("/p/:slug")}`],
        [offline, "http://test.local/"],
      ];
      for (const [handler, url] of requests) {
        const res = await handler(new Request(url));
        expect(res.status).toBe(500);
        expect(await res.text()).toBe("Internal Server Error");
      }
      const reports = logged.mock.calls.map((call) => String(call[0]));
      expect(reports).toHaveLength(4);
      expect(reports[0]).toContain('getStaticProps() threw for "/props": secret detail');
      expect(reports[1]).toContain('paths() threw for "/p/:slug": secret detail');
      expect(reports[2]).toContain('/__paths__: paths() threw for "/p/:slug": secret detail');
      expect(reports[3]).toContain('content view failed for "/": secret detail');
    } finally {
      logged.mockRestore();
    }
  });

  it("includes the full stack trace when includeErrorStack is true (embedded V8 / test path)", async () => {
    // Explicit includeErrorStack: true simulates the embedded V8 host
    // (where globalThis.__zfb.ssrDebug would be true).
    const throwingPage: PageModule = {
      default: () => {
        throw new Error("boom");
      },
    };
    const router = createPageRouter({
      pages: [{ route: "/throws", module: () => Promise.resolve(throwingPage) }],
      content: emptyContent(),
      includeErrorStack: true,
    });
    const res = await router(new Request("http://test.local/throws"));
    expect(res.status).toBe(500);
    const body = await res.text();
    // Must start with the message + route header.
    expect(body.startsWith('[zfb-runtime] render threw for "/throws": boom')).toBe(true);
    // Must also contain a stack frame (V8 stacks have lines starting with "    at ").
    expect(body).toContain("\n    at ");
  });

  it("successful renders are unaffected after adding the render try/catch", async () => {
    // Happy-path guard: the try/catch must not interfere with 200 renders.
    const { pages, content } = buildFixture();
    const router = createPageRouter({ pages, content });
    const res = await router(new Request("http://test.local/"));
    expect(res.status).toBe(200);
    const body = await res.text();
    expect(body).toContain("<h1>Blog</h1>");
  });
});

// ---------------------------------------------------------------------------
// Issue #530 — SSR HTML5 doctype prepend
// ---------------------------------------------------------------------------

describe("createPageRouter — SSR doctype prepend (issue #530)", () => {
  /**
   * Helper: build a router whose single page returns a canned string body
   * via renderToString.
   */
  function routerWithBody(
    renderedHtml: string,
    contentType?: string,
  ): ReturnType<typeof createPageRouter> {
    const page: PageModule = {
      default: () => renderedHtml,
      ...(contentType ? { contentType } : {}),
    };
    return createPageRouter({
      pages: [{ route: "/", module: () => Promise.resolve(page) }],
      content: emptyContent(),
    });
  }

  // (a) Plain <html> body without doctype — must prepend
  it("(a) prepends <!doctype html> when renderToString returns doctype-less <html> body", async () => {
    const router = routerWithBody("<html><head></head><body>hello</body></html>");
    const res = await router(new Request("http://test.local/"));
    expect(res.status).toBe(200);
    const body = await res.text();
    expect(body.startsWith("<!doctype html>")).toBe(true);
    expect(body).toContain("<html>");
  });

  // (b) Already has doctype — no double-prepend (case variation)
  it("(b) does not double-prepend when renderToString already returns <!DOCTYPE html>", async () => {
    const router = routerWithBody("<!DOCTYPE html><html><head></head><body>x</body></html>");
    const res = await router(new Request("http://test.local/"));
    const body = await res.text();
    expect(body.startsWith("<!DOCTYPE html>")).toBe(true);
    expect(body.toLowerCase().indexOf("<!doctype")).toBe(
      body.toLowerCase().lastIndexOf("<!doctype"),
    );
  });

  // (c-1) BOM-prefixed, no doctype — must prepend
  it("(c) prepends correctly when body starts with UTF-8 BOM + <html> (no doctype)", async () => {
    const bom = "﻿";
    const router = routerWithBody(`${bom}<html><head></head><body>bom</body></html>`);
    const res = await router(new Request("http://test.local/"));
    const body = await res.text();
    expect(body.startsWith("<!doctype html>")).toBe(true);
    expect(body).toContain("<html>");
  });

  // (c-2) BOM-prefixed + doctype already present — no double-prepend.
  // Note: Hono's c.body() strips the UTF-8 BOM when it encodes the
  // string to bytes, so the response body starts with `<!doctype html>`
  // (no BOM). The guard must not add a second doctype — there should be
  // exactly one `<!doctype` in the response.
  it("(c) does not double-prepend when BOM-prefixed body already has <!doctype html>", async () => {
    const bom = "﻿";
    const router = routerWithBody(`${bom}<!doctype html><html><head></head><body>x</body></html>`);
    const res = await router(new Request("http://test.local/"));
    const body = await res.text();
    // Exactly one <!doctype in the response (no double-prepend).
    const count = body.toLowerCase().split("<!doctype").length - 1;
    expect(count).toBe(1);
  });

  // (d-1) Leading whitespace, no doctype — must prepend
  it("(d) prepends correctly when body has leading whitespace before <html> (no doctype)", async () => {
    const router = routerWithBody("  \n<html><head></head><body>ws</body></html>");
    const res = await router(new Request("http://test.local/"));
    const body = await res.text();
    expect(body.startsWith("<!doctype html>")).toBe(true);
    expect(body).toContain("<html>");
  });

  // (d-2) Leading whitespace + doctype already present — no double-prepend
  it("(d) does not double-prepend when leading-whitespace body already has <!doctype html>", async () => {
    const router = routerWithBody("  \n<!doctype html><html><head></head><body>x</body></html>");
    const res = await router(new Request("http://test.local/"));
    const body = await res.text();
    expect(body.startsWith("<!doctype html>")).toBe(false);
    expect(body.startsWith("  \n<!doctype html>")).toBe(true);
  });

  // Non-HTML content type — must not touch the body
  it("does not prepend doctype for non-text/html content types", async () => {
    const router = routerWithBody(
      "<rss><channel><title>feed</title></channel></rss>",
      "application/xml; charset=utf-8",
    );
    const res = await router(new Request("http://test.local/"));
    const body = await res.text();
    expect(body.startsWith("<!doctype html>")).toBe(false);
    expect(body.startsWith("<rss>")).toBe(true);
  });
});

describe("createPageRouter — determinism", () => {
  beforeEach(() => {});
  /**
   * Identical input → identical output bytes.
   *
   * The acceptance criterion calls out determinism modulo timestamps.
   * Our stub framework is pure (no clocks, no Math.random); Hono's
   * fetch path likewise produces a stable response body. We render the
   * same route twice from two independently-constructed routers and
   * compare byte-equal.
   */
  it("two routers built from the same input produce byte-equal responses", async () => {
    const fx = buildFixture();
    const r1 = createPageRouter({ ...fx });
    const r2 = createPageRouter({ ...fx });

    const [b1, b2] = await Promise.all([
      r1(new Request("http://test.local/")).then((r) => r.text()),
      r2(new Request("http://test.local/")).then((r) => r.text()),
    ]);
    expect(b1).toBe(b2);

    const [c1, c2] = await Promise.all([
      r1(new Request("http://test.local/blog/hello")).then((r) => r.text()),
      r2(new Request("http://test.local/blog/hello")).then((r) => r.text()),
    ]);
    expect(c1).toBe(c2);
  });

  it("a single router is idempotent under repeat requests for the same route", async () => {
    const fx = buildFixture();
    const router = createPageRouter({ ...fx });
    const a = await router(new Request("http://test.local/blog/hello")).then((r) => r.text());
    const b = await router(new Request("http://test.local/blog/hello")).then((r) => r.text());
    const c = await router(new Request("http://test.local/blog/hello")).then((r) => r.text());
    expect(a).toBe(b);
    expect(b).toBe(c);
  });
});

// ---------------------------------------------------------------------------
// Synthetic __paths__ endpoint
// ---------------------------------------------------------------------------

describe("createPageRouter — __paths__ endpoint", () => {
  it("returns the paths() array as JSON for a registered route", async () => {
    const slugPage: PageModule & { paths: () => unknown[] } = {
      default: () => "",
      paths: () => [{ params: { slug: "hello" } }, { params: { slug: "world" } }],
    };
    const router = createPageRouter({
      pages: [{ route: "/blog/:slug", module: () => Promise.resolve(slugPage) }],
      content: emptyContent(),
    });

    const encoded = encodeURIComponent("/blog/:slug");
    const res = await router(new Request(`http://test.local/__paths__/${encoded}`));
    expect(res.status).toBe(200);
    expect(res.headers.get("Content-Type")).toContain("application/json");
    const body = await res.json();
    expect(body).toEqual([{ params: { slug: "hello" } }, { params: { slug: "world" } }]);
  });

  it("returns the result of an async paths() export", async () => {
    const asyncPage: PageModule & { paths: () => Promise<unknown[]> } = {
      default: () => "",
      paths: async () => [{ params: { tag: "rust" } }, { params: { tag: "js" } }],
    };
    const router = createPageRouter({
      pages: [{ route: "/tags/:tag", module: () => Promise.resolve(asyncPage) }],
      content: emptyContent(),
    });

    const encoded = encodeURIComponent("/tags/:tag");
    const res = await router(new Request(`http://test.local/__paths__/${encoded}`));
    expect(res.status).toBe(200);
    const body = await res.json();
    expect(body).toEqual([{ params: { tag: "rust" } }, { params: { tag: "js" } }]);
  });

  it("returns 404 when the route key is not registered", async () => {
    const router = createPageRouter({
      pages: [],
      content: emptyContent(),
    });

    const encoded = encodeURIComponent("/no-such/:slug");
    const res = await router(new Request(`http://test.local/__paths__/${encoded}`));
    expect(res.status).toBe(404);
    const body = await res.text();
    expect(body).toContain("/no-such/:slug");
  });

  it("returns 404 when the page module has no paths() export", async () => {
    const staticPage: PageModule = { default: () => null };
    const router = createPageRouter({
      pages: [{ route: "/about", module: () => Promise.resolve(staticPage) }],
      content: emptyContent(),
    });

    const encoded = encodeURIComponent("/about");
    const res = await router(new Request(`http://test.local/__paths__/${encoded}`));
    expect(res.status).toBe(404);
    const body = await res.text();
    expect(body).toContain("no paths() export");
  });

  it("returns 500 when paths() throws", async () => {
    const brokenPage: PageModule & { paths: () => Promise<unknown[]> } = {
      default: () => "",
      paths: async () => {
        throw new Error("collection unavailable");
      },
    };
    const router = createPageRouter({
      pages: [{ route: "/broken/:slug", module: () => Promise.resolve(brokenPage) }],
      content: emptyContent(),
      includeErrorStack: true,
    });

    const encoded = encodeURIComponent("/broken/:slug");
    const res = await router(new Request(`http://test.local/__paths__/${encoded}`));
    expect(res.status).toBe(500);
    const body = await res.text();
    expect(body).toContain("collection unavailable");
  });

  // R6: these used to reach the build as an empty body, a bare "Internal
  // Server Error" or "no paths() export", which the build only warned about.
  async function pathsResponse(mod: unknown): Promise<Response> {
    const router = createPageRouter({
      pages: [{ route: "/r/:slug", module: () => Promise.resolve(mod as PageModule) }],
      content: emptyContent(),
    });
    return router(new Request(`http://test.local/__paths__/${encodeURIComponent("/r/:slug")}`));
  }

  it("returns 500 naming the value when paths() returns undefined", async () => {
    const res = await pathsResponse({ default: () => "", paths: () => undefined });
    expect(res.status).toBe(500);
    expect(await res.text()).toContain("returned undefined; it must return an array");
  });

  it("returns 500 with the serializer error when the result holds a BigInt", async () => {
    const res = await pathsResponse({
      default: () => "",
      paths: () => [{ params: { slug: "a" }, props: { n: 1n } }],
    });
    expect(res.status).toBe(500);
    const body = await res.text();
    expect(body).toContain("cannot be serialized");
    expect(body).toContain("BigInt");
  });

  it("says that an exported array is not a function", async () => {
    const res = await pathsResponse({ default: () => "", paths: [{ params: { slug: "a" } }] });
    expect(res.status).toBe(404);
    expect(await res.text()).toContain("exports `paths` as an array; it must be a function");
  });

  it("registers /__paths__ before user routes so a top-level catchall does not shadow it", async () => {
    // A user page authored as `pages/[...rest].tsx` would, after
    // `bracket_to_hono`, register as `/:rest{.+}`. If that route
    // were dispatched first, Hono would match `/__paths__/<key>`
    // against it and we'd never reach the synthetic handler. The
    // router registers `/__paths__/...` first to defeat this.
    const slugPage: PageModule & { paths: () => unknown[] } = {
      default: () => "",
      paths: () => [{ params: { slug: "hello" } }],
    };
    const wildcardPage: PageModule = {
      default: () => "",
    };
    const router = createPageRouter({
      pages: [
        // Register the catchall first to confirm even reverse insertion
        // order does not let it eat the synthetic endpoint.
        { route: "/:rest{.+}", module: () => Promise.resolve(wildcardPage) },
        { route: "/blog/:slug", module: () => Promise.resolve(slugPage) },
      ],
      content: emptyContent(),
    });

    const encoded = encodeURIComponent("/blog/:slug");
    const res = await router(new Request(`http://test.local/__paths__/${encoded}`));
    expect(res.status).toBe(200);
    const body = await res.json();
    expect(body).toEqual([{ params: { slug: "hello" } }]);
  });

  it("does not double-decode the route key (literal % in key)", async () => {
    // Hono auto-decodes path params containing %. The router relies
    // on that single decode and does not call decodeURIComponent
    // again, so a literal % in the route key would survive the
    // round-trip if the build pipeline ever produced one. We use a
    // simple ASCII key here to confirm no extra decode happens.
    const page: PageModule & { paths: () => unknown[] } = {
      default: () => "",
      paths: () => [{ params: { x: "1" } }],
    };
    const router = createPageRouter({
      pages: [{ route: "/r/:x", module: () => Promise.resolve(page) }],
      content: emptyContent(),
    });

    const encoded = encodeURIComponent("/r/:x");
    const res = await router(new Request(`http://test.local/__paths__/${encoded}`));
    expect(res.status).toBe(200);
    const body = await res.json();
    expect(body).toEqual([{ params: { x: "1" } }]);
  });

  it("can list content through ctx.content inside paths()", async () => {
    // The canonical bundled basic-blog template pattern: paths() lists
    // metadata from the view the router passes in.
    const contentPage: PageModule = {
      default: () => "",
      paths: async ({ content }: PathsContext) => {
        const posts = await content.list("blog");
        return posts.map((p) => ({ params: { slug: p.id } }));
      },
    };
    const router = createPageRouter({
      pages: [{ route: "/blog/:slug", module: () => Promise.resolve(contentPage) }],
      content: createContentRuntime({
        providers: [
          createMemoryProvider({
            collections: {
              blog: [
                { id: "hello", data: { title: "Hello" } },
                { id: "world", data: { title: "World" } },
              ],
            },
          }),
        ],
      }),
    });

    const encoded = encodeURIComponent("/blog/:slug");
    const res = await router(new Request(`http://test.local/__paths__/${encoded}`));
    expect(res.status).toBe(200);
    const body = await res.json();
    expect(body).toEqual([{ params: { slug: "hello" } }, { params: { slug: "world" } }]);
  });
});

// ---------------------------------------------------------------------------
// __paths__ shadow-warning predicate
// ---------------------------------------------------------------------------

describe("createPageRouter — __paths__ shadow warning", () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it.each(["/__paths__/foo", "/__paths__/:x", "/__paths__/*"])(
    "warns with the corrected message for the shadowed route %s",
    (route) => {
      const warnSpy = vi.spyOn(console, "warn").mockImplementation(() => {});

      createPageRouter({
        pages: [{ route, module: () => Promise.resolve({ default: () => null }) }],
        content: emptyContent(),
      });

      expect(warnSpy).toHaveBeenCalledTimes(1);
      expect(warnSpy).toHaveBeenCalledWith(
        `[zfb-runtime] route "${route}" is hidden by the synthetic /__paths__ endpoint for GET/HEAD requests (it is registered first and wins); rename the page or use a more specific pattern`,
      );
    },
  );

  it("lets the synthetic GET 404 win while the user page still handles POST", async () => {
    const warnSpy = vi.spyOn(console, "warn").mockImplementation(() => {});
    const page: PageModule = {
      default: async () => new Response("user page", { status: 201 }),
    };
    const router = createPageRouter({
      pages: [{ route: "/__paths__/foo", module: () => Promise.resolve(page) }],
      content: emptyContent(),
    });

    expect(warnSpy).toHaveBeenCalledTimes(1);
    expect(warnSpy).toHaveBeenCalledWith(
      '[zfb-runtime] route "/__paths__/foo" is hidden by the synthetic /__paths__ endpoint for GET/HEAD requests (it is registered first and wins); rename the page or use a more specific pattern',
    );

    const getResponse = await router(new Request("http://test.local/__paths__/foo"));
    expect(getResponse.status).toBe(404);
    expect(await getResponse.text()).toBe(
      '[zfb-runtime] /__paths__: no page registered for route key "foo"',
    );

    const postResponse = await router(
      new Request("http://test.local/__paths__/foo", { method: "POST" }),
    );
    expect(postResponse.status).toBe(201);
    expect(await postResponse.text()).toBe("user page");
  });

  it.each(["/:slug{.+}", "/:slug{.+}?", "/*", "/a/__paths__/b", "/__paths__", "/__paths__/"])(
    "does not warn for safe route %s",
    (route) => {
      const warnSpy = vi.spyOn(console, "warn").mockImplementation(() => {});

      createPageRouter({
        pages: [{ route, module: () => Promise.resolve({ default: () => null }) }],
        content: emptyContent(),
      });

      expect(warnSpy).not.toHaveBeenCalled();
    },
  );
});

// ---------------------------------------------------------------------------
// Issue #812 — optional catchall (`[[...slug]]` → `/docs/:slug{.+}?`)
// ---------------------------------------------------------------------------

describe("createPageRouter — optional catchall (issue #812)", () => {
  /**
   * Helper: build a router with one optional-catchall page whose paths()
   * covers the zero-segment case (`slug: []`) and a nested path. Captures
   * the input passed to default() for shape assertions.
   */
  function optionalCatchallRouter(): {
    router: ReturnType<typeof createPageRouter>;
    received: () => unknown;
  } {
    let received: unknown = null;
    const page: PageModule & { paths: () => unknown[] } = {
      default: (input) => {
        received = input;
        return "";
      },
      paths: () => [
        { params: { slug: [] }, props: { title: "Docs home" } },
        { params: { slug: ["guides", "install"] }, props: { title: "Install" } },
      ],
    };
    const router = createPageRouter({
      pages: [{ route: "/docs/:slug{.+}?", module: () => Promise.resolve(page) }],
      content: emptyContent(),
    });
    return { router, received: () => received };
  }

  it("renders the bare URL from the explicit `slug: []` paths() entry", async () => {
    // Hono matches `/docs` for `/docs/:slug{.+}?` with NO params captured.
    // The router must still resolve the paths() entry whose slug is []
    // instead of rendering with `{}` (the pre-#812 bug).
    const { router, received } = optionalCatchallRouter();
    const res = await router(new Request("http://test.local/docs"));
    expect(res.status).toBe(200);
    expect(received()).toEqual({
      params: { slug: [] },
      title: "Docs home",
    });
  });

  it("renders nested paths exactly like a required catchall", async () => {
    const { router, received } = optionalCatchallRouter();
    const res = await router(new Request("http://test.local/docs/guides/install"));
    expect(res.status).toBe(200);
    expect(received()).toEqual({
      params: { slug: ["guides", "install"] },
      title: "Install",
    });
  });

  it("returns 404 for a nested URL not enumerated by paths()", async () => {
    const { router } = optionalCatchallRouter();
    const res = await router(new Request("http://test.local/docs/missing"));
    expect(res.status).toBe(404);
  });

  it("does not match the trailing-slash form of the bare URL", async () => {
    // `/docs/` is NOT matched by Hono's `:slug{.+}?` (probed on 4.12.x);
    // pin that here so a Hono behaviour change is caught by CI.
    const { router } = optionalCatchallRouter();
    const res = await router(new Request("http://test.local/docs/"));
    expect(res.status).toBe(404);
  });

  it("required catchall keeps rejecting the bare URL (no zero-segment match)", async () => {
    const page: PageModule & { paths: () => unknown[] } = {
      default: () => "",
      paths: () => [{ params: { slug: ["a"] } }],
    };
    const router = createPageRouter({
      pages: [{ route: "/docs/:slug{.+}", module: () => Promise.resolve(page) }],
      content: emptyContent(),
    });
    const bare = await router(new Request("http://test.local/docs"));
    expect(bare.status).toBe(404);
    const nested = await router(new Request("http://test.local/docs/a"));
    expect(nested.status).toBe(200);
  });

  it("zero-segment URL 404s when paths() has no `[]` entry", async () => {
    const page: PageModule & { paths: () => unknown[] } = {
      default: () => "",
      paths: () => [{ params: { slug: ["a"] } }],
    };
    const router = createPageRouter({
      pages: [{ route: "/docs/:slug{.+}?", module: () => Promise.resolve(page) }],
      content: emptyContent(),
    });
    const res = await router(new Request("http://test.local/docs"));
    expect(res.status).toBe(404);
  });
});

// ---------------------------------------------------------------------------
// Issue #974 — paths() memo: once per content revision (not per request)
// ---------------------------------------------------------------------------

describe("createPageRouter — paths() invocation-count memo (issue #974)", () => {
  it("invokes paths() exactly once across __paths__ + all page renders (not per-request)", async () => {
    // Regression test for #974: before the memo, paths() was called on
    // every request — GET /__paths__/<route> and each GET /blog/<slug>
    // each triggered a fresh invocation. With 3 entries and 4 requests
    // (1 __paths__ + 3 page renders) the counter reached 4 instead of 1.
    // The result is memoised per (route, content view revision); with no
    // content change paths() runs exactly once across every request.
    let counter = 0;
    const blogPage: PageModule & { paths: () => unknown[] } = {
      default: () => "",
      paths: () => {
        counter++;
        return [
          { params: { slug: "a" }, props: { title: "A" } },
          { params: { slug: "b" }, props: { title: "B" } },
          { params: { slug: "c" }, props: { title: "C" } },
        ];
      },
    };
    const router = createPageRouter({
      pages: [{ route: "/blog/:slug", module: () => Promise.resolve(blogPage) }],
      content: emptyContent(),
    });

    // The Rust build pipeline calls /__paths__ first to enumerate routes.
    const encoded = encodeURIComponent("/blog/:slug");
    const pathsRes = await router(new Request(`http://test.local/__paths__/${encoded}`));
    expect(pathsRes.status).toBe(200);

    // Then the renderer fetches each concrete URL.
    const a = await router(new Request("http://test.local/blog/a"));
    expect(a.status).toBe(200);
    const b = await router(new Request("http://test.local/blog/b"));
    expect(b.status).toBe(200);
    const c = await router(new Request("http://test.local/blog/c"));
    expect(c.status).toBe(200);

    // paths() must have been invoked exactly once across all 4 requests.
    expect(counter).toBe(1);
  });

  it("retries paths() after a throw (rejection is not cached)", async () => {
    // A throwing paths() must not poison the memo so that a later
    // request can succeed once the transient error resolves.
    let callCount = 0;
    const flakyPage: PageModule & { paths: () => unknown[] } = {
      default: () => "",
      paths: () => {
        callCount++;
        if (callCount === 1) throw new Error("transient failure");
        return [{ params: { slug: "ok" } }];
      },
    };
    const router = createPageRouter({
      pages: [{ route: "/retry/:slug", module: () => Promise.resolve(flakyPage) }],
      content: emptyContent(),
    });

    // First call throws → 500.
    const encoded = encodeURIComponent("/retry/:slug");
    const first = await router(new Request(`http://test.local/__paths__/${encoded}`));
    expect(first.status).toBe(500);

    // Second call succeeds — paths() is retried because the first threw.
    const second = await router(new Request(`http://test.local/__paths__/${encoded}`));
    expect(second.status).toBe(200);

    // Two invocations: one fail + one success.
    expect(callCount).toBe(2);
  });

  it("two separate createPageRouter instances each evaluate paths() once independently", async () => {
    // Each router instance has its own memo map — they do not share state.
    const makeModule = (counter: { n: number }): PageModule & { paths: () => unknown[] } => ({
      default: () => "",
      paths: () => {
        counter.n++;
        return [{ params: { slug: "x" } }];
      },
    });
    const cA = { n: 0 };
    const cB = { n: 0 };
    const modA = makeModule(cA);
    const modB = makeModule(cB);

    const routerA = createPageRouter({
      pages: [{ route: "/a/:slug", module: () => Promise.resolve(modA) }],
      content: emptyContent(),
    });
    const routerB = createPageRouter({
      pages: [{ route: "/a/:slug", module: () => Promise.resolve(modB) }],
      content: emptyContent(),
    });

    // Drive both routers — each should invoke paths() exactly once.
    const encA = encodeURIComponent("/a/:slug");
    await routerA(new Request(`http://test.local/__paths__/${encA}`));
    await routerA(new Request("http://test.local/a/x"));

    await routerB(new Request(`http://test.local/__paths__/${encA}`));
    await routerB(new Request("http://test.local/a/x"));

    expect(cA.n).toBe(1);
    expect(cB.n).toBe(1);
  });
});

// ---------------------------------------------------------------------------
// #4900 — explicit content contexts
// ---------------------------------------------------------------------------

describe("createPageRouter — content contexts (#4900)", () => {
  type PostData = { title: string };

  function executable(text: string): PreparedDocument {
    return { kind: "executable", component: () => text, headings: [] };
  }

  function postsProvider() {
    return createMemoryProvider({
      name: "posts-src",
      collections: {
        posts: [
          { id: "a", data: { title: "A" }, prepared: executable("body A") },
          { id: "b", data: { title: "B" }, prepared: executable("body B") },
        ],
      },
    });
  }

  it("runs getStaticProps for a dynamic route with the matched paths() props, spreading its result over them", async () => {
    const provider = postsProvider();
    const staticCalls: StaticPropsContext[] = [];
    let defaultProps: Record<string, unknown> | undefined;
    let defaultCtx: PageContext | undefined;
    const page: PageModule = {
      async paths({ content }) {
        const posts = await content.list<"posts", PostData>("posts");
        return posts.map((post) => ({
          params: { slug: post.id },
          props: { post, title: `paths ${post.data.title}` },
        }));
      },
      async getStaticProps(ctx) {
        staticCalls.push(ctx);
        const { post } = ctx.props as { post: EntryMeta<PostData> };
        const prepared = await ctx.content.prepare<PostData>(post.ref);
        return { props: { prepared, title: `static ${post.data.title}` } };
      },
      default(props, ctx) {
        defaultProps = props;
        defaultCtx = ctx;
        const { prepared } = props as { prepared: { Content: () => unknown } };
        return `${String(props["title"])}|${String(prepared.Content())}`;
      },
    };
    const router = createPageRouter({
      pages: [{ route: "/posts/:slug", module: () => Promise.resolve(page) }],
      content: createContentRuntime({ providers: [provider] }),
    });

    const res = await router(new Request("http://test.local/posts/b?x=1"));
    expect(res.status).toBe(200);
    expect(await res.text()).toBe("static B|body B");

    expect(staticCalls).toHaveLength(1);
    const ctx = staticCalls[0] as StaticPropsContext;
    expect(Object.keys(ctx.props).sort()).toEqual(["params", "post", "title"]);
    expect(ctx.props["params"]).toEqual({ slug: "b" });
    expect(ctx.props["title"]).toBe("paths B");
    expect(ctx.params).toEqual({ slug: "b" });
    expect(ctx.request.url).toBe("http://test.local/posts/b?x=1");
    expect(Object.isFrozen(ctx)).toBe(true);
    expect(Object.isFrozen(ctx.props)).toBe(true);

    // getStaticProps' props win over the matched props; the rest survive.
    expect(defaultProps?.["title"]).toBe("static B");
    expect(defaultProps?.["params"]).toEqual({ slug: "b" });
    expect((defaultProps!["post"] as EntryMeta<PostData>).id).toBe("b");

    // default() receives the same request context and view.
    expect(defaultCtx?.content).toBe(ctx.content);
    expect(defaultCtx?.params).toEqual({ slug: "b" });
    expect(defaultCtx?.request).toBe(ctx.request);

    // Only the requested entry was prepared; listing prepared nothing.
    expect(provider.prepareCount).toBe(1);
  });

  it("passes {} to getStaticProps on a static route and { params } on a dynamic route without paths()", async () => {
    const seen: Record<string, unknown>[] = [];
    const capture: PageModule = {
      async getStaticProps(ctx) {
        seen.push({ ...ctx.props });
        return { props: { extra: true } };
      },
      default: (props) => JSON.stringify(props),
    };
    const router = createPageRouter({
      pages: [
        { route: "/about", module: () => Promise.resolve(capture) },
        { route: "/live/:id", module: () => Promise.resolve(capture) },
      ],
      content: emptyContent(),
    });
    const about = await router(new Request("http://test.local/about"));
    expect(await about.text()).toBe('{"extra":true}');
    const live = await router(new Request("http://test.local/live/42"));
    expect(await live.text()).toBe('{"params":{"id":"42"},"extra":true}');
    expect(seen).toEqual([{}, { params: { id: "42" } }]);
  });

  it("captures one view per request", async () => {
    const views: ContentView[] = [];
    const page: PageModule = {
      async getStaticProps({ content }) {
        views.push(content);
        return { props: {} };
      },
      default: (_props, ctx) => {
        views.push(ctx.content);
        return "ok";
      },
    };
    const router = createPageRouter({
      pages: [{ route: "/", module: () => Promise.resolve(page) }],
      content: createContentRuntime({ providers: [postsProvider()] }),
    });
    await router(new Request("http://test.local/"));
    await router(new Request("http://test.local/"));
    expect(views).toHaveLength(4);
    expect(views[0]).toBe(views[1]);
    expect(views[2]).toBe(views[3]);
    expect(views[0]).not.toBe(views[2]);
    expect(views[0]?.revision).toBe(views[2]?.revision);
  });

  it("re-evaluates paths() on the next request after a memory provider commit", async () => {
    const provider = postsProvider();
    let pathsCalls = 0;
    const page: PageModule = {
      async paths({ content }) {
        pathsCalls += 1;
        return (await content.list("posts")).map((post) => ({ params: { slug: post.id } }));
      },
      default: (props) => String((props["params"] as { slug: string }).slug),
    };
    const router = createPageRouter({
      pages: [{ route: "/posts/:slug", module: () => Promise.resolve(page) }],
      content: createContentRuntime({ providers: [provider] }),
    });
    const encoded = encodeURIComponent("/posts/:slug");

    expect((await router(new Request("http://test.local/posts/a"))).status).toBe(200);
    expect((await router(new Request("http://test.local/posts/c"))).status).toBe(404);
    expect(
      await (await router(new Request(`http://test.local/__paths__/${encoded}`))).json(),
    ).toEqual([{ params: { slug: "a" } }, { params: { slug: "b" } }]);
    expect(pathsCalls).toBe(1);

    provider.commit({ posts: [{ id: "a" }, { id: "c" }] });

    expect((await router(new Request("http://test.local/posts/c"))).status).toBe(200);
    expect(pathsCalls).toBe(2);
    expect((await router(new Request("http://test.local/posts/b"))).status).toBe(404);
    expect(
      await (await router(new Request(`http://test.local/__paths__/${encoded}`))).json(),
    ).toEqual([{ params: { slug: "a" } }, { params: { slug: "c" } }]);
    expect(pathsCalls).toBe(2);
  });

  describe("runtime sources", () => {
    function runtimeContent(): { content: ContentRuntime; opens: () => number } {
      const live = createMemoryProvider({
        name: "drafts-src",
        lifetime: "runtime",
        collections: {
          drafts: [{ id: "d1", data: { title: "Draft" }, prepared: executable("draft body") }],
        },
      });
      let opens = 0;
      const counted: ContentProvider = {
        name: live.name,
        lifetime: live.lifetime,
        collections: live.collections,
        open: () => {
          opens += 1;
          return live.open();
        },
      };
      return { content: createContentRuntime({ providers: [counted] }), opens: () => opens };
    }

    const listingPage = (prerender: boolean | undefined): PageModule => ({
      ...(prerender === undefined ? {} : { prerender }),
      async getStaticProps({ content }) {
        const drafts = await content.list<"drafts", { title: string }>("drafts");
        return { props: { titles: drafts.map((d) => d.data.title) } };
      },
      default: (props) => (props["titles"] as string[]).join(","),
    });

    it("rejects a runtime source read from a prerendered route with unsupported-source", async () => {
      const { content, opens } = runtimeContent();
      const router = createPageRouter({
        pages: [{ route: "/drafts", module: () => Promise.resolve(listingPage(undefined)) }],
        content,
        includeErrorStack: true,
      });
      const res = await router(new Request("http://test.local/drafts"));
      expect(res.status).toBe(500);
      const body = await res.text();
      expect(body).toContain("getStaticProps() threw");
      expect(body).toContain("[zfb content:unsupported-source]");
      expect(body).toContain("prerender = false");
      expect(opens()).toBe(0);
    });

    it("rejects a runtime source read from a prerendered route's paths()", async () => {
      const { content } = runtimeContent();
      const page: PageModule = {
        async paths({ content: view }) {
          return (await view.list("drafts")).map((d) => ({ params: { slug: d.id } }));
        },
        default: () => "never",
      };
      const router = createPageRouter({
        pages: [{ route: "/drafts/:slug", module: () => Promise.resolve(page) }],
        content,
        includeErrorStack: true,
      });
      const res = await router(new Request("http://test.local/drafts/d1"));
      expect(res.status).toBe(500);
      expect(await res.text()).toContain("[zfb content:unsupported-source]");
      const encoded = encodeURIComponent("/drafts/:slug");
      const paths = await router(new Request(`http://test.local/__paths__/${encoded}`));
      expect(paths.status).toBe(500);
      expect(await paths.text()).toContain("[zfb content:unsupported-source]");
    });

    it("serves a runtime source to a `prerender = false` route", async () => {
      const { content, opens } = runtimeContent();
      const router = createPageRouter({
        pages: [{ route: "/drafts", module: () => Promise.resolve(listingPage(false)) }],
        content,
      });
      const res = await router(new Request("http://test.local/drafts"));
      expect(res.status).toBe(200);
      expect(await res.text()).toBe("Draft");
      expect(opens()).toBe(1);
      await router(new Request("http://test.local/drafts"));
      expect(opens()).toBe(2);
    });
  });

  it("returns 500 when the content runtime cannot capture a view", async () => {
    const broken: ContentRuntime = {
      providers: [],
      view: () => Promise.reject(new Error("runtime offline")),
    };
    const router = createPageRouter({
      pages: [{ route: "/", module: () => Promise.resolve({ default: () => "ok" }) }],
      content: broken,
      includeErrorStack: true,
    });
    const res = await router(new Request("http://test.local/"));
    expect(res.status).toBe(500);
    expect(await res.text()).toContain("runtime offline");
  });
});

// ---------------------------------------------------------------------------
// #5317: a paths() call the zfb host stopped is not kept
// ---------------------------------------------------------------------------

describe("createPageRouter — paths() memo after a stopped call (#5317)", () => {
  const host = globalThis as { __zfbHost?: unknown };
  let saved: unknown;
  beforeEach(() => {
    saved = host.__zfbHost;
  });
  afterEach(() => {
    host.__zfbHost = saved;
  });

  async function flush(): Promise<void> {
    for (let i = 0; i < 10; i++) await Promise.resolve();
  }

  function hangingOnce(): PageModule & { paths: () => Promise<unknown[]>; calls: () => number } {
    let calls = 0;
    return {
      default: () => "",
      paths: () => {
        calls += 1;
        return calls === 1
          ? new Promise<unknown[]>(() => {})
          : Promise.resolve([{ params: { slug: "hello" } }]);
      },
      calls: () => calls,
    };
  }

  function pathsRequest(router: ReturnType<typeof createPageRouter>): Promise<Response> {
    return router(new Request(`http://test.local/__paths__/${encodeURIComponent("/b/:slug")}`));
  }

  it("runs paths() again once the host stopped the call that left it unsettled", async () => {
    let stopped = 0;
    host.__zfbHost = { stoppedCalls: () => stopped };
    const page = hangingOnce();
    const router = createPageRouter({
      pages: [{ route: "/b/:slug", module: () => Promise.resolve(page) }],
      content: emptyContent(),
    });
    void pathsRequest(router);
    await flush();
    expect(page.calls()).toBe(1);
    stopped += 1; // the watchdog stopped the first call
    const res = await pathsRequest(router);
    expect(res.status).toBe(200);
    expect(await res.json()).toEqual([{ params: { slug: "hello" } }]);
    expect(page.calls()).toBe(2);
  });

  it("shares an in-flight paths() call while nothing was stopped", async () => {
    host.__zfbHost = { stoppedCalls: () => 0 };
    const page = hangingOnce();
    const router = createPageRouter({
      pages: [{ route: "/b/:slug", module: () => Promise.resolve(page) }],
      content: emptyContent(),
    });
    void pathsRequest(router);
    void pathsRequest(router);
    await flush();
    expect(page.calls()).toBe(1);
  });

  it("keeps the memo unchanged outside the native host", async () => {
    host.__zfbHost = undefined;
    const page = hangingOnce();
    const router = createPageRouter({
      pages: [{ route: "/b/:slug", module: () => Promise.resolve(page) }],
      content: emptyContent(),
    });
    void pathsRequest(router);
    await flush();
    void pathsRequest(router);
    await flush();
    expect(page.calls()).toBe(1);
  });
});
