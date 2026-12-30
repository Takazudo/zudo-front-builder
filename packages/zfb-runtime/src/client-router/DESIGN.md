# Client router design notes

The client router is a port of Astro's ClientRouter. These sections of the
original port spec (zudolab/zudo-doc#1512, 2026-05-07) still describe live
behavior, and the code cites them by section number: the persist directive (4),
the island-lifecycle contract (12) and the deviations from the source router
(15). The rest of the spec was removed after #5218; it remains in Git history.

## 4. Persist directive name (decision #4)

**Decision:** `data-zfb-transition-persist="<id>"` — direct mirror of Astro's `data-astro-transition-persist`.

**Collision grep result (mandatory check):**

```
$ rg -n "data-zfb-transition-persist|zfb:transition" \
    <consumer-checkout> \
    <zfb-checkout> 2>/dev/null
(empty)
```

**No collisions in either codebase.** Name is safe to commit.

Companion attribute (mirrors Astro's `data-astro-transition-persist-props`):

- `data-zfb-transition-persist-props="false"` — when present, the swap function copies new `props` into the persisted island marker so it can re-render with refreshed data. Default behavior (attribute absent or `"false"`) IS to copy. Astro's `shouldCopyProps` returns `true` when the value is `null` (absent) or `"false"`, both meaning "copy". Replicate verbatim.

## 12. Island-lifecycle contract (decision #12) — CRITICAL

This is the load-bearing decision. W3D implements against this; W6B writes tests against this.

### 12.1 Background — current zfb island bootstrap

(Read from `packages/zfb/src/runtime.ts` lines 240–414.)

zfb's `mountIslands(manifest)` is called once at script load. It:

1. `document.querySelectorAll("[data-zfb-island]")` — for SSR-hydrated islands, calls `scheduleMount(..., "hydrate")`.
2. `document.querySelectorAll("[data-zfb-island-skip-ssr]")` — for SSR-skip islands (Astro `client:only`-equivalent), calls `scheduleMount(..., "render")`.

`scheduleMount` is guarded by two module-level WeakSets: `mounted` (already mounted) and `pending` (dynamic-import in flight). Each guard is keyed by `Element`. If an element passes both guards, the manifest is consulted and either an inline `mount()` is called (shared-bundle path) or a dynamic `import(url)` chain runs (per-island bundle path).

`scheduleHydrate(target, when, fire)` defers the actual mount based on `data-when` (`"load"`, `"idle"`, `"visible"`).

**Idempotency status:** `mountIslands` IS already idempotent at the *element* level: a given DOM element is mounted at most once. **But it is NOT idempotent at the document level after a body swap** — see 12.3.

### 12.2 Re-hydration after `swapBodyElement`

**Contract:** after `swap-functions.ts:swap(doc)` finishes (which invokes `swapBodyElement`), the client-router router code MUST trigger an island re-bootstrap walk on the new body before dispatching `zfb:after-swap`.

**Implementation requirement (W3D):**

1. Add a new public entry point in `@takazudo/zfb`'s runtime export: `mountNewIslands()` (or similar) that walks ONLY the current document body for `[data-zfb-island]` and `[data-zfb-island-skip-ssr]` markers and runs `scheduleMount` against them. It re-uses the same module-level `mounted` and `pending` WeakSets.
   - **Why a new function vs. just calling `mountIslands(manifest)` again:** the existing `mountIslands` requires the manifest to be passed by the caller. The router should not need to know the manifest. Solution: store the manifest on first call (as a module-level captured `lastManifest` variable inside `mountIslands`) and expose `mountNewIslands()` that re-uses the captured value. **Named technical cause:** the router lives in `@takazudo/zfb-runtime`, the islands runtime lives in `@takazudo/zfb`; passing the manifest through the swap event would require either widening the event API or threading manifest into router options. The captured-manifest pattern keeps the boundary clean and matches the existing module-level singleton design (`mounted`, `pending`, `importImpl`).

2. Call `mountNewIslands()` from inside `client-router/router.ts`'s `runScripts` step or immediately after `triggerEvent('zfb:after-swap')`. The exact ordering: run AFTER `swap()` mutates the DOM, AFTER `runScripts()` re-runs new inline scripts (so any new `mountIslands` registration the new page might have done at script-evaluation time has executed), and BEFORE `triggerEvent('zfb:page-load')`. **Pin point:** call `mountNewIslands()` between `runScripts()` and `onPageLoad()` in router's `currentTransition.viewTransition?.updateCallbackDone.finally(...)` block.

3. The dispatch is fire-and-forget; mount scheduling happens asynchronously (idle / visible) after this point and is not awaited.

### 12.3 Persisted islands — recommendation by zone

Per `swapBodyElement` (lines 87–137), elements carrying `data-zfb-transition-persist` are physically moved from the old body into the new body via DOM `moveBefore` (Chrome 133+) or `appendChild` + `replaceWith`. They are NOT detached and re-rendered.

For islands specifically (Astro's branch around line 124–132 detects `astro-island` by `localName`), Astro copies the new `props` attribute onto the persisted element when the new HTML had different props, then sets a `ssr` attribute to trigger re-render.

**zfb has no `astro-island` custom element.** zfb's Island wrapper renders a plain `<div data-zfb-island="ComponentName" data-when="..." data-props="...">`. So the persist-merge branch keys differently:

```
// Replace Astro's:
//   if (newTarget.localName === 'astro-island' && shouldCopyProps(...) && !isSameProps(...)) {
//     el.setAttribute('ssr', '');
//     el.setAttribute('props', newTarget.getAttribute('props')!);
//   }
// With zfb equivalent:
//   if (newTarget.matches('[data-zfb-island]') && shouldCopyProps(...) && !isSameProps(...)) {
//     el.setAttribute('data-props', newTarget.getAttribute('data-props')!);
//     // Trigger re-render — see 12.3 zone-by-zone below for what "trigger" means.
//   }
```

**Named technical cause for the deviation:** Astro's `<astro-island>` is a custom element; it observes the `props` attribute mutation via its `connectedCallback` / `MutationObserver` and re-runs `hydrate` when `ssr` is re-set. zfb's `<div data-zfb-island>` is NOT a custom element — it's a marker div. There is no auto re-render trigger; we must explicitly invoke the mount path again.

#### 12.3.1 Zones

- **Sidebar / header / footer / nav (chrome zones):** persisted via `data-zfb-transition-persist="<stable-id>"`. Recommendation **(a) skipped entirely** — DOM continuity preserved, component instance preserved, internal Preact state (e.g. expanded/collapsed nav state, focused item, scroll position inside scrollable nav) preserved. NO props refresh. The new body's matching marker is discarded by `swapBodyElement`'s `newTarget.remove()` step.
  - Boundary signal: site-chrome islands. Examples in zudo-doc: `sidebar-tree.tsx`, `theme-toggle.tsx`, `mobile-toc.tsx`. These never need fresh props per page; their state IS the user's reading session.

- **Content-area islands (`toc.tsx`, `doc-history.tsx`, `find-bar.tsx`, etc.):** Recommendation **(b) re-rendered with new props from the new HTML** — the user navigated to a new doc, so the TOC headings, history dropdown, etc. should reflect the new page. Implementation: do NOT carry `data-zfb-transition-persist` on these. Let `swapBodyElement` discard them with the old body, and let `mountNewIslands()` mount the fresh marker from the new body.
  - Boundary signal: anything whose props are derived from the current page's frontmatter or content.

- **Hybrid case — content-area islands that DO want state preservation across navs (rare):** carry `data-zfb-transition-persist` AND `data-zfb-transition-persist-props` (default — copy props). The persist-merge branch (above) updates `data-props` on the surviving element. W3D MUST then call `scheduleMount` against the persisted element with the new props so the component re-renders. Concretely: after the persist-merge branch updates `data-props`, push the affected element into a "needs-remount" queue, then in `mountNewIslands()` clear the `mounted` WeakSet entry for those queued elements before walking. **Caveat:** this is a niche path; if no zudo-doc island opts in for v1, W3D MAY mark this branch as `// TODO post-v1` with a unit test asserting it throws or no-ops cleanly. **Recommended for v1: leave the niche path unimplemented.** Document the gap in the v1 release notes.

  > **Post-spec note (2026-07, issue #1389):** SHIPPED — the hybrid path is now
  > implemented, not left unimplemented. The "needs-remount queue" is realized
  > **through the DOM**, not an in-memory array: `swapBodyElement`'s persist-merge
  > branch marks the surviving element with a `data-zfb-island-remount` attribute
  > (and refreshes `data-props`), and `@takazudo/zfb`'s `mountNewIslands()` consumes
  > that flag in `clearMountedForRemount()` — it fires the stale instance's unmount
  > thunk, drops the `mounted` entry, strips the flag, and lets the following
  > `scheduleMount` re-mount with the new props. A cross-package in-memory queue is
  > impossible because the `mounted` map is module-private to `runtime.ts` (a
  > different package from the swap functions); the flagged DOM node IS the queue.
  > The original Astro port set a bare `ssr` attribute here that nothing consumed
  > (zfb islands are marker divs, not `<astro-island>` custom elements) — #1389
  > replaces it with the namespaced `data-zfb-island-remount` flag and wires the
  > consumer.
  >
  > **Post-spec update (2026-07, issue #1432):** the niche mid-import/deferred
  > gaps in that consumer are fixed. If a URL-bundle island is still importing
  > when the swap refreshes `data-props`, the pending import consumes the flag
  > after resolution and re-reads the refreshed props before mounting. If an
  > already-mounted deferred island is flagged for a props-change remount,
  > `mountNewIslands()` bypasses the deferred scheduler for the replacement mount
  > so the island is not left blank while waiting for idle/visible/media to fire
  > again. Ordinary first-time deferred hydration remains deferred.
  >
  > **Post-spec update (2026-10, issue #4097):** a retained island that has never
  > mounted still obeys `when` after its props change. It keeps a pending render
  > intent across navigation cancellation and repeat scans, then renders the
  > latest props over retained DOM when its first-mount condition fires. Only a
  > live root's replacement bypasses deferred scheduling.

#### 12.3.2 Boundary table (W3D pins this)

| Island | Persist? | Persist-props? | Behavior |
|--------|----------|----------------|----------|
| sidebar-tree | yes | no (state survives) | (a) DOM kept, no remount |
| sidebar-toggle | yes | no | (a) |
| theme-toggle | yes | no | (a) |
| mobile-toc | yes | no | (a) |
| ai-chat-modal | yes | no | (a) |
| toc | no | n/a | (b) discarded; remount fresh |
| doc-history | no | n/a | (b) |
| find-bar | yes (search state survives navs) | no | (a) |
| design-token-tweak panel | yes | no | (a) |

W3D applies this table by writing or updating `data-zfb-transition-persist="<id>"` attributes on the relevant island markers in zudo-doc's layout components. Stable ID convention: kebab-case island-component name (`sidebar-tree`, `theme-toggle`, etc.).

### 12.4 Idempotency of global island bootstrap

**Current state:** `mountIslands` IS idempotent per-element (WeakSet). It is NOT idempotent across full document re-walks because:

1. The WeakSets are module-level, so a re-call of `mountIslands(manifest)` with the same manifest re-walks the document but skips already-mounted elements. **Safe.**
2. **But:** if `mountIslands` is called from a per-page inline script (rather than once at the global runtime entry), each navigation that swaps in a new inline `mountIslands(...)` call from the new page's HTML would re-walk and re-mount any new markers — also safe per-element, but the manifest reference might differ.

**Conclusion for W3D:** confirm that `mountIslands` is called exactly ONCE at global runtime entry (the runtime bundle, `islands-runtime-<hash>.js`), NOT per-page-inline. Then introduce `mountNewIslands()` (no manifest arg) that captures the same manifest and is callable from the router. **If the current zfb pipeline embeds `mountIslands(...)` per page inline, fix it as part of W3D**: refactor to a single global call + module-level captured manifest.

### 12.5 Edge case — deferred-hydration islands navigated away before firing

An island with `data-when="idle"` or `data-when="visible"` schedules its hydration via `requestIdleCallback` or `IntersectionObserver`. If the user navigates away before the gate fires:

**Current state:** the `oneShot` gate's `cancel` function is returned by `scheduleHydrate`. Currently nothing in zfb keeps a reference to those cancel handles, so no cancel is called. The deferred fire still runs (rIC / observer), but on a swapped-out element that is no longer in the document.

**Failure modes if not handled:**

- **rIC fire on detached element:** `fire()` runs `mounted.add(element)` and calls `fn(props, element, mode)`. The component `hydrate(<X props />, element)` is called against a detached DOM node — Preact creates a new tree under the orphan, but it is invisible (the element is gone from the document tree). Effect: a small memory leak (orphan tree retained as long as something keeps the element alive — typically nothing, so GC eventually reclaims). Functionally harmless but wasteful.
- **IntersectionObserver fire on detached element:** observers don't fire for detached elements (entries report `isIntersecting: false`), so this case is naturally inert. No leak.
- **rIC for already-removed element:** same as the rIC fire case above.

**Decision (cleanup contract for W3D):**

1. Track the cancel handles. Inside `scheduleMount`, when `scheduleHydrate(element, when, fire)` returns its cancel function, store `(element, cancel)` in a module-level `Map<Element, () => void>` named `pendingCancels`.
2. On `zfb:before-swap` (or alternatively, in `swapBodyElement` itself for tighter coupling), iterate over the OLD body's `[data-zfb-island][data-when]:not([data-when="load"])` elements, look them up in `pendingCancels`, and call cancel(). Then clear those entries.
3. After the swap, the new body's deferred islands are scheduled fresh by `mountNewIslands()`.

**Named technical cause for cancel contract:** without it, deferred-fires can run against orphan elements and either leak memory (rIC) or warn loudly in dev (Preact's `hydrate` against detached DOM in dev mode). W6B should test this case explicitly.

### 12.6 Summary contract for W3D + W6B

Pinned in this order:

1. `mountIslands(manifest)` is called ONCE at runtime entry. Manifest is captured at module level.
2. `mountNewIslands()` (new export from `@takazudo/zfb`) re-walks the current body and mounts new markers using the captured manifest, no double-mount thanks to WeakSet.
3. The router calls `mountNewIslands()` after `swap()` + `runScripts()`, before `triggerEvent('zfb:page-load')`.
4. Persisted island markers (`data-zfb-transition-persist`) follow the boundary table in 12.3.2.
5. Persist-props branch is V1-out-of-scope; keep the marker check stub but no-op.
6. Deferred-hydration cancellation: track cancel handles in `pendingCancels: Map<Element, () => void>`; cancel for old body elements on `zfb:before-swap`.

> **Post-spec note (2026-07, issue #1389):** Items 4 and 5 are superseded by the
> shipped persist implementation. The pre-swap `unmountIslands()` walk now takes
> the incoming body as a second argument and **skips** any old-body island whose
> persist id matches an incoming marker — without this, the walk unmounted every
> island (persisted ones included) and emptied the container before
> `swapBodyElement` lifted it, so `data-zfb-transition-persist` preserved nothing
> (the case-(a) "component instance preserved" promise was never actually met).
> Item 5's "no-op stub" is now the fully-wired hybrid remount path — see the
> §12.3.1 post-spec note above.

W6B writes tests for: (1) mount-after-swap, (2) double-mount-prevention, (3) persisted-skip path, (4) deferred-cancel-on-swap.

## 15. Deviations from pure replication — summary

For audit. Each deviation has a NAMED TECHNICAL CAUSE per the guiding principle.

| # | Deviation | Named technical cause |
|---|-----------|----------------------|
| 1 | Module dir named `client-router/`, not `transitions/` | Existing `view-transitions.ts` typed-no-op shim would shadow; renaming it is a forbidden API break. |
| 2 | `<ClientRouter />` script body lives in a separate `init.ts` module instead of inline `<script>` block | Astro SFC `<script>` is bundler-processed; Preact JSX has no equivalent transform — `init.ts` is the literal mechanical equivalent. |
| 3 | `isSameProps` reads `data-props` instead of `props` | zfb islands are marker-divs (`data-props`), not custom elements (`props`). Different attribute, not a rename. |
| 4 | `localName === 'astro-island'` branch becomes `matches('[data-zfb-island]')` | Same root cause as #3. |
| 5 | `internalFetchHeaders` import dropped, replaced with `{}` | zfb adapters don't expose this contract. Empty object preserves call shape. |
| 6 | `prepareForClientOnlyComponents` skipped | DEV-mode-only Vue/Vite-CSS-injection workaround; zfb islands inject CSS via the bundle, not per-component-on-hydrate. |
| 7 | Drop `/** @deprecated */` JSDoc on `TRANSITION_*` event constants | Astro-internal lifecycle marker; misleading for new zfb consumers. |
| 8 | Drop prefetch + `__PREFETCH_DISABLED__` gating | Decision #7 — out of scope for v1. |
| 9 | New `mountNewIslands()` export from `@takazudo/zfb` (no manifest arg, captures from first `mountIslands` call) | Router lives in zfb-runtime, islands manifest lives in zfb. Captured-manifest pattern avoids threading manifest through the router. |
| 10 | `pendingCancels: Map<Element, () => void>` for deferred-hydration cancel-on-swap | Without it, deferred-fires (rIC / observer) run against orphan elements — memory leak + Preact dev warnings. |
| 11 | `swapRootAttributes` preserves a consumer-configurable attribute set — `NON_OVERRIDABLE_ZFB_ATTRS` ∪ the names in `<meta name="zfb-preserve-html-attrs">` (emitted by the new `<ClientRouter preserveHtmlAttrs>` prop) | Astro has no consumer-extensible preserve-list. Runtime `<html>` attributes a consumer sets from a persisted island (`data-theme`, `data-sidebar-hidden` from `localStorage`) were wiped on every swap — Takazudo/zudo-front-builder#1103. Additive + opt-in: with no meta the set is exactly `NON_OVERRIDABLE_ZFB_ATTRS`, byte-identical to Astro's behavior. |

All other Astro symbols port verbatim with mechanical `astro:` → `zfb:` and `data-astro-*` → `data-zfb-*` renames.

## Cross-page history recovery (#5387)

After a soft visit from A to B, the entries share a document. Back selects A before preparation runs. Assigning A’s fragment URL again can loop. Reloading A can retain classic history state, but if A returns without a router, Forward can select B while still displaying A. Replacing entries can discard application state or leave a temporary address behind on cancellation.

### Decide before sharing history

- Require the router marker and exactly one `<meta name="zfb-traversal-recovery" content="guaranteed">` in the head for cross-page soft navigation. The site supplies this declaration. A missing, duplicate or invalid declaration on the source leaves cross-page navigation to the browser. A direct GET replacement uses `location.replace()`.
- Check the incoming document too, including redirects and custom loaders. Finalize eligibility after waiting for the preceding transition and before committing shared history. A GET can fall back to a document load. Same-page fragments and application-managed history retain their existing rules.
- Leave HTML form submission native without participation. In the browser, reject imperative `navigate(url, { formData })` with `NotSupportedError` before supersession, fetching or history writes if the source cannot guarantee recovery or the target is cross-origin. Never turn a cancelled body into a GET or retry an unusable POST.
- Traversing existing entries creates no new shared entries. Keep recovery available across deployments, including reloads and error responses, for as long as any shared entry remains reachable. This includes entries created before the declaration existed. Removing the declaration cannot split them. With `fallback="none"` and no native View Transitions, participating documents still activate traversal handling while links and forms stay native.

### Preparation and swap have separate responsibilities

Use the cancelable `zfb:before-preparation` event and its loader for a veto. Revalidate after the last asynchronous wait. A newer navigation or an uncancelled same-context native submission takes precedence. For WebKit, commit the approved URL before starting a native View Transition. Keep `zfb:before-swap` non-cancelable and expose the active transition there.

An early write records approval for one URL and one incoming Document. If a swap listener edits the recovery declaration on that document, finish the committed visit with the router still enabled. The live declaration governs future departures. A replacement document, a retargeted URL or a deferred write must pass a fresh check. A late edit cannot split shared history. Never use the swap event to withdraw a deployment guarantee.

### One owner for the fallback

Keep the pending navigation registered through `zfb:navigation-aborted` so a synchronous soft or hard navigation can supersede it. A prevented GET traversal may reload once only if the owner, signal, address and entry still permit it. Prefer `navigation.currentEntry.id` for identity. Without that ID the fallback compares the address and classic `history.state` by identity. It cannot distinguish two same-URL entries whose state is `null`. Navigation API state and classic History API state are separate. The router does not rewrite application state to tag an entry.

### Rejected fragment after an early write

If a late replacement document, missing router marker or retarget fails validation, the visible page still belongs to the previous URL. A fragment-only `location.replace()` can keep that page alive. For an already committed GET entry, verify ownership after the abort event and reload the exact fragment once. If only the fragment changed, first correct it on that entry with the entire classic state and check ownership again. A refused correction must never load the earlier target. A cancelled reload leaves scroll saves suspended for the unrendered entry. The next router visit can reuse an abandoned push, and a traversal releases it.

### Ownership during a History write

An application can write History synchronously from `currententrychange`. Observe the early write, final write and fragment correction for the duration of the History call. A replacement reuses the key. Only one transition from the preceding ID to a fresh, still-current ID at the intended address can transfer ownership. An earlier capture listener can make the nested event arrive first. A later matching event cannot undo that loss. An update to Navigation API state alone does not transfer the entry.

A refused correction leaves the old claim intact if its entry is still current. A foreign write retires the claim. Protect the winner from outgoing scroll saves until a page renders or traversal takes over. Recheck permission to reuse an abandoned push at the next write or hard departure. A successful `syncHistoryEntry()` takes ownership explicitly. Without entry events, the fallback can detect URL, stack length, classic state key and scalar changes, but cannot prove the identity of indistinguishable replacements. No ownership data is written into application state.

A capture listener registered before the router can request a successor before the router sees the new entry. Resolve its URL immediately, but start the latest still-owned request when that synchronous History call returns. This lets the router check the entire event sequence before deciding whether the successor can reuse the push. A synchronous `syncHistoryEntry()` instead allocates from the index already installed by the browser. A nested sync write may advance that index again.

Between the early write and swap, losing ownership leaves the new entry unrendered. Preserve its scroll and require a real page load or swap before serving another fragment from the visible DOM. The address alone cannot identify the rendered page.
