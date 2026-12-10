#!/usr/bin/env bash
# Headless installer and self-extracting Claude Code plugin bundle for Waylode
# Collision Radar (`waylode-hook`, and optionally `waylode-mcp`).
#
# Installs `waylode-hook` into ~/.local/bin (or /usr/local/bin when run as root),
# extracts the minimal `plugins/waylode/` manifest bundle into
# ~/.local/share/waylode/plugin (or /usr/local/share/waylode/plugin as root),
# registers the plugin with `claude plugin` when the Claude CLI is available,
# and optionally runs a two-worktree `--demo` against `waylode-hook collision-guard`.
#
# Usage:
#   scripts/install-radar.sh [--with-mcp] [--demo] [--force] [--non-blocking] [--strict]
#
# Environment (all optional):
#   WAYLODE_BIN_DIR           where `waylode-hook` (and `waylode-mcp`) land
#   WAYLODE_PLUGIN_DIR        where the minimal Claude plugin bundle is staged
#   WAYLODE_STATE_DIR         build scratch directory
#   WAYLODE_SYSROOT           prefix for the root layout (tests)
#   WAYLODE_HOOK_BIN          prebuilt `waylode-hook` path to install directly
#   WAYLODE_MCP_BIN           prebuilt `waylode-mcp` path to install directly
#   WAYLODE_GIT               git repository URL for headless cargo builds
#   WAYLODE_REV               optional commit SHA for headless cargo builds
#   WAYLODE_INSTALL_TIMEOUT   seconds for cargo builds            (1800)
#   WAYLODE_CMD_TIMEOUT       seconds for plugin / demo commands  (60)
#   WAYLODE_RADAR_NONBLOCKING set to 1 to exit 0 on errors unless --strict
set -Eeuo pipefail

WITH_MCP=0
RUN_DEMO=0
FORCE=0
NON_BLOCKING="${WAYLODE_RADAR_NONBLOCKING:-0}"
STRICT=0

usage() {
  cat <<'EOF'
Usage: scripts/install-radar.sh [options]

Options:
  --with-mcp      Also install `waylode-mcp` and include `.mcp.json` in the plugin bundle.
  --demo          Run a self-cleaning two-worktree `waylode-hook collision-guard` demo.
  --force         Reinstall binaries even if already present in the target bin directory.
  --non-blocking  Exit 0 on install errors (for cloud session setup scripts).
  --strict        Exit 1 on errors (overrides --non-blocking / WAYLODE_RADAR_NONBLOCKING=1).
  -h, --help      Show this help text.
EOF
}

for arg in "$@"; do
  case "$arg" in
    --with-mcp) WITH_MCP=1 ;;
    --demo) RUN_DEMO=1 ;;
    --force) FORCE=1 ;;
    --non-blocking) NON_BLOCKING=1 ;;
    --strict) STRICT=1; NON_BLOCKING=0 ;;
    -h|--help) usage; exit 0 ;;
    *) echo "install-radar.sh: unknown argument: $arg" >&2; exit 2 ;;
  esac
done

DEMO_DIR=""
TEMP_LOGS=()

cleanup() {
  local f
  if [ -n "$DEMO_DIR" ] && [ -d "$DEMO_DIR" ]; then
    rm -rf "$DEMO_DIR" 2>/dev/null || true
  fi
  for f in "${TEMP_LOGS[@]:-}"; do
    if [ -n "$f" ] && [ -e "$f" ]; then
      rm -rf "$f" 2>/dev/null || true
    fi
  done
}
trap cleanup EXIT

fail() {
  echo "waylode-hook: UNAVAILABLE: $1"
  if [ "$NON_BLOCKING" = 1 ] && [ "$STRICT" != 1 ]; then
    exit 0
  fi
  exit 1
}

trap 'fail "unexpected failure (status $?) near line $LINENO of install-radar.sh"' ERR

INSTALL_TIMEOUT="${WAYLODE_INSTALL_TIMEOUT:-1800}"
CMD_TIMEOUT="${WAYLODE_CMD_TIMEOUT:-60}"
WAYLODE_GIT="${WAYLODE_GIT:-https://github.com/bharathvbcr/GitPulse}"
WAYLODE_REV="${WAYLODE_REV:-}"

# --- layout (matches scripts/cloud/setup.sh) --------------------------------
uid="$(id -u 2>/dev/null || echo 1)"
SYSROOT="${WAYLODE_SYSROOT:-}"
if [ "$uid" = 0 ]; then
  DEF_BIN="$SYSROOT/usr/local/bin"
  DEF_PLUGIN="$SYSROOT/usr/local/share/waylode/plugin"
  DEF_STATE="$SYSROOT/usr/local/share/waylode-radar"
else
  home="${HOME:-}"
  if [ -z "$home" ] && command -v getent >/dev/null 2>&1; then
    home="$(getent passwd "$uid" 2>/dev/null | cut -d: -f6 || true)"
  fi
  if [ -z "$home" ] && { [ -z "${WAYLODE_BIN_DIR:-}" ] || [ -z "${WAYLODE_PLUGIN_DIR:-}" ] || [ -z "${WAYLODE_STATE_DIR:-}" ]; }; then
    fail "HOME is not set and could not be looked up; set HOME or WAYLODE_BIN_DIR, WAYLODE_PLUGIN_DIR, and WAYLODE_STATE_DIR"
  fi
  DEF_BIN="$home/.local/bin"
  DEF_PLUGIN="$home/.local/share/waylode/plugin"
  DEF_STATE="$home/.local/share/waylode-radar"
fi

BIN_DIR="${WAYLODE_BIN_DIR:-$DEF_BIN}"
PLUGIN_DIR="${WAYLODE_PLUGIN_DIR:-$DEF_PLUGIN}"
STATE_DIR="${WAYLODE_STATE_DIR:-$DEF_STATE}"

# run_bounded SECONDS CMD...: kill CMD and its children when it overruns.
# Matches scripts/cloud/setup.sh bounded-timeout pattern.
run_bounded() {
  local secs="$1"; shift
  if command -v timeout >/dev/null 2>&1; then timeout "$secs" "$@"; return; fi
  if command -v gtimeout >/dev/null 2>&1; then gtimeout "$secs" "$@"; return; fi
  if ! set -m 2>/dev/null; then
    echo "install-radar: no timeout available: this step is NOT time-bounded" >&2
    "$@"; return
  fi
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

# Detect if running from inside a Waylode checkout.
REPO_ROOT=""
if [ -n "${BASH_SOURCE[0]:-}" ] && [ -f "${BASH_SOURCE[0]}" ]; then
  script_dir="$({ cd "$(dirname "${BASH_SOURCE[0]}")" 2>/dev/null && pwd; } || true)"
  if [ -n "$script_dir" ] && [ -f "$script_dir/../src-tauri/Cargo.toml" ]; then
    REPO_ROOT="$(cd "$script_dir/.." && pwd)"
  fi
fi

mkdir -p "$BIN_DIR" "$PLUGIN_DIR" "$STATE_DIR" 2>/dev/null \
  || fail "cannot create $BIN_DIR, $PLUGIN_DIR, or $STATE_DIR (not writable?)"
chmod 0755 "$STATE_DIR" 2>/dev/null || true

binary_ready() {
  local target="$1"
  [ -x "$target" ] && run_bounded "$CMD_TIMEOUT" "$target" --version >/dev/null 2>&1
}

place_bin() {
  local src="$1" name="$2"
  install -m 0755 "$src" "$BIN_DIR/$name" || fail "cannot install $name into $BIN_DIR"
}

# Resolve a binary from explicit env override, local checkout build, or PATH.
find_prebuilt_bin() {
  local name="$1" env_path="$2" candidate=""
  if [ -n "$env_path" ]; then
    if [ -x "$env_path" ]; then
      printf '%s\n' "$env_path"
      return 0
    fi
    fail "configured binary for $name is not executable: $env_path"
  fi
  if [ -n "$REPO_ROOT" ]; then
    for candidate in \
      "$REPO_ROOT/src-tauri/target/release/$name" \
      "$REPO_ROOT/src-tauri/target/debug/$name"; do
      if [ -x "$candidate" ]; then
        printf '%s\n' "$candidate"
        return 0
      fi
    done
  fi
  if candidate="$(command -v "$name" 2>/dev/null)" && [ -x "$candidate" ]; then
    if [ "$candidate" != "$BIN_DIR/$name" ]; then
      printf '%s\n' "$candidate"
      return 0
    fi
  fi
  return 1
}

build_missing_bins() {
  local bins=("$@")
  local cargo_log cargo_rc=0 bin_args=() b
  if ! command -v cargo >/dev/null 2>&1; then
    fail "cargo not found and no prebuilt ${bins[*]} binary available"
  fi
  for b in "${bins[@]}"; do
    bin_args+=(--bin "$b")
  done

  cargo_log="$(mktemp)" || fail "cannot create a temp log file"
  TEMP_LOGS+=("$cargo_log")

  if [ -n "$REPO_ROOT" ]; then
    echo "install-radar: building ${bins[*]} from local checkout ($REPO_ROOT; timeout ${INSTALL_TIMEOUT}s)" >&2
    run_bounded "$INSTALL_TIMEOUT" cargo build --release --locked \
      --manifest-path "$REPO_ROOT/src-tauri/Cargo.toml" \
      --no-default-features "${bin_args[@]}" >"$cargo_log" 2>&1 || cargo_rc=$?
    if [ "$cargo_rc" -eq 0 ]; then
      for b in "${bins[@]}"; do
        place_bin "$REPO_ROOT/src-tauri/target/release/$b" "$b"
      done
      return 0
    fi
  else
    local git_args=(--git "$WAYLODE_GIT")
    if [ -n "$WAYLODE_REV" ]; then
      git_args+=(--rev "$WAYLODE_REV")
    fi
    echo "install-radar: cargo install ${bins[*]} from $WAYLODE_GIT (timeout ${INSTALL_TIMEOUT}s)" >&2
    run_bounded "$INSTALL_TIMEOUT" cargo install "${git_args[@]}" waylode \
      --locked --no-default-features "${bin_args[@]}" \
      --root "$STATE_DIR/cargo" --force >"$cargo_log" 2>&1 || cargo_rc=$?
    if [ "$cargo_rc" -eq 0 ]; then
      for b in "${bins[@]}"; do
        place_bin "$STATE_DIR/cargo/bin/$b" "$b"
      done
      rm -rf "$STATE_DIR/cargo"
      return 0
    fi
  fi

  tail -n 40 "$cargo_log" >&2 || true
  local what tail_txt hint=""
  if [ "$cargo_rc" -eq 124 ] || [ "$cargo_rc" -eq 137 ]; then
    what="timed out after ${INSTALL_TIMEOUT}s (exit $cargo_rc)"
  else
    what="failed with exit status $cargo_rc"
  fi
  tail_txt="$(tail -n 5 "$cargo_log" | tr '\n' '|' | cut -c1-600)"
  if grep -Eqi 'could not resolve|couldn.t connect|failed to connect|unable to access|network|ssl|connection (refused|reset|timed out)' "$cargo_log"; then
    hint=" (output shows a network error: is github.com reachable?)"
  fi
  fail "cargo build of ${bins[*]} $what$hint; last output: ${tail_txt:-<none>}"
}

ensure_binaries() {
  local wanted=("waylode-hook")
  local missing=()
  local name env_val found
  if [ "$WITH_MCP" = 1 ]; then
    wanted+=("waylode-mcp")
  fi

  for name in "${wanted[@]}"; do
    if [ "$FORCE" != 1 ] && binary_ready "$BIN_DIR/$name"; then
      continue
    fi
    env_val=""
    if [ "$name" = "waylode-hook" ]; then
      env_val="${WAYLODE_HOOK_BIN:-}"
    elif [ "$name" = "waylode-mcp" ]; then
      env_val="${WAYLODE_MCP_BIN:-}"
    fi
    if found="$(find_prebuilt_bin "$name" "$env_val")"; then
      place_bin "$found" "$name"
    else
      missing+=("$name")
    fi
  done

  if [ "${#missing[@]}" -gt 0 ]; then
    build_missing_bins "${missing[@]}"
  fi

  for name in "${wanted[@]}"; do
    binary_ready "$BIN_DIR/$name" || fail "installed $name failed to run --version"
  done
}

# Self-extract the minimal Claude Code plugin bundle into $PLUGIN_DIR without
# requiring a full Git repository checkout.
extract_plugin_bundle() {
  mkdir -p \
    "$PLUGIN_DIR/.claude-plugin" \
    "$PLUGIN_DIR/plugins/waylode/.claude-plugin" \
    "$PLUGIN_DIR/plugins/waylode/hooks" \
    || fail "cannot create plugin bundle directories under $PLUGIN_DIR"

  cat >"$PLUGIN_DIR/.claude-plugin/marketplace.json" <<'EOF'
{
  "name": "waylode",
  "description": "Waylode headless collision radar plugin for Claude Code.",
  "owner": {
    "name": "Waylode Team",
    "url": "https://gitpulse.vbcr.dev"
  },
  "plugins": [
    {
      "name": "waylode",
      "source": "./plugins/waylode",
      "description": "Waylode edit-time collision radar and command gate hooks for Claude Code.",
      "category": "development",
      "author": {
        "name": "Waylode Team",
        "url": "https://gitpulse.vbcr.dev"
      },
      "homepage": "https://gitpulse.vbcr.dev",
      "license": "MIT OR Apache-2.0",
      "keywords": [
        "git",
        "worktrees",
        "collision-radar",
        "hooks"
      ]
    }
  ]
}
EOF

  cat >"$PLUGIN_DIR/plugins/waylode/.claude-plugin/plugin.json" <<'EOF'
{
  "name": "waylode",
  "displayName": "Waylode",
  "version": "0.2.0-beta.2",
  "description": "Waylode edit-time collision radar and command gate hooks for Claude Code.",
  "author": {
    "name": "Waylode Team",
    "url": "https://gitpulse.vbcr.dev"
  },
  "homepage": "https://gitpulse.vbcr.dev",
  "repository": "https://github.com/bharathvbcr/GitPulse",
  "license": "MIT OR Apache-2.0",
  "keywords": [
    "git",
    "worktrees",
    "collision-radar",
    "hooks"
  ]
}
EOF

  cat >"$PLUGIN_DIR/plugins/waylode/plugin.json" <<'EOF'
{
  "$schema": "https://agent-plugins.org/schemas/1.0.0/plugin.schema.json",
  "name": "waylode",
  "version": "0.2.0-beta.2",
  "description": "Waylode edit-time collision radar and command gate hooks for Claude Code.",
  "author": {
    "name": "Waylode Team",
    "url": "https://gitpulse.vbcr.dev"
  },
  "homepage": "https://gitpulse.vbcr.dev",
  "repository": "https://github.com/bharathvbcr/GitPulse",
  "license": "MIT OR Apache-2.0",
  "keywords": [
    "git",
    "worktrees",
    "collision-radar",
    "hooks"
  ]
}
EOF

  # Minimal PreToolUse hooks matching plugins/waylode/hooks/hooks.json:L1-L24.
  cat >"$PLUGIN_DIR/plugins/waylode/hooks/hooks.json" <<'EOF'
{
  "hooks": {
    "PreToolUse": [
      {
        "matcher": "^(Edit|MultiEdit|NotebookEdit|Write)$",
        "hooks": [
          {
            "type": "command",
            "command": "waylode-hook collision-guard",
            "timeout": 10
          }
        ]
      },
      {
        "matcher": "^Bash$",
        "hooks": [
          {
            "type": "command",
            "command": "waylode-hook command-gate",
            "timeout": 10
          }
        ]
      }
    ]
  }
}
EOF

  if [ "$WITH_MCP" = 1 ]; then
    cat >"$PLUGIN_DIR/plugins/waylode/.mcp.json" <<'EOF'
{
  "mcpServers": {
    "waylode": {
      "type": "stdio",
      "command": "waylode-mcp"
    }
  }
}
EOF
    chmod 0644 "$PLUGIN_DIR/plugins/waylode/.mcp.json" 2>/dev/null || true
  fi

  chmod 0755 \
    "$PLUGIN_DIR" \
    "$PLUGIN_DIR/.claude-plugin" \
    "$PLUGIN_DIR/plugins" \
    "$PLUGIN_DIR/plugins/waylode" \
    "$PLUGIN_DIR/plugins/waylode/.claude-plugin" \
    "$PLUGIN_DIR/plugins/waylode/hooks" 2>/dev/null || true
  chmod 0644 \
    "$PLUGIN_DIR/.claude-plugin/marketplace.json" \
    "$PLUGIN_DIR/plugins/waylode/.claude-plugin/plugin.json" \
    "$PLUGIN_DIR/plugins/waylode/plugin.json" \
    "$PLUGIN_DIR/plugins/waylode/hooks/hooks.json" 2>/dev/null || true
}

register_claude_plugin() {
  if ! command -v claude >/dev/null 2>&1; then
    echo "claude-plugin: SKIPPED (claude CLI not found on PATH)"
    echo "  remediation: install Claude Code, then run:"
    echo "    claude plugin marketplace add \"$PLUGIN_DIR\""
    echo "    claude plugin install waylode@waylode"
    return 0
  fi

  local out rc=0
  out="$(run_bounded "$CMD_TIMEOUT" claude plugin marketplace add "$PLUGIN_DIR" 2>&1)" || rc=$?
  if [ "$rc" -ne 0 ] && ! printf '%s' "$out" | grep -Eqi 'already (added|exists|registered)'; then
    echo "claude-plugin: WARN: 'claude plugin marketplace add' exited $rc: ${out:-<no output>}" >&2
  fi

  rc=0
  out="$(run_bounded "$CMD_TIMEOUT" claude plugin install waylode@waylode 2>&1)" || rc=$?
  if [ "$rc" -ne 0 ] && ! printf '%s' "$out" | grep -Eqi 'already installed|up to date'; then
    echo "claude-plugin: WARN: 'claude plugin install waylode@waylode' exited $rc: ${out:-<no output>}" >&2
    echo "claude-plugin: INCOMPLETE (run 'claude plugin marketplace add \"$PLUGIN_DIR\" && claude plugin install waylode@waylode' manually)"
    return 0
  fi

  echo "claude-plugin: REGISTERED waylode@waylode from $PLUGIN_DIR"
}

json_escape() {
  printf '%s' "$1" | sed 's/\\/\\\\/g; s/"/\\"/g'
}

run_demo() {
  if ! command -v git >/dev/null 2>&1; then
    fail "git is required to run --demo"
  fi

  DEMO_DIR="$(mktemp -d)" || fail "cannot create temporary demo directory"
  local main_repo="$DEMO_DIR/repo"
  local wt_a="$DEMO_DIR/wt-a"
  local wt_b="$DEMO_DIR/wt-b"

  mkdir -p "$main_repo/src"
  git -C "$main_repo" init -q 2>/dev/null
  git -C "$main_repo" checkout -q -b main 2>/dev/null || true

  cat >"$main_repo/src/demo.rs" <<'EOF'
pub fn greet(name: &str) -> String {
    format!("hello, {name}")
}
EOF

  git -C "$main_repo" add src/demo.rs
  git -C "$main_repo" \
    -c user.name="Waylode Demo" \
    -c user.email="demo@waylode.local" \
    -c commit.gpgsign=false \
    commit -q -m "initial demo file"

  git -C "$main_repo" worktree add -q -b demo-lane-a "$wt_a"
  git -C "$main_repo" worktree add -q -b demo-lane-b "$wt_b"

  # Stage an uncommitted edit in worktree A so worktree B collides on src/demo.rs.
  cat >"$wt_a/src/demo.rs" <<'EOF'
pub fn greet(name: &str) -> String {
    format!("welcome from lane A, {name}")
}
EOF

  local target_file="$wt_b/src/demo.rs"
  local cwd_json file_json payload hook_out hook_rc=0 status_label
  cwd_json="$(json_escape "$wt_b")"
  file_json="$(json_escape "$target_file")"

  payload="$(printf '{"hook_event_name":"PreToolUse","session_id":"waylode-demo","cwd":"%s","tool_name":"Edit","tool_input":{"file_path":"%s","old_string":"hello, {name}","new_string":"welcome from lane B, {name}"}}' \
    "$cwd_json" "$file_json")"

  hook_out="$(printf '%s' "$payload" | run_bounded "$CMD_TIMEOUT" "$BIN_DIR/waylode-hook" collision-guard 2>&1)" || hook_rc=$?

  if printf '%s' "$hook_out" | grep -qi 'Symbol check stayed at file level\|FileLevel'; then
    status_label="FileLevel (symbol check stayed at file level)"
  elif printf '%s' "$hook_out" | grep -qi 'distinct symbols\|DisjointSymbols'; then
    status_label="DisjointSymbols (same file, distinct symbols)"
  elif printf '%s' "$hook_out" | grep -qi 'SharedSymbol\|ContendedLine\|symbol'; then
    status_label="SymbolLevel (shared symbol or contended line)"
  else
    status_label="FileLevel (file-level collision warning)"
  fi

  echo "demo: staged two worktrees (demo-lane-a, demo-lane-b) and invoked waylode-hook collision-guard"
  echo "demo: collision-guard status: $status_label (exit $hook_rc)"
  if [ -n "$hook_out" ]; then
    echo "demo: warning output:"
    printf '%s\n' "$hook_out"
  else
    fail "collision-guard produced no warning output during --demo"
  fi
}

ensure_binaries
extract_plugin_bundle
register_claude_plugin

hook_ver="$(run_bounded "$CMD_TIMEOUT" "$BIN_DIR/waylode-hook" --version 2>&1 | head -n 1 || true)"
echo "waylode-hook: AVAILABLE ${hook_ver:-waylode-hook} at $BIN_DIR/waylode-hook (plugin staged at $PLUGIN_DIR)"
if [ "$WITH_MCP" = 1 ]; then
  mcp_ver="$(run_bounded "$CMD_TIMEOUT" "$BIN_DIR/waylode-mcp" --version 2>&1 | head -n 1 || true)"
  echo "waylode-mcp: AVAILABLE ${mcp_ver:-waylode-mcp} at $BIN_DIR/waylode-mcp"
fi

if [ "$RUN_DEMO" = 1 ]; then
  run_demo
fi
