#!/usr/bin/env bash
# Install DevMap for a Claude Code cloud environment, an SSH host, or the dev
# container. Idempotent. One owner of the pin: DEVMAP_REV in
# .github/workflows/ci.yml (read from there, never copied into this file).
#
# DevMap is installed by default on Linux. Pass `--with-radar` (or set
# WAYLODE_WITH_RADAR=1) to also run the headless `waylode-hook` and minimal
# Claude plugin installer (`scripts/install-radar.sh`). `waylode-mcp` (legacy
# `gitpulse-mcp`) has no published Linux build, so it is NOT installed here by
# default; docs/CLOUD_SESSIONS.md describes building the headless one from source.
#
# Default exit status is 0 even when DevMap could not be installed (or anything
# else went wrong), because a setup script that exits non-zero blocks the whole
# cloud session. The outcome is the last line: "devmap: AVAILABLE ..." or
# "devmap: UNAVAILABLE: <reason>". Only --strict (or DEVMAP_SETUP_STRICT=1)
# turns UNAVAILABLE into exit 1.
#
#   scripts/cloud/setup.sh [--strict] [--with-radar]
#
# Layout: as root (a cloud VM) devmap is a real 0755 copy in /usr/local/bin and
# the stamp is in /usr/local/share/waylode-devmap (falling back to legacy
# /usr/local/share/gitpulse-devmap for existing stamps), readable by the session
# user. As a normal user it is $HOME/.local/bin and
# $HOME/.local/share/waylode-devmap.
#
# Environment (all optional):
#   DEVMAP_REV                  pinned commit; wins over ci.yml
#   DEVMAP_BIN_DIR              where `devmap` lands
#   DEVMAP_STATE_DIR            stamp + build scratch
#   DEVMAP_SYSROOT              prefix for the root layout (tests)
#   DEVMAP_INSTALL_TIMEOUT      seconds for the cargo build     (1800)
#   DEVMAP_DOWNLOAD_TIMEOUT     seconds for fetching ci.yml     (120)
#   WAYLODE_RAW_BASE            where ci.yml is fetched from when the script is
#                               pasted without the repo (fallback: GITPULSE_RAW_BASE)
set -Eeuo pipefail

STRICT="${DEVMAP_SETUP_STRICT:-0}"
WITH_RADAR="${WAYLODE_WITH_RADAR:-0}"
for arg in "$@"; do
  case "$arg" in
    --strict) STRICT=1 ;;
    --with-radar) WITH_RADAR=1 ;;
    *) echo "setup.sh: unknown argument: $arg" >&2; exit 2 ;;
  esac
done

NO_MCP="waylode-mcp (legacy gitpulse-mcp): no published Linux build; not installed by this script (a headless build from source is in docs/CLOUD_SESSIONS.md; pass --with-radar to install waylode-hook)"

run_radar_install() {
  local here radar_script tmp_radar="" radar_args=() radar_rc=0
  local radar_bin_dir="${WAYLODE_BIN_DIR:-${DEVMAP_BIN_DIR:-}}"
  local radar_sysroot="${WAYLODE_SYSROOT:-${SYSROOT:-}}"
  local radar_timeout="${WAYLODE_INSTALL_TIMEOUT:-${INSTALL_TIMEOUT:-1800}}"
  if [ "$STRICT" = 1 ]; then
    radar_args=(--strict)
  else
    radar_args=(--non-blocking)
  fi

  here="$({ cd "$(dirname "${BASH_SOURCE[0]:-$0}")" 2>/dev/null && pwd; } || true)"
  radar_script="$here/../install-radar.sh"
  if [ -n "$here" ] && [ -f "$radar_script" ]; then
    WAYLODE_BIN_DIR="$radar_bin_dir" \
      WAYLODE_SYSROOT="$radar_sysroot" \
      WAYLODE_INSTALL_TIMEOUT="$radar_timeout" \
      bash "$radar_script" "${radar_args[@]}" || radar_rc=$?
    return "$radar_rc"
  fi

  if ! command -v curl >/dev/null 2>&1; then
    echo "waylode-hook: UNAVAILABLE: install-radar.sh not found beside setup.sh and curl is unavailable"
    return 1
  fi

  tmp_radar="$(mktemp)" || {
    echo "waylode-hook: UNAVAILABLE: cannot create temp file for install-radar.sh"
    return 1
  }
  if curl -fsSL --max-time "${DOWNLOAD_TIMEOUT:-120}" -o "$tmp_radar" "${RAW_BASE:-https://raw.githubusercontent.com/bharathvbcr/GitPulse/main}/scripts/install-radar.sh" 2>/dev/null; then
    WAYLODE_BIN_DIR="$radar_bin_dir" \
      WAYLODE_SYSROOT="$radar_sysroot" \
      WAYLODE_INSTALL_TIMEOUT="$radar_timeout" \
      bash "$tmp_radar" "${radar_args[@]}" || radar_rc=$?
  else
    echo "waylode-hook: UNAVAILABLE: failed to fetch scripts/install-radar.sh from ${RAW_BASE:-github}"
    radar_rc=1
  fi
  rm -f "$tmp_radar" 2>/dev/null || true
  return "$radar_rc"
}

finish_setup() { # $1 = devmap_ok (1|0), $2 = devmap outcome line
  local devmap_ok="$1" outcome="$2" radar_rc=0
  trap - ERR
  if [ "$WITH_RADAR" != 1 ]; then
    echo "$NO_MCP"
    echo "$outcome"
    if [ "$devmap_ok" != 1 ] && [ "$STRICT" = 1 ]; then exit 1; fi
    exit 0
  fi

  echo "$NO_MCP"
  echo "$outcome"
  run_radar_install || radar_rc=$?
  if [ "$STRICT" = 1 ] && { [ "$devmap_ok" != 1 ] || [ "$radar_rc" -ne 0 ]; }; then
    exit 1
  fi
  exit 0
}

# Last-line outcome. Never prints AVAILABLE for anything that was not verified.
unavailable() {
  finish_setup 0 "devmap: UNAVAILABLE: $1"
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
  here="$({ cd "$(dirname "${BASH_SOURCE[0]:-$0}")" 2>/dev/null && pwd; } || true)"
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
  finish_setup 1 "devmap: AVAILABLE $ver at $BIN_DIR/devmap ($1)"
}

existing_stamp() {
  if [ -f "$STAMP" ]; then
    cat "$STAMP"
  elif [ -z "${DEVMAP_STATE_DIR:-}" ] && [ -f "$LEGACY_STAMP" ]; then
    cat "$LEGACY_STAMP"
  fi
}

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
