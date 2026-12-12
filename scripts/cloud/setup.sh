#!/usr/bin/env bash
# Install DevMap and (when configured) the headless Waylode Linux bundle
# (`waylode-hook`, `waylode-mcp`, `wayloded`, `waylode-ptyd`) for a Claude Code
# cloud environment, an SSH host, or the dev container. Idempotent.
#
# One owner of the source fallback pin: DEVMAP_REV in .github/workflows/ci.yml
# (read from there, never copied into this file).
#
# Default exit status is 0 even when DevMap could not be installed (or anything
# else went wrong), because a setup script that exits non-zero blocks the whole
# cloud session. The outcome is the last line: "devmap: AVAILABLE ..." or
# "devmap: UNAVAILABLE: <reason>". Only --strict (or DEVMAP_SETUP_STRICT=1)
# turns UNAVAILABLE into exit 1.
#
#   scripts/cloud/setup.sh [--strict]
#
# Layout: as root (a cloud VM) binaries are real 0755 copies in /usr/local/bin
# and the stamp is in /usr/local/share/waylode-devmap (falling back to legacy
# /usr/local/share/gitpulse-devmap for existing stamps), readable by the session
# user. As a normal user it is $HOME/.local/bin and
# $HOME/.local/share/waylode-devmap.
#
# Environment (all optional):
#   DEVMAP_RELEASE_TAG          pinned prebuilt DevMap release tag (e.g. v0.3.0)
#   DEVMAP_RELEASE_SHA256       pinned 64-hex SHA-256 of the DevMap archive
#   DEVMAP_RELEASE_URL          override HTTPS download URL for DevMap archive
#   DEVMAP_REV                  pinned source commit; wins over ci.yml
#   WAYLODE_HEADLESS_VERSION    pinned Waylode headless bundle version (e.g. 0.2.6)
#   WAYLODE_HEADLESS_SHA256     pinned 64-hex SHA-256 of the headless .tar.gz
#   WAYLODE_HEADLESS_URL        override HTTPS download URL for headless .tar.gz
#   WAYLODE_ARCH                override detected arch (x86_64 or aarch64)
#   DEVMAP_BIN_DIR              where binaries land
#   DEVMAP_STATE_DIR            stamp + build scratch
#   DEVMAP_SYSROOT              prefix for the root layout (tests)
#   DEVMAP_INSTALL_TIMEOUT      seconds for the cargo build     (1800)
#   DEVMAP_DOWNLOAD_TIMEOUT     seconds for HTTPS downloads     (120)
#   WAYLODE_RAW_BASE            where ci.yml is fetched from when the script is
#                               pasted without the repo (fallback: GITPULSE_RAW_BASE)
set -Eeuo pipefail

STRICT="${DEVMAP_SETUP_STRICT:-0}"
for arg in "$@"; do
  case "$arg" in
    --strict) STRICT=1 ;;
    *) echo "setup.sh: unknown argument: $arg" >&2; exit 2 ;;
  esac
done

MCP_STATUS=""

# Last-line outcome. Never prints AVAILABLE for anything that was not verified.
unavailable() {
  if [ -n "$MCP_STATUS" ]; then echo "$MCP_STATUS"; fi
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
DEVCOUNCIL_RELEASE_BASE="https://github.com/bharathvbcr/DevCouncil/releases/download"
WAYLODE_RELEASE_BASE="https://github.com/bharathvbcr/GitPulse/releases/download"

# --- architecture -----------------------------------------------------------
detect_arch() {
  local raw="${WAYLODE_ARCH:-$(uname -m 2>/dev/null || echo unknown)}"
  case "$raw" in
    x86_64|amd64) echo "x86_64" ;;
    aarch64|arm64) echo "aarch64" ;;
    *) echo "unsupported" ;;
  esac
}
ARCH="$(detect_arch)"

is_sha256() {
  [ "${#1}" -eq 64 ] && [ -z "${1//[0-9a-fA-F]/}" ]
}

verify_sha256() { # $1 = file, $2 = expected hex
  local file="$1" expected got=""
  expected="$(printf '%s' "$2" | tr '[:upper:]' '[:lower:]')"
  if command -v sha256sum >/dev/null 2>&1; then
    got="$(sha256sum "$file" | awk '{print $1}' | tr '[:upper:]' '[:lower:]')"
  elif command -v shasum >/dev/null 2>&1; then
    got="$(shasum -a 256 "$file" | awk '{print $1}' | tr '[:upper:]' '[:lower:]')"
  else
    echo "setup: ERROR: neither sha256sum nor shasum is available to verify $file" >&2
    return 2
  fi
  if [ "$got" != "$expected" ]; then
    echo "setup: ERROR: SHA-256 mismatch for $file (expected $expected, got ${got:-<empty>})" >&2
    return 1
  fi
  return 0
}

download_https() { # $1 = url, $2 = dest
  local url="$1" dest="$2"
  case "$url" in
    https://*) ;;
    *) echo "setup: ERROR: refusing non-HTTPS download URL: $url" >&2; return 1 ;;
  esac
  command -v curl >/dev/null 2>&1 || { echo "setup: ERROR: curl not found" >&2; return 1; }
  curl -fsSL --proto '=https' --proto-redir '=https' --max-time "$DOWNLOAD_TIMEOUT" -o "$dest" "$url"
}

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
HEADLESS_STAMP="$STATE_DIR/waylode-headless.stamp"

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
    REV="$(curl -fsSL --proto '=https' --proto-redir '=https' --max-time "$DOWNLOAD_TIMEOUT" "$RAW_BASE/.github/workflows/ci.yml" 2>/dev/null \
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
  local out ver
  out="$(run_bounded 10 "$BIN_DIR/devmap" --version 2>&1)" || unavailable "installed binary failed to run --version"
  ver="$(printf '%s\n' "$out" | head -n 1)"
  [ -n "$ver" ] || unavailable "installed binary failed to run --version"
  if [ -n "$MCP_STATUS" ]; then echo "$MCP_STATUS"; fi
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

# --- optional Waylode headless Linux bundle ---------------------------------
install_waylode_headless() {
  local ver="${WAYLODE_HEADLESS_VERSION:-}"
  local sha="${WAYLODE_HEADLESS_SHA256:-}"
  local url="${WAYLODE_HEADLESS_URL:-}"
  if [ -z "$ver" ] && [ -z "$sha" ] && [ -z "$url" ]; then
    if [ -x "$BIN_DIR/waylode-mcp" ]; then
      MCP_STATUS="waylode-headless: AVAILABLE at $BIN_DIR/waylode-mcp"
    else
      MCP_STATUS="waylode-headless: not configured (set WAYLODE_HEADLESS_VERSION and WAYLODE_HEADLESS_SHA256 to install the prebuilt Linux headless bundle, or see docs/CLOUD_SESSIONS.md)"
    fi
    return 0
  fi
  if [ -z "$ver" ] || ! is_sha256 "$sha"; then
    MCP_STATUS="waylode-headless: UNAVAILABLE: WAYLODE_HEADLESS_VERSION and a 64-hex WAYLODE_HEADLESS_SHA256 are both required"
    return 0
  fi
  if [ "$ARCH" = "unsupported" ]; then
    MCP_STATUS="waylode-headless: UNAVAILABLE: unsupported architecture $(uname -m 2>/dev/null || echo unknown)"
    return 0
  fi
  local sha_lc expected_stamp
  sha_lc="$(printf '%s' "$sha" | tr '[:upper:]' '[:lower:]')"
  expected_stamp="release $ver $sha_lc"
  if [ -f "$HEADLESS_STAMP" ] && [ "$(cat "$HEADLESS_STAMP")" = "$expected_stamp" ] \
    && [ -x "$BIN_DIR/waylode-hook" ] && [ -x "$BIN_DIR/waylode-mcp" ] \
    && [ -x "$BIN_DIR/wayloded" ] && [ -x "$BIN_DIR/waylode-ptyd" ]; then
    MCP_STATUS="waylode-headless: AVAILABLE $ver at $BIN_DIR (already installed at pinned release)"
    return 0
  fi
  mkdir -p "$BIN_DIR" "$STATE_DIR" 2>/dev/null || { MCP_STATUS="waylode-headless: UNAVAILABLE: cannot create $BIN_DIR or $STATE_DIR"; return 0; }
  [ -n "$url" ] || url="$WAYLODE_RELEASE_BASE/v${ver}/Waylode_${ver}_linux_${ARCH}_headless.tar.gz"
  local tmp_dir archive
  tmp_dir="$(mktemp -d)" || { MCP_STATUS="waylode-headless: UNAVAILABLE: cannot create temp dir"; return 0; }
  archive="$tmp_dir/waylode-headless.tar.gz"
  if ! download_https "$url" "$archive"; then
    rm -rf "$tmp_dir"
    MCP_STATUS="waylode-headless: UNAVAILABLE: failed to download $url"
    return 0
  fi
  if ! verify_sha256 "$archive" "$sha_lc"; then
    rm -rf "$tmp_dir"
    MCP_STATUS="waylode-headless: UNAVAILABLE: SHA-256 verification failed for $ver (archive discarded)"
    return 0
  fi
  mkdir -p "$tmp_dir/extract"
  if ! tar -xzf "$archive" -C "$tmp_dir/extract"; then
    rm -rf "$tmp_dir"
    MCP_STATUS="waylode-headless: UNAVAILABLE: failed to extract headless archive"
    return 0
  fi
  local bin
  for bin in waylode-hook waylode-mcp wayloded waylode-ptyd; do
    if [ ! -f "$tmp_dir/extract/$bin" ]; then
      rm -rf "$tmp_dir"
      MCP_STATUS="waylode-headless: UNAVAILABLE: archive missing $bin"
      return 0
    fi
  done
  rm -f "$HEADLESS_STAMP"
  for bin in waylode-hook waylode-mcp wayloded waylode-ptyd; do
    install -m 0755 "$tmp_dir/extract/$bin" "$BIN_DIR/$bin" || { rm -rf "$tmp_dir"; MCP_STATUS="waylode-headless: UNAVAILABLE: cannot install $bin into $BIN_DIR"; return 0; }
  done
  rm -rf "$tmp_dir"
  printf '%s\n' "$expected_stamp" > "$HEADLESS_STAMP" 2>/dev/null || true
  chmod 0644 "$HEADLESS_STAMP" 2>/dev/null || true
  MCP_STATUS="waylode-headless: AVAILABLE $ver at $BIN_DIR (installed from verified prebuilt release)"
}

install_waylode_headless

# --- DevMap: 1. pinned prebuilt release (when configured) -------------------
DEVMAP_REL_TAG="${DEVMAP_RELEASE_TAG:-}"
DEVMAP_REL_SHA="${DEVMAP_RELEASE_SHA256:-}"
DEVMAP_REL_URL="${DEVMAP_RELEASE_URL:-}"
if [ -n "$DEVMAP_REL_TAG" ] || [ -n "$DEVMAP_REL_SHA" ] || [ -n "$DEVMAP_REL_URL" ]; then
  if [ -z "$DEVMAP_REL_TAG" ] || ! is_sha256 "$DEVMAP_REL_SHA"; then
    unavailable "DEVMAP_RELEASE_TAG and a 64-hex DEVMAP_RELEASE_SHA256 are both required for prebuilt devmap"
  fi
  DEVMAP_REL_SHA_LC="$(printf '%s' "$DEVMAP_REL_SHA" | tr '[:upper:]' '[:lower:]')"
  DEVMAP_REL_STAMP="release $DEVMAP_REL_TAG $DEVMAP_REL_SHA_LC"
  if [ -x "$BIN_DIR/devmap" ] && [ "$(existing_stamp)" = "$DEVMAP_REL_STAMP" ] \
    && "$BIN_DIR/devmap" --version >/dev/null 2>&1; then
    report_ok "already installed at pinned release $DEVMAP_REL_TAG"
  fi
  if [ "$ARCH" != "unsupported" ]; then
    mkdir -p "$BIN_DIR" "$STATE_DIR" 2>/dev/null || unavailable "cannot create $BIN_DIR or $STATE_DIR (not writable?)"
    chmod 0755 "$STATE_DIR" 2>/dev/null || true
    [ -n "$DEVMAP_REL_URL" ] || DEVMAP_REL_URL="$DEVCOUNCIL_RELEASE_BASE/${DEVMAP_REL_TAG}/devmap-cli-${ARCH}-unknown-linux-gnu.tar.xz"
    dm_tmp="$(mktemp -d)" || unavailable "cannot create a temp dir"
    dm_archive="$dm_tmp/$(basename "$DEVMAP_REL_URL")"
    if download_https "$DEVMAP_REL_URL" "$dm_archive"; then
      if ! verify_sha256 "$dm_archive" "$DEVMAP_REL_SHA_LC"; then
        rm -rf "$dm_tmp"
        unavailable "prebuilt devmap $DEVMAP_REL_TAG checksum mismatch (archive discarded)"
      fi
      mkdir -p "$dm_tmp/extract"
      extract_ok=0
      case "$dm_archive" in
        *.tar.xz|*.txz) tar -xJf "$dm_archive" -C "$dm_tmp/extract" && extract_ok=1 ;;
        *.tar.gz|*.tgz) tar -xzf "$dm_archive" -C "$dm_tmp/extract" && extract_ok=1 ;;
        *) cp "$dm_archive" "$dm_tmp/extract/devmap" && extract_ok=1 ;;
      esac
      if [ "$extract_ok" = 1 ]; then
        dm_bin="$(find "$dm_tmp/extract" -type f -name devmap | head -n 1 || true)"
        if [ -n "$dm_bin" ]; then
          dm_stage="$BIN_DIR/.devmap.prebuilt.$$"
          if install -m 0755 "$dm_bin" "$dm_stage" && run_bounded 10 "$dm_stage" --version >/dev/null 2>&1; then
            mv -f "$dm_stage" "$BIN_DIR/devmap"
            rm -rf "$dm_tmp"
            write_stamp "$DEVMAP_REL_STAMP"
            report_ok "installed from verified prebuilt release $DEVMAP_REL_TAG"
          fi
          rm -f "$dm_stage"
        fi
      fi
      rm -rf "$dm_tmp"
      echo "setup: WARNING: prebuilt devmap archive did not contain a runnable binary; falling back to cargo install" >&2
    else
      rm -rf "$dm_tmp"
      echo "setup: WARNING: prebuilt devmap download failed; falling back to cargo install" >&2
    fi
  else
    echo "setup: WARNING: no prebuilt devmap for arch $(uname -m 2>/dev/null || echo unknown); falling back to cargo install" >&2
  fi
fi

resolve_rev
REV_OK=0
if [ "${#REV}" -eq 40 ] && [ -z "${REV//[0-9a-f]/}" ]; then REV_OK=1; fi
PIN_NOTE="pin ${REV:0:12} from ${PIN_SRC:-none}"

# 2. Already installed at the pinned rev.
if [ "$REV_OK" = 1 ] && [ -x "$BIN_DIR/devmap" ] && [ "$(existing_stamp)" = "source $REV" ] \
  && "$BIN_DIR/devmap" --version >/dev/null 2>&1; then
  report_ok "already installed at pinned rev ${REV:0:12}; $PIN_NOTE"
fi

mkdir -p "$BIN_DIR" "$STATE_DIR" 2>/dev/null || unavailable "cannot create $BIN_DIR or $STATE_DIR (not writable?)"
chmod 0755 "$STATE_DIR" 2>/dev/null || true
reason=""

# 3. Pinned source build fallback.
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
