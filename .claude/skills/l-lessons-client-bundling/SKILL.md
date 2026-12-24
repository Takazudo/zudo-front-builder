---
name: l-lessons-client-bundling
description: "Project lessons learned for client bundling (zfb-build bundler, bundle.exclude, shadow staging, compiler resolution) and for running autonomous review→fix loops on this area. Read PROACTIVELY before planning or implementing work touching crates/zfb-build/src/bundler.rs, bundle.exclude semantics, or any fully-autonomous epic run. Holds the rules an earlier non-converging fix loop taught; its story is in git history (epic #1497)."
---

# Rules for client bundling

Rolldown in `zfb-bundler` is the only resolver; zfb runs no external bundler.

1. **Exclusion means absence from the staged shadow tree.** Rust may collect candidate sets but
   never predicts which file the resolver picks. Live-tree fallbacks (dual-target tsconfig
   `paths`, a `node_modules` link to the live tree, probing a sibling such as `foo.js` for an
   excluded `foo.ts`) can bring an excluded file back.
2. **The bundler's own record of its inputs is the only judge of what was bundled.** Audit that
   record; do not re-implement resolution to guess it. A spec of "match what the tool would do"
   has no finish line.
3. **Stop after two review rounds that flag the same seam.** If every finding is new and valid,
   the design is the bug: ask the design question instead of fixing again. An autonomous run
   needs an explicit round budget.
4. **A fix that keeps growing is diverging.** Converging fixes shrink (+366, +50, +5); growing ones
   (+366, +953, +1986) or a second "final" merge mean stop and escalate. A local loop leaves no
   GitHub trail, so check `git reflog` as well as the PR.
