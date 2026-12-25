#!/bin/sh
# shellcheck shell=sh
#
# tests/unit/pnpm-audit-with-retry.sh — offline unit tests for
# scripts/pnpm-audit-with-retry.sh (the fail-closed retry/classification
# wrapper around `pnpm audit --prod --audit-level=high`, issue #2074).
#
# Runs entirely offline: `scripts/pnpm-audit-with-retry.sh` is bash; this
# harness is POSIX sh (health.yml + run-b4push.sh invoke `sh tests/unit/*.sh`),
# so the script under test is exercised as a subprocess via `bash "$SCRIPT"`
# (mirrors tests/unit/file-exam-issue.sh's integration-test style) with a
# fake `pnpm` shim placed first on PATH — no real network involved, and
# PNPM_AUDIT_RETRY_DELAYS="0 0 0" makes every scenario run in well under a
# second instead of the real 30s/2m/5m backoff.
#
# The fake shim's error text for the "infra failure" scenarios
# ([ERR_PNPM_AUDIT_BAD_RESPONSE] ...) is not a guess: it mirrors the exact
# code + message shape pnpm's own audit test suite asserts
# (pnpm/pnpm's pnpm11/deps/compliance/audit/test/index.ts) and the real-world
# npm-registry-retirement incident (pnpm/pnpm#11265, 2026-04) — see
# scripts/pnpm-audit-with-retry.sh's header comment for the full citation.
#
# Requires: sh, bash, awk, grep, mktemp.
#
# Run:
#   sh tests/unit/pnpm-audit-with-retry.sh

set -eu

# Run from the repo root regardless of the caller's cwd.
SELF_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=$(CDPATH= cd -- "$SELF_DIR/../.." && pwd)
cd "$REPO_ROOT"

SCRIPT="scripts/pnpm-audit-with-retry.sh"

PASS=0
FAIL=0
pass() { printf 'PASS: %s\n' "$1"; PASS=$((PASS + 1)); }
fail() { printf 'FAIL: %s\n' "$1"; FAIL=$((FAIL + 1)); }

if [ ! -f "$SCRIPT" ]; then
  fail "script not found: $SCRIPT"
  printf '\n%d passed, %d failed\n' "$PASS" "$FAIL"
  exit 1
fi

# ── Static pins on the retry contract (issue #2074's review-amended
# contract: 4 attempts / 3 delays, 30s/2m/5m default) ───────────────────────
# These are cheap grep pins, not executions — actually sleeping the real
# defaults would make this "offline unit test" take 7.5 minutes.

if grep -q 'MAX_ATTEMPTS=4' "$SCRIPT"; then
  pass "contract: 4 attempts (MAX_ATTEMPTS=4)"
else
  fail "contract: expected MAX_ATTEMPTS=4 in $SCRIPT"
fi

if grep -q 'DELAYS=(30 120 300)' "$SCRIPT"; then
  pass "contract: default delays are 30s / 2m / 5m"
else
  fail "contract: expected default DELAYS=(30 120 300) in $SCRIPT"
fi

# ── Fake `pnpm` shim ─────────────────────────────────────────────────────────
#
# Only handles `pnpm audit ...` (the one invocation
# scripts/pnpm-audit-with-retry.sh makes). Behavior is selected by
# MOCK_PNPM_MODE; each call is recorded to MOCK_PNPM_CALL_LOG (one line per
# call) so tests can assert exactly how many attempts were made.

MOCK_BIN=$(mktemp -d)
trap 'rm -rf "$MOCK_BIN"' EXIT

cat >"$MOCK_BIN/pnpm" <<'MOCK_PNPM'
#!/bin/sh
if [ "${1:-}" != "audit" ]; then
  exit 0
fi
LOG="${MOCK_PNPM_CALL_LOG:-/dev/null}"
printf 'call\n' >>"$LOG"
printf '%s\n' "$*" >>"${MOCK_PNPM_ARGS_LOG:-/dev/null}"
CALL_NUM=$(awk 'END{print NR}' "$LOG")

case "${MOCK_PNPM_MODE:-}" in
  finding)
    # A genuine --audit-level=high finding. Deliberately carries no
    # ERR_PNPM_AUDIT_BAD_RESPONSE-shaped text anywhere.
    cat <<'EOF'
┌─────────────────────┬────────────────────────────────────┐
│ high                │ Prototype Pollution                 │
├─────────────────────┼────────────────────────────────────┤
│ Package              │ example-vulnerable-pkg              │
└─────────────────────┴────────────────────────────────────┘
1 vulnerabilities found
Severity: 1 high
EOF
    exit 1
    ;;
  finding-with-infra-token)
    # A genuine --audit-level=high finding whose advisory TITLE carries the
    # infra signature verbatim. `pnpm audit` renders `advisory.title` straight
    # from the GitHub Advisory Database, so this text is registry-supplied and
    # NOT controlled or reviewed by this repo. Before the FINDING_MARKERS
    # guard this classified as infrastructure: retried 4x, then exit 0 —
    # a silent bypass of a required security gate. Found by the epic #2071
    # fresh-context gate review.
    cat <<'EOF'
┌─────────────────────┬────────────────────────────────────────────────────┐
│ high                │ Improper handling of ERR_PNPM_AUDIT_BAD_RESPONSE   │
│                     │ leads to remote code execution                      │
├─────────────────────┼────────────────────────────────────────────────────┤
│ Package              │ example-vulnerable-pkg                             │
└─────────────────────┴────────────────────────────────────────────────────┘
1 vulnerabilities found
Severity: 1 high
EOF
    exit 1
    ;;
  unrecognized-error)
    # An unrecognized non-zero outcome that is NOT the captured infra
    # signature and NOT a finding-shaped table — proves the fail-closed
    # default (never guess "probably infrastructure" for the unknown).
    echo "ECONNRESET: socket hang up while contacting registry.npmjs.org" >&2
    exit 1
    ;;
  infra-always)
    echo '[ERR_PNPM_AUDIT_BAD_RESPONSE] The audit endpoint (at https://registry.npmjs.org/-/npm/v1/security/advisories/bulk) responded with 410: {"error":"This endpoint is being retired. Use the bulk advisory endpoint instead."}'
    exit 1
    ;;
  infra-then-success)
    SUCCEED_AT="${MOCK_PNPM_SUCCEED_AT:-3}"
    if [ "$CALL_NUM" -ge "$SUCCEED_AT" ]; then
      echo "No known vulnerabilities found"
      exit 0
    fi
    echo '[ERR_PNPM_AUDIT_BAD_RESPONSE] The audit endpoint (at https://registry.npmjs.org/-/npm/v1/security/advisories/bulk) responded with 500: {"message":"Something bad happened"}'
    exit 1
    ;;
  *)
    echo "test setup error: unset MOCK_PNPM_MODE" >&2
    exit 99
    ;;
esac
MOCK_PNPM
chmod +x "$MOCK_BIN/pnpm"

# Prepend the mock bin dir so `pnpm` resolves to the stub for the rest of
# this script; real bash/awk/etc. stay on PATH.
PATH="$MOCK_BIN:$PATH"
export PATH

call_count() {
  # awk 'END{print NR}' on a possibly-nonexistent/empty log both correctly
  # print 0, unlike `wc -l` (BSD wc pads its output and errors on a missing
  # file without a redirect guard).
  [ -f "$1" ] || { echo 0; return; }
  awk 'END{print NR}' "$1"
}

# ── Scenario 1: a real finding → immediate fail, no retry attempted ─────────

LOG=$(mktemp)
rm -f "$LOG"
set +e
OUTPUT_1=$(MOCK_PNPM_MODE=finding MOCK_PNPM_CALL_LOG="$LOG" PNPM_AUDIT_RETRY_DELAYS="0 0 0" \
  bash "$SCRIPT" 2>&1)
RC_1=$?
set -e

if [ "$RC_1" -ne 0 ]; then
  pass "finding: wrapper exits non-zero"
else
  fail "finding: expected non-zero exit, got 0"
fi

if [ "$(call_count "$LOG")" -eq 1 ]; then
  pass "finding: pnpm audit invoked exactly once (no retry)"
else
  fail "finding: expected exactly 1 pnpm invocation, got $(call_count "$LOG")"
fi

case "$OUTPUT_1" in
  *"failing immediately, no retry"*) pass "finding: immediate-fail message emitted" ;;
  *) fail "finding: expected an immediate-fail message, got: $OUTPUT_1" ;;
esac

case "$OUTPUT_1" in
  *"retrying in"*) fail "finding: should never mention retrying" ;;
  *) pass "finding: no retry language present" ;;
esac

# ── Scenario 1b: an unrecognized (non-finding-shaped) error also fails
# immediately — the fail-closed default must not special-case only
# finding-shaped output. ──────────────────────────────────────────────────

LOG=$(mktemp)
rm -f "$LOG"
set +e
OUTPUT_1B=$(MOCK_PNPM_MODE=unrecognized-error MOCK_PNPM_CALL_LOG="$LOG" PNPM_AUDIT_RETRY_DELAYS="0 0 0" \
  bash "$SCRIPT" 2>&1)
RC_1B=$?
set -e

if [ "$RC_1B" -ne 0 ]; then
  pass "unrecognized error: wrapper exits non-zero"
else
  fail "unrecognized error: expected non-zero exit, got 0"
fi

if [ "$(call_count "$LOG")" -eq 1 ]; then
  pass "unrecognized error: pnpm audit invoked exactly once (no retry)"
else
  fail "unrecognized error: expected exactly 1 pnpm invocation, got $(call_count "$LOG")"
fi

case "$OUTPUT_1B" in
  *"retrying in"*|*"ERR_PNPM_AUDIT_BAD_RESPONSE"*)
    fail "unrecognized error: must not be classified as infra (no retry language, no signature match), got: $OUTPUT_1B"
    ;;
  *)
    pass "unrecognized error: correctly stayed unclassified as infra"
    ;;
esac

# ── Scenario 2: recognized infra failure on every attempt → backoff
# observed, then exit 0 + ::warning:: annotation on exhaustion.
#
# This models the PR GATE specifically, which opts into the exhaustion
# relaxation via PNPM_AUDIT_EXHAUSTION_EXIT=0 (pr-checks.yml). The script's
# own default is fail-closed; the weekly-lane half of that contract is
# asserted separately below. ────────────────────────────────────────────────

LOG=$(mktemp)
rm -f "$LOG"
set +e
OUTPUT_2=$(MOCK_PNPM_MODE=infra-always MOCK_PNPM_CALL_LOG="$LOG" PNPM_AUDIT_RETRY_DELAYS="0 0 0" \
  PNPM_AUDIT_EXHAUSTION_EXIT=0 \
  bash "$SCRIPT" 2>&1)
RC_2=$?
set -e

if [ "$RC_2" -eq 0 ]; then
  pass "infra exhaustion: wrapper exits 0 (non-blocking)"
else
  fail "infra exhaustion: expected exit 0, got $RC_2"
fi

if [ "$(call_count "$LOG")" -eq 4 ]; then
  pass "infra exhaustion: pnpm audit invoked exactly 4 times (all attempts used)"
else
  fail "infra exhaustion: expected exactly 4 pnpm invocations, got $(call_count "$LOG")"
fi

RETRY_LINES=$(printf '%s\n' "$OUTPUT_2" | grep -c 'retrying in 0s' || true)
if [ "$RETRY_LINES" -eq 3 ]; then
  pass "infra exhaustion: backoff sequence observed (3 retry announcements)"
else
  fail "infra exhaustion: expected 3 retry announcements, got $RETRY_LINES"
fi

case "$OUTPUT_2" in
  *"::warning::pnpm audit signal missing"*"ERR_PNPM_AUDIT_BAD_RESPONSE"*)
    pass "infra exhaustion: loud ::warning:: annotation emitted, naming the signature"
    ;;
  *)
    fail "infra exhaustion: expected a ::warning:: annotation naming ERR_PNPM_AUDIT_BAD_RESPONSE, got: $OUTPUT_2"
    ;;
esac

# Every attempt's full captured output must be printed, not just the last —
# the classification boundary has to be auditable after the fact.
FULL_OUTPUT_OCCURRENCES=$(printf '%s\n' "$OUTPUT_2" | grep -c 'responded with 410' || true)
if [ "$FULL_OUTPUT_OCCURRENCES" -eq 4 ]; then
  pass "infra exhaustion: complete captured output printed on all 4 attempts"
else
  fail "infra exhaustion: expected the captured output on all 4 attempts (4 occurrences), got $FULL_OUTPUT_OCCURRENCES"
fi

# ── Scenario 3: recognized infra failure, then success on a later attempt
# → success, with the earlier retries recorded. ─────────────────────────────

LOG=$(mktemp)
rm -f "$LOG"
set +e
OUTPUT_3=$(MOCK_PNPM_MODE=infra-then-success MOCK_PNPM_SUCCEED_AT=3 MOCK_PNPM_CALL_LOG="$LOG" \
  PNPM_AUDIT_RETRY_DELAYS="0 0 0" bash "$SCRIPT" 2>&1)
RC_3=$?
set -e

if [ "$RC_3" -eq 0 ]; then
  pass "recovers before exhaustion: wrapper exits 0"
else
  fail "recovers before exhaustion: expected exit 0, got $RC_3"
fi

if [ "$(call_count "$LOG")" -eq 3 ]; then
  pass "recovers before exhaustion: pnpm audit invoked exactly 3 times (stopped once it passed)"
else
  fail "recovers before exhaustion: expected exactly 3 pnpm invocations, got $(call_count "$LOG")"
fi

case "$OUTPUT_3" in
  *"passed on attempt 3/4"*) pass "recovers before exhaustion: success recorded on attempt 3/4" ;;
  *) fail "recovers before exhaustion: expected 'passed on attempt 3/4', got: $OUTPUT_3" ;;
esac

RETRY_LINES_3=$(printf '%s\n' "$OUTPUT_3" | grep -c 'retrying in 0s' || true)
if [ "$RETRY_LINES_3" -eq 2 ]; then
  pass "recovers before exhaustion: the 2 earlier retries are recorded"
else
  fail "recovers before exhaustion: expected 2 retry announcements, got $RETRY_LINES_3"
fi

case "$OUTPUT_3" in
  *"::warning::"*) fail "recovers before exhaustion: should not emit the exhaustion ::warning::" ;;
  *) pass "recovers before exhaustion: no exhaustion ::warning:: emitted" ;;
esac

# ── Env-var override validation: a malformed PNPM_AUDIT_RETRY_DELAYS must
# fail loudly before ever invoking pnpm. ────────────────────────────────────

LOG=$(mktemp)
rm -f "$LOG"
set +e
OUTPUT_4=$(MOCK_PNPM_MODE=infra-always MOCK_PNPM_CALL_LOG="$LOG" PNPM_AUDIT_RETRY_DELAYS="5 5" \
  bash "$SCRIPT" 2>&1)
RC_4=$?
set -e

if [ "$RC_4" -eq 2 ]; then
  pass "malformed override: wrapper exits 2"
else
  fail "malformed override: expected exit 2, got $RC_4"
fi

if [ "$(call_count "$LOG")" -eq 0 ]; then
  pass "malformed override: pnpm audit never invoked"
else
  fail "malformed override: expected 0 pnpm invocations, got $(call_count "$LOG")"
fi

case "$OUTPUT_4" in
  *"::error::PNPM_AUDIT_RETRY_DELAYS must specify exactly 3 delays"*)
    pass "malformed override: ::error:: annotation explains the requirement"
    ;;
  *)
    fail "malformed override: expected an ::error:: annotation, got: $OUTPUT_4"
    ;;
esac

# ── Findings-plus-infra-token: a genuine finding must NEVER be classified as
#    infrastructure, even when the captured output also contains the infra
#    signature (registry-supplied advisory title). Regression test for the
#    bypass found by epic #2071's fresh-context gate review. ────────────────

: >"$LOG"
set +e
OUTPUT_5=$(MOCK_PNPM_MODE=finding-with-infra-token MOCK_PNPM_CALL_LOG="$LOG" \
  PNPM_AUDIT_RETRY_DELAYS="0 0 0" PNPM_AUDIT_EXHAUSTION_EXIT=0 \
  bash "$SCRIPT" 2>&1)
RC_5=$?
set -e

if [ "$RC_5" -ne 0 ]; then
  pass "finding+infra-token: wrapper exits non-zero (gate NOT bypassed)"
else
  fail "finding+infra-token: SECURITY — genuine finding passed the gate (exit 0)"
fi

if [ "$(call_count "$LOG")" -eq 1 ]; then
  pass "finding+infra-token: pnpm audit invoked exactly once (no retry)"
else
  fail "finding+infra-token: expected 1 invocation, got $(call_count "$LOG")"
fi

case "$OUTPUT_5" in
  *"genuine (non-infra) result"*)
    pass "finding+infra-token: classified as genuine, not infrastructure"
    ;;
  *)
    fail "finding+infra-token: expected the genuine-result ::error::, got: $OUTPUT_5"
    ;;
esac

# ── Exhaustion is per-caller: the same infra-always input must PASS for the
#    PR gate (opt-in 0) and FAIL for the weekly lane (default 1), so a
#    sustained outage can never false-green security-audit.yml's tracking
#    issue. ──────────────────────────────────────────────────────────────────

: >"$LOG"
set +e
MOCK_PNPM_MODE=infra-always MOCK_PNPM_CALL_LOG="$LOG" \
  PNPM_AUDIT_RETRY_DELAYS="0 0 0" PNPM_AUDIT_EXHAUSTION_EXIT=0 \
  bash "$SCRIPT" >/dev/null 2>&1
RC_6A=$?
: >"$LOG"
OUTPUT_6B=$(MOCK_PNPM_MODE=infra-always MOCK_PNPM_CALL_LOG="$LOG" \
  PNPM_AUDIT_RETRY_DELAYS="0 0 0" bash "$SCRIPT" 2>&1)
RC_6B=$?
set -e

if [ "$RC_6A" -eq 0 ]; then
  pass "exhaustion: PNPM_AUDIT_EXHAUSTION_EXIT=0 (PR gate) exits 0"
else
  fail "exhaustion: expected exit 0 with opt-in, got $RC_6A"
fi

if [ "$RC_6B" -ne 0 ]; then
  pass "exhaustion: default is fail-closed (weekly lane cannot false-green)"
else
  fail "exhaustion: SECURITY — default exhaustion exited 0; security-audit.yml would close its tracking issue on a registry outage"
fi

case "$OUTPUT_6B" in
  *"failing closed"*)
    pass "exhaustion: fail-closed path emits an ::error:: naming the reason"
    ;;
  *)
    fail "exhaustion: expected a failing-closed ::error::, got: $OUTPUT_6B"
    ;;
esac

# ── Delay VALUES are validated, not just the count: a non-numeric entry would
#    make `sleep` fail non-fatally and collapse the backoff to zero. ─────────

: >"$LOG"
set +e
OUTPUT_7=$(MOCK_PNPM_MODE=infra-always MOCK_PNPM_CALL_LOG="$LOG" \
  PNPM_AUDIT_RETRY_DELAYS="abc def ghi" bash "$SCRIPT" 2>&1)
RC_7=$?
set -e

if [ "$RC_7" -eq 2 ] && [ "$(call_count "$LOG")" -eq 0 ]; then
  pass "delay values: non-numeric override rejected before any audit runs"
else
  fail "delay values: expected exit 2 with 0 invocations, got $RC_7 / $(call_count "$LOG")"
fi

# ── Scope (#5188): prod stays the default command; full drops --prod and
#    the severity floor; anything else is rejected before any audit runs. ───

ARGS_LOG=$(mktemp)
for scope in default prod full; do
  : >"$LOG"
  : >"$ARGS_LOG"
  set +e
  if [ "$scope" = default ]; then
    MOCK_PNPM_MODE=infra-then-success MOCK_PNPM_SUCCEED_AT=1 MOCK_PNPM_CALL_LOG="$LOG" \
      MOCK_PNPM_ARGS_LOG="$ARGS_LOG" PNPM_AUDIT_RETRY_DELAYS="0 0 0" \
      bash "$SCRIPT" >/dev/null 2>&1
  else
    MOCK_PNPM_MODE=infra-then-success MOCK_PNPM_SUCCEED_AT=1 MOCK_PNPM_CALL_LOG="$LOG" \
      MOCK_PNPM_ARGS_LOG="$ARGS_LOG" PNPM_AUDIT_RETRY_DELAYS="0 0 0" PNPM_AUDIT_SCOPE="$scope" \
      bash "$SCRIPT" >/dev/null 2>&1
  fi
  RC_SCOPE=$?
  set -e
  case "$scope" in
    full) want="audit" ;;
    *) want="audit --prod --audit-level=high" ;;
  esac
  got=$(cat "$ARGS_LOG")
  if [ "$RC_SCOPE" -eq 0 ] && [ "$got" = "$want" ]; then
    pass "scope $scope: runs 'pnpm $want'"
  else
    fail "scope $scope: expected exit 0 running 'pnpm $want', got $RC_SCOPE running 'pnpm $got'"
  fi
done

: >"$LOG"
set +e
MOCK_PNPM_MODE=finding MOCK_PNPM_CALL_LOG="$LOG" PNPM_AUDIT_RETRY_DELAYS="0 0 0" \
  PNPM_AUDIT_SCOPE=full bash "$SCRIPT" >/dev/null 2>&1
RC_SCOPE_FINDING=$?
set -e
if [ "$RC_SCOPE_FINDING" -ne 0 ] && [ "$(call_count "$LOG")" -eq 1 ]; then
  pass "scope full: a finding fails immediately, no retry"
else
  fail "scope full: expected non-zero after 1 invocation, got $RC_SCOPE_FINDING / $(call_count "$LOG")"
fi

: >"$LOG"
set +e
PNPM_AUDIT_SCOPE=dev MOCK_PNPM_MODE=infra-always MOCK_PNPM_CALL_LOG="$LOG" \
  bash "$SCRIPT" >/dev/null 2>&1
RC_SCOPE_BAD=$?
set -e
if [ "$RC_SCOPE_BAD" -eq 2 ] && [ "$(call_count "$LOG")" -eq 0 ]; then
  pass "scope: unknown value rejected before any audit runs"
else
  fail "scope: expected exit 2 with 0 invocations, got $RC_SCOPE_BAD / $(call_count "$LOG")"
fi
rm -f "$ARGS_LOG"

# ── Summary ───────────────────────────────────────────────────────────────────

printf '\n%d passed, %d failed\n' "$PASS" "$FAIL"
[ "$FAIL" -eq 0 ]
