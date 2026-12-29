---
name: l-zudo-bump
description: Explicit first-party update planning or reviewed application, excluding demos.
disable-model-invocation: true
---

# First-party plan

Read DEPENDENCIES.md and SECURITY-DEPS.md. Run `node scripts/agent-workflows/resolve-bumps.mjs
all --json` or supply exact names instead of all. Default is a plan. --dry-run forbids
every write including installs, copies, generated pins and commits. Compare published notes
and package diffs, consumers, peer compatibility, catalogs and overrides. Ask about stale
channels or graduation. Review ZUDO_DEPS_PINS.md where present and vendored/generated resources
even for an empty plan. Keep lockstep versions aligned without bumping this project.
Only after explicit review apply the saved JSON via `--apply plan.json`. Reconcile manual
items and adapt affected consumers. Install using the pinned native manager at each affected
root, inspect lock diffs and run affected builds, tests and b4push. Record before/after,
reasons, checks and outstanding items. Demo changes use l-bump-deps-for-demos. No release.
