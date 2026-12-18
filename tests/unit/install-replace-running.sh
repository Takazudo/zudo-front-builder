#!/bin/sh
# shellcheck shell=sh
#
# tests/unit/install-replace-running.sh — offline test that install.sh can
# upgrade a zfb binary that is currently running (#5139).
#
# Linux refuses to open an executing ELF image for writing (ETXTBSY, "Text
# file busy"), so an in-place `cp new "$bin_dir/zfb"` fails while any zfb
# process (for example `zfb dev`) is alive. install.sh must stage the new
# binary beside the target and rename it over the old one, which replaces the
# directory entry and leaves the running process on its old inode.
#
# Like tests/unit/install-default-version.sh, this runs install.sh's real
# main() from a throwaway copy with only the trailing `main` line stripped,
# and mocks `curl` at the network boundary: the mock serves a locally built
# release archive and its .sha256 for whatever file name main() asks for.
# The "running zfb" is a copy of the system `bash` binary blocked on a builtin
# `read` (a real ELF on Linux, so the kernel enforces ETXTBSY). Not `sleep`:
# a multicall coreutils (ubuntu-26.04) refuses to run under another name (#5157). On macOS the kernel does not refuse
# the in-place write, so case 1 there only checks the result, not the bug.
#
# Requires: sh, bash, tar, mktemp, sha256sum or shasum. Offline.
#
# Run:
#   sh tests/unit/install-replace-running.sh

set -eu

SELF_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=$(CDPATH= cd -- "$SELF_DIR/../.." && pwd)
cd "$REPO_ROOT"

SCRIPT="install.sh"

PASS=0
FAIL=0
pass() { printf 'PASS: %s\n' "$1"; PASS=$((PASS + 1)); }
fail() { printf 'FAIL: %s\n' "$1"; FAIL=$((FAIL + 1)); }

WORK=$(mktemp -d)
RUNNING_PID=""
finish() {
  if [ -n "$RUNNING_PID" ]; then
    kill "$RUNNING_PID" 2>/dev/null || true
    wait "$RUNNING_PID" 2>/dev/null || true
  fi
  rm -rf "$WORK"
}
trap finish EXIT

if [ "$(grep -c '^main$' "$SCRIPT")" -ne 1 ]; then
  fail "install.sh does not have exactly one bare 'main' invocation line — update this test"
  printf '\n%d passed, %d failed\n' "$PASS" "$FAIL"
  exit 1
fi
INSTALL_LIB="$WORK/install-lib.sh"
grep -v '^main$' "$SCRIPT" >"$INSTALL_LIB"

SLEEP_BIN=$(command -v sleep)

# ── Release fixture: an archive whose zfb is a recognisable shell script ────

RELEASE="$WORK/release"
mkdir -p "$RELEASE/stage"
printf '#!/bin/sh\necho zfb-new-build\n' >"$RELEASE/stage/zfb"
chmod +x "$RELEASE/stage/zfb"

MOCK_BIN="$WORK/bin"
mkdir -p "$MOCK_BIN"
cat >"$MOCK_BIN/curl" <<'MOCK_CURL'
#!/bin/sh
# Mock curl for install.sh main(): handles `curl ... -o <file> <url>` by
# copying the fixture whose name is the URL's basename. Archive names depend
# on the host target triple, so the archive is built on demand.
out=""
url=""
while [ $# -gt 0 ]; do
  case "$1" in
    -o) out="$2"; shift 2 ;;
    -*) shift ;;
    *) url="$1"; shift ;;
  esac
done
[ -n "$out" ] || { echo "mock curl: no -o" >&2; exit 2; }
name=${url##*/}
case "$name" in
  *.tar.gz.sha256)
    archive="${name%.sha256}"
    [ -f "$MOCK_RELEASE/$archive" ] || tar -C "$MOCK_RELEASE/stage" -czf "$MOCK_RELEASE/$archive" zfb
    if command -v sha256sum >/dev/null 2>&1; then
      h=$(sha256sum "$MOCK_RELEASE/$archive" | awk '{print $1}')
    else
      h=$(shasum -a 256 "$MOCK_RELEASE/$archive" | awk '{print $1}')
    fi
    printf '%s  %s\n' "$h" "$archive" >"$out"
    ;;
  *.tar.gz)
    [ -f "$MOCK_RELEASE/$name" ] || tar -C "$MOCK_RELEASE/stage" -czf "$MOCK_RELEASE/$name" zfb
    cp "$MOCK_RELEASE/$name" "$out"
    ;;
  *) echo "mock curl: unexpected url $url" >&2; exit 22 ;;
esac
MOCK_CURL
chmod +x "$MOCK_BIN/curl"

run_install() {
  # $1 = install prefix, $2 = stdout/stderr log
  PATH="$MOCK_BIN:$PATH" MOCK_RELEASE="$RELEASE" ZFB_VERSION=v9.9.9 ZFB_INSTALL="$1" \
    INSTALL_LIB="$INSTALL_LIB" bash -c '. "$INSTALL_LIB"; main' >"$2" 2>&1
}

leftovers() {
  # Anything in bin/ other than the installed zfb is a leaked staging file.
  find "$1" -mindepth 1 ! -name zfb | head -n 5
}

# ── Case 1: upgrade while the old zfb is running ────────────────────────────

PREFIX_1="$WORK/prefix1"
mkdir -p "$PREFIX_1/bin"
cp "$(command -v bash)" "$PREFIX_1/bin/zfb"
chmod +x "$PREFIX_1/bin/zfb"
# Builtins only, so the copied image itself stays alive; a FIFO opened
# read-write never delivers data and never blocks the open.
mkfifo "$WORK/hold"
"$PREFIX_1/bin/zfb" -c 'exec 3<>"$1"; read -r -t 60 -u 3 _' zfb "$WORK/hold" &
RUNNING_PID=$!
# Give execve a moment to map the image before the installer writes.
"$SLEEP_BIN" 0.2 2>/dev/null || "$SLEEP_BIN" 1

LOG_1="$WORK/log1"
if run_install "$PREFIX_1" "$LOG_1"; then RC_1=0; else RC_1=$?; fi
NEW_OUT_1=$("$PREFIX_1/bin/zfb" 2>/dev/null || true)
STILL_RUNNING=no
if kill -0 "$RUNNING_PID" 2>/dev/null; then STILL_RUNNING=yes; fi
LEFT_1=$(leftovers "$PREFIX_1/bin")

if [ "$RC_1" -eq 0 ] && [ "$NEW_OUT_1" = "zfb-new-build" ] && [ "$STILL_RUNNING" = yes ] && [ -z "$LEFT_1" ]; then
  pass "upgrade while zfb runs: installs the new binary, running process untouched, no staging leftovers"
else
  fail "upgrade while zfb runs: exit=$RC_1 new-binary-output='$NEW_OUT_1' old-process-alive=$STILL_RUNNING leftovers='$LEFT_1' log='$(cat "$LOG_1")'"
fi
kill "$RUNNING_PID" 2>/dev/null || true
wait "$RUNNING_PID" 2>/dev/null || true
RUNNING_PID=""

# ── Case 2: fresh install into a prefix whose bin/ does not exist yet ───────

PREFIX_2="$WORK/prefix2"
LOG_2="$WORK/log2"
if run_install "$PREFIX_2" "$LOG_2"; then RC_2=0; else RC_2=$?; fi
NEW_OUT_2=$("$PREFIX_2/bin/zfb" 2>/dev/null || true)
LEFT_2=$( [ -d "$PREFIX_2/bin" ] && leftovers "$PREFIX_2/bin" || true)
if [ "$RC_2" -eq 0 ] && [ "$NEW_OUT_2" = "zfb-new-build" ] && [ -x "$PREFIX_2/bin/zfb" ] && [ -z "$LEFT_2" ]; then
  pass "fresh install: creates bin/ and an executable zfb, no staging leftovers"
else
  fail "fresh install: exit=$RC_2 output='$NEW_OUT_2' leftovers='$LEFT_2' log='$(cat "$LOG_2")'"
fi

# ── Summary ───────────────────────────────────────────────────────────────

printf '\n%d passed, %d failed\n' "$PASS" "$FAIL"

if [ "$FAIL" -gt 0 ]; then
  exit 1
fi
