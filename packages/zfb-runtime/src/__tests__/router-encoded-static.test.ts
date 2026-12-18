// #5161: a static route segment with a `decodeURI`-reserved character or a
// literal `%` matches both its canonical spelling (what the build, dev server
// and preview request) and its raw spelling (what a browser sends), while
// dynamic params keep their single-decode values.
import { describe, expect, it, vi } from "vite-plus/test";

import { createPageRouter } from "../router.js";
import type { PageDefinition, PageModule } from "../router.js";
import { createContentRuntime } from "@takazudo/zfb/content";

vi.mock("@takazudo/zfb/zudo-react/server", () => ({
  renderToString(node: unknown): string {
    return typeof node === "string" ? node : JSON.stringify(node);
  },
}));

const content = createContentRuntime({ providers: [] });

function echoPage(route: string, extra: Partial<PageModule> = {}): PageDefinition {
  const mod: PageModule = {
    default: (input: unknown) => `${route}|${JSON.stringify(input)}`,
    ...extra,
  };
  return { route, module: () => Promise.resolve(mod) };
}

function router(routes: readonly string[], opts: { devTrailingSlashDispatch?: boolean } = {}) {
  return createPageRouter({
    pages: routes.map((r) => echoPage(r)),
    content,
    ...opts,
  });
}

async function hit(
  fetch: (request: Request) => Promise<Response>,
  path: string,
): Promise<{ status: number; body: string }> {
  const res = await fetch(new Request(`http://localhost${path}`));
  return { status: res.status, body: await res.text() };
}

// [static route segment, canonical request path, raw request path or null]
const STATIC_CASES: ReadonlyArray<readonly [string, string, string | null]> = [
  ["a+b", "/a%2Bb", "/a+b"],
  ["a,b", "/a%2Cb", "/a,b"],
  ["a b+", "/a%20b%2B", "/a b+"],
  ["a;b", "/a%3Bb", "/a;b"],
  ["a@b", "/a%40b", "/a@b"],
  ["a&b", "/a%26b", "/a&b"],
  ["a=b", "/a%3Db", "/a=b"],
  ["a$b", "/a%24b", "/a$b"],
  ["a:b", "/a%3Ab", "/a:b"],
  ["a%b", "/a%25b", null],
  ["a?b", "/a%3Fb", null],
  ["a#b", "/a%23b", null],
];

describe("static routes with reserved punctuation (#5161)", () => {
  it.each(STATIC_CASES)(
    "%s matches its canonical and raw spellings",
    async (seg, canonical, raw) => {
      const route = `/${seg}`;
      const fetch = router([route]);
      expect(await hit(fetch, canonical)).toEqual({
        status: 200,
        body: `${route}|{}`,
      });
      if (raw !== null) {
        expect(await hit(fetch, raw)).toEqual({
          status: 200,
          body: `${route}|{}`,
        });
      }
    },
  );

  it("/a+b, /a%2Bb and /a%2bb reach the same page; /a%252Bb does not", async () => {
    const fetch = router(["/a+b"]);
    for (const path of ["/a+b", "/a%2Bb", "/a%2bb"]) {
      expect(await hit(fetch, path)).toEqual({ status: 200, body: "/a+b|{}" });
    }
    expect((await hit(fetch, "/a%252Bb")).status).toBe(404);
  });

  it("/a%252Bb reaches the page literally named a%2Bb, not a+b", async () => {
    const fetch = router(["/a+b", "/a%2Bb"]);
    expect(await hit(fetch, "/a%252Bb")).toEqual({
      status: 200,
      body: "/a%2Bb|{}",
    });
    expect(await hit(fetch, "/a%2Bb")).toEqual({
      status: 200,
      body: "/a+b|{}",
    });
  });

  it("a bare /a%b does not throw", async () => {
    const fetch = router(["/a%b", "/a+b"]);
    const res = await fetch(new Request("http://localhost/a%b"));
    expect([200, 404]).toContain(res.status);
  });

  it("keeps matching non-reserved characters in either spelling", async () => {
    const fetch = router(["/café", "/日本語", "/hello world"]);
    for (const [path, route] of [
      ["/café", "/café"],
      ["/caf%C3%A9", "/café"],
      ["/caf%c3%a9", "/café"],
      ["/日本語", "/日本語"],
      ["/%E6%97%A5%E6%9C%AC%E8%AA%9E", "/日本語"],
      ["/hello world", "/hello world"],
      ["/hello%20world", "/hello world"],
    ] as const) {
      expect(await hit(fetch, path)).toEqual({
        status: 200,
        body: `${route}|{}`,
      });
    }
  });

  it("keeps matching sub-delims that decodeURI already decoded", async () => {
    const fetch = router(["/a!b", "/a(b)'"]);
    for (const [path, route] of [
      ["/a!b", "/a!b"],
      ["/a%21b", "/a!b"],
      ["/a(b)'", "/a(b)'"],
      ["/a%28b%29%27", "/a(b)'"],
    ] as const) {
      expect(await hit(fetch, path)).toEqual({
        status: 200,
        body: `${route}|{}`,
      });
    }
  });

  it("leaves Hono `*` wildcard routes matching as before", async () => {
    const fetch = router(["/api/*", "/*b"]);
    expect(await hit(fetch, "/api/x+y")).toEqual({
      status: 200,
      body: "/api/*|{}",
    });
    expect(await hit(fetch, "/api/a%2Bb/c")).toEqual({
      status: 200,
      body: "/api/*|{}",
    });
    expect(await hit(fetch, "/*b")).toEqual({ status: 200, body: "/*b|{}" });
    expect(await hit(fetch, "/%2Ab")).toEqual({ status: 200, body: "/*b|{}" });
  });

  it("matches a wildcard segment that also carries reserved punctuation", async () => {
    const fetch = router(["/files/a+*"]);
    for (const path of ["/files/a+xyz", "/files/a%2Bxyz", "/files/a%2bxyz"]) {
      expect(await hit(fetch, path)).toEqual({
        status: 200,
        body: "/files/a+*|{}",
      });
    }
  });

  it("matches a static reserved directory segment inside a dynamic route", async () => {
    const fetch = router(["/a+b/:slug"]);
    for (const path of ["/a+b/x", "/a%2Bb/x", "/a%2bb/x"]) {
      expect(await hit(fetch, path)).toEqual({
        status: 200,
        body: '/a+b/:slug|{"params":{"slug":"x"}}',
      });
    }
  });

  it("matches a reserved static segment before a catch-all param", async () => {
    const fetch = router(["/docs/a,b/:rest{.+}"]);
    expect(await hit(fetch, "/docs/a%2Cb/x/y")).toEqual({
      status: 200,
      body: '/docs/a,b/:rest{.+}|{"params":{"rest":"x/y"}}',
    });
  });
});

describe("dynamic params keep their single-decode values (#5161)", () => {
  it.each([
    ["/blog/x%2By", "x+y"],
    ["/blog/x+y", "x+y"],
    ["/blog/%2541", "%41"],
    ["/blog/caf%C3%A9", "café"],
    ["/blog/x%2Fy", "x/y"],
    ["/blog/a%3Ab", "a:b"],
  ])("%s → slug %j", async (path, slug) => {
    const fetch = router(["/blog/:slug"]);
    expect(await hit(fetch, path)).toEqual({
      status: 200,
      body: `/blog/:slug|${JSON.stringify({ params: { slug } })}`,
    });
  });

  it("passes the matched paths() entry for an encoded param", async () => {
    const page = echoPage("/blog/:slug", {
      paths: () => [{ params: { slug: "x+y" }, props: { hit: true } }],
    });
    const fetch = createPageRouter({ pages: [page], content });
    expect(await hit(fetch, "/blog/x%2By")).toEqual({
      status: 200,
      body: '/blog/:slug|{"params":{"slug":"x+y"},"hit":true}',
    });
    expect((await hit(fetch, "/blog/%2541")).status).toBe(404);
  });
});

describe("%2F stays inside one segment while matching (#5161)", () => {
  it("/a%2Fb does not reach /a/b; /blog/x%2Fy is one /blog/:slug segment", async () => {
    const fetch = router(["/a/b", "/blog/:slug"]);
    expect((await hit(fetch, "/a%2Fb")).status).toBe(404);
    expect(await hit(fetch, "/a/b")).toEqual({ status: 200, body: "/a/b|{}" });
    expect(await hit(fetch, "/blog/x%2Fy")).toEqual({
      status: 200,
      body: '/blog/:slug|{"params":{"slug":"x/y"}}',
    });
    expect((await hit(fetch, "/blog/x/y")).status).toBe(404);
  });
});

describe("/__paths__ is unchanged (#5161)", () => {
  const paths = () => [{ params: { slug: "one" } }];
  const fetch = createPageRouter({
    pages: [
      echoPage("/blog/:slug", { paths }),
      echoPage("/a+b/:slug", { paths }),
      echoPage("/a%b/:slug", { paths }),
    ],
    content,
  });

  it.each(["/blog/:slug", "/a+b/:slug", "/a%b/:slug"])(
    "resolves the route key %s from its percent-encoded form",
    async (routeKey) => {
      expect(await hit(fetch, `/__paths__/${encodeURIComponent(routeKey)}`)).toEqual({
        status: 200,
        body: '[{"params":{"slug":"one"}}]',
      });
    },
  );

  it("does not double-decode a route key", async () => {
    const res = await hit(
      fetch,
      `/__paths__/${encodeURIComponent(encodeURIComponent("/a+b/:slug"))}`,
    );
    expect(res.status).toBe(404);
    expect(res.body).toContain('no page registered for route key "%2Fa%2Bb%2F%3Aslug"');
  });
});

describe("devTrailingSlashDispatch composes with canonical lookup (#5161)", () => {
  it("selects a reserved static route from its slash form in either spelling", async () => {
    const dev = router(["/a+b", "/a+b/:slug"], {
      devTrailingSlashDispatch: true,
    });
    for (const path of ["/a+b/", "/a%2Bb/", "/a%2bb/"]) {
      expect(await hit(dev, path)).toEqual({ status: 200, body: "/a+b|{}" });
    }
    expect(await hit(dev, "/a%2Bb/x%2By/")).toEqual({
      status: 200,
      body: '/a+b/:slug|{"params":{"slug":"x+y"}}',
    });
  });

  it("keeps the strict router strict for reserved routes", async () => {
    const strict = router(["/a+b"]);
    expect((await hit(strict, "/a%2Bb/")).status).toBe(404);
  });

  it("does not treat an encoded %2F as the trailing slash", async () => {
    const dev = router(["/a+b"], { devTrailingSlashDispatch: true });
    expect((await hit(dev, "/a%2Bb%2F")).status).toBe(404);
  });
});
