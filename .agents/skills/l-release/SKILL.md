---
name: l-release
description: Explicitly ship one owner-authorized zfb round or resume it.
disable-model-invocation: true
---

# Release one round

Read RELEASING.md in full. It controls distribution, arguments and gates.
Only explicit owner invocation for this specific release authorizes release actions.
Check Step 0, open PRs, remote release branches, drafts, tags, Actions, registry and site
receipts before claiming anything. Resume matching work via l-release-recover. For each
destination record the last independently verified SHA, version, channel and evidence.
If unknown or another target shares an active round, reconcile with its owner first.

Fetch main and develop. Record their object IDs and authorized scope. Use A3's candidate.mjs
analysis for each delivered SHA before version judgment. Review the union history
and combined tree diff. Stop on conflicts. Bind approval and reservation to that
tree and both frozen commits. Verify the actual merge with A3 before edits.
Stop on extras for narrow requests. Perform A1–A3 without moving refs or editing the checkout.
With `--confirm` present the proposal and wait for explicit owner approval before **any remote write** or checkout change, including reservation, remote comments, cancellation, dispatch or recovery.
Always obtain major confirmation separately. Reconfirm changed proposals.

Only after approval follow the A3 reservation procedure. Never use the durable
`release/reservation` ref as the PR branch or merge it. Use a distinct temporary
`release/round-<id>` branch from frozen main for the PR. A competing claim stops and
reads the winner. Resume existing work only after verifying ownership. Keep public
receipts in the PR and use the reservation commit if interrupted before PR creation.

Continue A4 through A8 on the temporary branch, never merging later develop commits. Invoke
l-release-audit before and after corrections. Decide separately for sites, binaries and npm.
Skip unaffected destinations with reasons. No package impact means no version or publication.
Otherwise judge aggregate compatibility, confirm any major, bump all eleven together,
regenerate derived files and add only affected changelog lanes and paired docs.
After every head (including bots) or base change re-audit the actual merge, repeat tests and
require fresh successful checks. No label, marker, skipped run or prior approval substitutes.
Only merge normally with authorization. Verify A9 against the accepted commit, then follow
A10, M and A11–15 in order. Preserve OIDC, staging and promotion order. Record each package's
version, provenance, dist-tag and clean-room result, binary smoke and each applicable
main deployment SHA and changed-route smoke separately. After delivery merge accepted main
into current develop through a checked sync PR. Preserve newer work. Retry sync alone if needed.
Keep the independent reservation through all deliveries and verified back-sync.
Only its owner may retire it after checking the exact reservation SHA and completed
ledger (or explicit authorized abandonment). Stop on a mismatch. Never force-update it.

## Cloud and Codex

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

## Arguments

- Version arguments map to `RELEASING.md` "A2. Version judgment".
- No `--confirm`: within the named authorization run autonomously. Explicit owner invocation authorizes this one release, including the
  `make_latest` promotion after a delivery-verifier exit 0. It never authorizes a provenance
  downgrade acknowledgement or `allow_provenance_downgrade=true`; those are the owner's.
- `--confirm`: show the A3 proposal and wait before the first change, ask before deleting drafts,
  stop after A10 with the draft unpublished and print the remaining steps.
- `cancel`: "Cancel and clean up". `resume`, or any re-invocation: "Step 0".

## Claude Code notes

- Run `release-status.mjs --probe-capabilities` once the version is known, and Step 0 after every
  interruption or compaction.
- Wait for CI and `release.yml` with `run_in_background: true` or `/watch-ci`; never end the turn
  waiting, and never poll in a blocking loop.
- Heavy local commands go through `$HOME/.claude/scripts/heavy-guard.sh` when present.
- Phase M runs here only on the owner's Mac or an Apple Silicon Grok macOS VM; anywhere else, print
  the Mac prompt from `RELEASING.md` and stop.
- A session that cannot push tags uses the Actions route (`release-coordinator.yml`), through the
  GitHub MCP server when `gh` is unavailable.
- Keep JSON evidence outside the checkout (the session scratchpad or the repo-scoped cclogs dir)
  and name the paths in the report.
