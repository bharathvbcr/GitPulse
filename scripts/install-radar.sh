#!/usr/bin/env bash
# Thin wrapper that ensures `waylode-mcp` and `waylode-hook` are installed and
# delegates cross-agent plugin registration to `waylode-hook plugin install`.
#
# All canonical Agent Plugins 1.0 manifests live in `plugins/waylode/` and are
# embedded directly into `waylode-hook`, so this script keeps zero duplicated
# JSON hook or MCP manifests.
#
# Usage:
#   scripts/install-radar.sh [--skip-build] [waylode-hook plugin install flags...]
#
# Examples:
#   scripts/install-radar.sh --all-agents
#   scripts/install-radar.sh --all-agents --dry-run
#   scripts/install-radar.sh --agents claude --all-claude-profiles
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
LOCAL_BIN="${WAYLODE_BIN_DIR:-${HOME}/.local/bin}"

SKIP_BUILD=0
PASS_ARGS=()
for arg in "$@"; do
  case "$arg" in
    --skip-build) SKIP_BUILD=1 ;;
    *) PASS_ARGS+=("$arg") ;;
  esac
done

if [ "${#PASS_ARGS[@]}" -eq 0 ]; then
  PASS_ARGS=("--all-agents")
fi

find_hook_bin() {
  if [ -n "${WAYLODE_HOOK_PATH:-}" ] && [ -x "${WAYLODE_HOOK_PATH}" ]; then
    printf '%s\n' "${WAYLODE_HOOK_PATH}"
    return 0
  fi
  if [ -x "${LOCAL_BIN}/waylode-hook" ]; then
    printf '%s\n' "${LOCAL_BIN}/waylode-hook"
    return 0
  fi
  if command -v waylode-hook >/dev/null 2>&1; then
    command -v waylode-hook
    return 0
  fi
  for candidate in \
    "${REPO_ROOT}/src-tauri/target/release/waylode-hook" \
    "${REPO_ROOT}/src-tauri/target/debug/waylode-hook"; do
    if [ -x "$candidate" ]; then
      printf '%s\n' "$candidate"
      return 0
    fi
  done
  return 1
}

HOOK_BIN="$(find_hook_bin || true)"

if [ -z "$HOOK_BIN" ] && [ "$SKIP_BUILD" -eq 0 ]; then
  if ! command -v cargo >/dev/null 2>&1; then
    echo "install-radar.sh: waylode-hook not found and cargo is unavailable." >&2
    exit 1
  fi
  echo "Building headless waylode-mcp and waylode-hook from ${REPO_ROOT}/src-tauri..." >&2
  cargo build \
    --manifest-path "${REPO_ROOT}/src-tauri/Cargo.toml" \
    --locked \
    --release \
    --no-default-features \
    --bin waylode-mcp \
    --bin waylode-hook
  HOOK_BIN="${REPO_ROOT}/src-tauri/target/release/waylode-hook"
  export WAYLODE_MCP_PATH="${REPO_ROOT}/src-tauri/target/release/waylode-mcp"
  export WAYLODE_HOOK_PATH="${HOOK_BIN}"
fi

if [ -z "$HOOK_BIN" ] || [ ! -x "$HOOK_BIN" ]; then
  echo "install-radar.sh: could not locate executable waylode-hook binary." >&2
  exit 1
fi

exec "$HOOK_BIN" plugin install "${PASS_ARGS[@]}"
