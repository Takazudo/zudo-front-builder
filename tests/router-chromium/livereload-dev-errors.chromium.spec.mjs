// @ts-check
// cli-4: `zfb dev` shows rebuild failures over the page in a real browser.
//
// A local fixture server serves the real crates/zfb-server/src/livereload.js
// and plays the dev server's WebSocket side: it sends the "error" and
// "clear" events and, like zfb-server, sends the open failures first to a
// client that connects. The page has typed form input and an island-like
// counter, which the overlay must leave alone. One page carries a CSP that
// blocks every inline style.
import { readFileSync } from "node:fs";
import { createServer } from "node:http";

import { expect, test } from "@playwright/test";
import { WebSocketServer } from "ws";

const LIVERELOAD_JS = readFileSync(
  new URL("../../crates/zfb-server/src/livereload.js", import.meta.url),
);

const HOSTILE =
  'pages/a.tsx:3:9: <img src=x onerror="window.__pwned=1"> & <script>window.__pwned=2</script>';
const LONG = Array.from({ length: 400 }, (_, i) => `  ${i} | line of a long frame`).join("\n");

/** @type {ReturnType<typeof createHarness>} */
let harness;

test.beforeEach(async () => {
  harness = createHarness();
  await harness.start();
});

test.afterEach(async () => {
  await harness?.stop();
});

const overlay = (/** @type {import("@playwright/test").Page} */ page) =>
  page.locator("zfb-dev-errors").getByRole("alert");

test("an error shows over the page as text, keeps page state, and clears", async ({ page }) => {
  await page.goto(`${harness.origin}/page.html`);
  await expect.poll(() => harness.connections).toBe(1);
  await page.fill("#name", "typed before the error");
  await page.click("#count");
  await page.click("#count");
  await expect(page.locator("#count")).toHaveText("2");

  harness.send("error", { messages: [HOSTILE] });
  await expect(overlay(page)).toBeVisible();
  await expect(overlay(page)).toContainText("pages/a.tsx:3:9");
  await expect(overlay(page)).toContainText('<img src=x onerror="window.__pwned=1">');
  expect(await page.evaluate(() => /** @type {any} */ (window).__pwned)).toBeUndefined();

  // The page under the overlay is untouched.
  await expect(page.locator("#name")).toHaveValue("typed before the error");
  await expect(page.locator("#count")).toHaveText("2");

  // A CSS-only fix hot-swaps without a reload; the failure list is unchanged.
  harness.send("css", {});
  await expect.poll(() => harness.requestsFor("/site.css").length).toBe(2);
  await expect(overlay(page)).toBeVisible();

  harness.send("clear", {});
  await expect(page.locator("zfb-dev-errors")).toHaveCount(0);
  await expect(page.locator("#name")).toHaveValue("typed before the error");
  await expect(page.locator("#count")).toHaveText("2");
});

test("Esc and the close button dismiss; the same text is not shown again", async ({ page }) => {
  await page.goto(`${harness.origin}/page.html`);
  await expect.poll(() => harness.connections).toBe(1);

  harness.send("error", { messages: ["first failure"] });
  await expect(overlay(page)).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(page.locator("zfb-dev-errors")).toHaveCount(0);

  harness.send("error", { messages: ["first failure"] });
  await page.waitForTimeout(300); // a negative check: nothing may appear
  await expect(page.locator("zfb-dev-errors")).toHaveCount(0);

  harness.send("error", { messages: ["first failure", "second failure"] });
  await expect(overlay(page)).toContainText("second failure");
  await page.locator("zfb-dev-errors").getByRole("button", { name: /close/i }).click();
  await expect(page.locator("zfb-dev-errors")).toHaveCount(0);

  // After a clear, the same text is news again.
  harness.send("clear", {});
  harness.send("error", { messages: ["first failure"] });
  await expect(overlay(page)).toBeVisible();
});

test("a long error scrolls", async ({ page }) => {
  await page.setViewportSize({ width: 800, height: 400 });
  await page.goto(`${harness.origin}/page.html`);
  await expect.poll(() => harness.connections).toBe(1);
  harness.send("error", { messages: [LONG] });
  await expect(overlay(page)).toBeVisible();
  const scroll = await overlay(page).evaluate((el) => ({
    client: el.clientHeight,
    scroll: el.scrollHeight,
  }));
  expect(scroll.scroll).toBeGreaterThan(scroll.client);
  await overlay(page).evaluate((el) => el.scrollTo(0, el.scrollHeight));
  await expect(overlay(page).getByText("399 | line of a long frame")).toBeInViewport();
});

test("a reconnecting tab gets the open failures; a restarted server has none", async ({ page }) => {
  harness.open = { messages: ["open before the tab connected"] };
  await page.goto(`${harness.origin}/page.html`);
  await expect(overlay(page)).toContainText("open before the tab connected");

  // The server restarts with no failure: the old overlay must go.
  harness.open = null;
  harness.dropConnections();
  await expect.poll(() => harness.connections, { timeout: 15_000 }).toBe(2);
  await expect(page.locator("zfb-dev-errors")).toHaveCount(0);
});

test("text stays readable when the page CSP blocks inline styles", async ({ page }) => {
  await page.goto(`${harness.origin}/csp.html`);
  await expect.poll(() => harness.connections).toBe(1);
  harness.send("error", { messages: ["readable under CSP"] });
  await expect(overlay(page)).toContainText("readable under CSP");
  await expect(overlay(page)).toBeVisible();
});

test("the dev 500 page shows no overlay and reloads once fixed", async ({ page }) => {
  // #5350: a page that fails through a broken module answers with the dev
  // 500 page, which already shows the error; there is no last good build
  // below it for the overlay to sit on.
  harness.open = { messages: ["components/card.tsx:1:40: Unexpected token"] };
  await page.goto(`${harness.origin}/error.html`);
  await expect.poll(() => harness.connections).toBe(1);
  harness.send("error", { messages: ["components/card.tsx:1:40: Unexpected token"] });
  await page.waitForTimeout(300); // a negative check: nothing may appear
  await expect(page.locator("zfb-dev-errors")).toHaveCount(0);

  harness.send("page", {});
  await expect.poll(() => harness.requestsFor("/error.html").length).toBe(2);
});

function createHarness() {
  /** @type {URL[]} */
  const requests = [];
  let origin = "";
  let connections = 0;

  const page = (/** @type {string} */ title) => `<!doctype html>
<html lang="en">
  <head>
    <meta charset="utf-8">
    <title>${title}</title>
    <link rel="stylesheet" href="/site.css">
    <script src="/__zfb/livereload.js"></script>
  </head>
  <body>
    <h1>${title}</h1>
    <label>Name <input id="name"></label>
    <button id="count" type="button">0</button>
    <script src="/counter.js"></script>
  </body>
</html>`;

  const server = createServer((request, response) => {
    const url = new URL(request.url ?? "/", origin || "http://127.0.0.1");
    if (url.pathname === "/__zfb/livereload.js") {
      response.writeHead(200, { "content-type": "text/javascript; charset=utf-8" });
      response.end(LIVERELOAD_JS);
      return;
    }
    if (url.pathname === "/counter.js") {
      response.writeHead(200, { "content-type": "text/javascript; charset=utf-8" });
      response.end(
        'document.getElementById("count").addEventListener("click", (e) => { e.target.textContent = String(Number(e.target.textContent) + 1); });',
      );
      return;
    }
    if (url.pathname === "/page.html") {
      response.writeHead(200, { "content-type": "text/html; charset=utf-8" });
      response.end(page("dev errors"));
      return;
    }
    if (url.pathname === "/error.html") {
      requests.push(url);
      response.writeHead(500, { "content-type": "text/html; charset=utf-8" });
      response.end(`<!doctype html><html lang="en"><head><meta charset="utf-8">
<script src="/__zfb/livereload.js"></script></head><body data-zfb-dev-render-error>
<h1>500 — this page failed to render</h1><pre>components/card.tsx:1:40</pre></body></html>`);
      return;
    }
    if (url.pathname === "/csp.html") {
      response.writeHead(200, {
        "content-type": "text/html; charset=utf-8",
        "content-security-policy": "default-src 'self'; style-src 'self'; connect-src 'self' ws:",
      });
      response.end(page("csp"));
      return;
    }
    if (url.pathname === "/site.css") {
      requests.push(url);
      response.writeHead(200, { "content-type": "text/css", "cache-control": "no-store" });
      response.end("body { font-family: sans-serif; }");
      return;
    }
    response.writeHead(404);
    response.end("Not found");
  });

  const websocketServer = new WebSocketServer({ server, path: "/__zfb/reload/ws" });
  const harnessState = {
    /** @type {null | { messages: string[] }} */
    open: null,
  };
  websocketServer.on("connection", (socket) => {
    connections += 1;
    if (harnessState.open) {
      socket.send(JSON.stringify({ event: "error", data: JSON.stringify(harnessState.open) }));
    }
  });

  return {
    get origin() {
      return origin;
    },
    get connections() {
      return connections;
    },
    set open(value) {
      harnessState.open = value;
    },
    /** @param {string} path */
    requestsFor(path) {
      return requests.filter((url) => url.pathname === path);
    },
    /** @param {string} event @param {object} data */
    send(event, data) {
      for (const socket of websocketServer.clients) {
        socket.send(JSON.stringify({ event, data: JSON.stringify(data) }));
      }
    },
    dropConnections() {
      for (const socket of websocketServer.clients) socket.terminate();
    },
    async start() {
      await new Promise((resolve, reject) => {
        server.once("error", reject);
        server.listen(0, "127.0.0.1", () => resolve(undefined));
      });
      const address = server.address();
      if (!address || typeof address === "string") {
        throw new Error("dev errors harness did not bind a TCP port");
      }
      origin = `http://127.0.0.1:${address.port}`;
    },
    async stop() {
      for (const socket of websocketServer.clients) socket.terminate();
      websocketServer.close();
      server.closeAllConnections();
      await new Promise((resolve, reject) => {
        server.close((error) => (error ? reject(error) : resolve(undefined)));
      });
    },
  };
}
