# zfb

zfb is a Rust front-end build tool: one CLI, shipped as a standalone binary and as npm packages that always share one version. `crates/` is the Cargo workspace, `packages/` and `crates/zfb-md-wasm/npm` are the npm packages, `docs/` is the public docs site. `docs/` is built with the published zfb, so a local Rust change does not show there.

This file holds rules and traps only. Read the code to learn how something works. Do not add status, receipts, counts, issue history or descriptions of internals to any `AGENTS.md`; they belong in the issue or PR.

## Read this first when you touch

| Area | Read |
| --- | --- |
| `#[ignore]`, `.config/nextest.toml`, a test that starts `zfb` | `crates/AGENTS.md` |
| Workflows, path filters, required checks | `.github/AGENTS.md` |
| The docs site or Japanese text | `docs/AGENTS.md`, `docs/TRANSLATION.md` |
| A dependency: add, replace, upgrade | `DEPENDENCIES.md`, `SECURITY-DEPS.md` |
| A version, npm tag, changelog page or release | `RELEASING.md` |
| Bundling or the dev-server watcher | skills `l-lessons-client-bundling`, `l-lessons-dev-watcher-narrowing` |
| Toolchain setup, a small disk, a Mac or Windows run | `BUILDING.md` |

## `main` is production

- Every push to `main` deploys the create-zfb showcase, and one that touches `docs/**` also deploys the docs site. `install.sh` and `install.ps1` on `main` are served to users as they are.
- Merging to `main`, releasing, publishing, moving an npm tag and dispatching a deploy each need the owner's explicit go-ahead. An approval covers the work it names and nothing else.
- After cutover target `develop` for features, dependency updates and main back-sync. Keep coordinated `base/**` integration PRs draft and target develop. Existing approved main integrations and the migration retain their bases. Only reviewed release or explicitly authorized production fixes target main thereafter. A ready PR uploads public previews, even when it targets `base/**`.

## Explicit project skills

Read `.agents/skills/<name>/SKILL.md` directly (also for Grok Build Agents Window).
Use the same source once even if both guides load. Claude and Grok wrappers forward all arguments.
Invoke l-release for an authorized round, l-release-audit for read-only review,
l-release-recover for interrupted delivery, l-zudo-bump for first-party planning or
l-deps-bump for one combined update. Demo updates stay with l-bump-deps-for-demos.
Run `node scripts/agent-workflows/check.mjs --write` after changing entry metadata,
then run it without flags and `node --test scripts/agent-workflows/contract.test.mjs`.

## One manager, many children (when using coordinated worktrees)

These rules override generic workflow skills that ask every child for full verification or wait for green CI before each merge.

- The manager session owns the root checkout, integration and CI. Children work in `worktrees/<topic>`, commit locally and report the branch and SHAs. They never push: the pre-push hook that `pnpm install` installs (`pnpm init-worktree` re-installs it) blocks it, and `ALLOW_WORKTREE_PUSH` is for humans.
- The manager pushes from the root checkout and batches pushes at useful boundaries, because every push starts CI.
- Children run cheap checks on what they changed: format, types, affected unit tests. Full builds, full suites, `pnpm b4push` and browser runs are the manager's, once per integrated batch, through the machine's `heavy-guard.sh`.
- Merge reviewed topics inside `base/**` without waiting for green CI, then continue with the next independent topic without asking again. Merged means integrated, not verified.
- Dependent work starts from the merged base and rechecks what it relies on.
- Remove a merged worktree as soon as it is clean. Each one's `target/` takes 6–30 GB.
- Never change machine-wide toolchain settings (`rustup default`, `rustup override`). Other sessions share them, so name the version on the command.
- A plan names its integration branch, dependencies and who verifies, and links here instead of copying these rules.

## Red CI and honest reports

- Every red check belongs to the manager until it is fixed or tracked in an issue. That includes checks that are not required and failures found after a merge.
- Keep working on unrelated topics while a failure is understood. Stop the dependent work when the cause is unknown, the build or runtime foundation is broken, or security, data loss or a deployment is involved.
- Never weaken a test, timeout, retry count or required check to get through, and never use the admin bypass. Loosening a gate needs an open issue and a review by someone who did not write the change.
- "Passed" means this commit ran it and it passed. Report pending, skipped, cancelled, deferred and passed-on-retry as exactly that. A build that timed out ran zero tests.
- Release qualification stays on one frozen commit while development moves on. Its result never covers a later commit.

## Testing

- Before writing a test, say what it checks, at which level (unit, DOM, build output, browser, pixels), and why that level. zfb generates code, so run the emitted output rather than compare strings.
- If the test passes but the bug remains, go up a level. Do not re-run it, and never answer "clear the cache". Check UI, CSS and visibility work in a real browser.
- Treat a flaky dev-server test as a product bug until you have compared the inputs of a failing and a passing run. One macOS "flake" here was a real bug that quarantine would have hidden. Wait on conditions, never on sleeps.
- `pnpm test:workspace` is the JS entry point. A plain `pnpm -r test` skips the workspace root and silently drops every suite under `scripts/`.
- Doctests need `cargo test --doc`; nextest does not run them.
- Windows is checked on the `windows-latest` lanes and macOS on the owner's Mac. Hand over paste-ready commands instead of dispatching hosted macOS jobs.
- Say what you did not test.

## Writing for this repo

- Documents are for users, or for specs, reasons and outside constraints the code cannot show. When code changes, delete the prose that restated it.
- Keep the English page and its Japanese pair in the same change.
- A dist-tag is a promise to keep moving it: `latest` always advances, `next` exists only while it is ahead of `latest`, and nothing installs from `release-pending`.
- Run `pnpm format` and `cargo fmt` before committing.
