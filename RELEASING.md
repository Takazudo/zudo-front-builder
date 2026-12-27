# Releasing zfb

> **Shortened procedure.** This file was cut to about half its length in #5236. Until one release
> has been completed with it, keep the
> [previous full text](https://github.com/Takazudo/zudo-front-builder/blob/2eeee53360b39472d54c7a2ac30f8a3225c2a3c5/RELEASING.md)
> open beside it and stop on any step this file does not answer. Remove this note after that
> release.

This is the only release procedure for `@takazudo/zfb` and its lockstep packages. A human, a local
Claude Code session (`/l-release`) or a Codex session (`.agents/skills/l-release`) follows
the same steps from a fresh checkout. The skills only map arguments to this file; when they
disagree, this file wins. Background that is not procedure:

- [`scripts/darwin-artifact-contract.md`](scripts/darwin-artifact-contract.md): the Darwin input
  contract, receipt schema and admission rules.
- [`research/npm-oidc-cutover.md`](research/npm-oidc-cutover.md): the owner's npm trusted
  publisher setup and credential runbook.

## Linux arm64 npm publication

`release/npm-publication-policy.json` at the release commit decides which packages are published.
Never hard-code a count, and never let a newer script change an old release's set: a source whose
policy suspends `@takazudo/zfb-linux-arm64-gnu` (v7.0.0) keeps ten packages, a source with no
policy file (v6.1.4) keeps eleven. Pack, publish, verification, status, finalize, promotion and
cleanup all use the source's set and reject a missing, duplicate or unexpected row. The only
allowed `suspended` values are `[]` and `["@takazudo/zfb-linux-arm64-gnu"]`. Linux arm64 builds,
archives and the standalone installer stay supported either way.

## Authority and stop conditions

With `--confirm`, including on resume, perform Step 0 and A1–A3 read-only first.
Present the proposal and wait for explicit approval before any write, including any
reservation, draft cleanup, PR, comment or dispatch. Stop again at the unpublished draft.
Major confirmation and owner-only actions retain their independent gates.

A release is a production action: it merges a reviewed PR to `main`, creates a tag, publishes the source-policy active set of
immutable npm versions and moves public channels. Only the owner authorizes one, per release.
Development integration, a merged PR or a green CI run never implies release authorization.

An agent following this file **stops and reports** (never works around) when:

- the release needs Darwin inputs that are missing or fail admission (a Phase M host produces
  them — see [Phase M](#phase-m-darwin-inputs-on-the-owners-mac));
- the provenance preflight reports a trust downgrade that the owner has not acknowledged (see
  [Provenance contract](#provenance-contract-and-the-downgrade-blocker));
- a recovery dispatch would need `allow_provenance_downgrade=true`;
- a step would create or edit `release/provenance-policy.json` (owner-authored only);
- a no-argument version judgment lands on a **major** (version-strategy question);
- GitHub capability is missing for the next step (push, Release write, workflow dispatch);
- `scripts/release/release-status.mjs` recommends `blocked:<reason>`.

Never: push a tag (publishing the draft creates it), delete or edit a **published** Release's tag, publish npm packages by hand, use
`gh release upload --clobber`, create a second Release for a version, add a hosted macOS runner,
invent or copy qualification evidence, weaken a gate, or treat pending/cancelled/skipped/
pass-on-retry as passed.

## Environments and phases

| Phase | Where | What |
| --- | --- | --- |
| **A** | any host: the owner's Mac, a Grok macOS VM, Linux, Codex or Claude Code Cloud | version, changelog, bump commit, CI, draft Release, admission, publish, watch, verify, promote |
| **M** | the owner's Apple Silicon Mac, or an Apple Silicon Grok Build Cloud macOS VM | build and qualify both Darwin targets with `scripts/build-darwin-local.sh` and upload them to the draft |

There is no hosted macOS runner in the release. `x86_64-apple-darwin` is qualified under Rosetta 2
and labelled **Rosetta-translated**, never "native Intel"; it says nothing about speed. A Linux or
Codex session can only use Darwin inputs that already exist. Otherwise give the owner the
[Mac prompt](#paste-ready-mac-prompt) and stop.

Some steps need more than a Cloud session has:

| Step | Who can do it |
| --- | --- |
| Phase M (Darwin build and receipts) | The owner's Mac, or an Apple Silicon Grok Build Cloud macOS VM. |
| A provenance-downgrade acknowledgement | Only the owner. |
| The A8 PR to `main` | Owner-authorized merge after all required checks. Never bypass protection. |
| Publishing the draft (this creates the tag) | A session that cannot publish or create tags uses the [Actions route](#a12-actions-route-release-coordinator). Nobody pushes a tag. |
| The A15 Homebrew push | Needs tap credentials. |

### Grok Build Cloud macOS VM

Validated on v10.0.0 as a Phase M host. On a fresh VM install Rosetta 2
(`softwareupdate --install-rosetta --agree-to-license`), Node `>=26.15.1`, `corepack` for pnpm,
and a darwin-x64 Node `>=24` for `ZFB_X64_NODE`. The bump goes
through a PR the owner merges; [A9](#a9-required-ci-on-the-source-sha) then runs on the merged SHA.
A push to `Takazudo/homebrew-tap` answers 403 unless that repository is attached; otherwise run
A15's Homebrew step elsewhere.

### Heavy local commands

Use the machine's `heavy-guard.sh` when it is installed (`HEAVY_GUARD`, else
`$HOME/.claude/scripts/heavy-guard.sh`, else `$HOME/.codex/scripts/heavy-guard.sh`) as
`<guard> -- <command>`; otherwise run the command directly. Exit 75 from the guard means not run,
never a test failure.

### GitHub capability (check first)

```sh
node scripts/release/release-status.mjs --tag v<version> --probe-capabilities
```

It reports `gh` authentication, the repository permission, whether Actions are readable and
whether `release-coordinator.yml` exists, and dispatches nothing. Phase A needs release branch push and PR access,
Release write and `actions: write`. Missing capability is a stop, not a reason to change
credentials or protection. A Cloud session with an unauthenticated `gh` may use another GitHub
tool it has (such as an MCP server that dispatches workflows); with none, report the exact owner
command.

## Identities to record

Record these in the release report and keep JSON evidence outside the checkout:

- **Source SHA**: the accepted main merge commit. The draft targets it, the tag peels to it, Darwin receipts bind
  to it, `release.yml` builds it. Later commits on `main` never join the release.
- **Source tree**: `git rev-parse <source-sha>^{tree}`.
- **Tested checkout**: `HEAD`, `HEAD^{tree}` and `git status --porcelain` where A7 ran. Its tree
  must equal the source tree.
- **Control SHA**: the commit whose `release.yml` ran. It equals the source for `release: published`
  and for the coordinator's dispatch at the tag; a recovery or finalize from `main` uses `main`'s
  head. Record both.
- **Run evidence**: every run, attempt and job ID with its first result and every retry; the
  Darwin receipt digests and the admission verdict.

## Step 0: where am I? (start and after every interruption)

```sh
node scripts/release/release-status.mjs --tag v<version> [--json]
```

Read-only. It reports the source (`kind: draft-target` before publication, `kind: tag` after), the
Release, the expected assets, required CI on the source, Darwin admission, npm state, dist-tags and
the `release.yml` runs, and **one** recommended action:

| Recommendation | Go to |
| --- | --- |
| `prepare-darwin` | [Phase M](#phase-m-darwin-inputs-on-the-owners-mac) (Linux or Codex Cloud: hand off and stop) |
| `publish-draft` | [A11](#a11-admission-and-provenance-preflight) then [A12](#a12-publish-the-draft), or its [Actions route](#a12-actions-route-release-coordinator) when the session cannot push tags |
| `wait-npm-processing` | [npm is still processing a package](#npm-is-still-processing-a-package): stop and report |
| `dispatch-recovery` | [Recovery](#recovery-a-published-release-whose-build-or-publish-failed) |
| `dispatch-finalize` | [Finalize](#finalize-only-dist-tags-digest-asset-verification) |
| `blocked:<reason>` | stop and report the reason |
| `complete` | [A14](#a14-verify-delivery) onward if not yet done, else report |

| Reason | Meaning |
| --- | --- |
| `blocked:release-missing` | no tag ref and no Release for the version (before A10, expected) |
| `blocked:release-target-not-sha` | the draft's `targetCommitish` is a branch name, not a full SHA; delete it and recreate it with `--target "$SOURCE_SHA"` (A10) |
| `blocked:tag-missing` | a **published** Release without a tag ref; investigate, never retag |

Before anything is bumped, start at [A1](#a1-preconditions). Resume by re-running Step 0 and acting
on its one recommendation. Never reconstruct state from memory or an earlier session's notes.

## Phase A: prepare (any environment)

### A1. Preconditions

1. Fresh checkout of `main`, clean tree (`git status --porcelain` empty), `git fetch --tags origin`.
2. `gh` authenticated and capable (see [GitHub capability](#github-capability-check-first)).
3. Node and pnpm per `package.json`. Defer installation until after the A3 gate.
4. At least one `v*` tag exists.
5. Orphaned drafts: `gh release list --json isDraft,tagName --jq '.[] | select(.isDraft) |
   .tagName'`. A different version may belong to another active round. Stop until ownership
   and explicit cancellation authority are confirmed. A draft for the
   target version is handled in [A10](#a10-partial-state-and-the-draft-release).

Freeze the current main and develop object IDs and inspect the proposed combined change
against the last verified delivery of each destination. Check for an existing
`release/reservation` on origin and resume only verified matching work. Do not write yet.

### A2. Version judgment

First compute the frozen candidate in A3. Read the current version with
`git show "$CANDIDATE_TREE:packages/zfb/package.json"` (the source of truth; the workspace root
stays `0.0.0`). Each rule sets **which component bumps** and **which channel** the result lands on:
`-next.N` publishes to npm `next`; a stable version publishes to `latest`, which `npm i`,
`brew install` and `install.sh` resolve.

**No argument — stable by default.** Judge the level from [A3](#a3-change-analysis-and-lanes):
any breaking change (`!` suffix or `BREAKING CHANGE`) → major; else any `feat:` → minor; else patch.

- From stable `X.Y.Z`: patch → `X.Y.{Z+1}`, minor → `X.{Y+1}.0`; land it stable.
- From prerelease `X.Y.Z-next.N`: promote to `X.Y.Z` (the triple already claims its level); only a
  breaking change escalates to `{X+1}.0.0`.
- **Major → stop and ask** the owner: stable `{X+1}.0.0` now, or `{X+1}.0.0-next.1` soak. `latest`
  is immutable once published. This is the only judgment that pauses.

**Explicit arguments:**

| Argument | Result |
| --- | --- |
| `next` | from stable: `-next.1` at the judged level; from `X.Y.Z-next.N`: `X.Y.Z-next.{N+1}` |
| `major` / `minor` / `patch` | prerelease on that component: `{X+1}.0.0-next.1`, `X.{Y+1}.0-next.1`, `X.Y.{Z+1}-next.1` |
| `stable` | strip `-next.N` from the current prerelease (error if already stable) |
| `stable major\|minor\|patch` | bump that component of the release triple and land it stable |

Post-1.0 semver is a compatibility claim, not a size estimate: anything that breaks an existing
project is a major. Prefix-derived levels measure shape, not risk — choose `next` deliberately when
a batch smells like it needs a soak.

**Validation:** the new version must be strictly greater under semver precedence
(`1.0.0-next.1 < 1.0.0`) and must not already exist as a published Release or npm version.

### A3. Change analysis and lanes

```sh
git fetch --tags origin
git tag -l 'v*' --sort=-v:refname | head -1                                    # normal base
git tag -l 'v*' --sort=-v:refname | grep -E '^v[0-9]+\.[0-9]+\.[0-9]+$' | head -1  # promotion base
# Resolve verified delivery tags to commits. Repeat for each destination.
node scripts/agent-workflows/candidate.mjs analyze "$MAIN_SHA" "$DEVELOP_SHA" "$DELIVERED_SHA"
```

Use a complete history checkout and Git 2.38 or later. Freeze both fetched tips before
analysis. For npm use the latest verified delivered version, or the latest verified stable
delivery for promotion. Verify the tag and peeled commit against delivery receipts.
Stop on uncertain baselines, merge conflicts, missing history or command failure.
The helper computes local Git objects only. No branch, index, worktree or remote changes
are needed for this proposal.

- Record the returned `tree` as `CANDIDATE_TREE`. Review `history`, the union of commits
  reachable from either frozen tip excluding the delivered history, including full
  message bodies for breaking changes. Use this and the combined diff for A2 and all
  lane decisions. Check for unauthorized extras on both sides. Ignore later branch tips.
- **Zero-commit guard:** an empty union means no new commits for that destination.
  Stop on inconsistent evidence (empty history but changed paths). A promotion can
  still have changes relative to the last stable release.
- Categorize by prefix: Breaking Changes, Features (`feat:`), Bug Fixes (`fix:`), Other Changes.

Then classify every user-facing change into the five package lanes. The lane list lives in
`scripts/release/changelog-pages.mjs`:

| Lane | Owns |
| --- | --- |
| `zfb` | the Rust engine and CLI, `@takazudo/zfb`, `@takazudo/zfb-slugify` and the native carrier packages |
| `zfb-runtime` | browser runtime behavior and API |
| `zfb-adapter-cloudflare` | Cloudflare adapter behavior and API |
| `create-zfb` | the generator CLI and the projects it generates |
| `zfb-md-wasm` | the MD/WASM package: entries, API, artifacts and package behavior |

- A change that affects several packages goes into every affected lane. Repo-only docs, tests, CI
  and maintenance with no package-facing effect go into none.
- **Decide and record each of the five lanes as `changed` or `unchanged`**, with the commits that
  make a lane `changed`, in the release report. Only a `changed` lane gets a page. An unchanged
  package gets no page, and the release body says "No package-specific changes" for it. Never copy
  another package's narrative into a lane.
- To decide a lane, also read the diff of its owned paths since the base, not only commit
  subjects: `git diff "$DELIVERED_SHA" "$CANDIDATE_TREE" -- <paths>`. An empty diff on a wrong path looks like
  "unchanged", so use these paths:

  | Lane | Paths |
  | --- | --- |
  | `zfb` | `crates/`, `Cargo.toml`, `Cargo.lock`, `packages/zfb`, `packages/zfb-slugify`, `packages/zfb-linux-*`, `packages/zfb-darwin-*`, `packages/zfb-win32-*`, `install.sh`, `install.ps1` |
  | `zfb-runtime` | `packages/zfb-runtime` |
  | `zfb-adapter-cloudflare` | `packages/zfb-adapter-cloudflare` |
  | `create-zfb` | `packages/create-zfb`, `crates/zfb/templates` (the generated projects) |
  | `zfb-md-wasm` | `crates/zfb-md-wasm` and every workspace crate it depends on, today `zfb-content`, `zfb-render`, `zfb-md-ast`, `zfb-md-extras`, `zfb-types`, `zfb-js-host`, `zfb-router` (check `crates/zfb-md-wasm/Cargo.toml` and those crates' path dependencies) |

- **No lane changed** (for example a patch that only restores provenance): give the `zfb` lane a
  page anyway, and say in it why the release exists. `create`, `notes` and the release
  coordinator all refuse a release with no page.

Print both tip SHAs, each delivered SHA, candidate tree, current → new version, categorized commits and all five lane decisions.

With `--confirm`, wait here for explicit approval before any write. Obtain separate major
approval when needed. Recheck authority, destination list, SHAs and existing rounds.
For an approved new round only, prepare a private JSON proposal with `base` (main SHA),
`develop` (SHA), `tree` (approved candidate tree SHA), `targets` (array drawn from npm, binaries, docs, showcase),
`authorized: true`, `confirm` (boolean reflecting the invocation) and `confirmed: true`
only after required confirmation. Run from the verified repository:

```sh
node scripts/agent-workflows/reserve.mjs --claim "$PROPOSAL_JSON"
```

Proceed only on `claimed: true`. Save the returned reservation SHA. Otherwise stop,
read the existing remote reservation commit and reconcile ownership. The independent
`release/reservation` branch must survive PR auto-deletion. Never merge or repurpose it.
Create a separate `release/round-<id>` from the approved main SHA. Merge only the frozen
develop SHA and check the actual result before installing or editing:

```sh
git merge --no-ff "$DEVELOP_SHA" &&
  node scripts/agent-workflows/candidate.mjs verify "$MAIN_SHA" "$DEVELOP_SHA" "$CANDIDATE_TREE"
```

Stop on conflict, wrong parents, dirty checkout or different tree. Reanalyze and
obtain fresh approval before proceeding with any changed candidate. After verification
run `pnpm install --frozen-lockfile`.
Re-audit the result before edits. Keep the reservation through verified delivery and
back-sync per l-release. A changed proposal requires renewed approval.

### A4. Artifact reports (not a rebaseline)

A version bump never rebaselines sizes. Do not edit `shipped-sizes.json` for it, and never refresh
it from a Mac. CI's md-wasm and Wind checks report size differences as information and still fail a
missing artifact, a failed build, a hash mismatch or a real CSS/HTML change.

### A5. Bump, sync, lockfile

Apply on the release working tree:

1. Set `version` in `packages/zfb/package.json` (no `v`).
2. `node scripts/sync-platform-versions.mjs` — propagates to all lockstep packages and
   `optionalDependencies`.
3. `pnpm install --lockfile-only` — never a plain install here (a non-TTY purge aborts with
   `ERR_PNPM_ABORTED_REMOVE_MODULES_DIR_NO_TTY`); use `CI=1 pnpm install` later when a consistent
   `node_modules` is needed.
4. Lockfile drift check: `git diff pnpm-lock.yaml | awk '/^[+-]/ && !/^[+-]  / { print }' | head -20`.
   Anything beyond `workspace:` version lines (a benign registry `deprecated:` annotation aside) is
   a stop.

### A6. Changelog MDX (changed lanes only)

Create a page for each `changed` lane from A3 (English only; the changelog has no Japanese pages):

```sh
node scripts/release/changelog-pages.mjs create <version> <changed lane>... [--date YYYY-MM-DD]
```

The script refuses an unknown lane, a lane named twice and an existing page, computes each page's
`sidebar_position` inside its own lane, and gives a lane's first-ever page `pagination_next: null`
so the pager cannot cross into another lane. It writes this shape with a `TODO(release)`
placeholder; replace the body:

```mdx
# v<version>

Released: <YYYY-MM-DD>

## Breaking Changes

- description (hash)

## Features

- description (hash)

## Bug Fixes

- description (hash)

## Other Changes

- description (hash)
```

Rules:

- Only include sections that have entries for that package. `Released:` is today's date.
- Each entry: commit subject followed by the short hash in parentheses.
- Duplicate a cross-package change into every affected page.
- **Never call shipped `zfb-md-wasm` artifacts "unchanged" without saying what that covers.** The
  four `.wasm` files embed `ZFB_RELEASE_VERSION`, so every release moves all four SHA-256 digests,
  even when the code and byte sizes are identical. "Artifacts and their sizes are unchanged" in
  v2.15.1 read as "nothing to re-verify" and nearly caused a skipped re-pin (#2885). Say sizes when
  you mean sizes, say that digests still move, and point to the Release asset
  `zfb-md-wasm-<version>-shipped-artifacts.json` and the package export
  `@takazudo/zfb-md-wasm/shipped-artifacts.json`. No digest table, no transient CI run as source.
- Releasing on an older line (a `2.6.x` patch after `2.7.0`) would place the page above `2.7.0`.
  It has never happened; if it does, renumber the tail by hand so position order matches semver,
  and say so in the report.

### A7. Focused checks

Run on the working tree that becomes the bump commit, and record the
[tested checkout](#identities-to-record):

```sh
pnpm --filter @takazudo/zfb test
<guard> cargo build -p zfb --bin zfb   # the config/dev lib tests spawn this binary
<guard> cargo test --package zfb --lib
pnpm --filter docs check
pnpm --filter docs build          # strict broken-link mode via the package script
pnpm --filter docs check:html
node scripts/release/changelog-pages.mjs notes <version>   # refuses a leftover placeholder
```

**Check the unchanged lanes now, before the commit.** Read every lane that `notes` prints as
"No package-specific changes" against the A3 diff of its paths. The release coordinator only
checks that at least one page exists, so a forgotten page would pass every later gate. A missing
page found here goes back to A6.

Any failure stops the release. With a `--lockfile-only` tree, either `CI=1 pnpm install` first or
pass `--config.verify-deps-before-run=false` to the TS test. The Rust leg is `--lib` because the
version stamp rebuilds every V8-linked integration binary; the full suite runs in `health.yml` on
the bump commit at A9. Run it locally only when the release has Rust changes CI has not tested on
`main`. When the release touches `packages/zfb-runtime` router code, the owner also runs
`pnpm test:webkit-back` on the Mac (never in CI).

### A8. Commit and push (freezes the source SHA)

One atomic commit: the lockstep `package.json` files, `pnpm-lock.yaml` and the pages A6 created.
Do not edit historical size tables or `shipped-sizes.json` to match the new version.

```sh
git add packages/*/package.json crates/zfb-md-wasm/npm/package.json pnpm-lock.yaml \
  docs/src/content/docs/changelog/*/v<version>.mdx
git status --porcelain   # nothing release-related left unstaged
git commit -m "chore(release): bump to v<version>"
git push -u origin HEAD
gh pr create --base main --draft
```

- **PR route** (no admin bypass): re-audit the final diff, verify required PR runs on the current head against the current main base, then mark ready with preview authorization. After the owner merges
  it, `git fetch origin main` and set `SOURCE_SHA=$(git rev-parse origin/main)` and
  `SOURCE_TREE=$(git rev-parse origin/main^{tree})`, after checking that this commit is the merge
  of the bump PR. Save the verified PR head, base, tree and run IDs for A9.
- **Resuming** in a new shell: take `SOURCE_SHA` from the source Step 0 reports, and
  `SOURCE_TREE=$(git rev-parse "$SOURCE_SHA^{tree}")`.

### A9. Required CI on the source SHA

```sh
node scripts/release/verify-source-ci.mjs --sha "$SOURCE_SHA" [--json]
```

It checks the required contexts from `scripts/apply-main-ruleset.sh` on exactly that SHA, counting
only check runs from each context's own workflow. Continue only on exit 0. Exit 1 is "not passed":
pending, cancelled, **skipped**, failed and missing alike; exit 2 is a usage or read error.
`pnpm audit (prod)` and `Docs gate` run only on pull requests, so on a direct push they are
reported `not-applicable-pr-only`, never counted as passed; name them in the report.
Require `--require-pr-only` on the PR head before merge. A merge commit has a different
SHA. Verify its parents are that base and head and its tree matches the tested merge.
Run A9 on that accepted SHA independently. Never transfer PR results to a different tree. The source
must also be reachable from `origin/main`. A fix on `main` is a new source commit: set
`SOURCE_SHA` to that commit and run A9 again, and if the fix is visible to users, correct the
changelog pages first (A6, then A8).
No draft Release before exit 0.

The full Wind comparison is not a required context: it runs in `wind-full.yml` on every push to
`main`. Continue only when that workflow's `wind-full` job concluded `success` on exactly
`SOURCE_SHA`; pending, cancelled, skipped, failed and missing stop the release like exit 1:

```sh
gh api "repos/Takazudo/zudo-front-builder/actions/workflows/wind-full.yml/runs?head_sha=$SOURCE_SHA&event=push" \
  --jq '.workflow_runs[] | [.id, .status, .conclusion] | @tsv'
```

### A10. Partial state and the draft Release

Re-run [Step 0](#step-0-where-am-i-start-and-after-every-interruption). For the target version:

- **Published Release exists** → stop; the version is live and immutable. A new attempt is a new
  version.
- **Draft exists targeting `$SOURCE_SHA`** → reuse it (its uploaded Darwin inputs stay valid).
- **Draft exists targeting another commit** → it is stale: delete it
  (`gh release delete v<version> --yes`, no `--cleanup-tag`) and recreate. Its Darwin inputs were
  bound to the other source and must be rebuilt.

Create the draft. The release body comes from the pages at the source; it names all five packages:

```sh
PRERELEASE_FLAG=$([[ "<version>" =~ -next\.|-beta\.|-rc\. ]] && echo --prerelease || true)
git checkout --detach "$SOURCE_SHA" \
  && node scripts/release/changelog-pages.mjs notes <version> > <evidence-dir>/release-notes.md \
  && gh release create v<version> --draft --target "$SOURCE_SHA" --title "v<version>" \
    --notes-file <evidence-dir>/release-notes.md $PRERELEASE_FLAG
git switch main
```

If `notes` shows a missing page here, the bump commit is wrong: `git switch main`, delete the draft
(`gh release delete v<version> --yes`), and fix it with a corrective PR from A6 (A8–A9 again).

The body never contains the provenance-downgrade marker when an agent creates it. A draft fires no
workflow; GitHub creates the tag ref only when the draft is published.

## Phase M: Darwin inputs on the owner's Mac

A Phase M host (the owner's Apple Silicon Mac or a [Grok macOS VM](#grok-build-cloud-macos-vm),
Rosetta 2 installed) builds `aarch64-apple-darwin` natively and `x86_64-apple-darwin` for
Rosetta-translated qualification from the exact source SHA, and uploads ten assets to the draft:
per target the CLI archive and its `.sha256`, the `zfb-css` addon and its `.sha256`, and
`zfb-<version>-<triple>.qualification.json`.

```sh
git fetch origin --tags && git checkout --detach <SOURCE_SHA>
git status --porcelain                         # must be empty
ZFB_X64_NODE=/absolute/path/to/x64/node CARGO_BUILD_JOBS=1 \
  scripts/build-darwin-local.sh --source <SOURCE_SHA> --upload v<version>
```

- `--source` must equal `HEAD`. Without a tag ref the script binds to the **draft**, which must
  target exactly `--source` as a full SHA; that is why A10 uses `--target "$SOURCE_SHA"`. Do not
  create a tag.
- It refuses a dirty tree, an out dir inside the checkout, a non-Apple-Silicon host or missing
  Rosetta; honors the heavy guard; qualifies each archive once (no retries); self-admits; and
  uploads only to a draft without `--clobber` (identical bytes skipped, different bytes stop).
  `--check-only` runs only the argument and source checks.
- A compile timeout means **build incomplete**. A receipt with `status=failed` is never uploaded.

Record the receipt digests, each `host.arch_label` (`native-arm64`, `rosetta-translated`) and the
`sw_vers` line.

### Paste-ready Mac prompt

When a non-Mac session finds Darwin inputs missing or rejected (`prepare-darwin`, or a failed
admission in A11), it stops and gives the owner this prompt for a
local session on the Mac (fill in the values):

```text
Phase M of RELEASING.md for zfb v<version>. Source SHA <SOURCE_SHA> (tree <SOURCE_TREE>); the
draft Release v<version> targets it. In a clean checkout of Takazudo/zudo-front-builder: fetch,
check out <SOURCE_SHA> detached (do not create a tag; the script binds to the draft), then run
`ZFB_X64_NODE=<x64 node> CARGO_BUILD_JOBS=1 scripts/build-darwin-local.sh --source <SOURCE_SHA>
--upload v<version>` through the heavy guard if present. Do not publish the Release, do not add the
provenance-downgrade marker unless I decide to, and do not use --clobber. Report the ten uploaded
asset names, both receipts' arch_label and qualification.status, the first result of every check
and the script's final admission line.
```

## Phase A continued: publish and deliver

### A11. Admission and provenance preflight

```sh
gh release download v<version> --pattern '*apple-darwin*' --dir <empty-dir>
node scripts/admit-darwin-artifacts.mjs --dir <empty-dir> --version <version> \
  --source-commit "$SOURCE_SHA" --source-tree "$SOURCE_TREE" --repo-root . \
  --json-out <evidence-dir>/admission.json \
  && node scripts/check-provenance-preflight.mjs --version <version> --mode mac-local
```

Admission: exit 0 admitted, 1 rejected, 2 usage or I/O error. Rejected or missing inputs go back
to Phase M; a conflicting asset is deleted only by the owner. Admission binds bytes to receipts and
the source; it cannot prove the receipt's execution
([contract](scripts/darwin-artifact-contract.md#what-linux-admission-cannot-prove)). `release.yml`
repeats it before any irreversible step.

Preflight: exit 0 means no downgrade, or every downgrade is covered by the owner's committed policy
(one `ACKNOWLEDGED ... by release/provenance-policy.json` line per package; record them and
continue). Exit 1 is an unacknowledged downgrade: stop. Exit 2 is a registry error: fail closed and
retry later. After the owner acknowledges, run the preflight again and continue only on exit 0.

### Provenance contract and the downgrade blocker

npm authentication is OIDC trusted publishing only (`Takazudo` / `zudo-front-builder` /
`release.yml`, no environment, **Allow npm dist-tag** on each package). There is no `NPM_TOKEN`,
and `scripts/npm-oidc-preflight.mjs` fails closed on a stored credential. The `pack` job builds and
packs without `id-token`; the `publish` job runs no package code, re-verifies every tarball and runs
`npm publish <tgz>` with explicit provenance per package.

Both Darwin packages are built on the owner's Mac, so they publish without an attestation; an
Actions attestation would be false. Older Darwin versions keep theirs
(`@takazudo/zfb-darwin-arm64` since 1.0.0, `@takazudo/zfb-darwin-x64` since 2.13.0), so every
release is a trust downgrade for users of pnpm's `trustPolicy: no-downgrade`; see the
[consumer troubleshooting page](docs/src/content/docs/build-with-zfb/extensions-troubleshooting/troubleshooting.mdx).
The preflight is default-deny. The owner acknowledges by one of two routes:

1. **Per run:** `<!-- zfb-release: allow-provenance-downgrade -->` in the draft body, or
   `allow_provenance_downgrade=true` on a dispatch.
2. **Durable:** a committed `release/provenance-policy.json` (schema `zfb-provenance-policy/v1`,
   read only from `origin/main`). It covers only `mac-local` mode, only the locally built Darwin
   carriers, from `unattested_from_version` on. It covers both carriers from 6.1.1, so a normal
   release prints two `ACKNOWLEDGED` lines and needs no marker.

**Only the owner writes that file or the marker, or sets that input.** On an uncovered downgrade an
agent stops, reports the package, version and earlier attested version, and points to
[`research/npm-oidc-cutover.md`](research/npm-oidc-cutover.md#c-darwin-provenance-downgrade-decision).

### A12. Publish the draft

**Only when Step 0 recommends `publish-draft`** — the single gate. Confirm its source is
`kind: draft-target` at `$SOURCE_SHA`. The direct checks — `verify-source-ci.mjs` exit 0 (A9),
`admit-darwin-artifacts.mjs` exit 0 and a clear or owner-acknowledged preflight (A11) — are a
cross-check: if any disagrees with Step 0, stop and report; they never substitute for
`publish-draft`.

- **Stable:** publish without GitHub Latest in **one** REST request. `install.sh` and
  `install.ps1` install whatever carries Latest, and delivery is not proven yet; a bare
  `gh release edit --draft=false` or the web UI's "Set as the latest release" would set it:

  ```sh
  RELEASE_ID=$(gh release view v<version> --json databaseId --jq .databaseId)
  printf '%s' '{"draft": false, "prerelease": false, "make_latest": "false"}' \
    | gh api -X PATCH "repos/Takazudo/zudo-front-builder/releases/${RELEASE_ID}" --input -
  gh api repos/Takazudo/zudo-front-builder/releases/latest --jq .tag_name   # still the previous stable
  ```

- **Prerelease:** `gh release edit v<version> --draft=false` (never Latest).

Publishing fires `release: published`, which runs `release.yml` from the tag (control SHA = source
SHA). Release assets are never clobbered: a missing asset is uploaded, an identical one skipped, a
different one fails the run.

### A12 (Actions route): release coordinator

For a session that cannot push tags or publish the draft (Claude Code Cloud's git proxy refuses
tags). Same gate: `publish-draft` and a clear or owner-acknowledged A11. Dispatch
`release-coordinator.yml` from `main` with the frozen version and SHA, first as a dry run:

```sh
gh workflow run release-coordinator.yml --ref main \
  -f version=<version> -f sha="$SOURCE_SHA" -f dry_run=true    # read-only gate first
gh workflow run release-coordinator.yml --ref main \
  -f version=<version> -f sha="$SOURCE_SHA" -f dry_run=false
```

`dry_run` defaults to **true** here, the opposite of `release.yml`; pass it explicitly anyway. The
coordinator (`scripts/release/coordinate-release.mjs`) repeats the gate before each write: it
checks the candidate's manifests, at least one changelog page, required CI, Darwin admission, the
tag and npm state and the provenance acknowledgement, then tags (`POST /git/refs`, never moving a
tag), publishes the draft without Latest and dispatches `release.yml` at the tag with
`dry_run=false`. It never substitutes another commit, never edits the body and never re-runs a
failed release. Sending the same inputs again resumes. Its plan line is `start` (nothing exists
yet), `resume` (the tag or Release already exists at the SHA and no run has happened) or `reuse`
(a run for this tag and SHA is active or succeeded). On `TAG_CREATE_FAILED`, report what it
recorded and let the owner decide; do not add a token or bypass protection. To audit an
acknowledgement, compare the Release-body SHA-256 the gate logs with the one the tag-dispatched
`release.yml` logs. Continue at A13.

### A13. Watch the runs

1. Find the run named `Release v<version>` (head branch `v<version>`; event `release`, or
   `workflow_dispatch` on the Actions route) and record its ID and attempt:
   `gh run list --workflow release.yml --limit 5 --json databaseId,attempt,headBranch,headSha,displayTitle,event,status,conclusion`.
   Poll it in the background, never in a blocking loop.
2. **Stable:** the installer smoke is `node-free-smoke.yml`'s `Smoke released (install.sh)` job. A
   `release` run triggers it by `workflow_run`; for a `workflow_dispatch` run, the
   `installer-smoke-dispatch` job starts or reuses it and names it in its summary. The run that
   counts is the one whose job installed the exact tag, from the final attempt. Record its ID and
   its `zfb-installer-bytes/v1 source=<sha> path=install.sh sha256=<digest>` line. Only if that job
   failed or was skipped and no installer run exists, dispatch it once by hand:
   `gh workflow run node-free-smoke.yml --ref refs/tags/v<version> -f release_tag=v<version>`.
3. Events created by `GITHUB_TOKEN` start no workflow, so every follow-up this procedure needs is
   an explicit dispatch.
4. On failure, read `gh run view <id> --log-failed`. Rerun once (`gh run rerun <id> --failed`) only
   for a clear runner or network failure, and record both results. Otherwise follow Step 0. Never
   unpublish or delete the Release.
5. Packages publish under `release-pending`, and channels move only after every package is
   verified (`scripts/promote-release-channel.sh`, which waits up to 20 minutes for a lagging
   tarball). If npm is still processing a package, the run fails, no channel moves, and you go to
   [npm is still processing a package](#npm-is-still-processing-a-package).

### A14. Verify delivery

Stable only, from this session (never as a `release.yml` step):

```sh
node scripts/verify-release-delivery.mjs --version <version> \
  --release-run-id <release-run-id> --installer-run-id <installer-run-id> \
  --expected-source "$SOURCE_SHA" --json <evidence-dir>/release-delivery-<version>.json
```

It only reads (prefix `NODE_USE_ENV_PROXY=1` behind a proxy) and needs `GH_TOKEN`, `GITHUB_TOKEN`
or `gh auth token` for job logs. Exit 0 verified; 1 definite failure; 2 incomplete evidence, never
a pass (re-run once if transient); 3 usage error. Also recompute the four `.wasm` digests from the
published `@takazudo/zfb-md-wasm@<version>` tarball and compare them with its
`dist/shipped-artifacts.json` and the Release asset `zfb-md-wasm-<version>-shipped-artifacts.json`.

Add `--finalize-run-id <finalizer-run-id>` only when the original run stopped on npm processing,
on the promotion wait or on clean-room consumption alone and a later finalize run from `main`
completed it. The original run stays the provenance authority; the verifier decides which of its
failed checks the finalize run may supersede and refuses everything else. A recovery run cannot be
verified as the original publisher.

`node scripts/release/npm-package-state.mjs --version <version> --source-commit "$SOURCE_SHA"
--admission <evidence-dir>/admission.json` checks each package on its own. `absent`: a definitive
404 on repeated reads. `present-verified`: the published bytes are bound to the source.
`present-unverified`: present but not bound to the source (fail closed). `uncertain`: a network,
5xx or authentication error. Only `present-verified` counts.

On exit 1 or a persistent 2: leave the Release published but not Latest, skip Homebrew, report.
npm versions are immutable — never unpublish.

### A15. Promote, Homebrew, read back (stable only, after exit 0)

```sh
RELEASE_ID=$(gh release view v<version> --json databaseId --jq .databaseId) \
  && printf '%s' '{"make_latest": "true"}' \
  | gh api -X PATCH "repos/Takazudo/zudo-front-builder/releases/${RELEASE_ID}" --input -
gh api repos/Takazudo/zudo-front-builder/releases/latest --jq .tag_name   # v<version>
./scripts/update-homebrew-formula.sh v<version> --push
```

The Homebrew script needs a checkout of `Takazudo/homebrew-tap` (`--tap-path`, `ZFB_TAP_PATH` or
`ZFB_TAP_REMOTE`) and push access; it refuses a diverged checkout and is idempotent (retry once at
most). Without tap credentials, report the exact command for the owner. Run it by hand also after a
recovery, a `--confirm` run or a Release published from the web page. A Homebrew failure does not
undo a verified release; report it separately.

Then read the channels back and report them separately from delivery:

```sh
node scripts/verify-release-delivery.mjs --version <version> \
  --release-run-id <release-run-id> --installer-run-id <installer-run-id> \
  --expected-source "$SOURCE_SHA" --expect-github-latest --expect-npm-latest --expect-homebrew \
  --json <evidence-dir>/release-delivery-<version>-channels.json
```

Add `--finalize-run-id <finalizer-run-id>` here too when A14 needed it. `raw.githubusercontent.com`
can serve the old formula for about five minutes after the tap push: if the Homebrew row is stale
and the tap's `main` already has the new formula, re-run once after that window and keep the stale
result as evidence.

**Dist-tags are a promise to keep moving them.** `latest` always advances. `next` exists only while
a prerelease is strictly ahead of `latest`; `scripts/retire-next-dist-tag.mjs` removes it otherwise
on every publish and always exits 0. `release-pending` is a transient holding tag that nothing
installs from. A frozen tag is worse than none because it still resolves: `next` once stayed on
`1.1.0-next.1` while `latest` reached 2.7.1. Never move `latest` or `next` by hand; only the
promotion script does, after verification. npm sets `latest` by itself on a package's first
publish.

Prereleases skip the installer smoke, the delivery verifier, Latest and Homebrew; report
`npm view @takazudo/zfb dist-tags`. Testers use `npm i -g @takazudo/zfb@next` or
`ZFB_VERSION=latest-prerelease`.

## Workflow dispatches: recovery, finalize, dry run

`release.yml`'s dispatch inputs are `dry_run`, `release_tag`, `allow_provenance_downgrade` and
`finalize_only`. **`dry_run` defaults to false.** Dispatch with `--ref main` whenever you pass
`release_tag` (recovery, finalize, a tagged dry run); a `v*` ref would load that tag's old workflow. The only tag-ref dispatch is the
coordinator's. Record the control SHA beside the source SHA.

### Recovery: a published Release whose build or publish failed

When Step 0 recommends `dispatch-recovery`. Fix a `release.yml` cause on `main` first, through
review and CI. Recovery checks out the tag's commit but runs `main`'s workflow:

- **Control commit = source commit:** OIDC names the source truthfully, so the normal `mac-local`
  mode and acknowledgement routes apply.
- **Control commit ≠ source commit:** OIDC would name the wrong commit, so it publishes the missing
  packages without provenance (`recovery-no-provenance`). That is a downgrade the committed policy
  never covers, so it needs `allow_provenance_downgrade=true`, an **owner-only** input.

An agent prints the command and stops; the owner runs it:

```sh
gh workflow run release.yml --ref main \
  -f dry_run=false -f release_tag=v<version> -f allow_provenance_downgrade=true
```

Watch it like A13. A recovered stable is not verified as a normal run, so its Latest promotion is
the owner's decision. Afterwards ship the next patch through the normal path to restore provenance
(#2623), and point affected users at the `ERR_PNPM_TRUST_DOWNGRADE` troubleshooting entry.

### Hosted CLI identity: recovery reuses the original bytes (#5037)

Linux and Windows builds are not reproducible, so recovery reuses the bytes already published and
never packs its own rebuild of a target whose archive is on the Release or whose carrier is on npm.
The `hosted-identity` job records one identity per target, and packing, re-verification and
`npm-package-state` check every hosted carrier against it. A reused archive needs one independent
proof of its source: the `hosted-cli-originals` artifact or the build log of an earlier
`Release v<version>` run at the source, or a published carrier bound to the source. Actions keeps
the first two for the repository's artifact and log retention, **30 days** today
(`gh api repos/Takazudo/zudo-front-builder/actions/permissions/artifact-and-log-retention`).

With no proof left, recovery fails closed. Ship the next patch; never delete or replace a Release
asset. A local copy of an expired artifact is not evidence; using one is an owner decision outside
the automated path.

### Finalize only: dist-tags, digest asset, verification

When Step 0 recommends `dispatch-finalize` (every package `present-verified` and every asset
present, but a post-publish step did not complete):

```sh
gh workflow run release.yml --ref main -f dry_run=false -f release_tag=v<version> -f finalize_only=true
```

It builds and publishes nothing. It promotes the channel tags (never backwards: a newer release
that owns a tag keeps it), retires `next` and `release-pending` where due, uploads a missing md-wasm
digest asset, runs the clean-room smoke and starts or reuses the installer smoke. With
`dry_run=true` it runs only its read-only gate. It is idempotent, and stops `blocked` when build
assets are missing; use recovery then. Next: A14 with the original run as `--release-run-id` and
this run as `--finalize-run-id`.

### npm is still processing a package

npm can accept a version and still answer 404 while it processes it (#4711: 6 to 12 minutes for
large carriers; a stuck one needs npm support). Signs: `Verify npm provenance expectations` exits
3 and lists the packages, and Step 0 recommends `wait-npm-processing` with the state `processing`,
never `absent`. A dropped publish connection with no `+ name@version` line is different: the job
then rechecks the registry and accepts only `present-verified`; an `absent` or `uncertain` recheck
fails the job as a broken publish, and you go back to Step 0.

1. Stop and report. Do not recover.
2. Check the status API with your own npm login, without printing the credential.
   `{"status":"validating"}` means still processing:

   ```sh
   TOKEN="$(sed -n 's|^//registry.npmjs.org/:_authToken=||p' "$HOME/.npmrc")"
   curl -s -H "Authorization: Bearer ${TOKEN}" \
     "https://registry.npmjs.org/-/package/<name, with / as %2f>/version/<version>/status"
   ```

   HTTP 401 or 403 means the local credential was refused, which proves nothing about
   the version: `npm login` again. Never edit stored credentials or add a token to CI for it.
3. Wait up to 24 hours, then contact npm support.
4. Once every package is visible and Step 0 recommends `dispatch-finalize`, finalize from `main`,
   then verify with A14 and `--finalize-run-id`.

**Never** republish (npm answers E409), never cut a new version to get around the wait, and never
move a tag by hand.

### Dry run

`gh workflow run release.yml --ref <branch> -f dry_run=true` (with `--ref main` when you add `release_tag`) exercises build, packaging and
checksums without uploading Release assets, changing dist-tags or publishing; with a `release_tag`
it also packs the tarballs. It runs in its own concurrency group and its name ends in ` (dry run)`.
It still uploads Actions artifacts and may send the failure alert. Skipped steps are not passes,
and a dry run never proves OIDC publication or dist-tag writes.

## Cancel and clean up

For an abandoned release (draft created, never published) or an orphan found in A1:

1. Confirm it is a draft (`gh release view v<version> --json isDraft --jq .isDraft` → `true`), then
   `gh release delete v<version> --yes` — this also removes its uploaded Darwin inputs. No
   `--cleanup-tag` (a draft has no tag ref; the flag fails with HTTP 422 after the deletion). Never
   delete a **published** Release.
2. Only with explicit authorization, if the accepted SHA is still main's tip, open a
   corrective PR from main reverting only the atomic bump commit (find it on the PR
   branch, never revert the entire merge). Verify the diff and repeat required checks.
   If subsequent work landed, leave it and let the next round supersede the version.

## Failure recovery quick reference

| Situation | Action |
| --- | --- |
| Lockfile drift beyond version lines | stop, surface the diff |
| A7 focused check fails | stop before committing; fix and restart |
| Required CI not passed on the source SHA | corrective PR to `main` → new source SHA → redo from A8 |
| An unchanged lane turns out to need a page (A10) | new bump commit from A6; never edit the draft body instead |
| Darwin inputs missing/rejected | Phase M (Linux or Codex Cloud: hand off and stop) |
| Preflight downgrade, no acknowledgement | stop; owner decision |
| Preflight registry error | retry later; fail closed |
| Draft targets a stale commit | delete and recreate; rebuild Darwin inputs |
| `release.yml` failed after publish | Step 0 → `dispatch-recovery` (owner) or `dispatch-finalize` |
| Asset conflict (different bytes) | stop; never clobber; owner decides |
| `hosted-identity` refused (no evidence, corrupt, diverged) | nothing was written; read its problems; after evidence expiry ship the next patch ([hosted CLI identity](#hosted-cli-identity-recovery-reuses-the-original-bytes-5037)) |
| Delivery verifier exit 1 / persistent 2 | Release stays not-Latest; no Homebrew; report |
| Homebrew push fails | release still delivered; report the command for a retry |
| Coordinator stopped in **gate** | nothing was written; fix the named cause, re-send the same inputs |
| Coordinator `OWNER_ACK_REQUIRED` | stop; owner decision (A11) |
| Coordinator `TAG_CREATE_FAILED` | report its recorded diagnostics; no PAT, no bypass; owner decides |
| Coordinator stopped after **tag** or **publish** | re-send the same inputs (it resumes) |
| Coordinator `RUN_FAILED` | Step 0 → recovery/finalize from `main` |
| Coordinator `RECOVERY_STARTED` | a recovery/finalize run already exists; Step 0 decides, not the coordinator |
| Coordinator `RUN_APPEARED` or `DISPATCH_READBACK_PENDING` | `gh run list --workflow release.yml --branch v<version>` first; a re-send reuses a listed run, never dispatches a second |
| Coordinator `RUNS_TRUNCATED` (exit 3) | the run history could not be read completely; do not treat it as "never ran" |
| No installer run after a coordinated release | `installer-smoke-dispatch` failed or was skipped: dispatch `node-free-smoke.yml` at the tag (A13) |

## Release report

Report with verdict headings: the version and channel; the five lane decisions (`changed` or
`unchanged`) and how each unchanged lane was checked against the diff; source SHA and tree; tested
checkout; control SHA for any dispatch; Darwin receipt digests and arch labels (x86_64
**Rosetta-translated**); admission verdict; preflight result and who acknowledged any downgrade;
every run/attempt/job ID with its first result and retries; delivery verifier exit and JSON path;
per-package npm state; GitHub Latest, dist-tags and Homebrew read-back reported separately;
anything skipped or blocked.
