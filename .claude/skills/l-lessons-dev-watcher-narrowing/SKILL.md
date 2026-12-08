---
name: l-lessons-dev-watcher-narrowing
description: "Project lessons learned for the zfb dev-server watcher and tick narrowing (zfb-watcher ChangeKind coalescing, zfb-build orchestrator fan_out_safe gate, commands/dev.rs tick-candidate derivation, the PageSelection::All fallback, the dependency graph's Content edges). Read PROACTIVELY before planning or implementing work touching crates/zfb-watcher/, crates/zfb-build/src/orchestrator.rs, crates/zfb-build/src/policy.rs, or crates/zfb/src/commands/dev.rs — and before quarantining ANY dev-server flake. Contains traps, root causes, and \"watch for next time\" notes from previous attempts."
---

# Lessons — dev-server watcher & tick narrowing

> **Before quarantining ANY flake in this area, apply the three rules** (zudo-test-wisdom →
> Deflaking Recipe → "The three rules"):
>
> 1. **"Flaky" is not a diagnosis** — it is an admission you have not diagnosed it yet. Prove it
>    first: diff the product's INPUT on a failing run vs a passing run. Identical inputs → test
>    bug. **Different inputs → product bug, stop and fix the product.**
> 2. **"It's OK, it's just flaky" is never acceptable** — every accepted flake devalues red, until
>    a real bug that fails 30% of the time is indistinguishable from noise.
> 3. **If a test seems irreducibly probabilistic, you are asserting the wrong thing** — assert the
>    invariant, not a sampled point value.
>
> The entry below is the case that produced those rules: this repo's quarantine pipeline was one
> step away from burying a live macOS product bug behind an immaculate paper trail.

## 2026-07-13 — a "flaky test" was a real macOS product bug (issue #1581 / PR #1582)

### What we set out to do

Triage `e2e_out_of_root_edit_narrows_rerender_and_discovers_new_entry`, which failed
~2-3 of every 4 runs on macOS and passed deterministically on ubuntu CI. The issue
proposed two possibilities and demanded one be ruled in: (1) test-harness timing, or
(2) a genuine macOS product gap.

### Approach we tried first

The issue's own "Recommended remediation" — written by an agent correctly following
root CLAUDE.md's `flaky:` quarantine pipeline — said: tag the test
`#[ignore = "flaky: <url>"]`, add a `crates/CLAUDE.md` manifest row, add it
to `exam.yml`'s `quarantine-heavy` filterset, investigate later.

**Following that would have buried a real bug behind a paper trail that looked
responsible.** Quarantine suspends PRODUCT coverage, and the product was the thing
that was broken.

### Why it went wrong (root cause)

Two independent structural facts, neither visible from the test:

1. **macOS FSEvents nondeterministically varies the SHAPE of the input.** An in-place
   edit of an EXISTING content file is sometimes delivered as `ChangeKind::Created`
   instead of `Modified` (`zfb_watcher::merge_kind` keeps a pending `Created` over a
   coalesced `Modified`). The orchestrator's strict `modified_only_content` gate
   requires the tick be exclusively in-place `Modified` content edits, so a coalesced
   `Created` sets `fan_out_safe = false` → `compute_tick_narrowing` returns `Off` →
   FULL FAN-OUT: every route re-rendered and re-stamped on disk.
2. **The guard that was supposed to absorb (1) was DEAD CODE.** #1058 already added a
   `Created` → `Modified` normalization for exactly this FSEvents artifact — but keyed
   it on `graph.consumers_of(path)` being non-empty. **No collection entry has a
   `DepKind::Content` edge on a cold boot:** `seed_boot_module_edges` writes only
   `DepKind::Module` edges, and the dev server's ONLY `DepKind::Content` writer is
   `make_discovery_hook`, which fires only for newly-CREATED files. So the
   normalization could never fire for a pre-existing entry.

The bug is **perf-only** (bytes still end up correct), which is why it survived: no
test asserted narrowing *on disk* until this one did, under `ZFB_DEV_EAGER=1`.

It is **not** out-of-root-specific — in-root collections lose narrowing on macOS too.

### What worked instead

A session-live `KnownContentEntries` registry on `GranularityPolicy` (same
shared-interior-mutability shape as the existing `RawImportInvalidation`), seeded at
boot from the collection MEMBERSHIP walk and extended by discovery. The normalization
consults it; #1058's graph check stays as a secondary source (a warm persisted graph
CAN restore Content edges).

Scoped to the normalization ONLY. See the `PageSelection::All` trap below for why.

### Watch for next time

- **If a dev-server test fails intermittently on macOS but never on ubuntu, suspect the
  PRODUCT, not the test.** Run with `ZFB_DEV_TIMING=1` and diff the tick line between a
  failing and a passing run. `orchestrator.rs`'s own comment names the smoking gun: *"a
  `narrowing=false` line whose kinds include a `Created` for an already-known content
  file."* This takes minutes and is the first thing to do — before any quarantine.

      [zfb-timing] tick(): kinds=[alpha.mdx:Created] eager_hint=true fan_out_safe=false

- **If you are about to narrow `dirty_pages`, STOP.** An unknown content path trips the
  planner's `PageSelection::All` sentinel, and that over-broad fallback is currently the
  ONLY thing re-rendering AGGREGATE pages (a post index listing every entry, tag pages,
  pagination) on a content edit. Narrowing it without first deriving authoritative
  aggregate/tag/pagination provenance **silently under-renders them** — trading a perf
  bug for a correctness bug. There is NO aggregate-page regression test in this repo.
  Write one FIRST. Tracked in issue #1583.

- **`graph.add_node()` is not a shortcut for "make the graph know this path."** It makes
  `consumers_of` return `Some(vec![])` (known-but-unused). Check what the planner does
  with an empty consumer set before relying on it.

- **If you add a guard/normalization keyed on a registry, assert the registry is actually
  POPULATED in the scenario you are guarding.** #1058's guard was correct in shape and
  dead in practice for two releases. A guard that can never fire is worse than no guard:
  it reads as coverage.

- **The watcher can report a created DIRECTORY whose children never surface as individual
  events.** Never register the watcher's raw event paths as your source of truth for
  collection membership — re-walk. (Caught by codex review; would have reintroduced the
  full fan-out one directory-create later.)

- **A `Removed` must purge registry state BEFORE any `Created` normalization reads it.**
  The watcher can batch a removed directory and a `Created` beneath it into ONE tick, so
  purging afterwards is too late and a genuine delete→recreate would skip discovery.

- **`#[cfg(feature = "direct-v8")]` (`embed_v8` before #4395) sitting between a doc
  comment and its `fn` is a footgun.** Insert a new function into that gap and the gate silently transfers to your
  function, leaving the original ungated. It still compiles with default features — only
  the no-v8 lane catches it.

- **`pnpm b4push` does NOT run the no-v8 lane** (it is a `B4PUSH_FULL=1` step). A green
  b4push is NOT sufficient before pushing anything that touches a `direct-v8` cfg
  boundary. Run `cargo check --no-default-features -p zfb --tests` by hand, or it costs a
  CI round-trip.

### Would-skip-if-redoing

- Reading the FSEvents/`notify` internals and theorising about directory-granularity
  event coalescing. The issue's hypothesis (candidate-set broadening) was wrong, and
  ~an hour went into reasoning about it from source. `ZFB_DEV_TIMING=1` — instrumentation
  that already existed, documented in a comment right next to the bug — answered it in
  one run. **Instrument before theorising.**
- The initial theory that the handshake's `__warmup-N.mdx` files were the whole story.
  They were a real second defect, but ablation proved they were not the primary cause.

## 2026-07 — a SECOND dynamic-watch registry: `css_mirror_roots` (epic #1799, issues #1801/#1802/#1805)

The watcher API surface grew a second dynamic-registration channel alongside the
file-parent `watch_additional_files`/`dynamic_dependency_paths()` pair this file
already covers: `Watcher::sync_recursive_dir_watches` (zfb-watcher, #1801) plus a
`css_mirror_roots` registry on `RawImportInvalidation`/`GranularityPolicy`, exposed via
`css_mirror_root_paths()` (zfb-build, #1802). Both channels are reconciled from the
SAME `orchestrator.rs` function, `register_dynamic_dependency_watches`, and both reuse
the SAME `watch-extra registered:` `ZFB_DEV_TIMING` signal — but they are watching for
structurally different things:

- `watch_additional_files` / `dynamic_dependency_paths()` — **non-recursive, file-parent**
  watches for out-of-root `?raw`/worker/plain-module import targets discovered by the
  browser pipeline (#1678/#1710/#1711).
- `sync_recursive_dir_watches` / `css_mirror_root_paths()` — **recursive-directory**
  watches for `zfb_build::SiblingMirrorPlan` mirror roots (tsconfig/plugin alias claims,
  computed by `build_default_css_payload_with_source_plan` on EVERY CSS-triggering tick,
  regardless of whether Tailwind is enabled or anything actually imports the alias
  target).

**Watch for next time:** a sibling directory can be claimed by BOTH channels
simultaneously (e.g. this repo's `dev_sibling_watch_1678_e2e.rs` fixture's `sub/shared`:
it is both a `?raw`/worker/plain-module import target AND carries a tsconfig alias
pointing at itself). If you write a confirm-e2e for ONE of the two channels reusing a
sibling directory already covered by the OTHER, the test proves nothing — it will keep
passing even with the channel under test fully reverted, because the other channel
already keeps the directory watched. `e2e_dev_sibling_tailwind_utility_class_refreshes_served_css`
(issue #1805) sidesteps this by using a fixture whose sibling is reached ONLY through
the tsconfig alias — no import touches it — verified by actually reverting
`sync_recursive_dir_watches`'s call site and confirming the test times out on
`wait_for_watch_extra` before restoring it. When adding a new dynamic-watch confirm-test,
check whether your chosen sibling path is already claimed by a channel you are not
trying to test.

## 2026-09 — one live SSR-dependency source; D4 retired (issue #3179 / #3171)

After #3162 the metafile-derived SSR dependency set lived in three places, all written by
`populate_module_edges` (`crates/zfb/src/commands/dev.rs`): the graph's `DepKind::Module` edges,
`RawImportInvalidation::ssr_module_deps`, and the #1284 D4 `out_of_root_watch_targets` extras.
D4 only grew, never filtered `node_modules` (a nested site's hoisted deps are "out of root"), and
registered its watches once at watcher construction — and in #3163's revert proof it MASKED the
registry for boot-imported nested-site deps, so the e2e could not tell whether the registry worked.

**Decision:** the registry is the single live source for the watch set and the SSR-reload
predicate; graph Module edges stay for page selection only; D4 is gone (`with_extra_watch_paths`
stays — config `extraWatchPaths`, CSS `@import` targets and out-of-root collections still feed it).
Deriving the watch set from graph edges was rejected: the reverse index has no edge kinds, a warm
persisted graph carries stale previous-session Module edges, and edges lack the registry's
`node_modules`/shadow filtering and alias expansion.

### Watch for next time

- **Retiring a backup channel re-opens the window it covered.** D4 was registered at watcher
  construction; the registry was registered only AFTER the boot hook, which runs the whole eager
  render. The fix calls `register_dynamic_dependency_watches` BEFORE the boot hook too (the eager
  bundle has already published into the registry by then). When you delete a redundant channel,
  list the time windows it was the only cover for.
- **Two overlapping channels make a revert proof lie.** If a confirm-e2e keeps passing with the
  channel under test reverted, look for another channel covering the same path (same lesson as the
  `css_mirror_roots` entry above) — here it was D4.

## 2026-09 — `ready` precedes the watch: an edit in between is lost for good (issue #3190 / #3181)

The eager dev boot bundles the SSR entry BEFORE bind, prints `ready`, and only then does the spawned
orchestrator task start the watcher and register the dynamic-dependency watches. A dependency edited
between the bundle's read and the watch produces no event, and nothing ever re-reads it: the page
keeps the boot value until the file changes AGAIN. #3186's pre-boot registration closed the longer
window (the whole eager boot render, v2.21.1) but not this one. `ZFB_DEV_TEST_SLOW_DIGEST_MS` (sleeps
before `run_with_boot`) widens it deterministically; on a small fixture it is a few ms and the e2e
passes by luck.

**Fix: reconcile, don't reorder.** Moving `ready` after the watcher start would put size-bound work
(recursive watch registration) back in front of reachability (#1166) and still leave the pre-bind
read uncovered. Instead every SSR dependency publication records when its bundle STARTED reading
(`replace_ssr_module_deps_read_since`), and every watch-arming point in `run_drain_loop` synthesizes a
`Modified` change for any dependency whose mtime is at or after that start (pre-boot: all of them;
post-boot and per tick: those under newly watched directories).

### Watch for next time

- **Any "watch arms after the read" gap loses edits for good, not just late.** When a watch is added
  for something already read, ask what re-reads it if it changed in between. A watch only reports
  edits made after it is armed.
- **An e2e that re-writes until served cannot see a lost-edit bug.** `edit_until_served` re-issues
  the write every 700 ms, so a write after the watch arms always rescues the first. Write ONCE.
- **Compare mtimes against the READ START, taken on the clock file times are stamped from — not
  with slack.** Linux stamps mtimes from the coarse clock, which can trail `SystemTime::now()` by a
  tick or more (NOHZ), and multigrain kernels hand out fine stamps ahead of it; a stat taken after
  the bundle leaves its own read-to-stat window open. The first cut compared against `now()` minus
  20 ms of slack, which flagged every file written in the 20 ms before the read — a freshly copied
  fixture, all of them — as "edited before its watch", queued a rebuild right after boot, and
  flipped `/__zfb/ready` back to false (`dev_200_document_declares_and_serves_islands_module`,
  red twice in CI, green locally where the copy-to-read gap happened to exceed 20 ms).
  `zfb_build::ssr_read_start` waits (~3 ms) until the coarse clock reaches `now()` and returns
  that: earlier writes are stamped before it, later ones at or after it, with no slack either way
  (Linux only at first). macOS hit the same trap in `dev_startup_marks_only_documents_served_from_a_past_build`
  (#4960, macos-15 exam, eager iteration only); APFS stamps from the fine realtime clock, so macOS now
  returns `now()` with no slack. Windows keeps the 20 ms slack until its stamping clock is verified.
- **Two overlapping recoveries mask each other's revert proof.** With the reconcile in place,
  reverting #3186's pre-boot registration no longer fails `e2e_3190_edit_before_the_watcher_is_armed_is_served`
  (measured): the reconcile recovers the edit instead. Revert the reconcile to prove the reconcile.

## 2026-12-08 — a removal rebundled under the tick/request exclusion (issue #4985)

A deleted content document held even unrelated page requests until the full SSR rebundle
published, while an addition kept answering. The cause was where each refresh runs. The created-file
refresh runs in the orchestrator's discovery hook, before the plan reaches `DevAssetPipeline`, and
outside `WriteShared.exclusion`. The removal refresh ran inside `apply_tick`: `reload_renderer` →
`refresh_for_edit_tick` → `refresh_bundle_and_routes`, with the exclusion held. A render-on-request
page renders against the live host without that lock but then waits for it in
`request_write_guarded_then`, so it waited for the whole bundle. Fresh pages are served from disk and
were never held.

**What worked:** removals now go to the same hook. `DiscoveryHook` takes `&DiscoveryChanges { created,
removed }`. The dev hook refreshes for paths under the content, pages and collection roots. The plan
then arrives with `renderer_fresh` and the vanished outputs in `prune_paths`, so `apply_tick` skips
its reload: one bundle per tick, nothing rebundles under the lock, and the discovery publication state
defers request repair commits exactly as it already did for additions. The known-content purge for
`Removed` paths still runs first in `tick_with_kinds`.

### Watch for next time

- **Instrument with the bundle gate before theorising.** `ZFB_DEV_TEST_NATIVE_BUNDLE_GATE` (armed
  per intake path by `arm_requested_bundle_gate`) holds a tick's bundle deterministically. A GET whose
  answer must arrive while the gate file still exists proves ordering without a duration. Order of
  `tick(): kinds=…` vs `ssr-bundle: start` tells you which side of the exclusion rebundled: a
  `discovery:` line first means the hook did it, outside the lock.
- **The gate arms only for an intake of exactly one change.** A swap (remove + add) cannot be held as
  one tick. Hold the removal, queue the addition behind it, and poll a page present in both revisions
  for 404/5xx throughout.
- **Edit ticks that rebundle are split into prepare and adopt (#4991).** The orchestrator's
  `renderer_preparer` runs `DevRenderSession::prepare_for_edit_tick` before `apply_prepared`, outside
  the exclusion; `apply_tick` adopts the result where it used to call `reload_renderer`. The skip
  key, content baseline and rejected-generation latch move only at adoption, so a candidate the
  tick never adopts is just dropped. Three things still rebundle under the lock, on purpose: a
  body-only edit whose file changes between the read-only probe and the admit, a removal outside
  the discovery roots, and the `renderer-memory-observe` build (it installs no preparer).
- **Only what the tick selects is re-rendered after a held edit.** A page the edit does not reach
  that rendered on request during the hold stays fresh (a `pages/index.tsx` edit marks one page
  stale). Assert "rendered again by the new host" on a page the edit affects.
- **`/__zfb/ready` stays true while an edit tick prepares its bundle.** Publication `Begin` is
  still emitted inside `apply_tick`; nothing live changes during the preparation.
- **A test hook that unconditionally returns `renderer_reloaded: true` now also runs on removal
  ticks.** Fake hooks that model created-only behaviour must return the default outcome when
  `created` is empty, or they silently skip the pipeline's reload and prune for a removal.

## 2026-12-08 — the discovery refresh swapped the host outside the exclusion (issue #4992)

#4985 moved the structural rebundle into the discovery hook, and the hook did the whole refresh there,
host swap included. Two orderings followed, both reproduced by a deterministic in-process test before
the fix:

- **A request's bytes from the previous host stayed fresh.** `adopt_prepared_bundle` replaces the host
  and only later calls `note_table_swap`, which bumps the claim generation. Outside the exclusion a
  request that had rendered on host A could run `request_write_guarded_then` in that gap: its
  `claim_is_current` check passed, it wrote A's bytes and cleared the claim. A cold route the tick did
  not select stayed fresh with A's bytes.
- **The new host served before its browser entries existed.** The hook ran before `apply_tick`'s
  client-script and island passes, and a failed pass left the new host live.

**What worked:** discovery uses the #4991 split. The hook prepares the bundle and the candidate host
and returns `DiscoveryOutcome::prepared`; the orchestrator marks the plan `ssr_reload_needed` (so a
tick with no page still applies and reaches a reload site), clears `fan_out_safe` (G6), and hands the
value to `apply_prepared` in place of the edit preparer's (one bundle per tick). `apply_tick` adopts it
under the exclusion after the entry passes. Changed sources and vanished outputs then arrive through
the adoption's `RefreshOutcome`, like an edit tick's.

### Watch for next time

- **What moved to the adoption:** the host swap, route tables, claim generation, live SSR route set,
  `known_content.insert_many`, `note_discovery_document_boundary`, the skip key and the latch.
  `begin_discovery_publication` + `Begin` stay in the hook, before the bundle, so request repairs
  during the bundle are still deferred. A failed preparation still arms the latch in the hook.
- **The pipeline reads the discovery boundary probe at `begin`, before the adoption.** A failure after
  an in-tick adoption would have answered `AbortBeforeDocumentWrite` with a new host live. The reload
  sites re-read the probe after a `Refreshed` result and switch the fallback to `LeavePending`
  (`external_document_boundary_reached`).
- **A candidate the tick never adopts releases the discovery transaction in its `Drop`.** The
  pipeline's Drop fallback has already answered the server (`active` is false by then), so the `Drop`
  only clears the session state and replays a deferred lazy repair. If `active` is still set, no
  pipeline terminal ran, and the `Drop` emits the `Abort` itself.
- **Vanished outputs of an in-tick adoption exist only in that tick.** The route tables have moved,
  so `apply_prepared` queues them as prune retries when the tick fails after the adoption (the
  `renderer_fresh && prune_paths` carry no longer sees them).
- **A discovery tick that fails before the adoption publishes nothing.** The created file is not in
  the live host until a later tick bundles again (#4993 owns failed-tick carries).
- **The `renderer-memory-observe` Linux build keeps the old in-hook swap**, so both orderings remain
  there. It cannot be compiled on a Mac.
- **Drive ordering tests through the real hook, orchestrator and pipeline over stub hosts.**
  `refresh_test_seams` queues a `PreparedBundle` for `prepare_bundle_and_routes` and runs a hook
  between the host swap and `note_table_swap`; `before_guarded_write_seam` stops a request after its
  render and before its guarded write; `RequestWriter::tick_exclusion_is_held` tells the swap hook
  whether a request write can land. No bundler, no V8, no sleeps.

## 2026-12-08 — a failed tick dropped its page selection and entry work (issue #4993)

`DevAssetPipeline::apply` carried a failed tick's CSS and vanished outputs, but not its pages, and a
failed discovery carried only CSS. A removal's former consumers leave the graph with the removal, so
a removal tick that failed at its island or client-script pass left the `/docs` listing fresh with
the deleted title for good. The failed runner itself was not rerun until something else asked for it.

**What worked:** `FailedTickCarry { pages, rerun_islands, rerun_client_scripts, ssr_reload_needed }`,
stored by the pipeline (`defer_failed_tick`) and taken by the orchestrator
(`merge_failed_tick_carry`) right after planning, before the no-op check, the content narrowing and
the preparer decision. The pipeline records the effective selection (plan pages plus folded
`changed_sources`) until the write loop completes, each runner until it succeeds, and a refresh
until one is adopted. The discovery-error branch defers the resolved plan with `ssr_reload_needed`.
A merged selection or refresh clears `fan_out_safe`, which also turns off the content fast path.

### Watch for next time

- **A bundle failure hides a missing carry.** `settle_refresh` arms the rejected-generation latch,
  and the next published refresh reselects every route source. An e2e that breaks a page or island
  (both are in the SSR bundle) passes without any carry. Break something only the browser bundle
  reads, such as a client script, and assert the latch's "generation recovered" line is absent.
- **An unknown path selects every page.** A freshly created or never-bundled component is unknown to
  the graph, so its edit plans `PageSelection::All` and re-renders the listing anyway. The fixing
  change has to select narrowly (removing the broken client script selects no page).
- **Carrying runners couples ticks.** While an island or client script stays broken, every tick
  fails at that pass and renders nothing. This is the intended publication order (no HTML naming an
  entry that is not written), and the carry clears on the first success.
- `ZFB_DEV_TIMING=1` prints `failed-tick carry: pages=… islands=… client_scripts=… ssr_reload=…`
  when a tick merges a carry.

## 2026-12-09 — the known-content registry races the bundle's snapshot, harmlessly (issue #4994)

The discovery refresh walks collection membership after the bundle read its content baseline,
snapshot and metadata index, and registers the walk at adoption. A file re-created in between is
registered without being in the bundle, so its `Created` event normalizes to `Modified`.
`ZFB_DEV_TEST_NATIVE_BUNDLE_GATE` holds the bundle after all three reads and before the walk, which
makes the window deterministic with no new seam.

**Outcome:** harmless, no product change. A `Modified` content path always marks
`ssr_reload_needed`, so the edit tick reaches the content fast path, and the committed baseline
(opened first, so it lacks the file) refuses it with "collection metadata changed" and rebundles.

### Watch for next time

- **The registry is not the only source of "known".** With the registration at adoption disabled
  the re-created file was still `Modified`: the removal tick's render batch re-derives the graph's
  `Content` edges from its own membership walk. Do not read the event kind as proof that the
  registry fired.
- **A static re-creation cannot tell a rebundle from none.** `paths()` and the listing read the
  host `"dev"` source at request time, so a static document is served correctly even when the edit
  tick skips the rebundle. Make the re-created entry executable; only a bundle that carries it can
  render it.

## 2026-12-09 — an entry carry no longer prepares bundles it will drop (issue #5002)

After #4993, a broken island or client script made every tick fail at its entry pass, yet the
discovery hook (and, before 1b0f68d3b, the edit preparer) still built a bundle and a candidate
host for each created or removed file, only to drop them. 1b0f68d3b stopped the edit preparer
while any runner was carried, which also stopped the tick that fixes the entry from preparing.

**What worked:** one rule for both, decided in the orchestrator: with a runner carried, a tick
prepares outside the lock only if its own changes re-run **every** carried runner
(`reruns_every_pending_runner`; islands and client scripts separately). The decision travels to
the hook as `DiscoveryChanges::defer_refresh`; the `zfb dev` hook then returns before
`begin_discovery_publication` with `DiscoveryOutcome::refresh_deferred`, and the orchestrator
marks the tick `ssr_reload_needed`, which the pipeline carries until a tick reaches a reload site.
The memory-observe build's in-hook swap is simply not called.

### Watch for next time

- **Keep the plan fold after the hook.** The issue proposed moving `plan_for_changes` and the
  removal loop ahead of the hook. Both builds' preparation upserts the new routes' `Module`
  edges (`populate_module_edges` in `prepare_bundle_and_routes`), so a created page folded
  before the hook is unknown and selects every page. The decision instead uses a separate fold
  of the same changes plus the extracted `fold_removed_paths`, run only when a runner is carried.
- **A deferred discovery upserts no `Module` edges either.** The review found that a created
  page whose refresh was deferred folded as unknown and carried every page. The fold now gets
  the deferred created paths (`FoldOptions::deferred_creations`), and a `Page`-class one skips
  the unknown-path `All` fallback: the recovering refresh reports it as a changed route source
  (`fold_changed_sources`). A created content entry keeps `All` on purpose. Nothing else
  selects the aggregate listing, deferred or not (see `KnownContentEntries`' doc).
- **The decision fold skips the `external_invalidation` hook.** A hook verdict only narrows
  page selection, so the flags differ only for an out-of-root global path, which then
  over-prepares. Do not reuse that fold as the tick's plan.
- **The carry is taken before the hook and merged after it.** Every return in between must hand
  it back with `defer_failed_tick` (the discovery-error branch does). The pipeline's defer merges,
  so handing back the carry and the tick's own deferral separately is safe.
- **The browser-graph refresh marks islands for every change, not client scripts.** An
  islands-only carry therefore always prepares under `zfb dev`; a client-script failure also
  carries the islands pass it never reached, so it prepares only on a tick that re-runs client
  scripts (editing or removing a `.client.ts`).
- **`ssr_reload_needed` from the plan fold usually covers a deferred discovery.** Only a path the
  classifier calls Unclassified (a created directory, an out-of-root collection file) depends
  on `refresh_deferred`; the lib test uses a created directory for that reason.
- **Assert per tick, not per window.** A broken-script write can produce a second watcher tick
  that re-runs client scripts and legitimately prepares. The e2e slices the log from the
  creation's `discovery: created=` line to its `rebuild tick failed`.
- `ZFB_DEV_TIMING=1` prints `carry-prepare: outside_lock=…` for each tick with a carried runner
  and `discovery-prepare: deferred` when the hook skips its refresh.
- **2026-12-09 — a test of the in-lock reload path cannot use the browser-graph policy.** Under
  `with_browser_graph_refresh()` every change marks islands, so every tick with an islands-only
  carry prepares outside the lock and the in-lock `reload_renderer` never runs.
  `an_unadopted_discovery_entry_is_registered_by_the_in_lock_refresh` failed in CI (0 reloads)
  for that reason. It now uses the default policy: a page edit fails at islands and sets up the
  carry. The creation tick defers discovery and fails again. After the islands fix, a
  stylesheet tick refreshes in the lock.
