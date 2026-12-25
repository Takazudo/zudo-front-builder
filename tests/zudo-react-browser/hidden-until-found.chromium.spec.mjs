// @ts-check
import { test, expect } from "@playwright/test";
import {
  collectBrowserErrors,
  expectNoBrowserErrors,
  openHeldScenario,
  releaseScenario,
} from "./browser-helpers.mjs";

const PAGE = "hidden-until-found";
const RUNTIME_NAMES = ["hydrated", "mounted"];
const NATIVE_CARD = `<div>
  <section class="card" id="native-card">
    <h2>Shipping</h2>
    <a href="#native-answer">When do orders ship?</a>
    <div class="panel" id="native-panel" hidden="until-found">
      <p id="native-answer">Orders ship within two days.</p>
    </div>
    <p>Prices include tax.</p>
  </section>
</div>`;

async function addNativeCard(page) {
  await page.evaluate((html) => {
    document.querySelector("#scenario-root").insertAdjacentHTML("afterbegin", html);
    const panel = document.querySelector("#native-panel");
    window.__nativeEvents = [];
    panel.addEventListener("beforematch", (event) => {
      window.__nativeEvents.push({
        type: event.type,
        bubbles: event.bubbles,
        attribute: panel.getAttribute("hidden"),
      });
    });
  }, NATIVE_CARD);
}

async function openWithNativeCard(page) {
  const errors = collectBrowserErrors(page);
  await page.goto(`/${PAGE}.html`);
  await expect.poll(() => page.evaluate(() => Boolean(globalThis.__zudoReactBrowser))).toBe(true);
  await addNativeCard(page);
  return errors;
}

function measure(page, name) {
  return page.evaluate((cardName) => {
    const card = document.querySelector(`#${cardName}-card`);
    const panel = document.querySelector(`#${cardName}-panel`);
    const style = getComputedStyle(panel);
    const cardBox = card.getBoundingClientRect();
    const box = panel.getBoundingClientRect();
    const shown = panel.getClientRects().length > 0;
    return {
      attribute: panel.getAttribute("hidden"),
      display: style.display,
      contentVisibility: style.contentVisibility,
      contentVisible: panel.querySelector("p").checkVisibility(),
      panelBox: shown
        ? { x: box.x - cardBox.x, y: box.y - cardBox.y, width: box.width, height: box.height }
        : null,
      cardSize: { width: cardBox.width, height: cardBox.height },
    };
  }, name);
}

function setHidden(page, value) {
  return page.evaluate(async (next) => {
    const browser = globalThis.__zudoReactBrowser;
    document.querySelector("#native-panel").hidden = next;
    for (const { result } of browser.roots) result.hidden.value = next;
    await browser.flush();
  }, value);
}

function runtimeState(page, index) {
  return page.evaluate((rootIndex) => {
    const { result, diagnostics } = globalThis.__zudoReactBrowser.roots[rootIndex];
    return { signal: result.hidden.value, events: result.events, diagnostics };
  }, index);
}

for (const width of [1280, 390]) {
  test(`hidden values match native elements at ${width}px, before and after hydration`, async ({
    page,
  }) => {
    await page.setViewportSize({ width, height: 900 });
    const state = await openHeldScenario(page, PAGE);
    try {
      await addNativeCard(page);
      const native = await measure(page, "native");
      expect(native).toMatchObject({
        attribute: "until-found",
        display: "block",
        contentVisibility: "hidden",
        contentVisible: false,
      });
      // Only the padding and borders are left: 2 * (12px + 2px).
      expect(native.panelBox?.height).toBe(28);
      expect(await measure(page, "hydrated")).toEqual(native);
      await page.evaluate(() => {
        window.__serverPanel = document.querySelector("#hydrated-panel");
      });

      await releaseScenario(page, state);
      expect(
        await page.evaluate(
          () => window.__serverPanel === document.querySelector("#hydrated-panel"),
        ),
      ).toBe(true);

      for (const [value, expected] of [
        ["until-found", { attribute: "until-found", contentVisible: false }],
        [true, { attribute: "", display: "none", contentVisible: false, panelBox: null }],
        [false, { attribute: null, display: "block", contentVisible: true }],
        ["until-found", { attribute: "until-found", contentVisible: false }],
      ]) {
        await setHidden(page, value);
        const reference = await measure(page, "native");
        expect(reference, `native ${value}`).toMatchObject(expected);
        for (const name of RUNTIME_NAMES)
          expect(await measure(page, name), `${name} ${value}`).toEqual(reference);
      }
      for (const index of [0, 1]) expect((await runtimeState(page, index)).diagnostics).toEqual([]);
      expectNoBrowserErrors(state.errors);
    } finally {
      await releaseScenario(page, state).catch(() => undefined);
      await state.heldModule.remove();
    }
  });
}

test("a link into the panel reveals it like native, and on:beforematch keeps the signal in step", async ({
  page,
}) => {
  const errors = await openWithNativeCard(page);
  await page.click("#native-card a");
  await expect(page.locator("#native-answer")).toBeVisible();
  const native = await measure(page, "native");
  expect(native).toMatchObject({ attribute: null, contentVisible: true });
  const nativeEvents = await page.evaluate(() => window.__nativeEvents);
  expect(nativeEvents).toEqual([{ type: "beforematch", bubbles: true, attribute: "until-found" }]);

  for (const [index, name] of RUNTIME_NAMES.entries()) {
    await page.click(`#${name}-card a`);
    await expect.poll(async () => (await measure(page, name)).attribute).toBe(null);
    expect(await measure(page, name)).toEqual(native);
    expect(await runtimeState(page, index)).toEqual({
      signal: false,
      events: nativeEvents,
      diagnostics: [],
    });
  }

  await setHidden(page, "until-found");
  for (const [index, name] of RUNTIME_NAMES.entries()) {
    expect(await measure(page, name)).toMatchObject({ attribute: "until-found" });
    await page.click(`#${name}-card a`);
    await expect.poll(async () => (await runtimeState(page, index)).events.length).toBe(2);
    await expect.poll(async () => (await measure(page, name)).contentVisible).toBe(true);
  }
  expectNoBrowserErrors(errors);
});

test("without a handler the bound signal keeps the old value after the browser reveals the content", async ({
  page,
}) => {
  const errors = await openWithNativeCard(page);
  await page.evaluate(() => {
    globalThis.__zudoReactBrowser.roots[0].result.syncSignal = false;
  });
  await page.click("#hydrated-card a");
  await expect.poll(async () => (await measure(page, "hydrated")).attribute).toBe(null);
  expect((await runtimeState(page, 0)).signal).toBe("until-found");

  await setHidden(page, "until-found");
  expect(await measure(page, "hydrated")).toMatchObject({ attribute: null, contentVisible: true });
  expect(await measure(page, "native")).toMatchObject({ attribute: "until-found" });
  expectNoBrowserErrors(errors);
});

test("a page opened at a fragment is revealed before hydration, and onActivate reads that state", async ({
  page,
}) => {
  const errors = collectBrowserErrors(page);
  let releaseClient = () => {};
  const clientHeld = new Promise((resolve) => {
    releaseClient = () => resolve(undefined);
  });
  await page.route(/\/zfb-dist\/zudo-react\/client\.js$/, async (route) => {
    await clientHeld;
    await route.continue();
  });
  try {
    await page.goto(`/${PAGE}.html#hydrated-answer`, { waitUntil: "domcontentloaded" });
    await expect.poll(async () => (await measure(page, "hydrated")).attribute).toBe(null);
    expect(await page.evaluate(() => Boolean(globalThis.__zudoReactBrowser))).toBe(false);

    releaseClient();
    await expect.poll(() => page.evaluate(() => Boolean(globalThis.__zudoReactBrowser))).toBe(true);
    expect(await measure(page, "hydrated")).toMatchObject({
      attribute: null,
      contentVisible: true,
    });
    expect(await runtimeState(page, 0)).toEqual({ signal: false, events: [], diagnostics: [] });
    expect(await measure(page, "mounted")).toMatchObject({ attribute: "until-found" });
    expectNoBrowserErrors(errors);
  } finally {
    releaseClient();
  }
});
