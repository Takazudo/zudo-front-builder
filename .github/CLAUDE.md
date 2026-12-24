# .github/: rules for workflows

Before you change Rust test wiring in `exam.yml` or `health.yml`, read `crates/CLAUDE.md`.

## Required checks

- `scripts/apply-main-ruleset.sh` lists the checks that `main` requires and says why the others are left out. Changing the live ruleset is the owner's step. GitHub matches a required check by job name, so a renamed job never reports.
- A required check must report on every PR. A workflow-level `paths:` filter leaves it pending for ever on the other PRs. Filter at job level, and let an always-running job such as `Docs gate` turn "passed or rightly skipped" into the required result. That job must fail when the detector fails or is cancelled.
- A job skipped by its own `if:` counts as success. A skipped matrix does not: its per-leg checks never appear. Run the legs and skip their steps.

## Path filters

- `.github/path-filters/*.yml` is read from the PR's base commit, so a PR cannot widen its own list. Land a filter change before the PR that relies on it.
- `docs-only.yml` names the prose that lets a PR skip the heavy lanes. Never add Markdown that a test or the binary reads. A single exception goes into `docs-test-inputs.yml`.
- Detectors fail closed: an error, an empty list or a truncated list runs everything.

## Deploying and publishing

- In a workflow that deploys, `cancel-in-progress` may be true only for `pull_request`. Otherwise a second push to `main` kills a deploy halfway.
- Beside a production token, run only tools installed from the frozen lockfile or pinned in the workflow itself. Never run `npx tool@<string a PR can edit>`: npm also accepts `file:`, `github:` and tarball URLs there. Never use `pull_request_target` to give a PR job secrets.
- Skip preview uploads on draft, fork and Dependabot PRs; those jobs cannot be required checks.
- `release.yml` publishes unless you pass `dry_run=true`. Never dispatch it as a test.
- Pin every action to a full commit SHA, with the version in a comment.

## Weekly lanes and cost

- `exam`, `drift-net`, `security-audit`, `yaml-candidate-watch` and `supervisor-watch` run on a schedule and never gate a PR. Each keeps one tracking issue through `scripts/file-exam-issue.sh`, and a green run closes it. Do not narrow a check to turn it green.
- Standard GitHub-hosted runners are free for this public repository. Larger runners, other paid compute and new hosted macOS jobs need the owner's approval. Avoid duplicate dispatches and purposeless reruns.
- A run is evidence for its exact SHA. Record the run and job IDs, and the first result before any retry.
