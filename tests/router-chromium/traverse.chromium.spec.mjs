/**
 * traverse.chromium.spec.mjs — Level-4 (real browser) confirm gate for the
 * Traverse Fastpath epic (issue #1375, sub-issue #1378).
 *
 * ============================================================
 * WHY THIS SUITE EXISTS
 * ============================================================
 * The two deliverables this suite proves are documented, at the Level-2
 * (happy-dom) layer, as having a real-browser blind spot:
 *   - packages/zfb-runtime/src/__tests__/client-router/router.test.ts's
 *     "same-page traverse fast-path (#1374 / #1376)" describe block hand-feeds
 *     `dispatchPopstate()` — it proves the gate's BRANCH LOGIC (fetch vs.
 *     fast-path), not that a REAL Back/Forward gesture in a real browser hits
 *     that branch, that no reload occurs, and that live DOM/JS state survives.
 *   - the same file's "syncHistoryEntry() — public history bookkeeping API
 *     (#1377)" describe block has the identical blind spot for the pathname-
 *     dialog case.
 * Both describe blocks say so explicitly: "Definitive proof is the Wave-3
 * chromium harness (#1378)." This file is that proof.
 *
 * ============================================================
 * DEFLAKING DISCIPLINE (issue #1346) — same rules as router.chromium.spec.mjs
 * ============================================================
 * Every wait is keyed on the router's OWN lifecycle events or on state the
 * router itself sets — NO bare `waitForTimeout`, NO `networkidle`. The harness
 * below (init script + helpers) is intentionally a byte-for-byte copy of
 * router.chromium.spec.mjs's, mirroring the tests/webkit-back-history vs.
 * tests/router-chromium precedent of deliberately duplicating shared harness
 * plumbing across sibling Level-4 suites rather than coupling them through a
 * shared module (see serve-fixture.mjs's header comment in this directory).
 *
 * The fast-path specs (1-3 below) have NO `zfb:page-load` (or any zfb:* event)
 * to await on the happy path — that is the entire point of the fast path. Per
 * the issue's required wait shape: wait on router-owned/user-visible state
 * that MUST change (`location.hash` reaching the expected value, plus the
 * DOM-rendered counter marker), THEN assert the seq counter is unchanged since
 * the pre-trigger baseline. Spec 4 (syncHistoryEntry pathname dialog) is the
 * mirror image: pathname changes, so the FULL lifecycle fires and is awaited
 * the normal way (waitForNavDone).
 */

// @ts-check
import { test, expect } from "@playwright/test";

// ---------------------------------------------------------------------------
// Harness installed before every document, before any page script runs.
// (Copied from router.chromium.spec.mjs — see that file's header for the full
// rationale of each piece; only the parts these specs need are exercised.)
// ---------------------------------------------------------------------------
const HARNESS_INIT = () => {
  // @ts-expect-error - test-only globals
  if (window.__zfbHarness) return;
  // @ts-expect-error
  window.__zfbHarness = true;

  const uuid =
    typeof crypto !== "undefined" && crypto.randomUUID
      ? crypto.randomUUID()
      : String(Math.random());
  // @ts-expect-error
  window.__docId = uuid;

  const NAMES = [
    "zfb:before-preparation",
    "zfb:after-preparation",
    "zfb:before-swap",
    "zfb:after-swap",
    "zfb:page-load",
    "zfb:navigation-aborted",
  ];
  const rec = { events: [], seq: 0 };
  // @ts-expect-error
  window.__zfb = rec;
  for (const name of NAMES) {
    document.addEventListener(name, (ev) => {
      rec.events.push({
        name,
        seq: ++rec.seq,
        direction:
          ev && typeof (/** @type {any} */ (ev).direction) === "string"
            ? /** @type {any} */ (ev).direction
            : null,
      });
    });
  }
};

test.beforeEach(async ({ page }) => {
  await page.addInitScript(HARNESS_INIT);
});

// ---------------------------------------------------------------------------
// Event-keyed wait helpers (no bare timeouts, no networkidle).
// ---------------------------------------------------------------------------

/** Current lifecycle sequence counter — capture BEFORE triggering a navigation. */
async function seqNow(page) {
  return page.evaluate(() => /** @type {any} */ (window).__zfb?.seq ?? 0);
}

/** Wait until a lifecycle event `name` has been recorded with seq > `after`. */
async function waitForZfbEvent(page, name, after, timeout = 8000) {
  await page.waitForFunction(
    ({ name, after }) =>
      /** @type {any} */ (window.__zfb?.events ?? []).some((e) => e.name === name && e.seq > after),
    { name, after },
    { timeout },
  );
}

/**
 * Wait until a navigation is fully finished AND quiescent — see
 * router.chromium.spec.mjs's `waitForNavDone` for the full rationale (the
 * `data-zfb-transition` absence check keeps the next step from starting
 * mid-animation, one of the 5 deflaking root causes).
 */
async function waitForNavDone(page, after, timeout = 8000) {
  await waitForZfbEvent(page, "zfb:page-load", after, timeout);
  await page.waitForFunction(
    () => !document.documentElement.hasAttribute("data-zfb-transition"),
    undefined,
    { timeout },
  );
}

/** Wait for the initial full-page load's `zfb:page-load` (router booted). */
async function waitForInitialLoad(page) {
  await page.waitForFunction(() =>
    /** @type {any} */ (window.__zfb?.events ?? []).some((e) => e.name === "zfb:page-load"),
  );
}

/** Names (in seq order) of lifecycle events recorded with seq > `after`. */
async function eventNamesSince(page, after) {
  return page.evaluate((after) => {
    const rec = /** @type {any} */ (window).__zfb;
    return rec.events.filter((e) => e.seq > after).map((e) => e.name);
  }, after);
}

/** Direction of the last `name` event recorded with seq > `after` (or null). */
async function lastDirectionSince(page, name, after) {
  return page.evaluate(
    ({ name, after }) => {
      const rec = /** @type {any} */ (window).__zfb;
      const evs = rec.events.filter((e) => e.name === name && e.seq > after);
      return evs.length ? evs[evs.length - 1].direction : null;
    },
    { name, after },
  );
}

// ===========================================================================
// Spec 1 — raw pushState modal + Back takes the same-page traverse fast path:
// no lifecycle event, no reload, live DOM/JS state preserved. (#1374 / #1376)
// ===========================================================================
test("raw pushState modal + Back takes the traverse fast path (no lifecycle event, no reload, state preserved)", async ({
  page,
}) => {
  await page.goto("/traverse-modal.html");
  await waitForInitialLoad(page);

  const docId = await page.evaluate(() => /** @type {any} */ (window).__docId);

  // Open the modal: a raw (non-router) pushState with a non-null state object.
  await page.click("#open-modal");
  await page.waitForFunction(() => location.hash === "#modal");
  await expect(page.locator("#counter")).toHaveText("1");

  const s = await seqNow(page);
  await page.goBack();
  // Deterministic wait shape (#1378): there is no zfb:* event to await on the
  // fast path, so wait on the one piece of router-owned/user-visible state
  // that MUST change — the hash clearing back to "".
  await page.waitForFunction(() => location.hash === "");

  // No lifecycle event fired for this Back at all: the fast path returns via
  // moveToLocation() before doPreparation() (which would dispatch
  // zfb:before-preparation) ever runs.
  expect(await eventNamesSince(page, s)).toEqual([]);
  // No full reload: same JS context, same __docId.
  expect(await page.evaluate(() => /** @type {any} */ (window).__docId)).toBe(docId);
  // No body swap either (a swap would re-execute the page's <script> and reset
  // the counter to "0") — the counter marker proves the live DOM/JS survived.
  await expect(page.locator("#counter")).toHaveText("1");
});

// ===========================================================================
// Spec 2 — Forward-reopen after the fast-path Back: same fast path, same
// guarantees, hash restored.
// ===========================================================================
test("Forward after the fast-path Back reopens the modal via the fast path too (no lifecycle event, no reload, state preserved)", async ({
  page,
}) => {
  await page.goto("/traverse-modal.html");
  await waitForInitialLoad(page);
  const docId = await page.evaluate(() => /** @type {any} */ (window).__docId);

  await page.click("#open-modal");
  await page.waitForFunction(() => location.hash === "#modal");

  let s = await seqNow(page);
  await page.goBack();
  await page.waitForFunction(() => location.hash === "");
  expect(await eventNamesSince(page, s)).toEqual([]);

  s = await seqNow(page);
  await page.goForward();
  await page.waitForFunction(() => location.hash === "#modal");

  expect(await eventNamesSince(page, s)).toEqual([]);
  expect(await page.evaluate(() => /** @type {any} */ (window).__docId)).toBe(docId);
  await expect(page.locator("#counter")).toHaveText("1");
});

// ===========================================================================
// Spec 3 — the zfb-traverse-refetch opt-out meta forces the FULL lifecycle
// back on for the identical Back gesture: opt-out respected. (#1376)
// ===========================================================================
test("the traverseRefetch opt-out meta forces the full lifecycle on Back (opt-out respected)", async ({
  page,
}) => {
  await page.goto("/traverse-modal-optout.html");
  await waitForInitialLoad(page);
  const docId = await page.evaluate(() => /** @type {any} */ (window).__docId);

  await page.click("#open-modal");
  await page.waitForFunction(() => location.hash === "#modal");

  const s = await seqNow(page);
  await page.goBack();
  // Opted out: this Back falls through to the normal fetch + swap pipeline, so
  // (unlike specs 1-2) there IS a zfb:before-preparation to await.
  await waitForZfbEvent(page, "zfb:before-preparation", s);
  await waitForNavDone(page, s);

  expect(await page.evaluate(() => location.hash)).toBe("");
  // Still a client-side swap, not a full browser reload: same JS context.
  expect(await page.evaluate(() => /** @type {any} */ (window).__docId)).toBe(docId);
});

// ===========================================================================
// Spec 4 — syncHistoryEntry()-driven pathname dialog: Back is a cross-page
// traverse (different pathname), so it is a NORMAL soft navigation — full
// lifecycle fires, correct direction, no stuck transition overlay, and
// history.state.index stays finite. (#1377)
// ===========================================================================
test("syncHistoryEntry pathname dialog: Back triggers a normal soft navigation with the correct direction", async ({
  page,
}) => {
  await page.goto("/sync-dialog.html");
  await waitForInitialLoad(page);

  const indexBefore = await page.evaluate(() => /** @type {any} */ (history.state)?.index);
  expect(Number.isFinite(indexBefore)).toBe(true);

  const s0 = await seqNow(page);
  await page.click("#open-dialog");
  await page.waitForFunction(() => location.pathname === "/photos/photo-1/");
  // syncHistoryEntry() is side-effect free: no lifecycle event, no DOM/scroll
  // change, just a router-managed history entry (#1377 contract).
  expect(await eventNamesSince(page, s0)).toEqual([]);
  const indexAfterPush = await page.evaluate(() => /** @type {any} */ (history.state)?.index);
  expect(indexAfterPush).toBe(indexBefore + 1);

  const s = await seqNow(page);
  await page.goBack();
  // The pathname changed (/photos/photo-1/ -> the dialog's own page), so
  // samePage() is false and this Back is a REAL cross-page traverse — unlike
  // specs 1-3, the full lifecycle fires and is awaited the normal way.
  await waitForNavDone(page, s);

  // Correct direction reported on zfb:before-swap.
  expect(await lastDirectionSince(page, "zfb:before-swap", s)).toBe("back");
  // Landed back on the dialog's own page, not stuck on the virtual photo URL.
  expect(new URL(page.url()).pathname).not.toBe("/photos/photo-1/");
  // No overlay anomaly: waitForNavDone already asserts data-zfb-transition is
  // gone; the page's own DOM is live and interactive again.
  await expect(page.locator("#open-dialog")).toBeVisible();
  // history.state.index is finite (a real, monotonic entry) — not NaN/
  // undefined, which a raw-pushState desync would have produced.
  const indexAfterBack = await page.evaluate(() => /** @type {any} */ (history.state)?.index);
  expect(Number.isFinite(indexAfterBack)).toBe(true);
});

// ===========================================================================
// Spec 5 — syncHistoryEntry same-pathname (hash) dialog: Forward-reopen after
// a fast-path Back preserves scroll — NOT reset to (0,0). (#1398)
//
// Unlike spec 4 (a DIFFERENT pathname, full lifecycle), #open-dialog-samepage
// keeps the current pathname and only changes the hash, so samePage() is true
// and Back/Forward takes the traverse fast path — the exact path
// syncHistoryEntry's scroll-stamping fix needs a real-browser proof for.
// Before the fix, syncHistoryEntry stamped the pushed entry's scroll as
// (0,0), so re-entering it via Forward would scrollTo(0,0) and snap the
// underlying page to the top under the reopened modal.
// ===========================================================================
test("syncHistoryEntry same-pathname (hash) dialog: Forward-reopen preserves scroll, not reset to (0,0)", async ({
  page,
}) => {
  await page.goto("/sync-dialog.html");
  await waitForInitialLoad(page);

  // Scroll the underlying page down before opening the dialog.
  await page.evaluate(() => window.scrollTo(0, 600));
  await page.waitForFunction(() => window.scrollY === 600);

  await page.click("#open-dialog-samepage");
  await page.waitForFunction(() => location.hash === "#modal");
  // syncHistoryEntry is side-effect free — scroll is unchanged by the push itself.
  expect(await page.evaluate(() => window.scrollY)).toBe(600);

  // Back: the same-page traverse fast path restores the pre-dialog entry's
  // persisted scroll (600) — already correct before this fix (updateScrollPosition
  // persists the OUTGOING entry's live scroll before the push).
  let s = await seqNow(page);
  await page.goBack();
  await page.waitForFunction(() => location.hash === "");
  expect(await eventNamesSince(page, s)).toEqual([]);
  expect(await page.evaluate(() => window.scrollY)).toBe(600);

  // Forward: reopen the dialog. Before the fix, syncHistoryEntry had stamped
  // THIS entry's scroll as (0,0), so the fast path's scrollTo(historyState.scrollX,
  // historyState.scrollY) would snap the page to the top here. After the fix,
  // the entry carries the CURRENT scroll at push time (600), so Forward
  // preserves it.
  s = await seqNow(page);
  await page.goForward();
  await page.waitForFunction(() => location.hash === "#modal");
  expect(await eventNamesSince(page, s)).toEqual([]);
  expect(await page.evaluate(() => window.scrollY)).toBe(600);
});

// ===========================================================================
// Specs 6-8 — fragment entries across a soft navigation (#4165).
//
// A → same-document fragment link → soft navigation to B → Back must render A
// again, not just restore A#fragment in the address bar. frag-a.html carries
// two links to the same fragment: one the router intercepts (router-managed
// entry) and one it leaves to the browser (data-zfb-reload), which creates a
// stateless entry. Before the fix the router ignored every popstate with a
// null state, so Back to the browser-created entry kept B rendered. Spec 8 is
// the counterpart: Back/Forward among the rendered document's own fragment
// entries stays the browser's job (no lifecycle, no swap, live DOM kept).
// ===========================================================================

const FULL_SWAP = [
  "zfb:before-preparation",
  "zfb:after-preparation",
  "zfb:before-swap",
  "zfb:after-swap",
  "zfb:page-load",
];

/** Collect uncaught page errors and console errors for the whole test. */
function collectErrors(page) {
  const errors = [];
  page.on("console", (message) => {
    if (message.type() === "error") errors.push(message.text());
  });
  page.on("pageerror", (error) => errors.push(error.message));
  return errors;
}

/**
 * Wait until #frag-target sits at its authored scroll margin below the
 * viewport top — the position a fragment navigation settles on.
 */
async function waitForFragmentSettled(page) {
  await page.waitForFunction(() => {
    const target = document.getElementById("frag-target");
    if (!target) return false;
    const margin = parseFloat(getComputedStyle(target).scrollMarginTop);
    return window.scrollY > 0 && Math.abs(target.getBoundingClientRect().top - margin) <= 1;
  });
}

async function expectFragmentPageA(page) {
  const url = new URL(page.url());
  expect(url.pathname).toBe("/frag-a.html");
  expect(url.hash).toBe("#frag-target");
  await expect(page.locator("h1")).toHaveText("Fragment A");
  await expect(page.locator("#a-only")).toHaveCount(1);
  await expect(page.locator("#b-only")).toHaveCount(0);
  await waitForFragmentSettled(page);
}

async function expectFragmentPageB(page) {
  expect(new URL(page.url()).pathname).toBe("/frag-b.html");
  await expect(page.locator("h1")).toHaveText("Fragment B");
  await expect(page.locator("#b-only")).toHaveCount(1);
  await expect(page.locator("#a-only")).toHaveCount(0);
}

for (const variant of [
  { link: "#native-frag-link", entry: "browser-created", state: "null" },
  { link: "#router-frag-link", entry: "router-managed", state: "object" },
]) {
  test(`fragment entry (${variant.entry}) + soft nav to B: Back restores A at the fragment, Forward/Back repeat cleanly`, async ({
    page,
  }) => {
    const errors = collectErrors(page);
    await page.goto("/frag-a.html");
    await waitForInitialLoad(page);
    const docId = await page.evaluate(() => /** @type {any} */ (window).__docId);

    // Same-document fragment navigation on A: no lifecycle event either way.
    let s = await seqNow(page);
    await page.click(variant.link);
    await page.waitForFunction(() => location.hash === "#frag-target");
    await waitForFragmentSettled(page);
    expect(await eventNamesSince(page, s)).toEqual([]);
    // Pins which kind of entry this variant really exercises.
    expect(
      await page.evaluate(() => (history.state === null ? "null" : typeof history.state)),
    ).toBe(variant.state);

    // Soft navigation to B (the link sits in the fixed nav: no scroll first).
    s = await seqNow(page);
    await page.click("#to-frag-b");
    await waitForNavDone(page, s);
    await expectFragmentPageB(page);
    const lengthOnB = await page.evaluate(() => history.length);

    // Back to the A#frag-target entry: A is fetched and swapped back in.
    s = await seqNow(page);
    await page.goBack();
    await waitForNavDone(page, s);
    expect(await eventNamesSince(page, s)).toEqual(FULL_SWAP);
    expect(await lastDirectionSince(page, "zfb:before-swap", s)).toBe("back");
    await expectFragmentPageA(page);

    // Forward to B, then Back again: each traversal swaps exactly once and
    // nothing is left mid-transition (waitForNavDone checks the attribute).
    s = await seqNow(page);
    await page.goForward();
    await waitForNavDone(page, s);
    // The direction of a traversal out of an entry without a router index is
    // not knowable, so only the swap itself is asserted here.
    expect(await eventNamesSince(page, s)).toEqual(FULL_SWAP);
    await expectFragmentPageB(page);

    s = await seqNow(page);
    await page.goBack();
    await waitForNavDone(page, s);
    expect(await eventNamesSince(page, s)).toEqual(FULL_SWAP);
    await expectFragmentPageA(page);

    // No phantom entry: traversals wrote nothing, and one more Back lands on
    // A's original entry — the rendered document, so no lifecycle at all.
    expect(await page.evaluate(() => history.length)).toBe(lengthOnB);
    s = await seqNow(page);
    await page.goBack();
    await page.waitForFunction(() => location.hash === "");
    expect(new URL(page.url()).pathname).toBe("/frag-a.html");
    expect(await eventNamesSince(page, s)).toEqual([]);
    await expect(page.locator("#a-only")).toHaveCount(1);

    // Soft navigations only: one JS context, no aborted navigation, no errors.
    expect(await page.evaluate(() => /** @type {any} */ (window).__docId)).toBe(docId);
    expect(
      await page.evaluate(() =>
        /** @type {any} */ (window).__zfb.events.filter((e) => e.name === "zfb:navigation-aborted"),
      ),
    ).toEqual([]);
    expect(errors).toEqual([]);
  });
}

test("browser-created fragment entry of the rendered page: Back/Forward stay no-fetch / no-swap (live DOM kept)", async ({
  page,
}) => {
  const errors = collectErrors(page);
  await page.goto("/frag-a.html");
  await waitForInitialLoad(page);
  const docId = await page.evaluate(() => /** @type {any} */ (window).__docId);
  // Live DOM marker a body swap would discard.
  await page.evaluate(() => {
    /** @type {any} */ (document.getElementById("a-only")).dataset.live = "kept";
  });

  const s = await seqNow(page);
  await page.click("#native-frag-link");
  await page.waitForFunction(() => location.hash === "#frag-target");
  await waitForFragmentSettled(page);
  expect(await page.evaluate(() => history.state)).toBeNull();

  await page.goBack();
  await page.waitForFunction(() => location.hash === "");
  await page.goForward();
  await page.waitForFunction(() => location.hash === "#frag-target");

  expect(await eventNamesSince(page, s)).toEqual([]);
  expect(new URL(page.url()).pathname).toBe("/frag-a.html");
  await expect(page.locator("#a-only")).toHaveAttribute("data-live", "kept");
  expect(await page.evaluate(() => /** @type {any} */ (window).__docId)).toBe(docId);
  expect(errors).toEqual([]);
});

// ===========================================================================
// Specs 9-14 — query-bearing documents and app-owned History (#4179).
//
// /list.html is templated on ?page=, so each query is its own document. A
// null-state entry is router-owned when it names a document other than the
// rendered one: another pathname, or a ?page= query the router itself rendered
// and left. A raw `pushState(null, "", "?…&q=…")` the app wrote stays the
// app's (no lifecycle, live counter kept). syncHistoryEntry() moves the URL,
// never the rendered document, so Back over its alias does not refetch.
// ===========================================================================

async function expectListPage(page, n, hash = "") {
  const url = new URL(page.url());
  expect(url.pathname).toBe("/list.html");
  expect(url.searchParams.get("page")).toBe(String(n));
  expect(url.hash).toBe(hash);
  await expect(page.locator("#page")).toHaveText(String(n));
}

/** Click the browser-handled #item link and wait for its null-state entry. */
async function nativeItemEntry(page) {
  const s = await seqNow(page);
  await page.click("#native-item-link");
  await page.waitForFunction(() => location.hash === "#item");
  expect(await page.evaluate(() => history.state)).toBeNull();
  expect(await eventNamesSince(page, s)).toEqual([]);
}

async function softNavTo(page, link) {
  const s = await seqNow(page);
  await page.click(link);
  await waitForNavDone(page, s);
}

/** Traverse with `go` and expect exactly one full swap. */
async function traverseWithSwap(page, go) {
  const s = await seqNow(page);
  await go();
  await waitForNavDone(page, s);
  expect(await eventNamesSince(page, s)).toEqual(FULL_SWAP);
  return s;
}

/** Traverse with `go` to `href` and expect no lifecycle event at all. */
async function traverseWithoutSwap(page, go, href) {
  const s = await seqNow(page);
  await go();
  await page.waitForFunction((href) => location.href === href, href);
  expect(await eventNamesSince(page, s)).toEqual([]);
}

const listUrl = (page, query) => new URL(`/list.html${query}`, page.url()).href;

test("query nav → fragment entry → other query: Back/Forward/Back swap the right ?page document each time", async ({
  page,
}) => {
  const errors = collectErrors(page);
  await page.goto("/list.html?page=1");
  await waitForInitialLoad(page);
  const docId = await page.evaluate(() => /** @type {any} */ (window).__docId);

  await nativeItemEntry(page);
  await softNavTo(page, "#to-page-2");
  await expectListPage(page, 2);

  let s = await traverseWithSwap(page, () => page.goBack());
  expect(await lastDirectionSince(page, "zfb:before-swap", s)).toBe("back");
  await expectListPage(page, 1, "#item");

  await traverseWithSwap(page, () => page.goForward());
  await expectListPage(page, 2);

  await traverseWithSwap(page, () => page.goBack());
  await expectListPage(page, 1, "#item");

  expect(await page.evaluate(() => /** @type {any} */ (window).__docId)).toBe(docId);
  expect(errors).toEqual([]);
});

test("raw History filter pushes stay app-owned: Back/Forward fire no lifecycle and keep the live counter", async ({
  page,
}) => {
  const errors = collectErrors(page);
  await page.goto("/list.html?page=1");
  await waitForInitialLoad(page);
  await page.click("#bump");
  await expect(page.locator("#counter")).toHaveText("1");

  await page.click("#filter-a");
  await page.waitForFunction(() => new URL(location.href).searchParams.get("q") === "a");
  await page.click("#filter-b");
  await page.waitForFunction(() => new URL(location.href).searchParams.get("q") === "b");

  await traverseWithoutSwap(page, () => page.goBack(), listUrl(page, "?page=1&q=a"));
  await traverseWithoutSwap(page, () => page.goBack(), listUrl(page, "?page=1"));
  await traverseWithoutSwap(page, () => page.goForward(), listUrl(page, "?page=1&q=a"));
  await traverseWithoutSwap(page, () => page.goForward(), listUrl(page, "?page=1&q=b"));
  await expect(page.locator("#counter")).toHaveText("1");
  await expect(page.locator("#page")).toHaveText("1");
  expect(errors).toEqual([]);
});

test("fragment-only traversal on a query page stays the browser's job (no swap, counter kept)", async ({
  page,
}) => {
  const errors = collectErrors(page);
  await page.goto("/list.html?page=2");
  await waitForInitialLoad(page);
  await page.click("#bump");
  await nativeItemEntry(page);

  await traverseWithoutSwap(page, () => page.goBack(), listUrl(page, "?page=2"));
  await traverseWithoutSwap(page, () => page.goForward(), listUrl(page, "?page=2#item"));
  await expect(page.locator("#counter")).toHaveText("1");
  expect(errors).toEqual([]);
});

test("raw History filter on a router-swapped query page stays app-owned", async ({ page }) => {
  const errors = collectErrors(page);
  await page.goto("/list.html?page=1");
  await waitForInitialLoad(page);
  await softNavTo(page, "#to-page-2");
  await expectListPage(page, 2);
  await page.click("#bump");

  await page.click("#filter-a");
  await page.waitForFunction(() => new URL(location.href).searchParams.get("q") === "a");
  await traverseWithoutSwap(page, () => page.goBack(), listUrl(page, "?page=2"));
  await traverseWithoutSwap(page, () => page.goForward(), listUrl(page, "?page=2&q=a"));
  await expect(page.locator("#counter")).toHaveText("1");
  await expect(page.locator("#page")).toHaveText("2");
  expect(errors).toEqual([]);
});

test("syncHistoryEntry alias over a browser-created fragment entry: Back keeps the live page (no refetch)", async ({
  page,
}) => {
  const errors = collectErrors(page);
  await page.goto("/sync-dialog.html");
  await waitForInitialLoad(page);
  await page.evaluate(() => {
    /** @type {any} */ (document.querySelector("main")).dataset.live = "kept";
  });

  let s = await seqNow(page);
  await page.click("#native-frag-link");
  await page.waitForFunction(() => location.hash === "#gallery-top");
  expect(await page.evaluate(() => history.state)).toBeNull();
  await page.click("#open-dialog");
  await page.waitForFunction(() => location.pathname === "/photos/photo-1/");
  expect(await eventNamesSince(page, s)).toEqual([]);

  // Back to the fragment entry, then to the page's own router entry: both
  // name the document still in the DOM.
  const base = new URL("/sync-dialog.html", page.url()).href;
  await traverseWithoutSwap(page, () => page.goBack(), `${base}#gallery-top`);
  await traverseWithoutSwap(page, () => page.goBack(), base);
  await expect(page.locator("main")).toHaveAttribute("data-live", "kept");
  expect(errors).toEqual([]);
});

test("three documents ?page=1#item → ?page=2#item → ?page=3: repeated Back/Forward restore each router-rendered page", async ({
  page,
}) => {
  const errors = collectErrors(page);
  await page.goto("/list.html?page=1");
  await waitForInitialLoad(page);
  await nativeItemEntry(page);
  await softNavTo(page, "#to-page-2");
  await nativeItemEntry(page);
  await softNavTo(page, "#to-page-3");
  await expectListPage(page, 3);

  for (let round = 0; round < 2; round++) {
    await traverseWithSwap(page, () => page.goBack());
    await expectListPage(page, 2, "#item");
    await traverseWithoutSwap(page, () => page.goBack(), listUrl(page, "?page=2"));
    await traverseWithSwap(page, () => page.goBack());
    await expectListPage(page, 1, "#item");

    await traverseWithSwap(page, () => page.goForward());
    await expectListPage(page, 2);
    await traverseWithoutSwap(page, () => page.goForward(), listUrl(page, "?page=2#item"));
    await traverseWithSwap(page, () => page.goForward());
    await expectListPage(page, 3);
  }
  expect(errors).toEqual([]);
});

// #5387: Back has already moved the URL when preparation fails. Assigning that
// same fragment can fire another popstate in B instead of loading A.
for (const failure of ["missing router", "prevented preparation", "failed fetch"]) {
  // Only a declared deployment may share entries. Scriptless hard responses
  // require a native boundary on departure, before a Back can need recovery.
  const declaration =
    failure === "missing router" ? "absent" : failure === "failed fetch" ? "duplicate" : "false";
  const variants = [
    { hash: "#frag-target", plain: false, native: false },
    { hash: "", plain: false, native: false },
    { hash: "#frag-target", plain: true, native: true },
    { hash: "#frag-target", plain: true, native: false },
    { hash: "", plain: true, native: false },
  ];
  for (const { hash, plain, native } of variants) {
    const variant = native
      ? " (routerless, null state)"
      : plain
        ? " (routerless, custom state)"
        : "";
    const journey = plain ? `native B (declaration ${declaration})` : `soft B (${failure})`;
    test(`#5387 Back to A${hash} after ${journey} loads one document and keeps Forward${variant}`, async ({
      page,
    }) => {
      const path = "/frag-a.html";
      await page.goto(native ? path : path + hash);
      await waitForInitialLoad(page);
      if (native) {
        await page.click("#native-frag-link");
        await page.waitForFunction(() => location.hash === "#frag-target");
        expect(await page.evaluate(() => history.state)).toBeNull();
      }
      if (hash) await waitForFragmentSettled(page);
      if (!native) {
        await page.evaluate(() =>
          history.replaceState({ ...history.state, app: { draft: 42 } }, ""),
        );
      }
      if (plain) {
        await page.evaluate((mode) => {
          const marker = document.head.querySelector('meta[name="zfb-traversal-recovery"]');
          if (!marker) throw new Error("missing fixture declaration");
          if (mode === "absent") marker.remove();
          else if (mode === "duplicate") marker.after(marker.cloneNode(true));
          else marker.setAttribute("content", "false");
        }, declaration);
      }
      const aState = await page.evaluate(() => history.state);
      const a = page.url();
      const original = await page.evaluate(() => /** @type {any} */ (window).__docId);
      const beforeLength = await page.evaluate(() => history.length);
      const outbound = [];
      page.on("request", (request) => {
        if (new URL(request.url()).pathname === "/frag-b.html")
          outbound.push(request.resourceType());
      });
      if (plain) await page.click("#to-frag-b");
      else await softNavTo(page, "#to-frag-b");
      await expectFragmentPageB(page);
      await expect(page).toHaveTitle("Fragment B");
      expect(outbound).toEqual([plain ? "document" : "fetch"]);
      const bId = await page.evaluate(() => /** @type {any} */ (window).__docId);
      expect(bId === original).toBe(!plain);
      const bState = await page.evaluate(() => history.state);
      const b = page.url();
      const length = await page.evaluate(() => history.length);

      expect(length).toBe(beforeLength + 1);
      // Bound the unfixed loop even when preparation never reaches fetch.
      // Flag a second popstate in this document so the test fails immediately.
      await page.evaluate((prevent) => {
        let traversed = false;
        window.addEventListener(
          "popstate",
          (event) => {
            if (traversed) {
              event.stopImmediatePropagation();
              document.documentElement.dataset.loop = "true";
            }
            traversed = true;
          },
          { capture: true },
        );
        document.addEventListener("zfb:before-preparation", (event) => {
          sessionStorage.setItem("back-preparation", /** @type {any} */ (event).navigationType);
          if (prevent) event.preventDefault();
        });
      }, failure === "prevented preparation");

      const requests = [];
      let repeat = false;
      await page.route(
        (url) => url.pathname === path,
        async (route) => {
          const type = route.request().resourceType();
          requests.push(type);
          if (requests.length > 2 || (!repeat && type === "fetch" && failure === "failed fetch")) {
            return route.abort();
          }
          if (!plain && (repeat || type === "document" || failure !== "missing router"))
            return route.continue();
          const response = await route.fetch();
          const body = (await response.text())
            .replace(/<meta name="zfb-traversal-recovery"[^>]*>/, "")
            .replace(/<meta name="zfb-view-transitions-enabled"[^>]*>/, "")
            .replace(/<script type="module">[\s\S]*?<\/script>/, "");
          return route.fulfill({ response, body });
        },
      );

      await page.goBack({ waitUntil: "commit" });
      await page.waitForFunction(
        (id) =>
          document.documentElement.dataset.loop ||
          (/** @type {any} */ (window).__docId !== id &&
            document.readyState === "complete" &&
            document.querySelector("#a-only")),
        bId,
      );
      expect(await page.evaluate(() => document.documentElement.dataset.loop)).toBeUndefined();
      await expect(page).toHaveURL(a);
      await expect(page.locator("h1")).toHaveText("Fragment A");
      if (plain) {
        await expect(page.locator('meta[name="zfb-view-transitions-enabled"]')).toHaveCount(0);
        const state = await page.evaluate(() => history.state);
        if (native) expect(state).toBeNull();
        else expect(state).toMatchObject({ index: aState.index, app: { draft: 42 } });
      }
      await expect(page).toHaveTitle("Fragment A");
      await expect(page.locator("#a-only")).toBeVisible();
      await expect(page.locator("#b-only")).toHaveCount(0);
      expect(await page.evaluate(() => sessionStorage.getItem("back-preparation"))).toBe(
        plain ? null : "traverse",
      );
      expect(await page.evaluate(() => /** @type {any} */ (window).__docId)).not.toBe(original);
      expect(await page.evaluate(() => history.length)).toBe(length);
      expect(requests).toEqual(
        plain || failure === "prevented preparation" ? ["document"] : ["fetch", "document"],
      );
      if (hash) await waitForFragmentSettled(page);
      if (!plain) {
        await expect(
          page.locator('meta[name="zfb-traversal-recovery"][content="guaranteed"]'),
        ).toHaveCount(1);
        expect(await page.evaluate(() => history.state)).toMatchObject({
          index: aState.index,
          app: { draft: 42 },
        });
      }
      expect(
        await page.evaluate(
          () =>
            document.activeElement === document.body &&
            document.documentElement.scrollWidth <= innerWidth,
        ),
      ).toBe(true);
      if (hash) {
        const geometry = await page.evaluate(() => {
          const target = document.querySelector("#frag-target");
          const nav = document.querySelector("nav");
          if (!target || !nav) throw new Error("missing fragment or navigation");
          return {
            margin: parseFloat(getComputedStyle(target).scrollMarginTop),
            clear: target.getBoundingClientRect().top >= nav.getBoundingClientRect().bottom,
            position: getComputedStyle(nav).position,
          };
        });
        expect(geometry).toEqual({ margin: 96, clear: true, position: "fixed" });
      } else expect(await page.evaluate(() => scrollY)).toBe(0);
      const recovered = await page.evaluate(() => /** @type {any} */ (window).__docId);
      await page.goForward({ waitUntil: "commit" });
      await expect(page).toHaveURL(b);
      await expect(page).toHaveTitle("Fragment B");
      await expectFragmentPageB(page);
      await expect(page.locator("#b-only")).toBeVisible();
      expect(await page.evaluate(() => history.state.index)).toBe(bState.index);
      await page.waitForFunction(
        () => scrollY === 0 && document.documentElement.scrollWidth <= innerWidth,
      );
      if (plain) {
        expect(await page.evaluate(() => /** @type {any} */ (window).__docId)).not.toBe(recovered);
      }
      expect(await page.evaluate(() => document.activeElement === document.body)).toBe(true);
      // A second Back must retain the destination and its payload. Let the
      // guaranteed journey use a successful fetch on this pass.
      repeat = true;

      requests.length = 0;
      await page.goBack({ waitUntil: "commit" });
      await expect(page).toHaveURL(a);
      await expect(page).toHaveTitle("Fragment A");
      await expect(page.locator("h1")).toHaveText("Fragment A");
      await expect(page.locator("#a-only")).toBeVisible();
      await expect(page.locator("#b-only")).toHaveCount(0);
      const state = await page.evaluate(() => history.state);
      if (native) expect(state).toBeNull();
      else expect(state).toMatchObject({ index: aState.index, app: { draft: 42 } });
      if (hash) await waitForFragmentSettled(page);
      expect(requests).toEqual([plain ? "document" : "fetch"]);
      expect(await page.evaluate(() => history.length)).toBe(length);
    });
  }
}

test("#5387 a navigation started by the abort listener wins over prevented Back", async ({
  page,
}) => {
  await page.goto("/frag-a.html#frag-target");
  await waitForInitialLoad(page);
  await waitForFragmentSettled(page);
  const original = await page.evaluate(() => /** @type {any} */ (window).__docId);
  await softNavTo(page, "#to-frag-b");
  await expectFragmentPageB(page);
  const before = await seqNow(page);
  const requests = [];
  page.on("request", (request) => {
    if (request.isNavigationRequest() || new URL(request.url()).pathname === "/frag-a.html") {
      requests.push(request.url());
    }
  });
  await page.evaluate(async () => {
    const { navigate } = await import("/dist/client-router/router.js");
    document.addEventListener("zfb:before-preparation", (event) => event.preventDefault(), {
      once: true,
    });
    document.addEventListener(
      "zfb:navigation-aborted",
      () => {
        void navigate("/list.html?page=2");
      },
      { once: true },
    );
  });
  await page.goBack({ waitUntil: "commit" });
  await waitForNavDone(page, before);
  await expectListPage(page, 2);
  await expect(page).toHaveTitle("List page 2");
  await expect(page.locator("#page")).toBeVisible();
  expect(await page.evaluate(() => /** @type {any} */ (window).__docId)).toBe(original);
  expect(await eventNamesSince(page, before)).toEqual([
    "zfb:before-preparation",
    "zfb:navigation-aborted",
    ...FULL_SWAP,
  ]);
  expect(requests).toEqual([]);
});

test("#5387 a native POST started by the abort listener wins over prevented Back", async ({
  page,
}) => {
  await page.goto("/frag-a.html#frag-target");
  await waitForInitialLoad(page);
  await waitForFragmentSettled(page);
  const initial = await page.evaluate(() => /** @type {any} */ (window).__docId);
  await softNavTo(page, "#to-frag-b");
  await expectFragmentPageB(page);
  expect(await page.evaluate(() => /** @type {any} */ (window).__docId)).toBe(initial);
  const requests = [];
  await page.route(
    (url) => ["/frag-a.html", "/search-results.html"].includes(url.pathname),
    (route) => {
      const request = route.request();
      requests.push([
        request.resourceType(),
        request.method(),
        new URL(request.url()).pathname,
        request.postData(),
      ]);
      if (requests.length > 1 || request.method() !== "POST") return route.abort();
      return route.continue();
    },
  );
  await page.evaluate(() => {
    const form = document.createElement("form");
    form.action = "/search-results.html";
    form.method = "post";
    form.setAttribute("data-zfb-reload", "");
    const input = document.createElement("input");
    input.name = "note";
    input.value = "once";
    form.append(input);
    document.body.append(form);
    document.addEventListener("zfb:before-preparation", (event) => event.preventDefault(), {
      once: true,
    });
    document.addEventListener("zfb:navigation-aborted", () => form.requestSubmit(), { once: true });
  });
  await page.goBack({ waitUntil: "commit" });
  await expect(page).toHaveURL(/\/search-results\.html$/);
  await expect(page).toHaveTitle(/Search Results/i);
  await expect(page.locator("h1")).toHaveText(/Search Results/i);
  expect(await page.evaluate(() => /** @type {any} */ (window).__docId)).not.toBe(initial);
  expect(requests).toEqual([["document", "POST", "/search-results.html", "note=once"]]);
});

// The source and parsed response must participate through preparation. The
// native before-swap event observes an already committed URL and active VT.
for (const phase of ["loader", "before-swap"]) {
  test(`#5387 recovery declaration removed during ${phase} leaves one usable entry`, async ({
    page,
  }) => {
    await page.goto("/frag-b.html");
    await waitForInitialLoad(page);
    const original = await page.evaluate(() => /** @type {any} */ (window).__docId);
    const length = await page.evaluate(() => history.length);
    const seq = await seqNow(page);
    const requests = [];
    await page.route(
      (url) => url.pathname === "/frag-a.html",
      (route) => {
        requests.push(route.request().resourceType());
        return requests.length > 2 ? route.abort() : route.continue();
      },
    );
    await page.evaluate((phase) => {
      const link = document.getElementById("to-frag-a");
      if (!link || !document.startViewTransition)
        throw new Error("requires native View Transitions and fragment fixture");
      link.setAttribute("href", "/frag-a.html#frag-target");
      const removeDeclaration = (/** @type {Document} */ doc) => {
        const marker = doc.head.querySelector('meta[name="zfb-traversal-recovery"]');
        if (!marker) throw new Error("expected recovery declaration");
        marker.remove();
        sessionStorage.setItem("decision-path", location.pathname);
      };
      if (phase === "loader") {
        document.addEventListener(
          "zfb:before-preparation",
          (event) => {
            const prep = /** @type {any} */ (event);
            const load = prep.loader;
            prep.loader = async () => {
              await load();
              removeDeclaration(prep.newDocument);
            };
          },
          { once: true },
        );
      } else {
        document.addEventListener(
          "zfb:before-swap",
          (event) => {
            if (event.cancelable || !(/** @type {any} */ (event).viewTransition))
              throw new Error("unexpected swap event");
            removeDeclaration(/** @type {any} */ (event).newDocument);
          },
          { once: true },
        );
      }
    }, phase);
    await page.click("#to-frag-a");
    if (phase === "loader") {
      await page.waitForFunction((id) => /** @type {any} */ (window).__docId !== id, original);
      await waitForInitialLoad(page);
    } else {
      await waitForNavDone(page, seq);
      expect(await eventNamesSince(page, seq)).toEqual(FULL_SWAP);
      expect(await page.evaluate(() => /** @type {any} */ (window).__docId)).toBe(original);
    }
    await expectFragmentPageA(page);
    await expect(page).toHaveTitle("Fragment A");
    expect(await page.evaluate(() => sessionStorage.getItem("decision-path"))).toBe(
      phase === "loader" ? "/frag-b.html" : "/frag-a.html",
    );
    expect(requests).toEqual(phase === "loader" ? ["fetch", "document"] : ["fetch"]);
    expect(await page.evaluate(() => history.length)).toBe(length + 1);
    if (phase === "before-swap") {
      const outbound = [];
      page.on("request", (request) => {
        if (new URL(request.url()).pathname === "/frag-b.html")
          outbound.push(request.resourceType());
      });
      await page.click("#to-frag-b");
      await expectFragmentPageB(page);
      await expect(page).toHaveTitle("Fragment B");
      expect(await page.evaluate(() => /** @type {any} */ (window).__docId)).not.toBe(original);
      expect(outbound).toEqual(["document"]);
      expect(await page.evaluate(() => history.length)).toBe(length + 2);
    }
  });
}

// A non-cancelable swap listener can invalidate the incoming Document after
// the browser accepted its URL. A fragment replacement alone can keep B alive.
for (const change of ["replacement", "router removal", "retarget"]) {
  test(`#5387 late ${change} loads the final fragment in the early entry`, async ({ page }) => {
    const errors = collectErrors(page);
    await page.goto("/frag-b.html");
    await waitForInitialLoad(page);
    const initial = await page.evaluate(() => ({
      id: /** @type {any} */ (window).__docId,
      index: history.state.index,
      length: history.length,
    }));
    const requests = [];
    await page.route(
      (url) => url.pathname === "/frag-a.html",
      (route) => {
        requests.push(route.request().resourceType());
        return requests.length > 2 ? route.abort() : route.continue();
      },
    );
    const start = change === "retarget" ? "#part" : "#frag-target";
    await page.evaluate(
      async ({ change, start }) => {
        const { navigate } = await import("/dist/client-router/router.js");
        const link = document.getElementById("to-frag-a");
        if (!link || !document.startViewTransition) throw new Error("requires native VT");
        link.addEventListener(
          "click",
          (event) => {
            event.preventDefault();
            void navigate("/frag-a.html" + start, { state: { app: { draft: 42 } } });
          },
          { once: true },
        );
        window.addEventListener(
          "popstate",
          (event) => {
            // No traversal should occur in B during this handoff.
            event.stopImmediatePropagation();
            sessionStorage.setItem("unexpected-pop", "true");
          },
          { capture: true },
        );
        document.addEventListener(
          "zfb:before-swap",
          (event) => {
            const swap = /** @type {any} */ (event);
            if (event.cancelable || !swap.viewTransition) throw new Error("expected active VT");
            sessionStorage.setItem(
              "early",
              JSON.stringify({
                path: location.pathname + location.hash,
                title: document.title,
                state: history.state,
              }),
            );
            if (change === "replacement") {
              swap.newDocument = document.implementation.createHTMLDocument("unapproved");
            } else if (change === "router removal") {
              swap.newDocument.head
                .querySelector('meta[name="zfb-view-transitions-enabled"]')
                .remove();
            } else {
              swap.newDocument.head.querySelector('meta[name="zfb-traversal-recovery"]').remove();
              swap.to = new URL("#frag-target", swap.to);
            }
          },
          { once: true },
        );
        document.addEventListener("zfb:navigation-aborted", () => {
          sessionStorage.setItem("aborts", String(Number(sessionStorage.getItem("aborts")) + 1));
        });
      },
      { change, start },
    );
    await page.click("#to-frag-a");
    await page.waitForFunction(
      (id) =>
        sessionStorage.getItem("unexpected-pop") ||
        (/** @type {any} */ (window).__docId !== id && document.readyState === "complete"),
      initial.id,
    );
    expect(await page.evaluate(() => sessionStorage.getItem("unexpected-pop"))).toBeNull();
    await waitForInitialLoad(page);
    expect(await page.evaluate(() => /** @type {any} */ (window).__docId)).not.toBe(initial.id);
    expect(await page.evaluate(() => sessionStorage.getItem("aborts"))).toBe("1");
    expect(
      await page.evaluate(() => JSON.parse(sessionStorage.getItem("early") ?? "null")),
    ).toEqual({
      path: "/frag-a.html" + start,
      title: "Fragment B",
      state: { index: initial.index + 1, scrollX: 0, scrollY: 0, app: { draft: 42 } },
    });
    await expectFragmentPageA(page);
    await expect(page).toHaveTitle("Fragment A");
    expect(requests).toEqual(["fetch", "document"]);
    expect(await page.evaluate(() => history.length)).toBe(initial.length + 1);
    expect(await page.evaluate(() => history.state)).toMatchObject({
      index: initial.index + 1,
      app: { draft: 42 },
    });
    expect(
      await page.evaluate(
        () =>
          document.activeElement === document.body &&
          document.documentElement.scrollWidth <= innerWidth,
      ),
    ).toBe(true);
    requests.length = 0;
    await page.goBack({ waitUntil: "commit" });
    await expect(page).toHaveTitle("Fragment B");
    await expectFragmentPageB(page);
    expect(await page.evaluate(() => history.state.index)).toBe(initial.index);
    await page.goForward({ waitUntil: "commit" });
    await expect(page).toHaveTitle("Fragment A");
    await expectFragmentPageA(page);
    expect(await page.evaluate(() => history.length)).toBe(initial.length + 1);
    expect(await page.evaluate(() => history.state)).toMatchObject({
      index: initial.index + 1,
      app: { draft: 42 },
    });
    expect(requests).toEqual(["fetch"]);
    expect(errors).toEqual([]);
  });
}

// Use the real Navigation API: replaceState reuses the key, but installs
// a new ID even when the URL and the classic payload are identical.
for (const mode of [
  "raw push",
  "raw replace",
  "sync push",
  "sync replace",
  "other URL",
  "nested copy",
  "cancel",
]) {
  test(`#5387 correction interrupted by ${mode} retains the right Back entry`, async ({ page }) => {
    const errors = collectErrors(page);
    await page.goto("/frag-b.html");
    await waitForInitialLoad(page);
    const original = await page.evaluate(() => ({
      id: /** @type {any} */ (window).__docId,
      length: history.length,
      index: history.state.index,
    }));
    const requests = [];
    await page.route(
      (url) => ["/frag-a.html", "/frag-b.html"].includes(url.pathname),
      (route) => {
        const req = route.request();
        requests.push([req.resourceType(), new URL(req.url()).pathname]);
        if (req.isNavigationRequest() || requests.length > 4) return route.abort();
        return route.continue();
      },
    );
    const before = await seqNow(page);
    const winner = await page.evaluate(async (mode) => {
      const { navigate, syncHistoryEntry } = await import("/dist/client-router/router.js");
      const api = window.navigation;
      if (!api?.currentEntry || !document.startViewTransition)
        throw new Error("requires Navigation API and VT");
      document.addEventListener(
        "zfb:before-swap",
        (event) => {
          const swap = /** @type {any} */ (event);
          swap.newDocument.head.querySelector('meta[name="zfb-traversal-recovery"]').remove();
          swap.to = new URL("#other", swap.to);
        },
        { once: true },
      );
      let changed = 0;
      let correctionId = "";
      const change = () => {
        if (location.hash !== "#other" || changed) return;
        changed++;
        const entry = api.currentEntry;
        if (!entry) throw new Error("missing corrected entry");
        correctionId = entry.id;
        const state = { ...history.state, app: { winner: mode } };
        if (mode === "sync push" || mode === "sync replace")
          syncHistoryEntry(location.href, { state, replace: mode === "sync replace" });
        else if (mode === "other URL") history.pushState(state, "", "/frag-b.html?winner");
        else if (mode === "raw push") history.pushState(state, "", location.href);
        else if (mode === "nested copy") {
          history.replaceState(history.state, "", location.href);
          history.replaceState(history.state, "", location.href);
          if (api.currentEntry?.key !== entry.key) throw new Error("expected the same key");
        } else history.replaceState(state, "", location.href);
      };
      const cancel = (/** @type {NavigateEvent} */ event) => {
        if (new URL(event.destination.url).hash !== "#other") return;
        changed++;
        event.preventDefault();
        if (!event.defaultPrevented) throw new Error("correction not cancelled");
      };
      if (mode === "cancel") api.addEventListener("navigate", cancel);
      else api.addEventListener("currententrychange", change, mode === "nested copy");
      try {
        await navigate("/frag-a.html#part", { state: { app: { draft: 42 } } });
      } finally {
        api.removeEventListener("navigate", cancel);
        api.removeEventListener("currententrychange", change, mode === "nested copy");
      }
      return {
        changed,
        correctionId,
        id: api.currentEntry.id,
        href: location.href,
        state: history.state,
        length: history.length,
      };
    }, mode);
    await page.waitForFunction(() => !document.documentElement.hasAttribute("data-zfb-transition"));
    expect(winner.changed).toBe(1);
    expect(winner.id).not.toBe(winner.correctionId);
    const cancelled = mode === "cancel";
    const other = mode === "other URL";
    const extra = other || mode.endsWith("push");
    expect(winner.href).toBe(
      new URL(
        other ? "/frag-b.html?winner" : cancelled ? "/frag-a.html#part" : "/frag-a.html#other",
        page.url(),
      ).href,
    );
    expect(winner.length).toBe(original.length + (extra ? 2 : 1));
    expect(winner.state.app).toEqual(
      cancelled || mode === "nested copy" ? { draft: 42 } : { winner: mode },
    );
    expect(await eventNamesSince(page, before)).toEqual([
      "zfb:before-preparation",
      "zfb:after-preparation",
      "zfb:before-swap",
      "zfb:navigation-aborted",
    ]);
    await expect(page).toHaveTitle("Fragment B");
    await expect(page.locator("#b-only")).toBeVisible();
    await expect(page.locator("#a-only")).toHaveCount(0);
    expect(requests).toEqual([["fetch", "/frag-a.html"]]);
    const next = await seqNow(page);
    await page.evaluate(async () => {
      const { navigate } = await import("/dist/client-router/router.js");
      await navigate("/frag-b.html?later");
    });
    await waitForNavDone(page, next);
    expect(await page.evaluate(() => history.length)).toBe(winner.length + (cancelled ? 0 : 1));
    const priorId = await page.evaluate(() => {
      const api = window.navigation;
      return api.entries().find((entry) => entry.index === api.currentEntry.index - 1)?.id;
    });
    if (!cancelled) expect(priorId).toBe(winner.id);
    await traverseWithSwap(page, () => page.goBack());
    await expect(page).toHaveURL(
      cancelled ? new URL("/frag-b.html", page.url()).href : winner.href,
    );
    const pageB = other || cancelled;
    await expect(page).toHaveTitle(pageB ? "Fragment B" : "Fragment A");
    await expect(page.locator("h1")).toHaveText(pageB ? "Fragment B" : "Fragment A");
    await expect(page.locator(pageB ? "#b-only" : "#a-only")).toBeVisible();
    await expect(page.locator(pageB ? "#a-only" : "#b-only")).toHaveCount(0);
    if (cancelled) expect(await page.evaluate(() => history.state.index)).toBe(original.index);
    else expect(await page.evaluate(() => history.state)).toEqual(winner.state);
    expect(
      await page.evaluate(() => document.activeElement === document.body && scrollY === 0),
    ).toBe(true);
    await traverseWithSwap(page, () => page.goForward());
    await expectFragmentPageB(page);
    await expect(page).toHaveURL(/\/frag-b\.html\?later$/);
    expect(await page.evaluate(() => /** @type {any} */ (window).__docId)).toBe(original.id);
    expect(requests).toEqual([
      ["fetch", "/frag-a.html"],
      ["fetch", "/frag-b.html"],
      ["fetch", pageB ? "/frag-b.html" : "/frag-a.html"],
      ["fetch", "/frag-b.html"],
    ]);
    expect(errors).toEqual([]);
  });
}

test("#5387 earlier capture listener's hard winner leaves no phantom Back stop", async ({
  page,
}) => {
  const errors = collectErrors(page);
  await page.goto("/frag-b.html");
  await waitForInitialLoad(page);
  const original = await page.evaluate(() => ({
    id: /** @type {any} */ (window).__docId,
    length: history.length,
  }));
  const requests = [];
  await page.route(
    (url) => ["/frag-a.html", "/search-results.html"].includes(url.pathname),
    (route) => {
      requests.push([route.request().resourceType(), new URL(route.request().url()).pathname]);
      return requests.length > 2 ? route.abort() : route.continue();
    },
  );
  await page.evaluate(async () => {
    const { navigate } = await import("/dist/client-router/router.js");
    const marker = 'meta[name="zfb-traversal-recovery"]';
    document.addEventListener(
      "zfb:before-swap",
      (event) => {
        const swap = /** @type {any} */ (event);
        swap.newDocument.head.querySelector(marker).remove();
        swap.to = new URL("#other", swap.to);
      },
      { once: true },
    );
    const winner = () => {
      if (location.hash !== "#other") return;
      window.navigation.removeEventListener("currententrychange", winner, true);
      document.head.querySelector(marker).remove();
      void navigate("/search-results.html");
    };
    window.navigation.addEventListener("currententrychange", winner, true);
    void navigate("/frag-a.html#part");
  });
  await expect(page).toHaveTitle("Search Results");
  await waitForInitialLoad(page);
  await expect(page.locator("h1")).toHaveText("Search Results");
  expect(await page.evaluate(() => /** @type {any} */ (window).__docId)).not.toBe(original.id);
  expect(await page.evaluate(() => history.length)).toBe(original.length + 1);
  await page.goBack({ waitUntil: "commit" });
  await expect(page).toHaveTitle("Fragment B");
  await expectFragmentPageB(page);
  expect(requests).toEqual([
    ["fetch", "/frag-a.html"],
    ["document", "/search-results.html"],
  ]);
  expect(errors).toEqual([]);
});

for (const mode of ["raw", "sync"]) {
  test(`#5387 ${mode} replacement before swap protects A's scroll and fetches its next fragment`, async ({
    page,
  }) => {
    const errors = collectErrors(page);
    await page.goto("/frag-b.html");
    await waitForInitialLoad(page);
    const requests = [];
    await page.route(
      (url) => url.pathname === "/frag-a.html",
      (route) => {
        requests.push(route.request().resourceType());
        return requests.length > 2 ? route.abort() : route.continue();
      },
    );
    const winner = await page.evaluate(async (mode) => {
      const { navigate, syncHistoryEntry } = await import("/dist/client-router/router.js");
      const base = history.state.index;
      const length = history.length;
      let id;
      document.addEventListener(
        "zfb:before-swap",
        () => {
          if (mode === "sync")
            syncHistoryEntry(location.href, { replace: true, state: { winner: true } });
          else history.replaceState({ ...history.state, winner: true }, "", location.href);
          id = window.navigation.currentEntry.id;
        },
        { once: true },
      );
      await navigate("/frag-a.html#part");
      return { id, length, base, doc: /** @type {any} */ (window).__docId };
    }, mode);
    await page.waitForFunction(() => !document.documentElement.hasAttribute("data-zfb-transition"));
    await expect(page).toHaveTitle("Fragment B");
    await expect(page.locator("#b-only")).toBeVisible();
    expect(winner.id).toBeTruthy();
    await page.evaluate(
      () =>
        new Promise((resolve) => {
          window.addEventListener("scrollend", () => resolve(true), { once: true });
          scrollTo(0, 321);
        }),
    );
    expect(await page.evaluate(() => scrollY)).toBe(321);
    expect(await page.evaluate(() => history.state)).toMatchObject({
      index: winner.base + 1,
      scrollY: 0,
      winner: true,
    });
    const seq = await seqNow(page);
    await page.evaluate(async () => {
      const { navigate } = await import("/dist/client-router/router.js");
      await navigate("/frag-a.html#frag-target");
    });
    await waitForNavDone(page, seq);
    await expectFragmentPageA(page);
    await expect(page).toHaveTitle("Fragment A");
    expect(requests).toEqual(["fetch", "fetch"]);
    expect(await page.evaluate(() => history.length)).toBe(winner.length + 2);
    expect(await page.evaluate(() => history.state.index)).toBe(winner.base + 2);
    expect(await page.evaluate(() => /** @type {any} */ (window).__docId)).toBe(winner.doc);
    await page.goBack();
    await expect(page).toHaveURL(/\/frag-a\.html#part$/);
    await page.waitForFunction(() => scrollY === 0);
    expect(await page.evaluate(() => window.navigation.currentEntry.id)).toBe(winner.id);
    expect(await page.evaluate(() => history.state)).toMatchObject({
      index: winner.base + 1,
      scrollY: 0,
      winner: true,
    });
    await expect(page.locator("#a-only")).toBeVisible();
    expect(errors).toEqual([]);
  });
}
