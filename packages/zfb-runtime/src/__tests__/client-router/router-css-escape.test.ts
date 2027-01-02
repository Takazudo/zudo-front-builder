/**
 * @vitest-environment jsdom
 */
// happy-dom rejects valid selectors that contain an escaped quote, so this case runs in jsdom.
import { beforeEach, expect, it, vi } from "vite-plus/test";
import { resetDocument } from "./_helpers.js";

vi.mock("@takazudo/zfb/runtime", () => ({
  mountNewIslands: vi.fn(),
  cancelPendingIslands: vi.fn(),
  unmountIslands: vi.fn(),
}));

const PERSIST_ATTR = "data-zfb-transition-persist";

// jsdom has no Web Animations API.
if (typeof document.getAnimations !== "function") {
  Object.defineProperty(document, "getAnimations", { configurable: true, value: () => [] });
}
(globalThis as { KeyframeEffect?: unknown }).KeyframeEffect ??= class KeyframeEffect {};

import { init, navigate } from "../../client-router/router.js";

function enableRouter() {
  const meta = document.createElement("meta");
  meta.setAttribute("name", "zfb-view-transitions-enabled");
  meta.setAttribute("content", "true");
  document.head.appendChild(meta);
  document.head.insertAdjacentHTML(
    "beforeend",
    '<meta name="zfb-traversal-recovery" content="guaranteed">',
  );
}

enableRouter();
init();

beforeEach(() => {
  resetDocument();
  enableRouter();
});

it("preloads without throwing when stylesheet persist id and href need CSS escaping", async () => {
  const persistId = 'style"] [data-x="bad]';
  const href = '/assets/app"] [data-x="bad].css';
  const fetchMock = vi.fn(async (url: RequestInfo) => {
    const u = String(url);
    if (u.endsWith("/styled")) {
      return new Response(
        `<!doctype html><html><head>
          <meta name="zfb-traversal-recovery" content="guaranteed"><meta name="zfb-view-transitions-enabled" content="true">
          <title>Styled</title>
          <link rel="stylesheet" data-zfb-transition-persist='${persistId}' href='${href}'>
        </head><body>
          <main>styled content</main>
        </body></html>`,
        { headers: { "content-type": "text/html; charset=utf-8" } },
      );
    }
    throw new Error(`unexpected fetch: ${u}`);
  });
  vi.stubGlobal("fetch", fetchMock);

  const oldLink = document.createElement("link");
  oldLink.setAttribute("rel", "stylesheet");
  oldLink.setAttribute(PERSIST_ATTR, persistId);
  oldLink.setAttribute("href", href);
  document.head.append(oldLink);

  await navigate("/styled");

  const stylesheets = document.head.querySelectorAll('link[rel="stylesheet"]');
  expect(stylesheets).toHaveLength(1);
  expect(stylesheets[0]).toBe(oldLink);
  expect(document.querySelector("main")?.textContent).toBe("styled content");
});
