# crates/: rules for Rust tests

## Ignored tests

Every `#[ignore]` reason starts with one of five tags.

| Tag | Use it when | Where it still runs |
| --- | --- | --- |
| `env-gate: <tool> — <how to run>` | it needs an external tool | weekly in `exam.yml`, or a `--run-ignored` lane in `health.yml` |
| `heavy: run with --ignored — <why>` | it is too slow for the PR gate | same |
| `flaky: <issue URL>` | it is quarantined and the issue is open | same, allowed to fail |
| `pending-feature: <issue URL>` | the feature does not exist yet | nowhere |
| `verification: <why>` | it was a one-time proof | nowhere |

- Add the test's full nextest name, module path included, to `exam.yml` in the same commit. A bare name does not match a nested test. `scripts/check-exam-ignore-parity.sh` fails on a gap and lists every ignored test with its lane, so there is no table to maintain.
- A test that only lacks an optional tool on a laptop is not ignored. Let it skip itself at run time through `zfb_test_utils::skip_or_fail` (or `require_node` and `skip_if_v8_off`, which call it), which skips locally and fails when `CI` is set, because CI has the tool.
- Say why a test exists, and how its failure was first shown, in the test file. Not here.
- Write a `pending-feature` test with its final assertions. The fix lands under them; assertions are never rewritten to suit a fix. Then delete the attribute, or retag it `env-gate:`, and remove any `--skip` that names the test, in one commit.
- Quarantine switches off a product guarantee. Before you tag `flaky:`, show that the test once passed for real and not by skipping itself, and compare the inputs of a failing and a passing run. Different inputs mean a product bug. A test that passes nowhere is broken: fix it or delete it.

## Tests that start zfb or boot V8

- They belong to a group in `.config/nextest.toml` that runs one at a time: `e2e-heavy-locked` if the test takes `CrossBinaryE2eLock`, otherwise `e2e-heavy-unlocked`. Outside a group, several V8 processes starve each other until the boot watchdogs fail.
- Every new file in `crates/zfb/tests/` goes into a group, or into `EXCLUSIONS` in `scripts/__tests__/nextest-heavy-binary-drift.test.mjs`. That test fails until you choose.
- A heavy test inside a shared test target needs a `test(...)` predicate in the unlocked group, because `binary(=...)` cannot reach it.
- The long timeouts in those groups are hang guards. Do not read them as budgets or raise them to hide a slow test.

## Runner traps

- nextest does not run doctests, and it silently skips a test target with a custom harness. After adding one, compare `cargo test --workspace -- --list` with `cargo nextest list --workspace --run-ignored all`.
- Some `zfb-md-extras` tests need `cargo nextest run -p zfb-md-extras --features test-utils`.
- Code behind the V8 feature must also compile without it: `cargo check --no-default-features -p zfb --tests`. A function inserted between a `#[cfg]` line and its item takes over the gate.
- CI retries once and reports a pass on retry as `FLAKY`; local runs do not retry. Raising `retries` hides the bug.
