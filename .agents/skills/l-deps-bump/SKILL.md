---
name: l-deps-bump
description: Explicit combined advisory and first- and third-party update review.
disable-model-invocation: true
---

# One composite update

Run `node scripts/agent-workflows/resolve-bumps.mjs --composite --json` once.
It inventories once and uses native audit JSON before the shared first-party resolution.
Use the l-zudo-bump review checklist without running its resolver again. Treat errors
as blockers. Check published fixes and third-party patch/minor candidates against each
advisory, including transitives. Reconcile one reviewed plan per root, flag majors and
unsupported ranges for decision. Never force fixes, suppress findings, relax age or trust
policy or add blanket overrides. Keep scoped exceptions. --dry-run ends before any writes.
Use --apply with the reviewed plan once, then native pinned install and tests per affected
root. Never npm install in pnpm. Run --audit-only --json and compare each original advisory,
new findings, unresolved issues and errors. Record evidence and reasons. No release.
