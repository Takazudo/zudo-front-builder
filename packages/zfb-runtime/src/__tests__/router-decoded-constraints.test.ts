// #5163: a `{...}` regex constraint on a single-segment param is tested
// against the once-decoded segment value, while route lookup stays canonically
// encoded so `%2F` cannot split a segment and params are decoded exactly once.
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

function echoPage(route: string): PageDefinition {
  const mod: PageModule = {
    default: (input: unknown) => `${route}|${JSON.stringify(input)}`,
  };
  return { route, module: () => Promise.resolve(mod) };
}

function router(routes: readonly string[]) {
  return createPageRouter({ pages: routes.map((r) => echoPage(r)), content });
}

async function hit(
  fetch: (request: Request) => Promise<Response>,
  path: string,
): Promise<{ status: number; body: string }> {
  const res = await fetch(new Request(`http://localhost${path}`));
  return { status: res.status, body: await res.text() };
}

describe("regex constraints see the decoded segment (#5163)", () => {
  it("matches a space-containing constraint against /tag/foo%20bar", async () => {
    const fetch = router(["/tag/:name{[a-z ]+}"]);
    expect(await hit(fetch, "/tag/foo%20bar")).toEqual({
      status: 200,
      body: '/tag/:name{[a-z ]+}|{"params":{"name":"foo bar"}}',
    });
  });

  it("matches a constraint that lists non-ASCII characters", async () => {
    const fetch = router(["/city/:name{[東京大阪]+}"]);
    expect(await hit(fetch, `/city/${encodeURIComponent("東京")}`)).toEqual({
      status: 200,
      body: '/city/:name{[東京大阪]+}|{"params":{"name":"東京"}}',
    });
    expect((await hit(fetch, `/city/${encodeURIComponent("京都")}`)).status).toBe(404);
  });

  it("matches a reserved-punctuation constraint in either request spelling", async () => {
    const fetch = router(["/v/:ver{[0-9]+\\+[a-z]+}"]);
    for (const path of ["/v/1+beta", "/v/1%2Bbeta", "/v/1%2bbeta"]) {
      expect(await hit(fetch, path)).toEqual({
        status: 200,
        body: '/v/:ver{[0-9]+\\+[a-z]+}|{"params":{"ver":"1+beta"}}',
      });
    }
  });

  it("falls through to a later matching route when the constraint fails", async () => {
    const fetch = router(["/item/:id{[0-9]+}", "/item/:slug"]);
    expect(await hit(fetch, "/item/42")).toEqual({
      status: 200,
      body: '/item/:id{[0-9]+}|{"params":{"id":"42"}}',
    });
    expect(await hit(fetch, "/item/a%20b")).toEqual({
      status: 200,
      body: '/item/:slug|{"params":{"slug":"a b"}}',
    });
  });

  it("falls through between two constraints on the same pattern", async () => {
    const fetch = router(["/x/:n{[0-9]+}", "/x/:w{[a-z ]+}"]);
    expect((await hit(fetch, "/x/7")).body).toBe('/x/:n{[0-9]+}|{"params":{"n":"7"}}');
    expect((await hit(fetch, "/x/a%20b")).body).toBe('/x/:w{[a-z ]+}|{"params":{"w":"a b"}}');
  });

  it("404s when no route accepts the decoded value", async () => {
    const fetch = router(["/tag/:name{[a-z]+}"]);
    expect((await hit(fetch, "/tag/foo%20bar")).status).toBe(404);
    expect((await hit(fetch, "/tag/FOO")).status).toBe(404);
  });

  it("anchors the constraint to the whole decoded value", async () => {
    const fetch = router(["/n/:id{[0-9]+}"]);
    expect((await hit(fetch, "/n/12a")).status).toBe(404);
    expect((await hit(fetch, "/n/a12")).status).toBe(404);
  });

  it("keeps a constrained param inside one segment", async () => {
    const fetch = router(["/tag/:name{[^/]+}", "/a/b"]);
    expect((await hit(fetch, "/a%2Fb")).status).toBe(404);
    expect(await hit(fetch, "/tag/a%20b")).toEqual({
      status: 200,
      body: '/tag/:name{[^/]+}|{"params":{"name":"a b"}}',
    });
    expect((await hit(fetch, "/tag/a%2Fb")).status).toBe(404);
    expect((await hit(fetch, "/tag/a/b")).status).toBe(404);
  });

  it.each([
    ["/f/:p{[a-z/]+}"],
    ["/f/:p{\\S+}"],
    ["/f/:p{\\W*[a-z/]+}"],
    ["/f/:p{[^-]+}"],
    ["/f/:p{[^\\s]+}"],
    ["/f/:p{[a-z\\/]+}"],
  ])("keeps Hono's path matching for %s, which can match a slash", async (route) => {
    const fetch = router([route]);
    expect(await hit(fetch, "/f/a/b")).toEqual({
      status: 200,
      body: `${route}|{"params":{"p":"a/b"}}`,
    });
  });

  it("supports an optional constrained param", async () => {
    const fetch = router(["/o/:n{[a-z ]+}?"]);
    expect(await hit(fetch, "/o/a%20b")).toEqual({
      status: 200,
      body: '/o/:n{[a-z ]+}?|{"params":{"n":"a b"}}',
    });
    expect((await hit(fetch, "/o/1")).status).toBe(404);
  });

  it("decodes a literal percent exactly once before testing", async () => {
    const fetch = router(["/blog/:slug{%[0-9A-F]{2}}"]);
    expect(await hit(fetch, "/blog/%2541")).toEqual({
      status: 200,
      body: '/blog/:slug{%[0-9A-F]{2}}|{"params":{"slug":"%41"}}',
    });
    expect((await hit(fetch, "/blog/A")).status).toBe(404);
  });
});

describe("catch-all and unconstrained params are unchanged (#5163)", () => {
  it("keeps /blog/%2541 as %41 for an unconstrained param", async () => {
    const fetch = router(["/blog/:slug"]);
    expect(await hit(fetch, "/blog/%2541")).toEqual({
      status: 200,
      body: '/blog/:slug|{"params":{"slug":"%41"}}',
    });
  });

  it("keeps {.+} and {.+}? catch-alls spanning segments", async () => {
    const fetch = router(["/docs/:slug{.+}", "/opt/:rest{.+}?"]);
    expect(await hit(fetch, "/docs/a/b%20c")).toEqual({
      status: 200,
      body: '/docs/:slug{.+}|{"params":{"slug":"a/b c"}}',
    });
    expect(await hit(fetch, "/opt")).toEqual({
      status: 200,
      body: '/opt/:rest{.+}?|{"params":{}}',
    });
    expect(await hit(fetch, "/opt/x/y")).toEqual({
      status: 200,
      body: '/opt/:rest{.+}?|{"params":{"rest":"x/y"}}',
    });
  });
});
