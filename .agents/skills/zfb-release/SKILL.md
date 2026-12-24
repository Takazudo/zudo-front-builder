---
name: zfb-release
description: "Release @takazudo/zfb and its lockstep packages by following the repository's canonical RELEASING.md (version judgment, bump, changelog pages for the packages that changed, required CI on the bump SHA, draft Release, Darwin admission, publish, watch, delivery verification, Latest promotion, Homebrew). Artifact sizes and island totals are reports; a version bump does not rebaseline them. Use only when the owner has authorized a specific release. Cloud sessions consume owner-Mac Darwin inputs and stop when they are missing."
---

# zfb release (Codex)

Follow [`RELEASING.md`](../../../RELEASING.md) at the repository root **exactly**, after reading all
of it. This file only adds Codex notes; where they disagree, `RELEASING.md` wins.

- Confirm the owner authorized **this** release in the task. A green CI run, a merged PR or a
  development instruction is not release authorization.
- Run `node scripts/release/release-status.mjs --tag v<version> --probe-capabilities` before any
  change. Missing capability is a stop; never change credentials, secrets or protection. A refused
  tag push is not missing capability: use the Actions route (`release-coordinator.yml`) through
  whatever can dispatch a workflow, or print the exact dispatch for the owner.
- A Cloud session never creates Mac evidence. Phase M runs on the owner's Mac or an Apple Silicon
  Grok macOS VM; when Darwin inputs are missing or rejected, print the Mac prompt from
  `RELEASING.md` and stop.
- Heavy commands use `HEAVY_GUARD` or a guard under `$HOME/.codex/scripts/` when present. Check free
  disk before any full Rust build (an observed Cloud filesystem was 32 GB).
- Homebrew needs push access to `Takazudo/homebrew-tap`; without it, report the exact command for
  the owner.
