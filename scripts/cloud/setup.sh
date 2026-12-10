#!/usr/bin/env bash
# Install DevMap and standalone Waylode CLI binaries (`waylode-mcp` and
# `waylode-hook`) for a Claude Code cloud environment, an SSH host, or the dev
# container. Idempotent. One owner of the DevMap pin: DEVMAP_REV in
# .github/workflows/ci.yml (read from there, never copied into this file).
#
# Waylode CLI binaries are downloaded from the version-matched GitHub Release
# tarball (`waylode-cli_<version>_linux_<arch>.tar.gz`) and verified against
# `Waylode_<version>_SHA256SUMS.txt`.
#
# Default exit status is 0 even when DevMap or Waylode CLI could not be
# installed (or anything else went wrong), because a setup script that exits
# non-zero blocks the whole cloud session. The outcome is the last line:
# "devmap: AVAILABLE ..." or "devmap: UNAVAILABLE: <reason>". Only --strict
# (or DEVMAP_SETUP_STRICT=1) turns UNAVAILABLE into exit 1.
#
#   scripts/cloud/setup.sh [--strict]
#
# Layout: as root (a cloud VM) binaries are real 0755 copies in /usr/local/bin
# and the stamps are in /usr/local/share/waylode-devmap (falling back to legacy
# /usr/local/share/gitpulse-devmap for existing stamps), readable by the session
# user. As a normal user they are in $HOME/.local/bin and
# $HOME/.local/share/waylode-devmap.
#
# Environment (all optional):
#   DEVMAP_REV                  pinned commit; wins over ci.yml
#   DEVMAP_BIN_DIR              where `devmap`, `waylode-mcp`, and `waylode-hook` land
#   DEVMAP_STATE_DIR            stamp + build scratch
#   DEVMAP_SYSROOT              prefix for the root layout (tests)
#   DEVMAP_INSTALL_TIMEOUT      seconds for the cargo build     (1800)
#   DEVMAP_DOWNLOAD_TIMEOUT     seconds for downloads           (120)
#   WAYLODE_RAW_BASE            where ci.yml/package.json are fetched from when the script is
#                               pasted without the repo (fallback: GITPULSE_RAW_BASE)
#   WAYLODE_CLI_VERSION         Waylode release version to install; wins over package.json
#   WAYLODE_RELEASE_BASE        override release download URL base (tests/mirrors)
set -Eeuo pipefail

STRICT="${DEVMAP_SETUP_STRICT:-0}"
for arg in "$@"; do
  case "$arg" in
    --strict) STRICT=1 ;;
    *) echo "setup.sh: unknown argument: $arg" >&2; exit 2 ;;
  esac
done

CLI_STATUS="waylode-cli: UNAVAILABLE: not attempted"

# Last-line outcome. Never prints AVAILABLE for anything that was not verified.
unavailable() {
  echo "$CLI_STATUS"
  echo "devmap: UNAVAILABLE: $1"
  if [ "$STRICT" = 1 ]; then exit 1; fi
  exit 0
}
# Anything not handled below still ends in the UNAVAILABLE outcome, not a bare non-zero exit.
trap 'unavailable "unexpected failure (status $?) near line $LINENO of setup.sh"' ERR

INSTALL_TIMEOUT="${DEVMAP_INSTALL_TIMEOUT:-1800}"
DOWNLOAD_TIMEOUT="${DEVMAP_DOWNLOAD_TIMEOUT:-120}"
RAW_BASE_ENV="${WAYLODE_RAW_BASE:-${GITPULSE_RAW_BASE:-}}"
RAW_BASE="${RAW_BASE_ENV:-https://raw.githubusercontent.com/bharathvbcr/GitPulse/main}"
DEVCOUNCIL_GIT="https://github.com/bharathvbcr/DevCouncil"

# --- layout -----------------------------------------------------------------
uid="$(id -u 2>/dev/null || echo 1)"
SYSROOT="${DEVMAP_SYSROOT:-}"
if [ "$uid" = 0 ]; then
  DEF_BIN="$SYSROOT/usr/local/bin"
  DEF_STATE="$SYSROOT/usr/local/share/waylode-devmap"
  LEGACY_STATE="$SYSROOT/usr/local/share/gitpulse-devmap"
else
  home="${HOME:-}"
  if [ -z "$home" ] && command -v getent >/dev/null 2>&1; then
    home="$(getent passwd "$uid" 2>/dev/null | cut -d: -f6 || true)"
  fi
  if [ -z "$home" ] && { [ -z "${DEVMAP_BIN_DIR:-}" ] || [ -z "${DEVMAP_STATE_DIR:-}" ]; }; then
    unavailable "HOME is not set and could not be looked up; set HOME or DEVMAP_BIN_DIR and DEVMAP_STATE_DIR"
  fi
  DEF_BIN="$home/.local/bin"
  DEF_STATE="$home/.local/share/waylode-devmap"
  LEGACY_STATE="$home/.local/share/gitpulse-devmap"
fi
BIN_DIR="${DEVMAP_BIN_DIR:-$DEF_BIN}"
STATE_DIR="${DEVMAP_STATE_DIR:-$DEF_STATE}"
STAMP="$STATE_DIR/stamp"
CLI_STAMP="$STATE_DIR/waylode-cli-stamp"
LEGACY_STAMP="$LEGACY_STATE/stamp"

# run_bounded SECONDS CMD...: kill CMD and its children when it overruns.
# Prefers timeout(1) (which signals its whole process group); otherwise runs the
# command in its own process group (job control) and kills the group.
run_bounded() {
  local secs="$1"; shift
  if command -v timeout >/dev/null 2>&1; then timeout "$secs" "$@"; return; fi
  if command -v gtimeout >/dev/null 2>&1; then gtimeout "$secs" "$@"; return; fi
  if ! set -m 2>/dev/null; then
    echo "setup: no timeout available: this step is NOT time-bounded" >&2
    "$@"; return
  fi
  # Looks every tenth of a second: a quick step returns as soon as it ends,
  # and an overrun gets up to a second after SIGTERM before the group is killed.
  "$@" &
  local pid=$! ticks=0 limit=$((secs * 10)) grace=0 rc=0
  set +m
  while kill -0 "$pid" 2>/dev/null; do
    if [ "$ticks" -ge "$limit" ]; then
      kill -TERM -- "-$pid" 2>/dev/null || kill -TERM "$pid" 2>/dev/null || true
      while kill -0 "$pid" 2>/dev/null && [ "$grace" -lt 10 ]; do
        sleep 0.1; grace=$((grace + 1))
      done
      kill -KILL -- "-$pid" 2>/dev/null || true
      wait "$pid" 2>/dev/null || true
      return 124
    fi
    sleep 0.1; ticks=$((ticks + 1))
  done
  wait "$pid" || rc=$?
  return "$rc"
}

# Pin: env DEVMAP_REV, then ci.yml beside this script, then ci.yml from GitHub.
# Sets REV and PIN_SRC (not run in a subshell).
REV=""; PIN_SRC=""
resolve_rev() {
  local here ci
  if [ -n "${DEVMAP_REV:-}" ]; then REV="$DEVMAP_REV"; PIN_SRC="env DEVMAP_REV"; return; fi
  here="$(cd "$(dirname "${BASH_SOURCE[0]:-$0}")" 2>/dev/null && pwd || true)"
  ci="$here/../../.github/workflows/ci.yml"
  if [ -n "$here" ] && [ -f "$ci" ]; then
    REV="$(sed -n 's/^  DEVMAP_REV: \([0-9a-f]\{40\}\)[[:space:]]*$/\1/p' "$ci" | head -n 1)"
    PIN_SRC="repo ci.yml"
  elif command -v curl >/dev/null 2>&1; then
    REV="$(curl -fsSL --max-time "$DOWNLOAD_TIMEOUT" "$RAW_BASE/.github/workflows/ci.yml" 2>/dev/null \
      | sed -n 's/^  DEVMAP_REV: \([0-9a-f]\{40\}\)[[:space:]]*$/\1/p' | head -n 1 || true)"
    if [ -n "$RAW_BASE_ENV" ]; then PIN_SRC="fetched ci.yml ($RAW_BASE)"; else PIN_SRC="github main ci.yml"; fi
  fi
}

write_stamp() {
  printf '%s\n' "$1" > "$STAMP" || unavailable "cannot write $STAMP"
  chmod 0644 "$STAMP" || true
}

place_binary() { # $1 = source file
  install -m 0755 "$1" "$BIN_DIR/devmap" || unavailable "cannot install devmap into $BIN_DIR"
}

report_ok() { # $1 = how
  local ver
  ver="$("$BIN_DIR/devmap" --version 2>&1 | head -n 1 || true)"
  [ -n "$ver" ] || unavailable "installed binary failed to run --version"
  echo "$CLI_STATUS"
  echo "devmap: AVAILABLE $ver at $BIN_DIR/devmap ($1)"
  exit 0
}

resolve_cli_version() {
  local here pkg ver=""
  if [ -n "${WAYLODE_CLI_VERSION:-}" ]; then
    printf '%s\n' "${WAYLODE_CLI_VERSION#v}"
    return
  fi
  here="$(cd "$(dirname "${BASH_SOURCE[0]:-$0}")" 2>/dev/null && pwd || true)"
  pkg="$here/../../package.json"
  if [ -n "$here" ] && [ -f "$pkg" ]; then
    ver="$(sed -n 's/^[[:space:]]*"version":[[:space:]]*"\([^"]*\)"[[:space:]]*,\?[[:space:]]*$/\1/p' "$pkg" | head -n 1 || true)"
  elif command -v curl >/dev/null 2>&1; then
    ver="$(curl -fsSL --max-time "$DOWNLOAD_TIMEOUT" "$RAW_BASE/package.json" 2>/dev/null \
      | sed -n 's/^[[:space:]]*"version":[[:space:]]*"\([^"]*\)"[[:space:]]*,\?[[:space:]]*$/\1/p' | head -n 1 || true)"
  fi
  printf '%s\n' "${ver#v}"
}

install_waylode_cli() {
  local os arch cli_arch ver archive sums release_base tmpdir expected_sum actual_sum mcp_ver
  os="$(uname -s 2>/dev/null || echo unknown)"
  if [ "$os" != "Linux" ]; then
    CLI_STATUS="waylode-cli: UNAVAILABLE: standalone Linux CLI installer skipped on $os"
    return 0
  fi
  arch="$(uname -m 2>/dev/null || echo unknown)"
  case "$arch" in
    x86_64|amd64) cli_arch="x86_64" ;;
    aarch64|arm64) cli_arch="aarch64" ;;
    *)
      CLI_STATUS="waylode-cli: UNAVAILABLE: unsupported Linux architecture $arch"
      return 0
      ;;
  esac
  ver="$(resolve_cli_version)"
  if [ -z "$ver" ]; then
    CLI_STATUS="waylode-cli: UNAVAILABLE: could not determine Waylode release version"
    return 0
  fi
  if [ -x "$BIN_DIR/waylode-mcp" ] && [ -x "$BIN_DIR/waylode-hook" ] \
    && [ -f "$CLI_STAMP" ] && [ "$(cat "$CLI_STAMP" 2>/dev/null || true)" = "release $ver $cli_arch" ] \
    && "$BIN_DIR/waylode-mcp" --version >/dev/null 2>&1; then
    mcp_ver="$("$BIN_DIR/waylode-mcp" --version 2>&1 | head -n 1 || true)"
    CLI_STATUS="waylode-cli: AVAILABLE ${mcp_ver:-$ver} at $BIN_DIR/waylode-mcp and $BIN_DIR/waylode-hook (already installed at release v$ver $cli_arch)"
    return 0
  fi
  if ! command -v curl >/dev/null 2>&1; then
    CLI_STATUS="waylode-cli: UNAVAILABLE: curl not found"
    return 0
  fi
  if ! command -v tar >/dev/null 2>&1; then
    CLI_STATUS="waylode-cli: UNAVAILABLE: tar not found"
    return 0
  fi
  if ! command -v sha256sum >/dev/null 2>&1 && ! command -v shasum >/dev/null 2>&1; then
    CLI_STATUS="waylode-cli: UNAVAILABLE: sha256sum/shasum not found"
    return 0
  fi
  if ! mkdir -p "$BIN_DIR" "$STATE_DIR" 2>/dev/null; then
    CLI_STATUS="waylode-cli: UNAVAILABLE: cannot create $BIN_DIR or $STATE_DIR"
    return 0
  fi
  archive="waylode-cli_${ver}_linux_${cli_arch}.tar.gz"
  sums="Waylode_${ver}_SHA256SUMS.txt"
  release_base="${WAYLODE_RELEASE_BASE:-https://github.com/bharathvbcr/GitPulse/releases/download/v${ver}}"
  tmpdir="$(mktemp -d 2>/dev/null || true)"
  if [ -z "$tmpdir" ]; then
    CLI_STATUS="waylode-cli: UNAVAILABLE: cannot create temp directory"
    return 0
  fi
  if ! curl -fsSL --max-time "$DOWNLOAD_TIMEOUT" -o "$tmpdir/$sums" "$release_base/$sums" 2>/dev/null; then
    rm -rf "$tmpdir"
    CLI_STATUS="waylode-cli: UNAVAILABLE: failed to download $sums from $release_base"
    return 0
  fi
  if ! curl -fsSL --max-time "$DOWNLOAD_TIMEOUT" -o "$tmpdir/$archive" "$release_base/$archive" 2>/dev/null; then
    rm -rf "$tmpdir"
    CLI_STATUS="waylode-cli: UNAVAILABLE: failed to download $archive from $release_base"
    return 0
  fi
  expected_sum="$(awk -v target="$archive" '$2 == target || $2 == "*" target { print $1; exit }' "$tmpdir/$sums")"
  if [ -z "$expected_sum" ] || [ "${#expected_sum}" -ne 64 ]; then
    rm -rf "$tmpdir"
    CLI_STATUS="waylode-cli: UNAVAILABLE: $archive not found in $sums"
    return 0
  fi
  if command -v sha256sum >/dev/null 2>&1; then
    actual_sum="$(sha256sum "$tmpdir/$archive" | awk '{ print $1 }')"
  else
    actual_sum="$(shasum -a 256 "$tmpdir/$archive" | awk '{ print $1 }')"
  fi
  if [ "$actual_sum" != "$expected_sum" ]; then
    rm -rf "$tmpdir"
    CLI_STATUS="waylode-cli: UNAVAILABLE: SHA-256 mismatch for $archive"
    return 0
  fi
  if ! tar -xzf "$tmpdir/$archive" -C "$tmpdir" waylode-mcp waylode-hook 2>/dev/null; then
    rm -rf "$tmpdir"
    CLI_STATUS="waylode-cli: UNAVAILABLE: failed to extract waylode-mcp and waylode-hook from $archive"
    return 0
  fi
  if ! install -m 0755 "$tmpdir/waylode-mcp" "$BIN_DIR/waylode-mcp" 2>/dev/null \
    || ! install -m 0755 "$tmpdir/waylode-hook" "$BIN_DIR/waylode-hook" 2>/dev/null; then
    rm -rf "$tmpdir"
    CLI_STATUS="waylode-cli: UNAVAILABLE: cannot install waylode-mcp/waylode-hook into $BIN_DIR"
    return 0
  fi
  rm -rf "$tmpdir"
  printf '%s\n' "release $ver $cli_arch" > "$CLI_STAMP" 2>/dev/null || true
  chmod 0644 "$CLI_STAMP" 2>/dev/null || true
  mcp_ver="$("$BIN_DIR/waylode-mcp" --version 2>&1 | head -n 1 || true)"
  if [ -z "$mcp_ver" ]; then
    CLI_STATUS="waylode-cli: UNAVAILABLE: installed waylode-mcp failed to run --version"
    return 0
  fi
  CLI_STATUS="waylode-cli: AVAILABLE $mcp_ver at $BIN_DIR/waylode-mcp and $BIN_DIR/waylode-hook (verified $archive)"
  return 0
}

existing_stamp() {
  if [ -f "$STAMP" ]; then
    cat "$STAMP"
  elif [ -z "${DEVMAP_STATE_DIR:-}" ] && [ -f "$LEGACY_STAMP" ]; then
    cat "$LEGACY_STAMP"
  fi
}

install_waylode_cli || true

resolve_rev
REV_OK=0
if [ "${#REV}" -eq 40 ] && [ -z "${REV//[0-9a-f]/}" ]; then REV_OK=1; fi
PIN_NOTE="pin ${REV:0:12} from ${PIN_SRC:-none}"

# 1. Already installed at the pinned rev.
if [ "$REV_OK" = 1 ] && [ -x "$BIN_DIR/devmap" ] && [ "$(existing_stamp)" = "source $REV" ] \
  && "$BIN_DIR/devmap" --version >/dev/null 2>&1; then
  report_ok "already installed at pinned rev ${REV:0:12}; $PIN_NOTE"
fi

mkdir -p "$BIN_DIR" "$STATE_DIR" 2>/dev/null || unavailable "cannot create $BIN_DIR or $STATE_DIR (not writable?)"
chmod 0755 "$STATE_DIR" 2>/dev/null || true
reason=""

# 2. Pinned source build.
if [ "$REV_OK" != 1 ]; then
  reason="could not resolve a 40-character DEVMAP_REV (set DEVMAP_REV, or run from a Waylode checkout)"
elif ! command -v cargo >/dev/null 2>&1; then
  reason="cargo not found"
else
  echo "setup: cargo install devmap-cli at ${REV:0:12} ($PIN_NOTE; timeout ${INSTALL_TIMEOUT}s)" >&2
  cargo_log="$(mktemp)" || unavailable "cannot create a temp file"
  cargo_rc=0
  run_bounded "$INSTALL_TIMEOUT" cargo install --git "$DEVCOUNCIL_GIT" --rev "$REV" devmap-cli --locked --root "$STATE_DIR/cargo" --force >"$cargo_log" 2>&1 || cargo_rc=$?
  tail -n 40 "$cargo_log" >&2
  if [ "$cargo_rc" -eq 0 ]; then
    rm -f "$cargo_log"
    place_binary "$STATE_DIR/cargo/bin/devmap"
    rm -rf "$STATE_DIR/cargo"
    write_stamp "source $REV"
    report_ok "built from source at pinned rev ${REV:0:12}; $PIN_NOTE"
  else
    # Report what happened: a timeout only on the timeout exit codes, the real
    # status otherwise, a bounded stderr tail, and a network hint only when the
    # output shows a network error.
    if [ "$cargo_rc" -eq 124 ] || [ "$cargo_rc" -eq 137 ]; then
      what="timed out after ${INSTALL_TIMEOUT}s (exit $cargo_rc)"
    else
      what="failed with exit status $cargo_rc"
    fi
    tail_txt="$(tail -n 5 "$cargo_log" | tr '\n' '|' | cut -c1-600)"
    hint=""
    if grep -Eqi 'could not resolve|couldn.t connect|failed to connect|unable to access|network|ssl|connection (refused|reset|timed out)' "$cargo_log"; then
      hint=" (output shows a network error: is github.com reachable?)"
    fi
    rm -f "$cargo_log"
    reason="cargo install at ${REV:0:12} $what$hint; last output: ${tail_txt:-<none>}"
  fi
fi
echo "setup: ERROR: $reason" >&2
unavailable "$reason"
