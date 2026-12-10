#!/usr/bin/env bash
# Install DevMap (and standalone Waylode CLI binaries when a pinned release
# exists) for a Claude Code cloud environment, an SSH host, or the dev
# container. Idempotent. One owner of the source pin: DEVMAP_REV in
# .github/workflows/ci.yml (read from there, never copied into this file).
#
# When WAYLODE_CLI_RELEASE_TAG and WAYLODE_CLI_RELEASE_SHA256 are pinned, this
# script downloads and SHA-256 verifies the standalone `waylode-cli-<target>.tar.gz`
# archive from GitPulse Releases (installing `waylode-mcp`, `waylode-hook`, and
# `devmap` together with zero Rust compilation). Until a release is pinned, it
# falls back to compiling `devmap-cli` at `DEVMAP_REV` from source;
# docs/CLOUD_SESSIONS.md describes building headless `waylode-mcp` from source.
#
# Default exit status is 0 even when DevMap could not be installed (or anything
# else went wrong), because a setup script that exits non-zero blocks the whole
# cloud session. The outcome is the last line: "devmap: AVAILABLE ..." or
# "devmap: UNAVAILABLE: <reason>". Only --strict (or DEVMAP_SETUP_STRICT=1)
# turns UNAVAILABLE into exit 1.
#
#   scripts/cloud/setup.sh [--strict]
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
#   WAYLODE_CLI_RELEASE_TAG     pinned GitPulse release tag for standalone CLI
#                               archive download (requires WAYLODE_CLI_RELEASE_SHA256)
#   WAYLODE_CLI_RELEASE_SHA256  expected 64-hex SHA-256 of waylode-cli-<target>.tar.gz
#   WAYLODE_RELEASE_BASE        release download base URL override (default:
#                               https://github.com/bharathvbcr/GitPulse/releases/download)
set -Eeuo pipefail

STRICT="${DEVMAP_SETUP_STRICT:-0}"
for arg in "$@"; do
  case "$arg" in
    --strict) STRICT=1 ;;
    *) echo "setup.sh: unknown argument: $arg" >&2; exit 2 ;;
  esac
done

NO_MCP="waylode-mcp (legacy gitpulse-mcp): no published Linux build; not installed by this script (a headless build from source is in docs/CLOUD_SESSIONS.md)"

# Last-line outcome. Never prints AVAILABLE for anything that was not verified.
unavailable() {
  echo "$NO_MCP"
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
RELEASE_BASE="${WAYLODE_RELEASE_BASE:-https://github.com/bharathvbcr/GitPulse/releases/download}"
DEVCOUNCIL_GIT="https://github.com/bharathvbcr/DevCouncil"
CLI_RELEASE_TAG="${WAYLODE_CLI_RELEASE_TAG:-}"
CLI_RELEASE_SHA256="${WAYLODE_CLI_RELEASE_SHA256:-}"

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
  echo "$NO_MCP"
  echo "devmap: AVAILABLE $ver at $BIN_DIR/devmap ($1)"
  exit 0
}

existing_stamp() {
  if [ -f "$STAMP" ]; then
    cat "$STAMP"
  elif [ -z "${DEVMAP_STATE_DIR:-}" ] && [ -f "$LEGACY_STAMP" ]; then
    cat "$LEGACY_STAMP"
  fi
}

detect_cli_target() {
  local os arch
  os="$(uname -s 2>/dev/null || true)"
  arch="$(uname -m 2>/dev/null || true)"
  case "$os:$arch" in
    Linux:x86_64|Linux:amd64) echo "x86_64-unknown-linux-gnu" ;;
    Linux:aarch64|Linux:arm64) echo "aarch64-unknown-linux-gnu" ;;
    Darwin:arm64|Darwin:aarch64) echo "aarch64-apple-darwin" ;;
    Darwin:x86_64) echo "x86_64-apple-darwin" ;;
    *) return 1 ;;
  esac
}

sha256_file() { # $1 = file
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1}'
  else
    return 1
  fi
}

report_cli_ok() { # $1 = how
  local devmap_ver mcp_ver
  devmap_ver="$("$BIN_DIR/devmap" --version 2>&1 | head -n 1 || true)"
  [ -n "$devmap_ver" ] || unavailable "installed devmap binary failed to run --version"
  mcp_ver="$("$BIN_DIR/waylode-mcp" --version 2>&1 | head -n 1 || true)"
  [ -n "$mcp_ver" ] || unavailable "installed waylode-mcp binary failed to run --version"
  echo "waylode-mcp: AVAILABLE $mcp_ver at $BIN_DIR/waylode-mcp ($1)"
  echo "devmap: AVAILABLE $devmap_ver at $BIN_DIR/devmap ($1)"
  exit 0
}

# 0. Pinned standalone GitPulse CLI release archive (`waylode-cli-<target>.tar.gz`).
if [ -n "$CLI_RELEASE_TAG" ]; then
  if [ "${#CLI_RELEASE_SHA256}" -ne 64 ] || [ -n "${CLI_RELEASE_SHA256//[0-9a-f]/}" ]; then
    unavailable "WAYLODE_CLI_RELEASE_TAG is set ($CLI_RELEASE_TAG) without a valid 64-character lowercase hex WAYLODE_CLI_RELEASE_SHA256"
  fi
  CLI_TARGET="$(detect_cli_target || true)"
  if [ -z "$CLI_TARGET" ]; then
    unavailable "no standalone CLI archive target for $(uname -s 2>/dev/null || echo unknown)/$(uname -m 2>/dev/null || echo unknown)"
  fi
  if [ -x "$BIN_DIR/devmap" ] && [ -x "$BIN_DIR/waylode-mcp" ] && [ -x "$BIN_DIR/waylode-hook" ] \
    && [ "$(existing_stamp)" = "release $CLI_RELEASE_TAG $CLI_RELEASE_SHA256" ] \
    && "$BIN_DIR/devmap" --version >/dev/null 2>&1 \
    && "$BIN_DIR/waylode-mcp" --version >/dev/null 2>&1; then
    report_cli_ok "already installed from standalone CLI release $CLI_RELEASE_TAG"
  fi
  mkdir -p "$BIN_DIR" "$STATE_DIR" 2>/dev/null || unavailable "cannot create $BIN_DIR or $STATE_DIR (not writable?)"
  chmod 0755 "$STATE_DIR" 2>/dev/null || true
  if ! command -v curl >/dev/null 2>&1; then
    unavailable "curl not found (needed to download standalone CLI release $CLI_RELEASE_TAG)"
  fi
  cli_tmp="$(mktemp -d)" || unavailable "cannot create temp directory"
  cli_asset="waylode-cli-${CLI_TARGET}.tar.gz"
  cli_url="${RELEASE_BASE%/}/${CLI_RELEASE_TAG}/${cli_asset}"
  cli_archive="$cli_tmp/$cli_asset"
  cli_stage="$cli_tmp/unpacked"
  mkdir -p "$cli_stage"
  echo "setup: downloading $cli_asset ($CLI_RELEASE_TAG)" >&2
  if ! run_bounded "$DOWNLOAD_TIMEOUT" curl -fsSL --proto '=https' --proto-redir '=https' --max-time "$DOWNLOAD_TIMEOUT" -o "$cli_archive" "$cli_url"; then
    rm -rf "$cli_tmp"
    unavailable "failed to download standalone CLI archive $cli_asset from $CLI_RELEASE_TAG"
  fi
  actual_sha="$(sha256_file "$cli_archive" || true)"
  if [ -z "$actual_sha" ]; then
    rm -rf "$cli_tmp"
    unavailable "neither sha256sum nor shasum is available to verify $cli_asset"
  fi
  if [ "$actual_sha" != "$CLI_RELEASE_SHA256" ]; then
    rm -rf "$cli_tmp"
    unavailable "SHA-256 mismatch for $cli_asset (expected $CLI_RELEASE_SHA256, got $actual_sha)"
  fi
  if ! tar -xzf "$cli_archive" -C "$cli_stage"; then
    rm -rf "$cli_tmp"
    unavailable "failed to extract $cli_asset"
  fi
  for bin in devmap waylode-mcp waylode-hook; do
    if [ ! -f "$cli_stage/$bin" ]; then
      rm -rf "$cli_tmp"
      unavailable "standalone CLI archive $cli_asset is missing $bin"
    fi
  done
  for bin in devmap waylode-mcp waylode-hook; do
    install -m 0755 "$cli_stage/$bin" "$BIN_DIR/$bin" || { rm -rf "$cli_tmp"; unavailable "cannot install $bin into $BIN_DIR"; }
  done
  rm -rf "$cli_tmp"
  write_stamp "release $CLI_RELEASE_TAG $CLI_RELEASE_SHA256"
  report_cli_ok "standalone CLI release $CLI_RELEASE_TAG"
fi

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
