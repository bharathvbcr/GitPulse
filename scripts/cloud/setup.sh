#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
# SPDX-License-Identifier: MIT OR Apache-2.0

# Install DevMap for a Claude Code cloud environment, an SSH host, or the dev
# container. Idempotent.
#
# By default, downloads the version-locked, SHA-256-verified prebuilt release
# archive for x86_64 or aarch64. Cold `cargo install --git` source compilation
# is only run when explicitly requested via `--from-source` (or
# `DEVMAP_FROM_SOURCE=1`), pinned to `DEVMAP_REV` in `.github/workflows/ci.yml`.
#
# Default exit status is 0 even when DevMap could not be installed (or anything
# else went wrong), because a setup script that exits non-zero blocks the whole
# cloud session. The outcome is the last line: "devmap: AVAILABLE ..." or
# "devmap: UNAVAILABLE: <reason>". Only --strict (or DEVMAP_SETUP_STRICT=1)
# turns UNAVAILABLE into exit 1. An argument this script does not know is one
# more UNAVAILABLE reason, not an exit of its own.
#
# The default archive is a release, not the DEVMAP_REV pin: nothing here says
# which commit a release was built from, so the outcome line and the session
# hook both say it was not checked against the pin.
#
#   scripts/cloud/setup.sh [--strict] [--from-source]
#
# Layout: as root (a cloud VM) devmap is a real 0755 copy in /usr/local/bin and
# the stamp is in /usr/local/share/waylode-devmap (falling back to legacy
# /usr/local/share/gitpulse-devmap for existing stamps), readable by the session
# user. As a normal user it is $HOME/.local/bin and
# $HOME/.local/share/waylode-devmap.
#
# Environment (all optional):
#   DEVMAP_VERSION              pinned release tag for prebuilt archive (v0.3.2)
#   DEVMAP_RELEASE_BASE         base URL for DevCouncil release archives
#   DEVMAP_FROM_SOURCE          set to 1 to build from source via cargo
#   DEVMAP_REV                  pinned commit for --from-source; wins over ci.yml
#   DEVMAP_BIN_DIR              where `devmap` lands
#   DEVMAP_STATE_DIR            stamp + build scratch
#   DEVMAP_SYSROOT              prefix for the root layout (tests)
#   DEVMAP_INSTALL_TIMEOUT      seconds for the cargo build     (1800)
#   DEVMAP_DOWNLOAD_TIMEOUT     seconds for fetching archives/ci.yml (120)
#   WAYLODE_RAW_BASE            where ci.yml is fetched from when the script is
#                               pasted without the repo (fallback: GITPULSE_RAW_BASE)
set -Eeuo pipefail

STRICT="${DEVMAP_SETUP_STRICT:-0}"
FROM_SOURCE="${DEVMAP_FROM_SOURCE:-0}"
UNKNOWN_ARGS=""
for arg in "$@"; do
  case "$arg" in
    --strict) STRICT=1 ;;
    --from-source) FROM_SOURCE=1 ;;
    *) UNKNOWN_ARGS="$UNKNOWN_ARGS $arg" ;;
  esac
done

NO_MCP="waylode-mcp (legacy gitpulse-mcp): not installed by setup.sh (use scripts/cloud/bootstrap.sh or docs/CLOUD_SESSIONS.md)"

# Last-line outcome. Never prints AVAILABLE for anything that was not verified.
unavailable() {
  echo "$NO_MCP"
  echo "devmap: UNAVAILABLE: $1"
  if [ "$STRICT" = 1 ]; then exit 1; fi
  exit 0
}
# Anything not handled below still ends in the UNAVAILABLE outcome, not a bare non-zero exit.
trap 'unavailable "unexpected failure (status $?) near line $LINENO of setup.sh"' ERR

# Only once every argument is read, so `--bogus --strict` still fails. Nothing
# is installed: what the unknown argument was meant to change is not known.
if [ -n "$UNKNOWN_ARGS" ]; then
  unavailable "unknown argument:$UNKNOWN_ARGS (setup.sh takes --strict, --from-source)"
fi

INSTALL_TIMEOUT="${DEVMAP_INSTALL_TIMEOUT:-1800}"
DOWNLOAD_TIMEOUT="${DEVMAP_DOWNLOAD_TIMEOUT:-120}"
RAW_BASE_ENV="${WAYLODE_RAW_BASE:-${GITPULSE_RAW_BASE:-}}"
RAW_BASE="${RAW_BASE_ENV:-https://raw.githubusercontent.com/bharathvbcr/GitPulse/main}"
DEVCOUNCIL_GIT="https://github.com/bharathvbcr/DevCouncil"
DEVMAP_VERSION="${DEVMAP_VERSION:-v0.3.2}"
DEVMAP_RELEASE_BASE="${DEVMAP_RELEASE_BASE:-https://github.com/bharathvbcr/DevCouncil/releases/download}"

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

place_binary() { # $1 = source file, $2 = optional target name (default: devmap)
  local target="${2:-devmap}"
  install -m 0755 "$1" "$BIN_DIR/$target" || unavailable "cannot install $target into $BIN_DIR"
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

verify_sha256() {
  local checksum_file="$1"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum -c "$checksum_file"
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 -c "$checksum_file"
  else
    return 1
  fi
}

# --- Default path: SHA-256-verified prebuilt release archive ----------------
NOT_PINNED="not checked against the repo's DEVMAP_REV pin, which --from-source builds"
if [ "$FROM_SOURCE" != "1" ]; then
  if [ -x "$BIN_DIR/devmap" ] && [ "$(existing_stamp)" = "archive $DEVMAP_VERSION" ] \
    && "$BIN_DIR/devmap" --version >/dev/null 2>&1; then
    report_ok "already installed from verified archive $DEVMAP_VERSION; $NOT_PINNED"
  fi

  mkdir -p "$BIN_DIR" "$STATE_DIR" 2>/dev/null || unavailable "cannot create $BIN_DIR or $STATE_DIR (not writable?)"
  chmod 0755 "$STATE_DIR" 2>/dev/null || true

  arch="$(uname -m)"
  case "$arch" in
    x86_64|amd64) RUST_TRIPLE="x86_64-unknown-linux-gnu" ;;
    aarch64|arm64) RUST_TRIPLE="aarch64-unknown-linux-gnu" ;;
    *) unavailable "unsupported architecture $arch (pass --from-source to build with cargo)" ;;
  esac

  if ! command -v curl >/dev/null 2>&1; then
    unavailable "curl not found for prebuilt archive download (pass --from-source to build with cargo)"
  fi
  if ! command -v sha256sum >/dev/null 2>&1 && ! command -v shasum >/dev/null 2>&1; then
    unavailable "sha256sum/shasum not found to verify archive integrity"
  fi

  archive="devmap-${RUST_TRIPLE}.tar.xz"
  tmp_dir="$(mktemp -d)" || unavailable "cannot create a temp directory"
  trap 'rm -rf "$tmp_dir"' EXIT

  dl_rc=0
  curl -fsSL --max-time "$DOWNLOAD_TIMEOUT" "${DEVMAP_RELEASE_BASE}/${DEVMAP_VERSION}/${archive}" -o "$tmp_dir/${archive}" 2>/dev/null || dl_rc=$?
  if [ "$dl_rc" -ne 0 ]; then
    unavailable "failed to download prebuilt archive ${archive} (${DEVMAP_VERSION}) (pass --from-source to build with cargo)"
  fi
  curl -fsSL --max-time "$DOWNLOAD_TIMEOUT" "${DEVMAP_RELEASE_BASE}/${DEVMAP_VERSION}/${archive}.sha256" -o "$tmp_dir/${archive}.sha256" 2>/dev/null || dl_rc=$?
  if [ "$dl_rc" -ne 0 ]; then
    unavailable "failed to download checksum ${archive}.sha256 (${DEVMAP_VERSION})"
  fi

  if ! (cd "$tmp_dir" && verify_sha256 "${archive}.sha256" >/dev/null 2>&1); then
    unavailable "SHA-256 verification failed for ${archive} (${DEVMAP_VERSION})"
  fi

  mkdir -p "$tmp_dir/extract"
  if ! tar -xJf "$tmp_dir/${archive}" -C "$tmp_dir/extract" --strip-components=1 2>/dev/null; then
    unavailable "failed to extract ${archive}"
  fi
  if [ ! -f "$tmp_dir/extract/devmap" ]; then
    unavailable "prebuilt archive ${archive} did not contain devmap"
  fi
  for bin in devmap dcstore dcverify dcgrep; do
    if [ -f "$tmp_dir/extract/$bin" ]; then
      place_binary "$tmp_dir/extract/$bin" "$bin"
    fi
  done
  write_stamp "archive $DEVMAP_VERSION"
  report_ok "installed from SHA-256-verified archive $DEVMAP_VERSION; $NOT_PINNED"
fi

# --- Explicit --from-source fallback: pinned cargo install ------------------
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
