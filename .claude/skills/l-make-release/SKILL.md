---
description: "Release @takazudo/zfb by following the canonical RELEASING.md: judge the version, bump the eleven lockstep packages, write a changelog page for each package that changed, push, verify required CI on the bump SHA, create the draft GH Release, admit the owner-Mac Darwin inputs (built with scripts/build-darwin-local.sh; x86_64 Rosetta-translated), publish without GitHub Latest, watch release.yml and the installer smoke, verify delivery, then promote Latest and update Homebrew. Artifact sizes and island totals are reports; a version bump does not rebaseline them. npm auth is OIDC trusted publishing only. STABLE-BY-DEFAULT: with no argument a patch/minor lands on npm `latest`; a major stops and asks. Stops (never works around) on missing Darwin inputs or an unacknowledged provenance downgrade. Pass --confirm to stop at the unpublished draft. Triggers on rough requests like \"bump version\", \"cut a release\", \"release zfb\", \"make a release\"."
user-invocable: true
argument-description: "Optional — no argument: judge the level from the commits and land a patch/minor stable (a major stops and asks). next — force a prerelease (-next.1 at the judged level from a stable, or -next.N+1 continuing a prerelease). major|minor|patch — force a prerelease on that component. stable — promote the current prerelease. stable major|minor|patch — force a specific stable bump. --confirm — present the proposal and wait, and stop at the unpublished draft. cancel — delete an orphaned draft GH Release instead of releasing. resume — re-run scripts/release/release-status.mjs and continue from its recommendation."
---

# /l-make-release

**Follow [`RELEASING.md`](../../../RELEASING.md) exactly**, after reading all of it. This skill only
maps arguments and adds Claude Code notes; where they disagree, `RELEASING.md` wins.

## Arguments

- Version arguments map to `RELEASING.md` "A2. Version judgment".
- No `--confirm`: run autonomously. The invocation authorizes this one release, including the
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
