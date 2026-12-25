---
name: l-lessons-dev-watcher-narrowing
description: "Project lessons learned for the zfb dev-server watcher and tick narrowing (zfb-watcher ChangeKind coalescing, zfb-build orchestrator fan_out_safe gate, commands/dev.rs tick-candidate derivation, the PageSelection::All fallback, the dependency graph's Content edges). Read PROACTIVELY before planning or implementing work touching crates/zfb-watcher/, crates/zfb-build/src/orchestrator.rs, crates/zfb-build/src/policy.rs, or crates/zfb/src/commands/dev.rs — and before quarantining ANY dev-server flake. Holds the rules earlier incidents taught; their stories are in git history and the linked issues."
---

# Rules for the dev-server watcher and tick narrowing

Each rule came from a real incident (issue in brackets). The full stories are in this file's git
history.

## Diagnosing

1. **A dev-server flake on macOS is a product bug until the inputs of a failing and a passing run
   match.** Run with `ZFB_DEV_TIMING=1` and diff the tick lines. A `narrowing=false` tick whose
   kinds include `Created` for an already-known content file is the classic sign. Different inputs
   mean fix the product; only identical inputs make it a test problem. (#1581)
2. **Prove ordering with `ZFB_DEV_TEST_NATIVE_BUNDLE_GATE`, never with durations.** It holds one
   tick's bundle; a request answered while the gate file exists proves the order. It arms only for
   an intake of exactly one change. (#4985)
3. **Two overlapping channels hide each other's failures.** If a confirm test still passes with
   the channel under test reverted, another channel covers the same path (the dynamic-dependency
   and `css_mirror_roots` watches, or the boot registration and the reconcile). Pick a fixture only
   the channel under test reaches, and revert that channel to prove it. (#1805, #3179, #3190)
4. **End-to-end tests write once.** A helper that rewrites until served rescues a lost first edit
   and cannot see the bug. (#3190)

## Page selection

5. **Do not narrow `PageSelection::All`.** An unknown path selects every page, and that is what
   re-renders pages listing every entry (indexes, tags, pagination).
   `dev_content_aggregate_cold_boot_e2e.rs` guards it; keep it green before and after any change
   to selection. A created content entry keeps `All` on purpose. (#1583, #5002)
6. **`graph.add_node()` marks a path known but unused** (`consumers_of` returns `Some(vec![])`).
   Check what the planner does with an empty set before relying on it.
7. **A guard keyed on a registry is dead code until you prove the registry is filled at a cold
   boot**, in the scenario you guard. A guard that never fires reads as coverage. (#1058)

## Watching

8. **Re-walk a newly created directory.** The watcher can report the directory and never its
   children. Never treat raw event paths as collection membership.
9. **Handle `Removed` before `Created`.** One tick can hold a removed directory and a creation
   beneath it; purging afterwards skips discovery on a delete and re-create.
10. **`ssr_module_deps` (the dynamic-dependency registry) is the only live source of SSR watch
    paths and the SSR-reload predicate.** Graph `Module` edges are for page selection only.
    Register the watches before the boot hook as well as after. (#3179)
11. **`ready` comes before the watch. Reconcile afterwards; do not reorder.** Every arming point
    synthesizes `Modified` for a dependency whose modification time is at or after the read start.
    Compare against the read start on the clock the file system stamps from, without slack
    (`zfb_build::ssr_read_start`); slack flags freshly copied fixtures as edited. Windows still
    keeps 20 ms of slack until its clock is verified. (#3190, #4960)

## Ticks and the exclusion

12. **Prepare bundles outside `WriteShared.exclusion` and adopt them inside it.** The host swap,
    route tables, known-content registration, skip key and latch move only at adoption; a
    candidate never adopted is dropped. Two paths still rebundle under the lock on purpose: a
    body-only edit whose file changes between probe and admit, and a removal outside the
    discovery roots. (#4985, #4991, #4992)
13. **A failed tick carries its page selection and entry work forward.** Test it by breaking
    something only the browser bundle reads (a client script); breaking the SSR bundle arms the
    rejected-generation latch and hides a missing carry. With a runner carried, a tick prepares
    outside the lock only if it re-runs every carried runner. (#4993, #5002)
14. **A reload test that needs the in-lock path cannot use `with_browser_graph_refresh()`**:
    under it every change marks islands, so the tick always prepares outside the lock. (#5002)
15. **The islands build token hashes every input of the islands graph, and the SSR render embeds
    it.** A plain `.css` file a module imports loads with the empty loader, yet its bytes still
    change the token. Skip the islands pass only together with the SSR reload, and only for a file
    no bundle's dependency set holds. (#5360)

## Build gates

- A function inserted between a `#[cfg(feature = "direct-v8")]` line and its item takes over the
  gate. Run `cargo check --no-default-features -p zfb --tests`; plain `pnpm b4push` does not.
