/// <reference lib="dom" />
/// <reference lib="dom.iterable" />
// Ported from Astro transitions/router.ts (transition orchestration half).
// Source: https://raw.githubusercontent.com/withastro/astro/main/packages/astro/src/transitions/router.ts
// Issue: zudolab/zudo-doc#1516 (W3C1), parent epic zudolab/zudo-doc#1510.
//
// Mechanical renames per W1B §13.5:
//   astro:* event names         → zfb:*
//   data-astro-* attributes     → data-zfb-*
//   astro-view-transitions-*    → zfb-view-transitions-*
//   .astro-route-announcer      → .zfb-route-announcer
//   dataset.astroExec           → dataset.zfbExec
//   dataset.astroHistory        → dataset.zfbHistory
//   dataset.astroRerun          → dataset.zfbRerun
//
// Named-cause deviations:
//   - `internalFetchHeaders` import dropped; replaced with `{}` (W1B §13.5 — zfb adapters
//     do not currently expose a per-fetch internal-headers contract).
//   - `prepareForClientOnlyComponents` dropped entirely (W1B §13.5 / W3C2 — DEV-only
//     iframe trick that compensates for Vite per-component CSS injection on hydrate;
//     not applicable to zfb islands which inject CSS via the bundle).
//   - `import.meta.env.SSR` access uses `(import.meta as any).env?.SSR` (no Vite
//     ambient types in zfb-runtime tsconfig — same workaround used in W3B).
//   - `inBrowser` evaluates to `typeof document !== "undefined"` rather than relying
//     on the SSR flag, because the runtime package serves both server- and client-side
//     code; same observable behavior in browser and on SSR.
//   - `announce()` was a TODO stub at W1B port time; W3C3 implemented it and #1063 gave
//     its 60ms timer explicit lifecycle ownership — see the route-announcer block below.
//
// W3C2 additions (this file):
//   - `navigate()` public entry.
//   - `onPopState`, `onScrollEnd`.
//   - Seeding `currentHistoryIndex` from `history.state`, registering popstate /
//     load / scrollend listeners, and marking already-executed scripts with
//     `dataset["zfbExec"] = ""`. W3C2 did all of this in two bare top-level
//     `if (inBrowser)` blocks; #2436 folded both into `init()` (see the two
//     once-guards there) so evaluating this module has no side effect at all.
//
// W3C1 items deferred to — and since implemented in — W3C3:
//   - `announce()` route-announcer implementation (see the route-announcer block below;
//     timer lifecycle ownership hardened in #1063).
//   - Click + form intercept (see `handleClick` / `handleSubmit` / `init()` below).
//
// zfb-only additions (no Astro upstream — #1076):
//   - `onPageShow` pageshow/bfcache re-sync, registered inside the init block alongside
//     popstate/load/scrollend. Verified against live Astro `main`: neither
//     `transitions/router.ts` nor `ClientRouter.astro` has any pageshow/`persisted`
//     handler, so this is original design, not a port. WebKit serves Back after an SPA
//     route change from the bfcache without re-evaluating this module, desyncing the
//     tracked `currentHistoryIndex` from the live history stack; `onPageShow` re-seeds it
//     (and restores scroll) on a persisted restore — see the `onPageShow` block below.
//   - `derivePopDirection` hardens the popstate forward/back calc against an unchanged or
//     missing/NaN `state.index` that a bfcache restore can leave behind (#1076).
//   - `onPopState` restores the page for a stateless (browser-created) entry whose
//     pathname is not the rendered one, instead of always ignoring it (#4165), and
//     for one naming a query the router rendered and left on that pathname (#4179).

import {
  doPreparation,
  doSwap,
  onPageLoad,
  setScrollSaveSuspended,
  triggerEvent,
  updateScrollPosition,
  type TransitionBeforePreparationEvent,
} from "./events.js";
import {
  safeReplaceState,
  tryPushState,
  tryReplaceState,
  type HistoryWriteResult,
} from "./history-safe.js";
import { assertUniquePersistKeys, detectScriptExecuted } from "./swap-functions.js";
import type { Direction, Fallback, Options, SyncHistoryEntryOptions } from "./types.js";
// Island re-bootstrap and deferred-cancel after body swap (W1B §12.2, §12.5).
// mountNewIslands() is called after runScripts() and before onPageLoad().
// cancelPendingIslands() and unmountIslands() run inside doSwap()'s synchronous
// commit section so deferred callbacks cannot fire against orphan elements.
import { cancelPendingIslands, mountNewIslands, unmountIslands } from "@takazudo/zfb/runtime";

type State = {
  index: number;
  scrollX: number;
  scrollY: number;
};
// The entry a popstate traversal landed on. `null` is a browser-created entry
// (hash link, `location.hash`) that carries no router state: still a traverse,
// but with no saved scroll, so the location settles like a fresh arrival.
type TraversedState = State | null;
type Navigation = {
  controller: AbortController;
  domCommitStarted: boolean;
  awaitingSwap?: boolean;
  abortEventEmitted: boolean;
  // Submit listeners later in the same dispatch can still cancel the default.
  nativeSubmits?: SubmitEvent[];
};
type Transition = {
  // The view transitions object (API and simulation)
  viewTransition?: ViewTransition;
  // Simulation: Whether transition was skipped
  transitionSkipped: boolean;
  // Simulation: The resolve function of the finished promise
  viewTransitionFinished?: () => void;
};

type DOMUpdateOutcome = "swapped" | "aborted";

// Adapter-specific internal fetch headers. zfb adapters do not currently expose this
// contract — the empty object preserves the call-shape so the loop in fetchHTML is a
// no-op until/unless an adapter wires this up.
const internalFetchHeaders: Record<string, string> = {};

// Detect browser context. Astro uses `import.meta.env.SSR === false` (Vite-injected).
// The zfb-runtime tsconfig has no Vite ambient types; checking for `document` is
// behaviorally identical and avoids a Vite type dependency.
const inBrowser = typeof document !== "undefined";

export const supportsViewTransitions = inBrowser && !!document.startViewTransition;

function hasRouterMarker(page: Document): boolean {
  return !!page.head?.querySelector('meta[name="zfb-view-transitions-enabled"]');
}

export const transitionEnabledOnThisPage = () => inBrowser && hasRouterMarker(document);

// A deployment promise for the lifetime of shared entries, including reloads
// and error responses. Seeing the router on today's response alone is insufficient.
function guaranteesRecovery(page: Document = document): boolean {
  const declarations = page.head?.querySelectorAll('meta[name="zfb-traversal-recovery"]');
  return (
    declarations?.length === 1 &&
    declarations[0]?.getAttribute("content") === "guaranteed" &&
    hasRouterMarker(page)
  );
}

function requiresBoundary(target: URL): boolean {
  if (target.origin !== location.origin) return true;
  if (guaranteesRecovery()) return false;
  return (
    !samePage(new URL(location.href), target) ||
    (navigationStateSeeded && !samePage(originalLocation, target)) ||
    currentEntryUnrendered
  );
}

function mayShareEntry(from: URL, to: URL, incoming: Document, submission: boolean): boolean {
  if (to.origin !== location.origin) return false;
  if (!submission && samePage(from, to)) return true;
  return guaranteesRecovery() && guaranteesRecovery(incoming);
}

// A same-page Back/Forward traversal (two history entries sharing pathname +
// search) is served from the live DOM by the fast-path in transition() — no
// re-fetch, no re-swap, no lifecycle events. A per-request SSR page
// (`prerender = false`) whose server output can differ between two visits to
// the SAME url opts back INTO the fetch by emitting
// <meta name="zfb-traverse-refetch" content="true"> (via <ClientRouter
// traverseRefetch />); skipping the fetch on such a page would pin the stale
// first-render content. Read from the CURRENT document — for a same-page
// traverse the current document IS the target page. Mirrors the
// zfb-prefetch-disabled meta reader. (#1376)
const traverseRefetchOptedOut = () =>
  inBrowser && !!document.querySelector('meta[name="zfb-traverse-refetch"][content="true"]');

const samePage = (thisLocation: URL, otherLocation: URL) =>
  thisLocation.pathname === otherLocation.pathname && thisLocation.search === otherLocation.search;

// A fragment navigation, including an empty one (`<a href="#">`): `URL.hash` is
// "" for an empty fragment, but the serialized URL still carries the "#" (#5132).
const hasFragment = (url: URL) => url.href.includes("#");

// The previous navigation that might still be in processing
let mostRecentNavigation: Navigation | undefined;
// The previous transition that might still be in processing
let mostRecentTransition: Transition | undefined;
// When we traverse the history, the window.location is already set to the new location.
// This variable tells us where we came from
let originalLocation: URL;
// True while the current history entry belongs to a navigation that committed
// its URL early but never rendered its page (the final write was rejected). The
// address bar then names a page the live DOM is not, so URL equality must not be
// taken as "already rendered" until a swap settles the location.
let currentEntryUnrendered = false;
// Only a push that never rendered can be reused. Permission belongs to
// one history entry, not to the URL or even to the navigation alone.
let earlyPush: { owner: Navigation; current: () => boolean; reusable: boolean } | undefined;
let syncRevision = 0;

// A capture listener can run before our own currententrychange listener.
// Hold its imperative successor only until this synchronous History call
// returns, when the full event sequence and ownership are known.
type PendingWrite = {
  installed: () => boolean;
  index: number;
  successor?: (run: boolean) => void;
};
let pendingWrite: PendingWrite | undefined;

function protectUnrenderedEntry(): void {
  currentEntryUnrendered = true;
  setScrollSaveSuspended(true);
}

function adoptManagedIndex(index: number): void {
  currentHistoryIndex = index;
  onUnindexedEntry = false;
}

function canReusePush(): boolean {
  if (earlyPush && !earlyPush.current()) earlyPush = undefined;
  return earlyPush?.reusable === true;
}

// The document the live DOM actually shows. Unlike `originalLocation`, only a
// fresh page or a committed swap moves it: syncHistoryEntry(), raw History
// writes and rejected/early URL writes name a URL, not a rendered document.
let renderedLocation: URL;
// Documents (pathname + search) a committed swap replaced, oldest first. A
// stateless entry naming one of them on the rendered pathname is a page the
// router itself rendered there, not an app's raw `?q=` entry. Bounded so a
// long session cannot grow it without limit; an evicted document's stateless
// entry is then left alone, as it was before #4179.
const departedDocuments = new Set<string>();
const DEPARTED_DOCUMENTS_LIMIT = 50;
const documentKey = (url: URL) => url.pathname + url.search;

function commitRenderedLocation(to: URL): void {
  const departed = documentKey(renderedLocation);
  if (departed !== documentKey(to)) {
    departedDocuments.delete(departed);
    departedDocuments.add(departed);
    if (departedDocuments.size > DEPARTED_DOCUMENTS_LIMIT) {
      departedDocuments.delete(departedDocuments.values().next().value!);
    }
  }
  renderedLocation = new URL(to.href);
}

// Route announcer — ported from Astro's announce(). Each navigation appends a fresh
// aria-live <div> (after removing any prior announcer, so exactly one ever exists) and
// writes the new page title into it 60ms later, so screen readers announce the new page.
//
// zfb deviation from Astro / design decision for #1063 (timer lifecycle ownership):
//   - The 60ms timer id is stored and cleared when a newer navigation supersedes a
//     still-pending announcement, so a superseded page's title is never written to a
//     now-detached announcer. (Astro leaves the timer fire-and-forget.)
//   - The previous announcer is removed before a new one is appended, so they never
//     accumulate. We deliberately do NOT *reuse* one element across navigations (which
//     #1063 floated): a reused live region is detached and re-inserted into the a11y
//     tree on every body swap, and a repeated title would be a no-op text write — both
//     make re-announcement unreliable across screen readers. Creating a fresh empty
//     element and writing text 60ms later is Astro's proven, reliable announce trigger.
//
// The 60ms delay is Astro's magic number: screen readers need to see the element change
// and may miss it if it happens too quickly.
let announceTimer: number | undefined;

const announce = () => {
  // A newer navigation supersedes any still-pending announcement: cancel the old
  // timer so it can't write a now-stale title after this navigation's swap.
  if (announceTimer !== undefined) window.clearTimeout(announceTimer);

  // Keep exactly one announcer: drop any leftover from a prior navigation that the
  // body swap did not already detach.
  document.querySelector(".zfb-route-announcer")?.remove();
  const div = document.createElement("div");
  div.setAttribute("aria-live", "assertive");
  div.setAttribute("aria-atomic", "true");
  div.className = "zfb-route-announcer";
  document.body.append(div);

  announceTimer = window.setTimeout(() => {
    announceTimer = undefined;
    // This timer can outlive its document context — a test-env teardown
    // (vitest/happy-dom) or a real page unload removes `document` (and
    // `location`) before the 60ms elapses. `typeof` is safe even when the
    // global is gone, so bail out instead of throwing an unhandled
    // ReferenceError (#1061); the announcement is moot once the page is gone.
    // Both globals the callback dereferences are checked, not just `document`.
    if (typeof document === "undefined" || typeof location === "undefined") return;
    const title = document.title || document.querySelector("h1")?.textContent || location.pathname;
    div.textContent = title;
  }, 60);
};

const PERSIST_ATTR = "data-zfb-transition-persist";

const attrValueSelector = (attr: string, value: string): string =>
  value === "" ? `[${attr}=""]` : `[${attr}=${CSS.escape(value)}]`;

const querySelectorWithAttrValue = (
  root: ParentNode,
  selectorPrefix: string,
  attr: string,
  value: string,
): Element | null => {
  const escapedMatch = root.querySelector(`${selectorPrefix}${attrValueSelector(attr, value)}`);
  if (escapedMatch) return escapedMatch;
  return (
    Array.from(root.querySelectorAll(`${selectorPrefix}[${attr}]`)).find(
      (el) => el.getAttribute(attr) === value,
    ) ?? null
  );
};
const DIRECTION_ATTR = "data-zfb-transition";
const OLD_NEW_ATTR = "data-zfb-transition-fallback";

let parser: DOMParser;

// The History API does not tell you if navigation is forward or back, so
// you can figure it using an index. On pushState the index is incremented so you
// can use that to determine popstate if going forward or back.
let currentHistoryIndex = 0;
// True after a popstate landed on a stateless entry without adopting an index:
// the tracked index still names the entry the router pushed from it, so a
// Forward onto that entry arrives with an equal index.
let onUnindexedEntry = false;

let loadedAddressChecked = false;
const RELOAD_MARK = "zfb-router:loaded-address-reload";
// A recovery reload of a fragment entry that never rendered. The entry is
// stamped scroll 0,0, so init must land on the fragment rather than restore
// that unrendered origin (#5387).
const FRAGMENT_RELOAD_MARK = "zfb-router:fragment-reload";
// Bind a recovery mark to the entry that requested the reload. A later visit
// to the same URL is a different entry and must not consume the old mark.
const FRAGMENT_RELOAD_ENTRY = "zfb-router:fragment-reload-entry";

/**
 * True when this document was loaded for another address than the current
 * entry's, which happens when Back reaches a router-made entry of the same
 * document before init() could listen for `popstate` (#5366). Checked once,
 * before any navigation of this document: afterwards the two differ by design.
 * An entry without a router index was not made by an in-place navigation, so a
 * page that changes its own address before init() keeps it. At most one reload
 * per mismatch: a page whose early script rewrites its address on every load
 * (a timestamp query) would otherwise reload forever, so the document after
 * this reload never reloads again, and no reload happens without the mark.
 */
function documentBelongsToAnotherEntry(): boolean {
  if (loadedAddressChecked) return false;
  loadedAddressChecked = true;
  const reloaded = takeReloadMark();
  if (reloaded || navigationStateSeeded || !Number.isFinite(history.state?.index)) return false;
  const loaded = loadedAddress();
  if (!loaded || samePage(loaded, new URL(location.href))) return false;
  try {
    sessionStorage.setItem(RELOAD_MARK, "1");
    return true;
  } catch {
    return false;
  }
}

function takeReloadMark(): boolean {
  try {
    if (sessionStorage.getItem(RELOAD_MARK) === null) return false;
    sessionStorage.removeItem(RELOAD_MARK);
    return true;
  } catch {
    return false;
  }
}

// A router-owned entry keeps scrollRestoration "manual". A later Back that
// reloads a routerless document then restores neither the saved offset nor
// the fragment. Hand that entry back to the browser before the native visit
// (#5387). Same-document fragment links stay on the current entry.
function releaseScrollForBrowserNavigation(href: string): void {
  try {
    const target = new URL(href, location.href);
    if (target.origin === location.origin && samePage(new URL(location.href), target)) return;
    history.scrollRestoration = "auto";
  } catch {
    // A hostile URL or a history object without scrollRestoration is ignored.
  }
}

// Document handlers run before later window listeners. Release immediately so
// an uncancelled departure is visible to the current turn, then restore the
// entry's previous ownership if dispatch ends cancelled on the same entry.
// The first handler for this event records that value: a later handler must
// not capture the temporary "auto" and write it back after the restore.
const dispatchScrollRelease = Symbol.for("zfb.clientRouter.dispatchScrollRelease");
// Shared across router instances: a later navigation on this page must be
// visible to the restore scheduled by the handler that first saw the event.
const navigationEpochSlot = Symbol.for("zfb.clientRouter.navigationEpoch");

function navigationEpoch(): number {
  return (
    (globalThis as typeof globalThis & { [navigationEpochSlot]?: number })[navigationEpochSlot] ?? 0
  );
}

function noteNavigationOwnership(): void {
  const g = globalThis as typeof globalThis & { [navigationEpochSlot]?: number };
  g[navigationEpochSlot] = navigationEpoch() + 1;
}

function releaseScrollUnlessDispatchCancels(ev: Event, href: string): void {
  const marked = ev as Event & { [dispatchScrollRelease]?: true };
  if (marked[dispatchScrollRelease]) return;
  marked[dispatchScrollRelease] = true;
  const ownsEntry = captureEntryOwner();
  const epoch = navigationEpoch();
  const previous = history.scrollRestoration;
  releaseScrollForBrowserNavigation(href);
  queueMicrotask(() => {
    if (!ev.defaultPrevented || !ownsEntry() || epoch !== navigationEpoch()) return;
    try {
      history.scrollRestoration = previous;
    } catch {
      // Ignore.
    }
  });
}

function traversedEntryStillUnrendered(): boolean {
  return (
    currentEntryUnrendered || documentKey(new URL(location.href)) !== documentKey(renderedLocation)
  );
}

// Return auto only when this click will leave the current browsing context.
// Canceled, download, new-context, and modifier clicks keep manual ownership.
function nativeClickLeavesCurrentDocument(
  ev: MouseEvent,
  linkEl: HTMLAnchorElement | SVGAElement | HTMLAreaElement,
  href: string,
  linkTarget: string,
): boolean {
  if (ev.defaultPrevented) return false;
  if (linkEl.hasAttribute("download")) return false;
  if (linkTarget && linkTarget.toLowerCase() !== "_self") return false;
  if (leavesWindow(ev)) return false;
  try {
    const target = new URL(href, location.href);
    if (target.origin !== location.origin) return true;
    return !samePage(new URL(location.href), target);
  } catch {
    return false;
  }
}

function nativeSubmitLeavesCurrentDocument(
  ev: SubmitEvent,
  form: HTMLFormElement,
  submitter: HTMLElement | null,
): boolean {
  if (ev.defaultPrevented) return false;
  const target = (
    submitter?.getAttribute("formtarget") ||
    contentAttribute(form, "target") ||
    ""
  ).toLowerCase();
  if (target && target !== "_self") return false;
  return true;
}

function fragmentReloadIdentity(): string {
  const index = history.state?.index;
  const id = typeof window !== "undefined" ? (window.navigation?.currentEntry?.id ?? "") : "";
  return `${location.href}\n${Number.isFinite(index) ? index : ""}\n${id}`;
}

function clearFragmentReloadMark(): void {
  try {
    sessionStorage.removeItem(FRAGMENT_RELOAD_MARK);
    sessionStorage.removeItem(FRAGMENT_RELOAD_ENTRY);
  } catch {
    // Ignore.
  }
}

function reloadUnrenderedFragment(): void {
  try {
    sessionStorage.setItem(FRAGMENT_RELOAD_MARK, location.href);
    sessionStorage.setItem(FRAGMENT_RELOAD_ENTRY, fragmentReloadIdentity());
  } catch {
    // Without sessionStorage the reload still happens; init restores saved scroll.
  }
  try {
    history.scrollRestoration = "auto";
  } catch {
    // Ignore.
  }
  location.reload();
}

function fragmentTarget(hash: string): Element | null {
  if (!hash || hash === "#") return null;
  let id = hash.slice(1);
  try {
    id = decodeURIComponent(id);
  } catch {
    // Keep the raw fragment when it is not valid URI encoding.
  }
  const byId = document.getElementById(id);
  if (byId) return byId;
  try {
    return document.querySelector(`[name="${CSS.escape(id)}"]`);
  } catch {
    return null;
  }
}

function scrollToRecoveredFragment(): boolean {
  let marked = false;
  try {
    marked = sessionStorage.getItem(FRAGMENT_RELOAD_MARK) === location.href;
    if (!marked) return false;
    const markedEntry = sessionStorage.getItem(FRAGMENT_RELOAD_ENTRY);
    // A sidecar written for another entry at this URL is stale. Consume it
    // without treating the current entry as the unrendered reload.
    if (markedEntry !== null && markedEntry !== fragmentReloadIdentity()) {
      clearFragmentReloadMark();
      return false;
    }
    clearFragmentReloadMark();
  } catch {
    return false;
  }
  if (!location.hash) return false;
  const target = fragmentTarget(location.hash);
  if (!target) return false;
  const ownsEntry = captureEntryOwner();
  target.scrollIntoView();
  // scrollIntoView can synchronously hand the document to another entry.
  // Stamp only the entry that requested the fragment landing.
  if (!ownsEntry()) return true;
  // Auto restoration can still apply the unrendered entry's saved 0,0 after
  // load. Record the fragment landing and take scroll ownership back.
  updateScrollPosition({ scrollX, scrollY });
  return true;
}

// `name` is the address the document was loaded for, also after a redirect, a
// reload and Back. Early Navigation Timing drafts reported the literal
// "document", which is no answer.
function loadedAddress(): URL | undefined {
  try {
    const [loaded] = performance.getEntriesByType?.("navigation") ?? [];
    return loaded?.name ? new URL(loaded.name) : undefined;
  } catch {
    return undefined;
  }
}

// Once-guard for the navigation bookkeeping below. `init()` sets it too, so a
// later ensureNavigationState() can never clobber the activation-time seed.
let navigationStateSeeded = false;

/**
 * Seed the module's navigation bookkeeping — `originalLocation` (declared
 * without an initializer) and the tracked history index — from the live
 * document, once.
 *
 * Deliberately side-effect free beyond those two variables: it registers no
 * listener, writes no history entry, never scrolls, and never marks scripts.
 * All of that belongs to {@link init}. Its only job is to keep an init-less
 * `navigate()` / `syncHistoryEntry()` from reading `undefined` or stamping a
 * fresh entry with the module default index — using the router without
 * activating it is documented as unsupported, but it must not throw and must
 * not mis-stamp. An existing finite `history.state.index` is ADOPTED, never
 * reset: on a page whose entry is already index 7, the next push must be 8. (#2436)
 */
function ensureNavigationState(): void {
  if (navigationStateSeeded || !inBrowser) return;
  navigationStateSeeded = true;
  originalLocation = new URL(location.href);
  renderedLocation = new URL(location.href);
  const index = history.state?.index;
  if (Number.isFinite(index)) currentHistoryIndex = index;
}

// returns the contents of the page or null if the router can't deal with it.
async function fetchHTML(
  href: string,
  init?: RequestInit,
): Promise<null | { html: string; redirected?: string; mediaType: DOMParserSupportedType }> {
  try {
    // Apply adapter-specific headers for internal fetches
    const headers = new Headers(init?.headers);
    for (const [key, value] of Object.entries(internalFetchHeaders) as [string, string][]) {
      headers.set(key, value);
    }
    const res = await fetch(href, { ...init, headers });
    const contentType = res.headers.get("content-type") ?? "";
    // drop potential charset (+ other name/value pairs) as parser needs the mediaType
    const mediaType = contentType.split(";", 1)[0]!.trim();
    // the DOMParser can handle two types of HTML
    if (mediaType !== "text/html" && mediaType !== "application/xhtml+xml") {
      // everything else (e.g. audio/mp3) will be handled by the browser but not by us
      return null;
    }
    const html = await res.text();
    // exactOptionalPropertyTypes: true forbids assigning `undefined` to a `redirected?: string`
    // slot, so omit the property when not redirected instead of setting it to undefined.
    return res.redirected ? { html, redirected: res.url, mediaType } : { html, mediaType };
  } catch {
    // can't fetch, let someone else deal with it.
    return null;
  }
}

export function getFallback(): Fallback {
  const el = document.querySelector('[name="zfb-view-transitions-fallback"]');
  if (el) {
    // Astro casts `content` straight to Fallback; harden against an arbitrary/typo'd
    // attribute value by validating against the known set and defaulting to "animate".
    const content = el.getAttribute("content");
    if (content === "none" || content === "animate" || content === "swap") {
      return content;
    }
  }
  return "animate";
}

// Upper bound (ms) for waiting on a single external <script>'s load/error in
// runScripts(). Not an Astro upstream value — added so a slow/broken external
// script can never hang the transition indefinitely.
const EXTERNAL_SCRIPT_WAIT_TIMEOUT = 5000;

function runScripts() {
  let wait = Promise.resolve();
  let needsWaitForInlineModuleScript = false;
  // The original code made the assumption that all inline scripts are directly executed when inserted into the DOM.
  // This is not true for inline module scripts, which are deferred but still executed in order.
  // inline module scripts cannot be awaited for with onload.
  // Thus to be able to wait for the execution of all scripts, we make sure that the last inline module script
  // is always followed by an external module script
  for (const script of document.getElementsByTagName("script")) {
    if (script.dataset["zfbExec"] === undefined && script.getAttribute("type") === "module") {
      needsWaitForInlineModuleScript = script.getAttribute("src") === null;
    }
  }
  if (needsWaitForInlineModuleScript) {
    document.body.insertAdjacentHTML(
      "beforeend",
      `<script type="module" src="data:application/javascript,"/>`,
    );
  }

  for (const script of document.getElementsByTagName("script")) {
    if (script.dataset["zfbExec"] === "") continue;
    const type = script.getAttribute("type");
    if (type && type !== "module" && type !== "text/javascript") continue;
    const newScript = document.createElement("script");
    newScript.innerHTML = script.innerHTML;
    for (const attr of script.attributes) {
      if (attr.name === "src") {
        // Astro awaits onload/onerror with no upper bound; a slow or broken
        // external <script> would then hang the whole transition. Race the
        // load against a timeout so the transition can always proceed.
        const p = new Promise<void>((r) => {
          let timer: ReturnType<typeof setTimeout>;
          const done = () => {
            clearTimeout(timer);
            r();
          };
          newScript.onload = newScript.onerror = done;
          timer = setTimeout(done, EXTERNAL_SCRIPT_WAIT_TIMEOUT);
        });
        wait = wait.then(() => p as any);
      }
      newScript.setAttribute(attr.name, attr.value);
    }
    newScript.dataset["zfbExec"] = "";
    script.replaceWith(newScript);
  }
  return wait;
}

// What transition() already wrote for THIS navigation before the swap (the
// WebKit early commit, outside any native View Transition callback).
// "tolerated" means the write reached an about:srcdoc restriction, which the
// router degrades through without touching History again.
type EarlyCommit = "none" | "committed" | "tolerated";

type LocationWrite =
  | { readonly status: "lost" }
  // `ownsEntry`: the entry is this navigation's own (pushed, or a stranded early
  // entry it replaced), not one that already belonged to a rendered page.
  | { readonly status: "unchanged" | "committed" | "tolerated"; readonly ownsEntry?: boolean }
  // `replace`: a deliberate recovery load must replace the current entry
  // rather than add one. `error` is absent when no write was attempted
  // because a new entry cannot be pushed from inside a native View Transition.
  | { readonly status: "rejected"; readonly replace: boolean; readonly error?: unknown };

const UNCHANGED: LocationWrite = { status: "unchanged" };

// Point the current history entry at `to` (push or replace), advancing the
// tracked index only once the browser has actually accepted a push.
//
// `early` is the write transition() already made for this navigation. When a
// `zfb:before-swap` listener has since changed `event.to` (writable per Astro
// parity), the already-committed entry is REPLACED rather than a second one
// pushed — one navigation must never leave a phantom Back stop (#1398).
//
// A push from inside a native View Transition update callback is not reliably
// committed by WebKit (zudolab/zzmod#662), so it is reported as rejected
// without being attempted; the caller recovers with a full document load.
const writeLocationEntry = (
  owner: Navigation,
  to: URL,
  options: Options,
  historyState: TraversedState | undefined,
  early: EarlyCommit,
  insideNativeViewTransition: boolean,
): LocationWrite => {
  // A traverse already moved the browser; a srcdoc restriction is not retried.
  if (historyState !== undefined || early === "tolerated" || to.href === location.href) {
    return UNCHANGED;
  }
  const reuse = canReusePush();
  const inheritsStranded = reuse && options.history !== "replace" && early !== "committed";
  const replace = options.history === "replace" || early === "committed" || reuse;
  let result: ObservedWrite;
  if (replace) {
    // `history.state` can be null or a foreign shape (page entered without a
    // transition state, or written by raw-History code); fall back per field.
    const current = history.state;
    result = observeEntryWrite(owner, "replace", to.href, {
      ...options.state,
      index:
        current != null && Number.isFinite(current.index) ? current.index : currentHistoryIndex,
      scrollX: Number.isFinite(current?.scrollX) ? current.scrollX : scrollX,
      scrollY: Number.isFinite(current?.scrollY) ? current.scrollY : scrollY,
    });
  } else {
    if (insideNativeViewTransition) return { status: "rejected", replace: false };
    const index = currentHistoryIndex + 1;
    result = observeEntryWrite(owner, "push", to.href, {
      ...options.state,
      index,
      scrollX: 0,
      scrollY: 0,
    });
  }
  if (result.outcome === "lost") return { status: "lost" };
  if (result.outcome === "rejected") return { status: "rejected", replace, error: result.error };
  if (result.outcome === "committed") {
    earlyPush = undefined;
    setScrollSaveSuspended(false);
  }
  return { status: result.outcome, ownsEntry: !replace || inheritsStranded };
};

// Settle the page on its new location after the entry was written: re-point
// the "from" URL and set the scroll position according to the hash fragment
// (or the traversed entry's saved scroll).
const settleLocation = (to: URL, from: URL, historyState?: TraversedState) => {
  const intraPage = samePage(from, to);

  let scrolledToTop = false;
  // now we are on the new page for non-history navigation!
  // (with history navigation page change happens before popstate is fired)
  originalLocation = to;
  earlyPush = undefined;
  currentEntryUnrendered = false;
  setScrollSaveSuspended(false);

  // freshly loaded pages start from the top
  if (!intraPage) {
    scrollTo({ left: 0, top: 0, behavior: "instant" });
    scrolledToTop = true;
  }

  if (historyState) {
    // Raw-History consumers may push partial/empty state (`{}`), so the tracked
    // scroll fields can be absent or non-finite. Never scrollTo(undefined, …) —
    // leave scroll where it is rather than jumping to (0,0). #1376.
    if (Number.isFinite(historyState.scrollX) && Number.isFinite(historyState.scrollY)) {
      scrollTo(historyState.scrollX, historyState.scrollY);
    }
  } else {
    if (hasFragment(to)) {
      // because we are already on the target page ...
      // ... what comes next is an intra-page navigation
      // that won't reload the page but instead scroll to the fragment
      history.scrollRestoration = "auto";
      const savedState = history.state;
      location.href = to.href; // this kills the history state on Firefox
      if (!history.state) {
        safeReplaceState(savedState, ""); // this restores the history state
        if (intraPage) {
          window.dispatchEvent(new PopStateEvent("popstate"));
        }
      }
    } else {
      if (!scrolledToTop) {
        scrollTo({ left: 0, top: 0, behavior: "instant" });
      }
    }
    history.scrollRestoration = "manual";
  }
};

let syncHistoryEntryOnServerWarned = false;

/**
 * Write a router-managed history entry (push or replace) WITHOUT any
 * navigation, DOM, or lifecycle side effect. This is the supported path for
 * consumers deep-linking transient UI state (dialogs/modals, a photo
 * viewer's `/photos/<slug>/` URL). Hand-rolled raw `history.pushState`
 * desyncs `originalLocation` and the index bookkeeping that popstate
 * direction detection ({@link derivePopDirection}) and the same-page
 * traverse fast-path depend on; `navigate()` can't be used instead because
 * it forces a fetch. See #1377 / #1374.
 *
 * Never scrolls the viewport itself — but the entry it writes IS stamped
 * with the CURRENT scroll position (`scrollX`/`scrollY` at call time), not
 * `(0, 0)` (issue #1398). This matters only for a later Forward-traversal
 * back to this entry: the same-page traverse fast-path restores whatever
 * scroll position was stamped on the entry, so a same-page push (e.g.
 * opening a dialog) does not snap the underlying page to the top when the
 * dialog is later reopened via Forward.
 *
 * @param url - The URL to write. Cross-origin URLs throw rather than
 *   silently falling back to a full-page load.
 * @param options.replace - Use `history.replaceState` instead of
 *   `history.pushState` (no new Back-button entry). Default: push.
 * @param options.state - Merged into the entry's `history.state`; the
 *   router's own bookkeeping keys (`index`, `scrollX`, `scrollY`) always win
 *   on a colliding key.
 * @throws The browser's own History error, rethrown unchanged, when it rejects
 *   the URL write (e.g. WebKit's History-write rate limit). The router's
 *   tracked history index and "from" URL are left describing the entry that
 *   is still current; no navigation, fetch, DOM change or scroll happens. A
 *   push may already have saved the outgoing entry's scroll position. Inside
 *   an `about:srcdoc` document the browser's History restriction is tolerated
 *   instead: the call returns without writing or throwing.
 */
export function syncHistoryEntry(url: string | URL, options: SyncHistoryEntryOptions = {}): void {
  // SSR guard: no window/history to touch. Mirror navigate()'s server no-op +
  // one-time console warning. Checked at call time via `typeof document` (not the
  // module-eval `inBrowser` const) so the branch is reachable and behavior is
  // identical in a real environment (document is always present in a browser).
  if (typeof document === "undefined") {
    if (!syncHistoryEntryOnServerWarned) {
      // instantiate an error for the stacktrace to show to user.
      const warning = new Error(
        "syncHistoryEntry() was called during a server side render. This may be unintentional as it is expected to be called in response to a client-side user interaction. Please make sure that your usage is correct.",
      );
      warning.name = "Warning";
      // biome-ignore lint/suspicious/noConsole: allowed
      console.warn(warning);
      syncHistoryEntryOnServerWarned = true;
    }
    return;
  }

  // Adopt this page's existing history index before stamping an entry — an
  // init-less caller must not reset a live entry's index to the module default.
  ensureNavigationState();

  const to = new URL(url, location.href);

  // Cross-origin is not ours to manage. The History API would throw a native
  // SecurityError for a cross-origin URL, but we guard explicitly so the failure
  // is a clear, documented contract violation rather than an opaque platform
  // error — and never a silent full-page load. #1377.
  if (to.origin !== location.origin) {
    throw new Error(
      `syncHistoryEntry(): refusing to write a cross-origin history entry for "${to.href}" (current origin: ${location.origin}).`,
    );
  }

  // syncHistoryEntry is synchronous. A nested push must allocate from
  // the entry the browser already installed, even in an earlier listener.
  if (pendingWrite?.installed()) {
    adoptManagedIndex(pendingWrite.index);
    protectUnrenderedEntry();
  }
  if (mostRecentNavigation?.awaitingSwap && !mostRecentNavigation.domCommitStarted)
    protectUnrenderedEntry();
  let write: HistoryWriteResult;
  if (options.replace) {
    // Replace keeps the current entry's index. A consumer migrating from raw
    // history.pushState may have left a missing/invalid index, so fall back to
    // the tracked index rather than stamping NaN/undefined.
    const current = history.state;
    const index =
      current != null && Number.isFinite(current.index) ? current.index : currentHistoryIndex;
    write = tryReplaceState(
      {
        ...options.state,
        index,
        scrollX: Number.isFinite(current?.scrollX) ? current.scrollX : scrollX,
        scrollY: Number.isFinite(current?.scrollY) ? current.scrollY : scrollY,
      },
      "",
      to.href,
    );
  } else {
    // Persist the CURRENT (outgoing) entry's latest scroll before pushing, so a
    // later Back restoration can't lose scroll that `scrollend` hasn't flushed
    // yet — the same guard transition() applies before a non-traverse push.
    updateScrollPosition({ scrollX, scrollY });
    // Stamp the CURRENT scroll on the freshly-pushed entry too — NOT (0,0).
    // This is a same-page push (dialog/photo-viewer pattern): the underlying
    // page never actually scrolled anywhere, it just gained an overlay. A
    // (0,0)-stamped entry would make the traverse fast-path (settleLocation's
    // historyState branch) scrollTo(0,0) when this entry is later
    // Forward-reopened, snapping the page to the top under the reopened
    // dialog. #1398.
    const index = currentHistoryIndex + 1;
    write = tryPushState({ ...options.state, index, scrollX, scrollY }, "", to.href);
    if (write.outcome === "committed") adoptManagedIndex(index);
  }

  // The browser kept the old URL: report it with the browser's own error and
  // leave the bookkeeping describing the entry that is actually current.
  if (write.outcome === "rejected") throw write.error;
  // Re-point originalLocation so the next transition()/onPopState uses the
  // correct "from" URL. Skipping this is exactly what makes a raw pushState
  // desync the router (a same-page Back would miss the traverse fast path).
  // A tolerated srcdoc restriction did not move the URL, so neither does this.
  if (write.outcome === "committed") {
    originalLocation = to;
    syncRevision++;
    // This entry now belongs to the app. A sync write cannot render a
    // pending destination or authorize saving the outgoing DOM's scroll.
    earlyPush = undefined;
    setScrollSaveSuspended(currentEntryUnrendered);
  }
}

function preloadStyleLinks(newDocument: Document) {
  const links: Promise<any>[] = [];
  for (const el of newDocument.querySelectorAll("head link[rel=stylesheet]")) {
    const persistId = el.getAttribute(PERSIST_ATTR);
    const href = el.getAttribute("href");
    const existingSelectors = [
      persistId !== null ? attrValueSelector(PERSIST_ATTR, persistId) : null,
      href !== null ? `link[rel=stylesheet]${attrValueSelector("href", href)}` : null,
    ].filter((selector): selector is string => selector !== null);
    const existingLink =
      (existingSelectors.length ? document.querySelector(existingSelectors.join(", ")) : null) ??
      (persistId !== null
        ? querySelectorWithAttrValue(document, "", PERSIST_ATTR, persistId)
        : null) ??
      (href !== null
        ? querySelectorWithAttrValue(document, "link[rel=stylesheet]", "href", href)
        : null);

    // Do not preload links that are already on the page.
    if (href !== null && !existingLink) {
      const c = document.createElement("link");
      c.setAttribute("rel", "preload");
      c.setAttribute("as", "style");
      c.setAttribute("href", href);
      links.push(
        new Promise<any>((resolve) => {
          ["load", "error"].forEach((evName) => c.addEventListener(evName, resolve));
          document.head.append(c);
        }),
      );
    }
  }
  return links;
}

// replace head and body of the windows document with contents from newDocument
// if !popstate, update the history entry and scroll position according to toLocation
// if popState is given, this holds the scroll position for history navigation
// if fallback === "animate" then simulate view transitions
async function updateDOM(
  preparationEvent: TransitionBeforePreparationEvent,
  options: Options,
  currentNavigation: Navigation,
  currentTransition: Transition,
  historyState: TraversedState | undefined,
  fallback: Fallback | undefined,
  historyCommit: HistoryCommitPlan,
): Promise<DOMUpdateOutcome> {
  async function animate(phase: string) {
    function isInfinite(animation: Animation) {
      const effect = animation.effect;
      if (!effect || !(effect instanceof KeyframeEffect) || !effect.target) return false;
      const style = window.getComputedStyle(effect.target, effect.pseudoElement);
      return style.animationIterationCount === "infinite";
    }
    const currentAnimations = document.getAnimations();
    // Trigger view transition animations waiting for data-zfb-transition-fallback
    document.documentElement.setAttribute(OLD_NEW_ATTR, phase);
    const nextAnimations = document.getAnimations();
    const newAnimations = nextAnimations.filter(
      (a) => !currentAnimations.includes(a) && !isInfinite(a),
    );
    // Wait for all new animations to finish (resolved or rejected).
    // Do not reject on canceled ones.
    return Promise.allSettled(newAnimations.map((a) => a.finished));
  }

  const animateFallbackOld = async () => {
    if (
      fallback === "animate" &&
      !currentTransition.transitionSkipped &&
      !preparationEvent.signal.aborted
    ) {
      try {
        await animate("old");
      } catch {
        // animate might reject as a consequence of a call to skipTransition()
        // ignored on purpose
      }
    }
  };

  const finishAbortedUpdate = (): DOMUpdateOutcome => {
    notifyNavigationAborted(currentNavigation);
    // Simulation owns its `finished` promise explicitly. Resolve it on the
    // no-swap path so transition cleanup still runs.
    currentTransition.viewTransitionFinished?.();
    return "aborted";
  };

  // A newer navigation or popstate may have won after preparation/history
  // commit but before the update callback started.
  if (preparationEvent.signal.aborted) return finishAbortedUpdate();
  function releaseLostEntry(): void {
    if (currentNavigation !== mostRecentNavigation) return;
    if (historyCommit.early === "committed") {
      earlyPush = undefined;
      protectUnrenderedEntry();
    } else setScrollSaveSuspended(currentEntryUnrendered);
  }
  if (!historyCommit.stillOwnsEntry()) {
    releaseLostEntry();
    return finishAbortedUpdate();
  }

  let rejectedWrite = undefined as RejectedLocationWrite | undefined;
  const swapResult = await doSwap(
    preparationEvent,
    currentTransition.viewTransition!,
    animateFallbackOld,
    (event) => {
      // Teardown and swap are a synchronous point-of-no-return. doSwap checks
      // the signal after the animation await and invokes this callback only for
      // a navigation that still owns the commit.
      // Raw history writes need not emit popstate. Recheck after listeners
      // and the animation await, before the synchronous DOM commit.
      if (!historyCommit.stillOwnsEntry() || hasNativeSubmit(currentNavigation)) return false;
      // Once the entry exists, editing the declaration on the accepted page
      // affects future departures. A different URL or Document never inherits
      // that approval. Deferred writes still require live eligibility.
      const accepted = historyCommit.accepted;
      const sameApprovedPage =
        accepted?.document === event.newDocument &&
        accepted.href === event.to.href &&
        hasRouterMarker(event.newDocument);
      if (
        historyState === undefined &&
        !sameApprovedPage &&
        !mayShareEntry(
          preparationEvent.from,
          event.to,
          event.newDocument,
          !historyCommit.recoverByDocumentLoad,
        )
      ) {
        rejectedWrite = {
          status: "rejected",
          replace: historyCommit.early === "committed" || options.history === "replace",
        };
        return false;
      }
      assertUniquePersistKeys(document, "current");
      assertUniquePersistKeys(event.newDocument, "incoming");
      // Commit the final URL — a before-swap listener may have changed
      // `event.to` — while the old page is still intact. Written before the
      // swap, the outgoing entry also keeps the old page's title.
      const write = writeLocationEntry(
        currentNavigation,
        event.to,
        options,
        historyState,
        historyCommit.early,
        historyCommit.insideNativeViewTransition,
      );
      if (write.status === "lost") return false;
      if (write.status === "rejected") {
        rejectedWrite = write;
        return false;
      }
      currentNavigation.domCommitStarted = true;
      cancelPendingIslands();
      // Unmount mounted islands on the OLD body before the swap so component
      // trees receive render(null, element) / root.unmount() and their useEffect
      // cleanups fire. Pass the incoming body so persisted islands are kept.
      unmountIslands(document.body, event.newDocument.body);
      return true;
    },
  );
  if (!swapResult.swapped) {
    if (!historyCommit.stillOwnsEntry()) releaseLostEntry();
    if (rejectedWrite) {
      abandonNavigation(
        currentNavigation,
        swapResult.event.to,
        rejectedWrite,
        historyCommit.recoverByDocumentLoad,
        historyCommit.early === "committed" ? historyCommit.stillOwnsEntry : undefined,
      );
    }
    return finishAbortedUpdate();
  }

  const swapEvent = swapResult.event;
  commitRenderedLocation(swapEvent.to);
  settleLocation(swapEvent.to, swapEvent.from, historyState);
  triggerEvent("zfb:after-swap");

  // Resolve the finished promise of the simulation's ViewTransition.
  // For 'animate', wait for the new-page animation to complete first.
  // For other fallback modes (e.g. 'swap'), resolve immediately — no animation needed.
  if (fallback === "animate" && !currentTransition.transitionSkipped) {
    void animate("new").finally(() => currentTransition.viewTransitionFinished!());
  } else {
    currentTransition.viewTransitionFinished?.();
  }
  return "swapped";
}

function notifyNavigationAborted(navigation: Navigation): void {
  // From island teardown onward the navigation is committed and must finish,
  // even if an overridden event.swap() synchronously starts a newer one.
  if (navigation.domCommitStarted || navigation.abortEventEmitted) return;
  navigation.abortEventEmitted = true;
  triggerEvent("zfb:navigation-aborted");
}

type RejectedLocationWrite = Extract<LocationWrite, { status: "rejected" }>;

type HistoryCommitPlan = {
  accepted: { href: string; document: Document } | undefined;
  stillOwnsEntry: () => boolean;
  early: EarlyCommit;
  // The swap runs inside a native startViewTransition update callback.
  insideNativeViewTransition: boolean;
  // False for a submitted form: its request may already have changed server
  // state, so a rejected URL write must never be retried as a document load.
  recoverByDocumentLoad: boolean;
};

// A raw history change can replace an entry without firing popstate, even
// at the same URL. Guard both traversals and the interval from early write
// to the final decision inside the transition callback.
function captureEntryOwner(): () => boolean {
  const revision = syncRevision;
  const href = location.href;
  const id = window.navigation?.currentEntry?.id;
  const state = history.state;
  return () =>
    revision === syncRevision &&
    href === location.href &&
    (id !== undefined ? id === window.navigation?.currentEntry?.id : state === history.state);
}

// Without entry events, a cloned object cannot identify a replacement.
// Reject observable changes in the router fields, keys or scalar values
// without stringifying arbitrary (possibly cyclic) application state.
function matchesClassicState(expected: State, actual: unknown): boolean {
  if (expected === actual) return true;
  if (!actual || typeof actual !== "object") return false;
  const entries = Object.entries(expected);
  return (
    entries.length === Object.keys(actual).length &&
    entries.every(([key, value]) => {
      if (!Object.hasOwn(actual, key)) return false;
      const observed = Reflect.get(actual, key);
      return value !== null && typeof value === "object"
        ? observed !== null && typeof observed === "object"
        : Object.is(value, observed);
    })
  );
}

type ObservedWrite = HistoryWriteResult | { outcome: "lost" };

// History methods can return normally after a veto, or after an application
// listener replaced the result again. Observe the transition *during* the
// call: a replace retains the key but must give us exactly one new ID.
function observeEntryWrite(
  owner: Navigation,
  kind: "push" | "replace",
  href: string,
  state: State,
): ObservedWrite {
  const api = window.navigation;
  const from = api?.currentEntry?.id;
  const observable = from !== undefined && typeof api.addEventListener === "function";
  const previous = captureEntryOwner();
  const revision = syncRevision;
  const length = history.length;
  let installed: string | undefined;
  let foreign = false;
  const claim = earlyPush?.owner === owner ? earlyPush : undefined;
  const parent = pendingWrite;
  const pending: PendingWrite = {
    index: state.index,
    installed: () =>
      revision === syncRevision &&
      location.href === href &&
      history.state?.index === state.index &&
      !previous(),
  };
  const record = (event: NavigationCurrentEntryChangeEvent) => {
    const id = api.currentEntry?.id;
    if (event.navigationType === null && event.from.id === id) return;
    // A capture listener registered earlier may dispatch the nested event
    // first. Seeing our own event later cannot undo that evidence.
    if (
      installed !== undefined ||
      event.from.id !== from ||
      event.navigationType !== kind ||
      id === undefined ||
      id === from ||
      location.href !== href
    ) {
      foreign = true;
      return;
    }
    installed = id;
    if (foreign || owner !== mostRecentNavigation || revision !== syncRevision) return;
    if (kind === "push") {
      // A later listener may start a hard navigation before pushState
      // returns. It may consume this witnessed push, never a nested one.
      earlyPush = { owner, current: captureEntryOwner(), reusable: false };
      setScrollSaveSuspended(true);
    } else if (claim && earlyPush === claim) claim.current = captureEntryOwner();
  };
  if (observable) api.addEventListener("currententrychange", record, true);
  else if (claim && kind === "replace") {
    // Legacy History has no entry event. During this call a reentrant
    // hard navigation can inherit the correction only with the exact
    // supplied state object and an unchanged stack length.
    claim.current = () =>
      previous() ||
      (revision === syncRevision &&
        location.href === href &&
        history.length === length &&
        history.state === state);
  }
  let result: HistoryWriteResult;
  pendingWrite = pending;
  try {
    result = (kind === "push" ? tryPushState : tryReplaceState)(state, "", href);
  } finally {
    pendingWrite = parent;
    if (observable) api.removeEventListener("currententrychange", record, true);
    else if (claim && earlyPush === claim && claim.current()) claim.current = captureEntryOwner();
  }
  // Record a real push before its successor starts. A nested sync write
  // already adopted or advanced this index and invalidated our revision.
  const active = owner === mostRecentNavigation && !owner.controller.signal.aborted;
  if (active && pending.installed()) {
    if (kind === "push") adoptManagedIndex(state.index);
    if (pending.successor) protectUnrenderedEntry();
  }
  pending.successor?.(active && !hasNativeSubmit(owner));
  if (owner !== mostRecentNavigation || owner.controller.signal.aborted) return { outcome: "lost" };
  if (!foreign && installed === undefined && previous()) {
    // A cancelled navigate event can make History silently do nothing.
    return result.outcome === "committed" ? { outcome: "lost" } : result;
  }
  const matches = observable
    ? installed !== undefined && installed === api.currentEntry?.id
    : (kind !== "replace" || length === history.length) &&
      matchesClassicState(state, history.state);
  if (
    result.outcome !== "committed" ||
    foreign ||
    !matches ||
    location.href !== href ||
    revision !== syncRevision
  ) {
    // Do not let either preparation's outgoing save or scrollend rewrite
    // a winner whose URL is now current while the old DOM is still visible.
    earlyPush = undefined;
    protectUnrenderedEntry();
    return { outcome: "lost" };
  }
  if (claim && earlyPush === claim) claim.current = captureEntryOwner();
  if (hasNativeSubmit(owner)) return { outcome: "lost" };
  return result;
}

// End a navigation whose URL write the browser rejected, before any DOM
// change. A GET is recovered with one deliberate document load of its resolved
// destination (replacing the entry this navigation already made, or honoring
// its replace intent); anything else stays on the intact old page.
function abandonNavigation(
  navigation: Navigation,
  to: URL,
  write: RejectedLocationWrite,
  recoverByDocumentLoad: boolean,
  ownsCommittedEntry?: () => boolean,
): void {
  if (ownsCommittedEntry && !ownsCommittedEntry()) return;
  if (write.error !== undefined) {
    const err = write.error as Error;
    // biome-ignore lint/suspicious/noConsole: allowed
    console.log("[zfb]", err?.name, err?.message);
  }
  // An early write may already have moved the URL; describe where the browser
  // actually is rather than the location this navigation started from. Done
  // before the abort event so a navigation started by a listener sees it too.
  // That entry's page was never rendered, so remember the mismatch.
  const actual = new URL(location.href);
  if (!samePage(actual, originalLocation)) currentEntryUnrendered = true;
  originalLocation = actual;
  // Snapshot the final destination before notifying application listeners.
  const destination = new URL(to.href);
  const fragmentHandoff =
    ownsCommittedEntry &&
    hasFragment(destination) &&
    actual.href.split("#", 1)[0] === destination.href.split("#", 1)[0];
  if (fragmentHandoff) {
    // A refused reload must neither leak the outgoing page's scroll into
    // this entry nor leave an extra Back stop when the next visit succeeds.
    setScrollSaveSuspended(true);
    if (earlyPush?.owner === navigation) earlyPush.reusable = true;
  }
  notifyNavigationAborted(navigation);
  // An abort listener may have started a newer navigation, which now owns the
  // page; this one must not load over it.
  if (navigation.controller.signal.aborted || navigation !== mostRecentNavigation) return;
  try {
    if (ownsCommittedEntry && !ownsCommittedEntry()) {
      earlyPush = undefined;
      setScrollSaveSuspended(currentEntryUnrendered);
      return;
    }
    if (!recoverByDocumentLoad || hasNativeSubmit(navigation)) return;
    if (fragmentHandoff) {
      // location.replace("#…") can leave the outgoing DOM in place. For a
      // retarget, correct only this fragment, retaining the complete payload.
      // Never retry a failed correction or reload a different destination.
      if (actual.href !== destination.href) {
        if (write.error !== undefined) return;
        const correction = observeEntryWrite(
          navigation,
          "replace",
          destination.href,
          history.state,
        );
        // Navigation API currententrychange can reenter during replaceState.
        if (navigation !== mostRecentNavigation || navigation.controller.signal.aborted) return;
        if (correction.outcome !== "committed" || location.href !== destination.href) return;
        originalLocation = destination;
        if (hasNativeSubmit(navigation)) return;
      }
      reloadUnrenderedFragment();
    } else if (write.replace) location.replace(destination.href);
    else location.href = destination.href;
  } finally {
    if (navigation === mostRecentNavigation) mostRecentNavigation = undefined;
  }
}

function abortAndRecreateMostRecentNavigation(): Navigation {
  const previousNavigation = mostRecentNavigation;
  const nextNavigation: Navigation = {
    controller: new AbortController(),
    domCommitStarted: false,
    abortEventEmitted: false,
  };
  // Install the new owner before abort/event dispatch. Either operation can
  // synchronously re-enter navigate(); that newer call must remain the winner.
  mostRecentNavigation = nextNavigation;
  if (previousNavigation) {
    if (earlyPush?.owner === previousNavigation && !previousNavigation.domCommitStarted)
      earlyPush.reusable = true;
    previousNavigation.controller.abort();
    // Native View Transitions may settle updateCallbackDone without ever
    // invoking the skipped update callback. Emit here so updateDOM is not the
    // only observer of a real pre-commit abort.
    notifyNavigationAborted(previousNavigation);
  }
  return nextNavigation;
}

async function transition(
  direction: Direction,
  from: URL,
  to: URL,
  options: Options,
  historyState?: TraversedState,
  hasUAVisualTransition = false,
) {
  // The most recent navigation always has precedence
  // Yes, there can be several navigation instances as the user can click links
  // while we fetch content or simulate view transitions. Even synchronous creations are possible
  // e.g. by calling navigate() from a transition event.
  // Invariant: all but the most recent navigation are already aborted.

  const stillOwnsEntry = historyState !== undefined ? captureEntryOwner() : () => true;
  const currentNavigation = abortAndRecreateMostRecentNavigation();
  // A traversal has already moved the browser off any stranded early entry.
  if (historyState !== undefined) earlyPush = undefined;

  // Emitting the previous navigation's abort event is synchronous. A listener
  // may have started an even newer navigation before this call resumes.
  if (currentNavigation.controller.signal.aborted) return;

  // not ours
  if (!transitionEnabledOnThisPage() || location.origin !== to.origin) {
    if (currentNavigation === mostRecentNavigation) mostRecentNavigation = undefined;
    if (!options.formData) {
      releaseScrollForBrowserNavigation(to.href);
      location.href = to.href;
    }
    return;
  }

  const navigationType =
    historyState !== undefined ? "traverse" : options.history === "replace" ? "replace" : "push";

  if (navigationType !== "traverse") {
    updateScrollPosition({ scrollX, scrollY });
  }
  // An unrendered early entry shares its URL with no live DOM: never serve it
  // from the current page, fetch and swap instead.
  if (samePage(from, to) && !options.formData && !currentEntryUnrendered) {
    if (
      // Same-page Back/Forward: serve from the live DOM (no re-fetch/re-swap)
      // unless this page opted back into the fetch (per-request SSR). #1374/#1376.
      (navigationType === "traverse" && !traverseRefetchOptedOut()) ||
      (direction !== "back" && hasFragment(to)) ||
      (direction === "back" && hasFragment(from))
    ) {
      const write = writeLocationEntry(currentNavigation, to, options, historyState, "none", false);
      if (write.status === "lost") {
        if (currentNavigation === mostRecentNavigation) mostRecentNavigation = undefined;
        notifyNavigationAborted(currentNavigation);
        return;
      }
      if (write.status === "rejected") {
        // A clean abort: the page and URL stay as they are, with no fragment
        // scroll and no state advance for a location that never happened.
        abandonNavigation(currentNavigation, to, write, false);
        return;
      }
      // This same-document navigation is committed. Native hash scrolling can
      // synchronously emit popstate; it must not abort the completed owner.
      if (currentNavigation === mostRecentNavigation) mostRecentNavigation = undefined;
      settleLocation(to, from, historyState);
      return;
    }
  }

  // The traversed entry is current, but its page is not rendered until the swap.
  if (navigationType === "traverse") setScrollSaveSuspended(true);

  // Set when the default loader already sent a formData request and cannot use
  // its response: a fallback load would be a second request (#4622).
  let submittedRequestUnusable = false;
  const prepEvent = await doPreparation(
    from,
    to,
    direction,
    navigationType,
    options.sourceElement,
    options.info,
    currentNavigation!.controller.signal,
    options.formData,
    defaultLoader,
  );
  if (!stillOwnsEntry() && currentNavigation === mostRecentNavigation) {
    mostRecentNavigation = undefined;
    setScrollSaveSuspended(false);
    notifyNavigationAborted(currentNavigation);
    return;
  }
  // The cancelable preparation event remains live while we wait for the
  // preceding transition. Never wait on it just to reject a failed load.
  function acceptPreparation(): boolean {
    if (currentNavigation !== mostRecentNavigation || prepEvent.signal.aborted) {
      notifyNavigationAborted(currentNavigation);
      return false;
    }
    const submitted = !!(options.formData || prepEvent.formData);
    if (
      !prepEvent.defaultPrevented &&
      navigationType !== "traverse" &&
      !mayShareEntry(from, prepEvent.to, prepEvent.newDocument, submitted)
    ) {
      if (submitted) markSubmittedRequestUnusable(prepEvent.to.href);
      prepEvent.preventDefault();
    }
    if (!prepEvent.defaultPrevented && !hasNativeSubmit(currentNavigation)) return true;

    // Abort listeners can synchronously supersede this owner, including via
    // native submission. Neither a POST nor its response may become a GET.
    notifyNavigationAborted(currentNavigation);
    if (currentNavigation !== mostRecentNavigation) return false;
    // Keep this traversal as the current owner until the fallback decision.
    // A queued successor or native submit can still take the entry.
    if (!stillOwnsEntry()) {
      mostRecentNavigation = undefined;
      setScrollSaveSuspended(false);
      return false;
    }
    if (
      !hasNativeSubmit(currentNavigation) &&
      !prepEvent.signal.aborted &&
      !submittedRequestUnusable &&
      !submitted &&
      !prepEvent.formData
    ) {
      if (navigationType === "traverse") {
        // Abort listeners can queue a winner for the next microtask. Decide
        // only after that checkpoint, using the later navigation, submit and
        // entry identity rather than the state at abort time.
        const owner = currentNavigation;
        const ownsEntry = stillOwnsEntry;
        queueMicrotask(() => {
          const superseded =
            owner.controller.signal.aborted ||
            (mostRecentNavigation !== undefined && mostRecentNavigation !== owner) ||
            hasNativeSubmit(owner) ||
            !ownsEntry();
          if (mostRecentNavigation === owner) mostRecentNavigation = undefined;
          if (superseded) {
            // A reserved POST or hard navigation can win without rendering.
            // Keep the pause while the live DOM still shows the page we left.
            if (!traversedEntryStillUnrendered()) setScrollSaveSuspended(false);
            return;
          }
          location.reload();
        });
      } else {
        mostRecentNavigation = undefined;
        if (options.history === "replace" || canReusePush()) location.replace(to.href);
        else location.href = to.href;
      }
    } else {
      mostRecentNavigation = undefined;
    }
    return false;
  }
  if (!acceptPreparation()) return;

  function markSubmittedRequestUnusable(href: string) {
    submittedRequestUnusable = true;
    // biome-ignore lint/suspicious/noConsole: allowed
    console.warn(
      "[zfb] submitted request to",
      href,
      "returned a response the router cannot display; the navigation was aborted and the request was not resent.",
    );
  }
  async function defaultLoader(preparationEvent: TransitionBeforePreparationEvent) {
    const href = preparationEvent.to.href;
    if (
      (options.formData || preparationEvent.formData) &&
      (!preparationEvent.formData ||
        !guaranteesRecovery() ||
        preparationEvent.to.origin !== location.origin)
    ) {
      preparationEvent.preventDefault();
      return;
    }
    const init: RequestInit = { signal: preparationEvent.signal };
    if (preparationEvent.formData) {
      init.method = "POST";
      let encoding = submissionEncodings.get(options);
      if (encoding === undefined) {
        const source = preparationEvent.sourceElement;
        const form = formOwnerOf(source);
        // `form` is null when the source has no form-owner API and no ancestor
        // form, or when the native `.form` value is null. An absent encoding
        // stays multipart FormData. text/plain is not serialized here:
        // handleSubmit leaves those POSTs to the browser before navigate(), and
        // an imperative navigate() call keeps FormData.
        const submitter = source != null && source !== form ? source : null;
        encoding = form != null ? selectedFormEncoding(form, submitter) : "multipart";
      }
      init.body =
        encoding === "urlencoded"
          ? urlEncodedFormEntries(preparationEvent.formData)
          : preparationEvent.formData;
    }
    const response = await fetchHTML(href, init);
    // If there is a problem fetching the new page, just do an MPA navigation to
    // it, unless the formData request was already sent (see markSubmittedRequestUnusable).
    if (response === null) {
      if (preparationEvent.formData) markSubmittedRequestUnusable(href);
      preparationEvent.preventDefault();
      return;
    }
    // if there was a redirection, show the final URL in the browser's address bar
    if (response.redirected) {
      const redirectedTo = new URL(response.redirected);
      // but do not redirect cross origin
      if (redirectedTo.origin !== preparationEvent.to.origin) {
        if (preparationEvent.formData) markSubmittedRequestUnusable(href);
        preparationEvent.preventDefault();
        return;
      }
      // preserve fragment
      const fragment = preparationEvent.to.hash;
      preparationEvent.to = redirectedTo;
      preparationEvent.to.hash = fragment;
    }

    parser ??= new DOMParser();

    preparationEvent.newDocument = parser.parseFromString(response.html, response.mediaType);
    // The next line might look like a hack,
    // but it is actually necessary as noscript elements
    // and their contents are returned as markup by the parser,
    // see https://developer.mozilla.org/en-US/docs/Web/API/DOMParser/parseFromString
    preparationEvent.newDocument.querySelectorAll("noscript").forEach((el) => el.remove());

    // Refuse an unusable response before preloading its styles. Check again
    // after preparation in case a custom loader replaces the document.
    if (
      !hasRouterMarker(preparationEvent.newDocument) ||
      (navigationType !== "traverse" &&
        !mayShareEntry(
          from,
          preparationEvent.to,
          preparationEvent.newDocument,
          !!preparationEvent.formData,
        ))
    ) {
      if (preparationEvent.formData) markSubmittedRequestUnusable(href);
      preparationEvent.preventDefault();
      return;
    }

    const links = preloadStyleLinks(preparationEvent.newDocument);
    if (links.length && !preparationEvent.signal.aborted) await Promise.all(links);

    // W3C2: prepareForClientOnlyComponents() goes here. Astro's DEV-only iframe
    // trick that hoists Vite per-component CSS for client:only islands does not
    // apply to zfb (W1B §13.5 — zfb islands inject CSS via the bundle), so the
    // call is intentionally absent rather than stubbed.
  }
  async function abortAndRecreateMostRecentTransition(): Promise<Transition> {
    if (mostRecentTransition) {
      if (mostRecentTransition.viewTransition) {
        try {
          mostRecentTransition.viewTransition.skipTransition();
        } catch {
          // might throw AbortError DOMException. Ignored on purpose.
        }
        try {
          // UpdateCallbackDone might already been settled, i.e. if the previous transition finished updating the DOM.
          // Could not take long, we wait for it to avoid parallel updates
          // (which are very unlikely as long as swap() is not async).
          await mostRecentTransition.viewTransition.updateCallbackDone;
        } catch {
          // There was an error in the update callback of the transition which we cancel.
          // Ignored on purpose
        }
      }
    }
    return (mostRecentTransition = { transitionSkipped: false });
  }

  const currentTransition = await abortAndRecreateMostRecentTransition();

  if (prepEvent.signal.aborted || !stillOwnsEntry()) {
    if (currentNavigation === mostRecentNavigation) {
      mostRecentNavigation = undefined;
      setScrollSaveSuspended(false);
    }
    if (currentTransition === mostRecentTransition) mostRecentTransition = undefined;
    notifyNavigationAborted(currentNavigation);
    return;
  }

  // Final eligibility window. No await or application event separates this
  // decision from the early history write. The subsequent non-cancelable
  // before-swap event runs with the active ViewTransition, as before.
  if (!acceptPreparation()) {
    if (currentTransition === mostRecentTransition) mostRecentTransition = undefined;
    return;
  }
  const preparedTarget = { href: prepEvent.to.href, document: prepEvent.newDocument };

  // A submitted form's request may already have changed server state, so a
  // rejected URL write can be neither retried as a document load nor followed
  // by an SPA swap. Its single history write is therefore deferred until the
  // final target is known — after zfb:before-swap, right before teardown — so
  // no early entry can strand the old page under an intermediate URL. That
  // write may push a new entry, which must not happen inside a native View
  // Transition callback (see below), so form navigations swap through the
  // simulated transition instead.
  const submittedForm = options.formData !== undefined || prepEvent.formData !== undefined;
  const useNativeViewTransition =
    supportsViewTransitions && !hasUAVisualTransition && !submittedForm;

  // Commit the SPA history entry BEFORE the transition's update callback runs.
  //
  // WebKit (all iOS browsers, incl. iOS Chrome) does not reliably commit a
  // distinct back/forward history entry when history.pushState() is issued
  // *inside* the document.startViewTransition() update callback: the URL bar
  // updates but no new entry is created, so a single Back press falls off the
  // site to the browser home (zudolab/zzmod#662). Committing the entry here —
  // outside the transition's update callback — makes WebKit create it; Chromium
  // is unaffected either way. The final write in updateDOM (inside the
  // callback) then has nothing left to do unless a zfb:before-swap listener
  // retargets `event.to`, in which case it replaces this entry.
  //
  // We use prepEvent.to (redirects are already resolved into it during
  // preparation) and write before the swap, while document.title is still the
  // old page's title — so the back entry keeps the correct (old-page) title.
  // Simulated cross-page fragment swaps defer the write (see below).
  //
  // Traverse (popstate) navigations carry historyState: the browser has already
  // moved, so they must NOT create a new entry here.
  let early: EarlyCommit = "none";
  // A simulated swap can defer a fragment write until after before-swap.
  // A veto then hands the URL to the browser from the original document,
  // avoiding a same-fragment replacement of an unrendered early entry.
  const deferFragment =
    !useNativeViewTransition && hasFragment(prepEvent.to) && !samePage(from, prepEvent.to);
  if (!submittedForm && !deferFragment) {
    const write = writeLocationEntry(
      currentNavigation,
      prepEvent.to,
      options,
      historyState,
      "none",
      false,
    );
    if (write.status === "lost") {
      if (currentTransition === mostRecentTransition) mostRecentTransition = undefined;
      if (currentNavigation === mostRecentNavigation) mostRecentNavigation = undefined;
      notifyNavigationAborted(currentNavigation);
      return;
    }
    if (write.status === "rejected") {
      // Nothing has been swapped or started yet: release the transition slot
      // and let the browser load the resolved destination itself.
      if (currentTransition === mostRecentTransition) mostRecentTransition = undefined;
      abandonNavigation(currentNavigation, prepEvent.to, write, true);
      return;
    }
    if (write.status !== "unchanged") early = write.status;
    if (write.status === "committed") {
      currentNavigation.awaitingSwap = true;
      setScrollSaveSuspended(true);
      if (write.ownsEntry)
        earlyPush = { owner: currentNavigation, current: captureEntryOwner(), reusable: false };
    }
  }
  const historyCommit: HistoryCommitPlan = {
    accepted: early === "committed" ? preparedTarget : undefined,
    stillOwnsEntry: early === "committed" ? captureEntryOwner() : stillOwnsEntry,
    early,
    insideNativeViewTransition: useNativeViewTransition,
    recoverByDocumentLoad: !submittedForm,
  };

  document.documentElement.setAttribute(DIRECTION_ATTR, prepEvent.direction);

  let domUpdateOutcome: DOMUpdateOutcome | undefined;

  if (useNativeViewTransition) {
    // This automatically cancels any previous transition
    // We also already took care that the earlier update callback got through
    currentTransition.viewTransition = document.startViewTransition(async () => {
      domUpdateOutcome = await updateDOM(
        prepEvent,
        options,
        currentNavigation,
        currentTransition,
        historyState,
        undefined,
        historyCommit,
      );
    });
    // A skipped native transition rejects ready even when its update callback
    // succeeds (or never runs). The browser does not mark ready as handled.
    // Update failures are reported through updateCallbackDone below.
    currentTransition.viewTransition.ready.catch(() => {});
  } else {
    // Simulation mode requires a bit more manual work.
    // Also used when PopStateEvent.hasUAVisualTransition indicates the browser already
    // provided a visual transition (e.g. Safari swipe gesture) — in that case, fallback
    // is "swap" to skip animations. Submitted forms use it too (see submittedForm).
    const updateDone = (async () => {
      // Immediately paused to set up the ViewTransition object for Fallback mode
      await Promise.resolve(); // hop through the micro task queue
      domUpdateOutcome = await updateDOM(
        prepEvent,
        options,
        currentNavigation,
        currentTransition,
        historyState,
        hasUAVisualTransition ? "swap" : getFallback(),
        historyCommit,
      );
      return undefined;
    })();

    // When the updateDone promise is settled,
    // we have run and awaited all swap functions and the after-swap event
    // This qualifies for "updateCallbackDone".
    //
    // For the build in ViewTransition, "ready" settles shortly after "updateCallbackDone",
    // i.e. after all pseudo elements are created and the animation is about to start.
    // In simulation mode the "old" animation starts before swap,
    // the "new" animation starts after swap. That is not really comparable.
    // Thus we go with "very, very shortly after updateCallbackDone" and make both equal.
    //
    // "finished" resolves after all animations are done.

    currentTransition.viewTransition = {
      updateCallbackDone: updateDone, // this is about correct
      ready: updateDone, // good enough
      // Finished promise could have been done better: finished rejects iff updateDone does.
      // Our simulation always resolves, never rejects.
      finished: new Promise((r) => (currentTransition.viewTransitionFinished = r as () => void)), // see end of updateDOM
      skipTransition: () => {
        currentTransition.transitionSkipped = true;
        // This cancels all animations of the simulation
        document.documentElement.removeAttribute(OLD_NEW_ATTR);
      },
      types: new Set<string>(), // empty by default
    };
  }
  // In earlier versions was then'ed on viewTransition.ready which would not execute
  // if the visual part of the transition has errors or was skipped
  currentTransition.viewTransition?.updateCallbackDone.then(
    async () => {
      if (domUpdateOutcome !== "swapped") return;
      await runScripts();
      // Mount new island markers introduced by the body swap. Fire-and-forget;
      // each island's scheduleHydrate call is async (idle / visible). Called after
      // runScripts() so any new mountIslands() registration from inline scripts in
      // the new page has already run. Called before onPageLoad() per W1B §12.2.
      mountNewIslands();
      onPageLoad();
      announce();
    },
    () => {}, // the await below reports genuine update callback errors
  );
  // finished.ready and finished.finally are the same for the simulation but not
  // necessarily for native view transition, where finished rejects when updateCallbackDone does.
  const clearTransition = () => {
    // exactOptionalPropertyTypes: true forbids assigning `undefined` to an optional
    // `viewTransition?: ViewTransition` slot — `delete` is the equivalent reset.
    delete currentTransition.viewTransition;
    if (currentTransition === mostRecentTransition) mostRecentTransition = undefined;
    if (currentNavigation === mostRecentNavigation) mostRecentNavigation = undefined;
    document.documentElement.removeAttribute(DIRECTION_ATTR);
    document.documentElement.removeAttribute(OLD_NEW_ATTR);
  };
  // A discarded finally() child would itself reject on an update error.
  currentTransition.viewTransition?.finished.then(clearTransition, clearTransition);
  try {
    // Compatibility:
    // In an earlier version we awaited viewTransition.ready, which includes animation setup.
    // Scripts that depend on the view transition pseudo elements should hook on viewTransition.ready.
    await currentTransition.viewTransition?.updateCallbackDone;
  } catch (e) {
    // This log doesn't make it worse than before, where we got error messages about uncaught exceptions, which can't be caught when the trigger was a click or history traversal.
    // Needs more investigation on root causes if errors still occur sporadically
    const err = e as Error;
    // biome-ignore lint/suspicious/noConsole: allowed
    console.log("[zfb]", err.name, err.message, err.stack);
  }
}

function routerEligible(): boolean {
  return supportsViewTransitions || getFallback() !== "none";
}

let navigateOnServerWarned = false;

export async function navigate(href: string, options?: Options) {
  if (inBrowser === false) {
    if (!navigateOnServerWarned) {
      // instantiate an error for the stacktrace to show to user.
      const warning = new Error(
        "The view transitions client API was called during a server side render. This may be unintentional as the navigate() function is expected to be called in response to user interactions. Please make sure that your usage is correct.",
      );
      warning.name = "Warning";
      // biome-ignore lint/suspicious/noConsole: allowed
      console.warn(warning);
      navigateOnServerWarned = true;
    }
    return;
  }
  const url = new URL(href, location.href);
  // An imperative body has no native submitter. Reject before disturbing
  // another navigation; assigning a URL would silently turn it into a GET.
  if (options?.formData && (url.origin !== location.origin || !guaranteesRecovery())) {
    throw new DOMException(
      "FormData navigation requires guaranteed same-origin traversal recovery",
      "NotSupportedError",
    );
  }
  noteNavigationOwnership();
  if (pendingWrite?.installed()) {
    const pending = pendingWrite;
    const current = captureEntryOwner();
    pending.successor?.(false);
    return new Promise<void>((resolve, reject) => {
      pending.successor = (run) => {
        if (!run || !current()) resolve();
        else navigate(url.href, options).then(resolve, reject);
      };
    });
  }
  if (!options?.formData && (!routerEligible() || requiresBoundary(url))) {
    // This path skips transition(), but a document load started by an abort
    // listener still supersedes the pending fallback. Aborting can re-enter too.
    if (mostRecentNavigation) {
      const navigation = abortAndRecreateMostRecentNavigation();
      if (navigation !== mostRecentNavigation) return;
      mostRecentNavigation = undefined;
      if (hasNativeSubmit(navigation)) return;
    }
    // Consume the superseded push just as a soft winner would. A refused
    // document load leaves that unrendered entry available to its successor.
    releaseScrollForBrowserNavigation(url.href);
    if (options?.history === "replace" || canReusePush()) {
      location.replace(url.href);
    } else {
      location.href = url.href;
    }
    return;
  }
  // `originalLocation` is seeded by init(); seed it here too so an init-less
  // caller never hands transition() an undefined "from" URL.
  ensureNavigationState();
  await transition("forward", originalLocation, url, options ?? {});
}

// onPopState, handleClick and handleSubmit are event handlers and cannot await
// a navigation. `void` detaches it on purpose: a rejection still reaches the
// page as an unhandledrejection.
function onPopState(ev: PopStateEvent) {
  // The browser moved to another entry; a stranded early entry is no longer
  // current, and neither is the entry of a traversal still loading.
  earlyPush = undefined;
  setScrollSaveSuspended(false);
  if (!transitionEnabledOnThisPage() && ev.state) {
    // The current page doesn't have View Transitions enabled
    // but the page we navigate to does (because it set the state).
    // Do a full page refresh to reload the client-side router from the new page.
    location.reload();
    return;
  }

  // History entries without state are created by the browser (e.g. for hash links)
  // Our view transition entries always have state.
  if (ev.state === null) {
    const to = new URL(location.href);
    if (!currentEntryUnrendered && !nullEntryNeedsRestore(to)) {
      // A fragment entry of the rendered document: the browser has already
      // handled it, and this URL is now where the router is. (A raw `?q=`
      // entry is not re-pointed: Back to the router's own entry of this
      // document must stay a same-page traverse.)
      if (documentKey(to) === documentKey(renderedLocation)) {
        originalLocation = to;
        // The browser made this entry (an address-bar fragment edit, a hash
        // link the router left alone) and it inherited "manual" from the
        // router's entry before it. Without a state the router has no
        // position to restore, so leave a reload or Back to the browser.
        // The setting belongs to this entry only (#5290).
        history.scrollRestoration = "auto";
      }
      // Detach before dispatch: an abort listener can synchronously navigate,
      // and that newer owner must survive this traversal's cleanup.
      const supersededNavigation = mostRecentNavigation;
      mostRecentNavigation = undefined;
      if (supersededNavigation) {
        supersededNavigation.controller.abort();
        notifyNavigationAborted(supersededNavigation);
      }
      return;
    }
    // The entry belongs to a page the live DOM no longer shows (A#frag after a
    // soft navigation to B, or /list?page=1#item after the router swapped in
    // ?page=2): restore it. Without an index the direction is unknowable, so
    // it takes derivePopDirection's safe default. (#4165, #4179)
    onUnindexedEntry = true;
    void transition(
      derivePopDirection(Number.NaN, currentHistoryIndex),
      originalLocation,
      to,
      {},
      null,
      ev.hasUAVisualTransition,
    );
    return;
  }
  const state: State = history.state;
  const nextIndex = state.index;
  const direction: Direction =
    onUnindexedEntry && nextIndex === currentHistoryIndex
      ? "forward"
      : derivePopDirection(nextIndex, currentHistoryIndex);
  onUnindexedEntry = false;
  // Only advance the tracked index when the entry carries a usable index.
  // After a bfcache restore the index can be missing/NaN; clobbering the
  // tracked value with NaN would poison every subsequent direction calc, so
  // keep the last known-good index in that case (see derivePopDirection).
  if (Number.isFinite(nextIndex)) {
    currentHistoryIndex = nextIndex;
  }
  void transition(
    direction,
    originalLocation,
    new URL(location.href),
    {},
    state,
    ev.hasUAVisualTransition,
  );
}

// Whether a stateless popstate entry names a document other than the one the
// live DOM shows (#4179). Compared against the RENDERED document, never the
// last-known URL that syncHistoryEntry() moves without rendering:
//   - another pathname: router-owned document navigation, restore it;
//   - the rendered pathname and search: a fragment entry, the browser's job;
//   - the rendered pathname, another search: restore it only if the router
//     itself rendered and left that document. Any other search is an app's
//     raw `pushState(null, "", "?q=…")`, which owns its own Back/Forward.
// Residual: a raw push of exactly a search the router rendered and left is
// restored too; app-owned entries should use syncHistoryEntry().
function nullEntryNeedsRestore(to: URL): boolean {
  if (to.pathname !== renderedLocation.pathname) return true;
  if (to.search === renderedLocation.search) return false;
  return departedDocuments.has(documentKey(to));
}

// Decide forward vs back from the popped entry's index against the last
// tracked index. Two desync cases a WebKit bfcache restore can produce:
//   - missing / NaN `next` (restored entry lost its index): handled explicitly
//     below — we cannot prove a forward move, so treat it as "back" (the safe
//     default; a forward misclassification is what makes Back skip to the wrong
//     page).
//   - `next === current` (index unchanged after a desync/replace): falls out of
//     the `>` comparison as "back" — not a forward navigation.
function derivePopDirection(nextIndex: number, trackedIndex: number): Direction {
  if (!Number.isFinite(nextIndex)) return "back";
  return nextIndex > trackedIndex ? "forward" : "back";
}

const onScrollEnd = () => {
  // A cancelled traversal handoff may leave B visible at A’s address.
  // Its scroll must not overwrite the saved position of the unrendered entry.
  if (currentEntryUnrendered || !samePage(originalLocation, new URL(location.href))) return;
  // NOTE: our "popstate" event handler may call `pushState()` or
  // `replaceState()` and then `scrollTo()`, which will fire "scroll" and
  // "scrollend" events. To avoid redundant work and expensive calls to
  // `replaceState()`, we simply check that the values are different before
  // updating.
  if (history.state && (scrollX !== history.state.scrollX || scrollY !== history.state.scrollY)) {
    updateScrollPosition({ scrollX, scrollY });
  }
};

// zfb-only addition (no Astro upstream — see file header "zfb-only additions").
// WebKit serves Back navigations after an SPA route change from the bfcache:
// the page is restored without re-evaluating this module or re-running init(),
// so `seedPageState()` below (which sets `currentHistoryIndex` from
// `history.state.index`) never re-runs and the tracked index can desync from
// the live history stack. A desynced index makes onPopState's direction calc
// misfire, so Back skips an entry. On a persisted (bfcache) restore we re-seed
// the tracked index and the `originalLocation` "from" URL from the live state,
// and restore scroll — mirroring that seed. This is a no-op on a normal load
// (`persisted` falsy/absent) and idempotent (re-seeding from the same state
// twice changes nothing and fires no transition).
const onPageShow = (ev: PageTransitionEvent) => {
  // Normal (non-bfcache) loads already ran init()'s seed; leave them be.
  if (!ev.persisted) return;
  // init() seeds `originalLocation` and `currentHistoryIndex` together; re-sync
  // both here so the next transition() gets the correct `from` URL (a stale
  // `originalLocation` would feed onPopState the wrong origin).
  originalLocation = new URL(location.href);
  // `renderedLocation` is deliberately NOT re-seeded: the bfcache restores the
  // DOM and this module's state together, so it still names the shown
  // document, while the URL may be a syncHistoryEntry() alias of it.
  currentEntryUnrendered = false;
  earlyPush = undefined;
  setScrollSaveSuspended(false);
  onUnindexedEntry = false;
  const index = history.state?.index;
  if (Number.isFinite(index)) {
    currentHistoryIndex = index;
  }
  if (history.state) {
    scrollTo({ left: history.state.scrollX, top: history.state.scrollY });
  }
};

// ---- initialization (folded out of module scope by #2436) ----

// Once-guard for the page-state phase of init(). Deliberately SEPARATE from the
// `initialized` latch below, because the two phases have different eligibility:
// this one runs on EVERY browser page — including one where view transitions
// are ineligible (no native support and fallback "none") — while the activation
// listeners are VT-gated. A single shared latch would either skip this phase
// forever after an ineligible early call, or latch activation on a page that
// never qualified for it. (#2436)
let pageStateSeeded = false;

/**
 * Everything module evaluation used to do for EVERY browser page, regardless
 * of view-transition eligibility: restore (or seed) this page's history entry
 * and its scroll position, and mark the scripts the initial page load already
 * executed so runScripts() does not re-run them after a swap.
 *
 * Called from init() BEFORE its eligibility early-return — that gating
 * asymmetry is load-bearing and predates the fold: a page with fallback "none"
 * still needs its history entry restored and its scripts marked. (#2436)
 */
function seedPageState(): void {
  if (pageStateSeeded) return;
  pageStateSeeded = true;

  if (history.state) {
    // Here we reloaded a page with history state
    // (e.g. history navigation from non-transition page or browser reload)
    // Adopt only a finite index — a foreign pre-init history.state (e.g. a
    // consumer's own replaceState({modal: true})) has no router index, and
    // adopting undefined would stamp the next push with NaN. Same guard as
    // ensureNavigationState() and onPageShow(). (#2436)
    const index = history.state.index;
    if (Number.isFinite(index)) currentHistoryIndex = index;
    // Skip the scroll restore when an init-less navigate()/syncHistoryEntry()
    // already ran on this page (navigationStateSeeded latched before init):
    // the entry it pushed is stamped scrollX/scrollY 0, and a late-activating
    // init() must not yank the already-scrolled viewport to the top. (#2436)
    if (!navigationStateSeeded && !scrollToRecoveredFragment()) {
      scrollTo({ left: history.state.scrollX, top: history.state.scrollY });
    }
  } else if (transitionEnabledOnThisPage()) {
    // This page is loaded from the browser address bar or via a link from extern,
    // it needs a state in the history
    safeReplaceState({ index: currentHistoryIndex, scrollX, scrollY }, "");
    history.scrollRestoration = "manual";
  }

  for (const script of document.getElementsByTagName("script")) {
    detectScriptExecuted(script);
    script.dataset["zfbExec"] = "";
  }
}

/**
 * Register the window-level navigation listeners. Called from init() only
 * after the view-transition eligibility check, and only once — the
 * `initialized` latch owns this phase.
 */
function registerNavigationListeners(): void {
  addEventListener("popstate", onPopState);
  addEventListener("load", onPageLoad);
  // Re-sync the tracked history index + scroll on a WebKit bfcache restore;
  // a no-op on normal loads. See onPageShow above.
  addEventListener("pageshow", onPageShow);
  // There's not a good way to record scroll position before a history back
  // navigation, so we will record it when the user has stopped scrolling.
  if ("onscrollend" in window) addEventListener("scrollend", onScrollEnd);
  else {
    // Keep track of state between intervals
    let intervalId: number | undefined, lastY: number, lastX: number, lastIndex: State["index"];
    const scrollInterval = () => {
      // The interval can outlive its document context — a test-env teardown or a
      // real page unload removes window/history before the 50ms tick. `typeof`
      // never throws even when the global is gone: stop the interval and bail
      // rather than dereferencing a torn-down global (the #1061 bug class; #1063).
      // In a real browser these globals always exist, so this path is test-env
      // only. clearInterval may itself be mid-teardown, so guard the call too.
      if (typeof window === "undefined" || typeof history === "undefined") {
        if (typeof clearInterval === "function") clearInterval(intervalId);
        intervalId = undefined;
        return;
      }
      // Check the index to see if a popstate event was fired
      if (lastIndex !== history.state?.index) {
        clearInterval(intervalId);
        intervalId = undefined;
        return;
      }
      // Check if the user stopped scrolling
      if (lastY === scrollY && lastX === scrollX) {
        // Cancel the interval and update scroll positions
        clearInterval(intervalId);
        intervalId = undefined;
        onScrollEnd();
        return;
      } else {
        lastY = scrollY;
        lastX = scrollX;
      }
    };
    // We can't know when or how often scroll events fire, so we'll just use them to start intervals
    addEventListener(
      "scroll",
      () => {
        if (intervalId !== undefined) return;
        lastIndex = history.state?.index;
        lastY = scrollY;
        lastX = scrollX;
        intervalId = window.setInterval(scrollInterval, 50);
      },
      { passive: true },
    );
  }
}

// ---- W3C3: click + form intercept, public idempotent init() ----

// Returns true when the modifier-key combo or mouse button means "open in new tab / download".
// Matches Astro's `leavesWindow` helper in ClientRouter.astro.
const leavesWindow = (ev: MouseEvent): boolean =>
  (ev.button !== undefined && ev.button !== 0) || // non-left-click
  ev.metaKey || // new tab (Mac)
  ev.ctrlKey || // new tab (Windows/Linux)
  ev.altKey || // download
  ev.shiftKey; // new window

let modifiedFormActivation: { click: MouseEvent; path: EventTarget[] } | undefined;
let modifiedFormActivationTimer: ReturnType<typeof setTimeout> | undefined;

function clearModifiedFormActivation(): void {
  clearTimeout(modifiedFormActivationTimer);
  modifiedFormActivationTimer = undefined;
  modifiedFormActivation = undefined;
}

// WHATWG encoding keywords, matched ASCII-case-insensitively and not trimmed.
const FORM_URLENCODED = "application/x-www-form-urlencoded";
const FORM_MULTIPART = "multipart/form-data";
const FORM_TEXT_PLAIN = "text/plain";

type FormBodyEncoding = "urlencoded" | "multipart" | "text/plain";

// The body encoding a routed form submission selected at decision time, keyed
// by that navigation's own options object. Browsers select it before firing
// `formdata`, so a listener's later attribute change must not reach the POST
// body, and a zfb:before-preparation listener replacing formData keeps it
// (#4616). An imperative navigate() has no entry and derives it from the source.
const submissionEncodings = new WeakMap<Options, FormBodyEncoding>();

function asciiLower(value: string): string {
  let out = "";
  for (let i = 0; i < value.length; i++) {
    const code = value.charCodeAt(i);
    out += code >= 65 && code <= 90 ? String.fromCharCode(code + 32) : value.charAt(i);
  }
  return out;
}

// Content attributes, not IDL properties. A control named "enctype" can shadow
// the property; the prototype NamedNodeMap still sees the attribute.
function contentAttribute(element: Element, name: string): string | null {
  const attributes = Reflect.get(Element.prototype, "attributes", element) as NamedNodeMap | null;
  return attributes?.getNamedItem(name)?.value ?? null;
}

// Brand check through Element.prototype getters: unlike tagName it cannot be
// shadowed by a named control, and unlike instanceof it accepts a form adopted
// from another realm (e.g. created in an iframe document).
function isHtmlFormElement(target: EventTarget | null | undefined): target is HTMLFormElement {
  try {
    return (
      Reflect.get(Element.prototype, "localName", target) === "form" &&
      Reflect.get(Element.prototype, "namespaceURI", target) === "http://www.w3.org/1999/xhtml"
    );
  } catch {
    // Not an Element: the getter rejects the receiver.
    return false;
  }
}

// The native form-owner getter lives on the control's own prototype. Adoption
// updates ownerDocument without switching that prototype, so `instanceof
// HTMLElement` rejects a real submitter while this getter still returns its
// owner. Null is authoritative: do not replace it with an ancestor form.
// https://html.spec.whatwg.org/multipage/form-control-infrastructure.html#form-owner
function nativeFormOwner(source: object): HTMLFormElement | null | undefined {
  try {
    let proto: object | null = Object.getPrototypeOf(source);
    while (proto) {
      const desc = Object.getOwnPropertyDescriptor(proto, "form");
      if (desc) {
        if (typeof desc.get !== "function") return undefined;
        try {
          const owner = desc.get.call(source);
          return isHtmlFormElement(owner) ? owner : null;
        } catch {
          return null;
        }
      }
      proto = Object.getPrototypeOf(proto);
    }
  } catch {
    return undefined;
  }
  return undefined;
}

// Like the form-owner getter above, read `type` through the control's own
// prototype so an adopted control keeps its native (normalized) type state.
function nativeControlType(control: object): unknown {
  try {
    let proto: object | null = Object.getPrototypeOf(control);
    while (proto) {
      const getter = Object.getOwnPropertyDescriptor(proto, "type")?.get;
      if (getter) return getter.call(control);
      proto = Object.getPrototypeOf(proto);
    }
  } catch {
    // Not a form control: the getter rejects the receiver.
  }
  return undefined;
}

// `new FormData(form, submitter)` throws unless the submitter is still a submit
// button whose form owner is `form`. An earlier form submit listener can remove,
// reassociate or retype it, while native submission keeps the original
// submitter. Judged at this checkpoint only, so a restored submitter proceeds.
// https://xhr.spec.whatwg.org/#dom-formdata
function isSubmitButtonOf(submitter: object, form: HTMLFormElement): boolean {
  let localName: unknown;
  try {
    if (
      Reflect.get(Element.prototype, "namespaceURI", submitter) !== "http://www.w3.org/1999/xhtml"
    )
      return false;
    localName = Reflect.get(Element.prototype, "localName", submitter);
  } catch {
    return false;
  }
  if (localName !== "button" && localName !== "input") return false;
  const type = nativeControlType(submitter);
  if (type !== "submit" && !(localName === "input" && type === "image")) return false;
  return isSameNodeAs(nativeFormOwner(submitter), form);
}

// happy-dom returns a form's Proxy from the owner getter but dispatches with
// the raw target; its proxied methods bind to that target. In a browser a
// non-identical node is a different node, so the fallback stays false (or
// throws on a shadowing named control).
function isSameNodeAs(node: object | null | undefined, other: Node): boolean {
  if (node === other) return true;
  try {
    return node != null && (node as { isSameNode(node: Node): boolean }).isSameNode(other) === true;
  } catch {
    return false;
  }
}

function ancestorForm(source: object): HTMLFormElement | null {
  try {
    const closest = (source as { closest?: unknown }).closest;
    if (typeof closest !== "function") return null;
    const found = closest.call(source, "form");
    return isHtmlFormElement(found) ? found : null;
  } catch {
    return null;
  }
}

// Read through Node.prototype: a control named "isConnected" shadows the form's
// own property ([LegacyOverrideBuiltIns]).
function isConnectedNode(node: Node): boolean {
  try {
    return Reflect.get(Node.prototype, "isConnected", node) === true;
  } catch {
    return false;
  }
}

// Native submission targets the navigable of the form's current node document,
// so a form moved into another document is no longer this router's. Read through
// Node.prototype: a control named "ownerDocument" shadows the form's own property.
function inThisDocument(node: Node): boolean {
  let owner: unknown;
  try {
    owner = Reflect.get(Node.prototype, "ownerDocument", node);
  } catch {
    return false;
  }
  return isSameNodeAs(owner as object | null, document);
}

function formOwnerOf(source: EventTarget | null | undefined): HTMLFormElement | null {
  if (isHtmlFormElement(source)) return source;
  if (source == null || typeof source !== "object") return null;
  const native = nativeFormOwner(source);
  if (native !== undefined) return native;
  return ancestorForm(source);
}

// Submitter formenctype wins when the attribute is present, including when it is
// empty. Otherwise the form enctype. When neither attribute exists, keep the
// multipart FormData default (Astro 4 compatibility, not the HTML initial value).
// An explicit empty or unrecognized keyword selects URL-encoded.
function selectedFormEncoding(form: HTMLFormElement, submitter: Element | null): FormBodyEncoding {
  const submitterValue =
    submitter != null && submitter !== form ? contentAttribute(submitter, "formenctype") : null;
  const raw = submitterValue !== null ? submitterValue : contentAttribute(form, "enctype");
  if (raw === null) return "multipart";
  const keyword = asciiLower(raw);
  if (keyword === FORM_URLENCODED) return "urlencoded";
  if (keyword === FORM_MULTIPART) return "multipart";
  if (keyword === FORM_TEXT_PLAIN) return "text/plain";
  return "urlencoded";
}

// Standalone CR or LF becomes CRLF; existing CRLF pairs are kept.
function normalizeFormNewlines(value: string): string {
  return value.replace(/\r\n|\r|\n/g, "\r\n");
}

// UTF-8 URL-encoded entry conversion: File values become their names, then names
// and values get CRLF newlines. FormData(form) leaves both to serialization.
// https://html.spec.whatwg.org/multipage/form-control-infrastructure.html#converting-an-entry-list-to-a-list-of-name-value-pairs
function urlEncodedFormEntries(formData: FormData): URLSearchParams {
  const params = new URLSearchParams();
  formData.forEach((value, name) => {
    params.append(
      normalizeFormNewlines(name),
      normalizeFormNewlines(typeof value === "string" ? value : value.name),
    );
  });
  return params;
}

function handleClick(ev: MouseEvent): void {
  let link: EventTarget | null = ev.target;

  clearModifiedFormActivation();
  if (leavesWindow(ev)) {
    // Dispatch clears composedPath before button activation; capture it now.
    modifiedFormActivation = { click: ev, path: ev.composedPath() };
    // A task preserves trusted click activation; a microtask can precede submit.
    modifiedFormActivationTimer = setTimeout(clearModifiedFormActivation, 0);
  }

  // Shadow DOM: prefer composedPath target over ev.target.
  if (ev.composed) {
    link = ev.composedPath()[0] ?? link;
  }

  // Walk up to the nearest <a>, <area>, or <svg:a>.
  if (link instanceof Element) {
    link = link.closest("a, area");
  }

  if (
    !(link instanceof HTMLAnchorElement) &&
    !(link instanceof SVGAElement) &&
    !(link instanceof HTMLAreaElement)
  ) {
    return;
  }

  const linkEl = link as HTMLAnchorElement | SVGAElement | HTMLAreaElement;
  // Chromium applies the first base target to both missing and explicitly empty HTML targets.
  const linkTarget =
    linkEl instanceof HTMLElement
      ? linkEl.getAttribute("target") ||
        document.querySelector("base[target]")?.getAttribute("target") ||
        ""
      : (linkEl as SVGAElement).target.baseVal;
  // HTML .href is already absolute. SVG href.baseVal is the raw href, or
  // xlink:href when href is absent. Resolve that once against the element's
  // base URI and pass the same absolute URL to the origin check and navigate().
  // https://www.w3.org/TR/SVG2/linking.html#processingURL-absolute
  const rawHref =
    linkEl instanceof HTMLElement ? linkEl.href : (linkEl as SVGAElement).href.baseVal;
  if (!rawHref) return;
  const href = linkEl instanceof HTMLElement ? rawHref : new URL(rawHref, linkEl.baseURI).href;
  const origin = new URL(href).origin;

  if (
    // data-zfb-reload: caller wants a full browser reload, not a SPA transition.
    (linkEl as HTMLElement).dataset["zfbReload"] !== undefined ||
    // download attribute: let browser handle download.
    linkEl.hasAttribute("download") ||
    // Non-self target opens in a new context — skip.
    (linkTarget && linkTarget.toLowerCase() !== "_self") ||
    // Cross-origin: not ours to handle.
    origin !== location.origin ||
    // Modifier key / non-left-click combo: user wants new tab / window / download.
    leavesWindow(ev) ||
    // Another handler already handled this event.
    ev.defaultPrevented
  ) {
    if (nativeClickLeavesCurrentDocument(ev, linkEl, href, linkTarget)) {
      releaseScrollUnlessDispatchCancels(ev, href);
    }
    return;
  }

  // Leave ordinary links to the browser. Explicit replacement and a pending
  // owner still need navigate() to preserve intent and supersede older work.
  if (
    (!routerEligible() || requiresBoundary(new URL(href))) &&
    !mostRecentNavigation &&
    linkEl.getAttribute("data-zfb-history") !== "replace"
  ) {
    releaseScrollUnlessDispatchCancels(ev, href);
    return;
  }
  ev.preventDefault();
  void navigate(href, {
    // data-zfb-history="replace" opts a link into replaceState instead of pushState.
    history: (linkEl as HTMLElement).dataset["zfbHistory"] === "replace" ? "replace" : "auto",
    sourceElement: linkEl,
  });
}

function hasNativeSubmit(navigation: Navigation): boolean {
  return (
    navigation.nativeSubmits?.some(
      (event) =>
        !event.defaultPrevented &&
        isHtmlFormElement(event.target) &&
        isConnectedNode(event.target) &&
        inThisDocument(event.target),
    ) ?? false
  );
}

function handleSubmit(ev: SubmitEvent): void {
  const form = ev.target;
  // A plain Event (not a SubmitEvent) has no submitter property at all.
  const submitter = (ev.submitter ?? null) as HTMLElement | null;

  // If the submit was triggered by a modifier-key click, treat as normal browser submit.
  const clickedWithKeys =
    submitter !== null &&
    modifiedFormActivation?.click.defaultPrevented === false &&
    modifiedFormActivation.path.includes(submitter);
  clearModifiedFormActivation();

  // Named or id'd controls shadow form instance properties (tagName, dataset,
  // getAttribute, action, ...), so classify by brand and read content attributes.
  // https://html.spec.whatwg.org/multipage/forms.html#the-form-element
  if (!isHtmlFormElement(form) || ev.defaultPrevented || clickedWithKeys) return;

  const formAction = contentAttribute(form, "action");
  const target =
    (submitter?.getAttribute("formtarget") ?? contentAttribute(form, "target")) ||
    document.querySelector("base[target]")?.getAttribute("target") ||
    "";
  // Chromium falls back to base target for empty targets, including an empty submitter override.
  // Only _self/default belong to this router; other browsing contexts stay native.
  if (target !== "" && target.toLowerCase() !== "_self") return;

  // Resolve method: submitter formmethod attr overrides form method, fallback to "get".
  const rawMethod = (
    submitter?.getAttribute("formmethod") ??
    contentAttribute(form, "method") ??
    ""
  ).toLowerCase();
  // HTML enumerated methods default to GET for empty/invalid values, without trimming.
  const method = rawMethod === "post" || rawMethod === "dialog" ? rawMethod : "get";

  // The "dialog" method is a special keyword used within <dialog> elements —
  // https://html.spec.whatwg.org/multipage/form-control-infrastructure.html#attr-fs-method
  if (method === "dialog") return;

  // Observe same-context native ownership without preventing submission.
  // Check defaultPrevented only after the nested submit dispatch completes.
  if (mostRecentNavigation && !mostRecentNavigation.domCommitStarted) {
    (mostRecentNavigation.nativeSubmits ??= []).push(ev);
  }
  if (
    contentAttribute(form, "data-zfb-reload") !== null ||
    !routerEligible() ||
    !guaranteesRecovery()
  ) {
    if (nativeSubmitLeavesCurrentDocument(ev, form, submitter)) {
      const action = new URL(
        submitter?.getAttribute("formaction") ?? formAction ?? document.URL,
        document.baseURI,
      );
      releaseScrollUnlessDispatchCancels(ev, action.href);
    }
    return;
  }

  const rawAction = submitter?.getAttribute("formaction") ?? formAction;
  // Empty actions use the document URL, not its base URL (including for an empty override).
  const action = new URL(rawAction || document.URL, document.baseURI);
  if (location.origin !== action.origin) {
    // No SPA transition in these cases — let browser handle it.
    if (nativeSubmitLeavesCurrentDocument(ev, form, submitter)) {
      releaseScrollUnlessDispatchCancels(ev, action.href);
    }
    return;
  }

  // happy-dom reports the form itself as the submitter of a submitter-less
  // requestSubmit(); browsers report null.
  const entrySubmitter = submitter !== null && isSameNodeAs(submitter, form) ? null : submitter;
  // Selected now, with method and action, before any formdata listener runs;
  // the loader encodes the POST body with this value (#4616).
  const encoding = method === "post" ? selectedFormEncoding(form, entrySubmitter) : null;
  // POST text/plain stays a single native submission. Decide before FormData
  // and preventDefault so the router never owns the request.
  // https://html.spec.whatwg.org/multipage/form-control-infrastructure.html#attr-fs-enctype
  if (encoding === "text/plain") {
    if (nativeSubmitLeavesCurrentDocument(ev, form, submitter)) {
      releaseScrollUnlessDispatchCancels(ev, action.href);
    }
    return;
  }

  // Native submission abandons a form that "cannot navigate" (is disconnected)
  // after the submit event and again after building the entry list; a formdata
  // listener can remove it during construction. Decline without preventDefault()
  // so the browser applies its own abort. No latch: a reinserted form proceeds.
  // A form moved into another document is declined at both checkpoints too, so
  // the browser submits it from that document (#4617).
  // https://html.spec.whatwg.org/multipage/form-control-infrastructure.html#form-submission-algorithm
  if (!isConnectedNode(form) || !inThisDocument(form)) return;
  // Decline an invalidated submitter before FormData and preventDefault(); the
  // browser's own submission still owns it.
  if (entrySubmitter !== null && !isSubmitButtonOf(entrySubmitter, form)) {
    if (nativeSubmitLeavesCurrentDocument(ev, form, submitter)) {
      releaseScrollForBrowserNavigation(action.href);
    }
    return;
  }
  const formData = new FormData(form, entrySubmitter ?? undefined);
  if (!isConnectedNode(form) || !inThisDocument(form)) return;
  if (!guaranteesRecovery() || !routerEligible()) {
    releaseScrollForBrowserNavigation(action.href);
    return;
  }
  const options: Options = { sourceElement: submitter ?? form };
  if (encoding === null) {
    action.search = urlEncodedFormEntries(formData).toString();
  } else {
    options.formData = formData;
    submissionEncodings.set(options, encoding);
  }

  ev.preventDefault();
  void navigate(action.href, options);
}

export interface InitOptions {
  /** Reserved for forward-compat with Astro's prefetch integration. Ignored in v1. */
  prefetchAll?: boolean;
}

// Guard flag — ensures the activation listeners (popstate/load/pageshow/scroll
// plus click + submit) are registered only once even if init() is called
// multiple times (e.g. two <ClientRouter> mounts on the same page).
let initialized = false;

/**
 * Bootstrap the client router on this page: restore its history entry, mark
 * the already-executed scripts, and wire up the navigation, click and
 * form-submit listeners. Safe to call multiple times — each of the two phases
 * runs at most once (idempotent).
 *
 * Evaluating this module does nothing; every side effect the router performs
 * at startup happens here (#2436). Two once-guards rather than one, because
 * the phases have different eligibility — see `pageStateSeeded`.
 *
 * @param _options - Forward-compat hook matching Astro's init() signature. Ignored in v1.
 */
export function init(_options?: InitOptions): void {
  if (!inBrowser) return;

  if (documentBelongsToAnotherEntry()) {
    location.reload();
    return;
  }

  // Phase 1 — runs on every browser page, even a view-transition-ineligible
  // one, and therefore BEFORE the eligibility early-return below.
  seedPageState();

  if (initialized) return;

  // Phase 2 — activation. Latch the guard only AFTER this eligibility check:
  // an ineligible early call (fallback "none" and no native view transitions)
  // must not permanently latch `initialized`, or a later legitimately-eligible
  // init() would no-op forever.
  // Even without native VT, a participating document must independently
  // recover existing shared entries. Clicks and forms stay eligibility-gated.
  if (!routerEligible() && !guaranteesRecovery()) return;

  initialized = true;

  // Where we came from, for the first transition() of this page. Re-seeded
  // unconditionally at activation (as module evaluation used to do), so it
  // reflects the URL at activation time even if an init-less navigate() or
  // syncHistoryEntry() already primed it via ensureNavigationState(). The
  // rendered document is seeded only once: after an init-less
  // syncHistoryEntry() the URL is an alias, not the document in the DOM.
  if (!navigationStateSeeded) renderedLocation = new URL(location.href);
  navigationStateSeeded = true;
  originalLocation = new URL(location.href);
  currentEntryUnrendered = false;
  earlyPush = undefined;
  setScrollSaveSuspended(false);
  onUnindexedEntry = false;

  registerNavigationListeners();

  document.addEventListener("click", handleClick);
  document.addEventListener("submit", handleSubmit as EventListener);

  // Prefetch hook intentionally omitted from v1 — see https://github.com/zudolab/zudo-doc/issues/1527
  // (Followup tracker for porting Astro prefetch module).
}
