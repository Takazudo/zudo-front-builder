#!/bin/sh
# shellcheck shell=sh
#
# tests/unit/install-musl.sh — offline test for install.sh's musl check.
#
# install.sh reaches every user as soon as it is on main, so the check must
# stop only on musl Linux. This sources install.sh without its trailing
# `main`, mocks `uname`, `getconf` and `ldd` on PATH, points MUSL_LOADER_DIR
# at a temp directory, and calls detect_target for each host shape:
#
#   glibc                         -> installs the gnu target
#   musl (Alpine)                 -> stops with the npm package's explanation
#   glibc with /lib/ld-musl-*     -> installs the gnu target
#   glibc without getconf + musl  -> installs (ldd reports glibc)
#   macOS with a musl loader dir  -> installs the darwin target
#
# Run:
#   sh tests/unit/install-musl.sh

set -eu

SELF_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=$(CDPATH= cd -- "$SELF_DIR/../.." && pwd)
cd "$REPO_ROOT"

PASS=0
FAIL=0
pass() { printf 'PASS: %s\n' "$1"; PASS=$((PASS + 1)); }
fail() { printf 'FAIL: %s\n' "$1"; FAIL=$((FAIL + 1)); }

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

if [ "$(grep -c '^main$' install.sh)" -ne 1 ]; then
  fail "install.sh does not have exactly one bare 'main' line; update this test"
  printf '\n%d passed, %d failed\n' "$PASS" "$FAIL"
  exit 1
fi
INSTALL_LIB="$WORK/install-lib.sh"
grep -v '^main$' install.sh >"$INSTALL_LIB"

MOCK_BIN="$WORK/bin"
mkdir -p "$MOCK_BIN"

cat >"$MOCK_BIN/uname" <<'MOCK'
#!/bin/sh
case "$1" in
  -s) printf '%s\n' "${MOCK_OS:-Linux}" ;;
  -m) printf '%s\n' "${MOCK_ARCH:-x86_64}" ;;
  *) exit 1 ;;
esac
MOCK

# glibc's getconf knows GNU_LIBC_VERSION; musl's getconf rejects it.
cat >"$MOCK_BIN/getconf" <<'MOCK'
#!/bin/sh
if [ "$1" = GNU_LIBC_VERSION ] && [ "${MOCK_LIBC:-}" = glibc ] && [ -z "${MOCK_NO_GETCONF:-}" ]; then
  echo "glibc 2.39"
  exit 0
fi
echo "getconf: $1: unknown variable" >&2
exit 1
MOCK

cat >"$MOCK_BIN/ldd" <<'MOCK'
#!/bin/sh
if [ "${MOCK_LIBC:-}" = glibc ]; then
  echo "ldd (Ubuntu GLIBC 2.39-0ubuntu8) 2.39"
  exit 0
fi
echo "musl libc (x86_64)" >&2
echo "Version 1.2.5" >&2
exit 1
MOCK
chmod +x "$MOCK_BIN/uname" "$MOCK_BIN/getconf" "$MOCK_BIN/ldd"

NO_MUSL_DIR="$WORK/lib-plain"
MUSL_DIR="$WORK/lib-musl"
mkdir -p "$NO_MUSL_DIR" "$MUSL_DIR"
: >"$MUSL_DIR/ld-musl-x86_64.so.1"

# run_case <name> <libc> <loader dir> <expected target or STOP> [VAR=value ...]
run_case() {
  _name=$1
  _libc=$2
  _dir=$3
  _expect=$4
  shift 4
  _err="$WORK/stderr"
  if _out=$(env PATH="$MOCK_BIN:$PATH" MOCK_LIBC="$_libc" LOADER_DIR="$_dir" \
    INSTALL_LIB="$INSTALL_LIB" "$@" \
    sh -c '. "$INSTALL_LIB"; MUSL_LOADER_DIR="$LOADER_DIR"; detect_target' 2>"$_err"); then
    _rc=0
  else
    _rc=$?
  fi
  if [ "$_expect" = STOP ]; then
    if [ "$_rc" -ne 0 ] && [ -z "$_out" ] \
      && grep -q "musl/Alpine is not supported yet" "$_err" \
      && grep -q "Use a glibc-based Linux image (e.g. Debian/Ubuntu) instead of Alpine." "$_err"; then
      pass "$_name: stops with the musl explanation"
    else
      fail "$_name: expected a musl stop, got exit=$_rc stdout='$_out' stderr='$(cat "$_err")'"
    fi
  else
    if [ "$_rc" -eq 0 ] && [ "$_out" = "$_expect" ] && [ ! -s "$_err" ]; then
      pass "$_name: installs $_expect"
    else
      fail "$_name: expected $_expect, got exit=$_rc stdout='$_out' stderr='$(cat "$_err")'"
    fi
  fi
}

run_case "glibc x86_64" glibc "$NO_MUSL_DIR" x86_64-unknown-linux-gnu
run_case "glibc aarch64" glibc "$NO_MUSL_DIR" aarch64-unknown-linux-gnu MOCK_ARCH=aarch64
run_case "musl x86_64" musl "$MUSL_DIR" STOP
run_case "musl aarch64" musl "$MUSL_DIR" STOP MOCK_ARCH=aarch64
run_case "glibc with /lib/ld-musl-*" glibc "$MUSL_DIR" x86_64-unknown-linux-gnu
run_case "glibc without getconf, with /lib/ld-musl-*" glibc "$MUSL_DIR" x86_64-unknown-linux-gnu MOCK_NO_GETCONF=1
run_case "no glibc signal and no musl loader" musl "$NO_MUSL_DIR" x86_64-unknown-linux-gnu
run_case "macOS with a musl loader dir" musl "$MUSL_DIR" aarch64-apple-darwin MOCK_OS=Darwin MOCK_ARCH=arm64

# The real /lib must stay the default probe location.
if grep -q '^MUSL_LOADER_DIR="/lib"$' install.sh; then
  pass "install.sh probes /lib by default"
else
  fail "install.sh must default MUSL_LOADER_DIR to /lib"
fi

printf '\n%d passed, %d failed\n' "$PASS" "$FAIL"
[ "$FAIL" -eq 0 ]
