#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
# SPDX-License-Identifier: MIT OR Apache-2.0

# Claude Code SessionStart hook for cloud / remote sessions. Never downloads or
# installs anything (scripts/cloud/setup.sh does that, before the session).
# Silent unless CLAUDE_CODE_REMOTE=true or WAYLODE_SESSION_BOOTSTRAP=1
# (legacy GITPULSE_SESSION_BOOTSTRAP=1 fallback). Always exits 0.
# Output: SessionStart JSON with hookSpecificOutput.additionalContext (plain
# stdout is also added as context, used when jq is missing).
set -uo pipefail

# Cloud sessions set CLAUDE_CODE_REMOTE=true. SSH hosts opt in explicitly with
# WAYLODE_SESSION_BOOTSTRAP=1 (legacy GITPULSE_SESSION_BOOTSTRAP=1 fallback;
# deliberately not keyed off SSH_CONNECTION).
BOOTSTRAP_OPT_IN="${WAYLODE_SESSION_BOOTSTRAP:-${GITPULSE_SESSION_BOOTSTRAP:-}}"
[ "${CLAUDE_CODE_REMOTE:-}" = "true" ] || [ "$BOOTSTRAP_OPT_IN" = "1" ] || exit 0

emit() {
  local msg="${1:0:6000}"
  if command -v jq >/dev/null 2>&1; then
    jq -cn --arg c "$msg" '{hookSpecificOutput:{hookEventName:"SessionStart",additionalContext:$c}}'
  else
    printf '%s\n' "$msg"
  fi
  exit 0
}

# bound SECONDS CMD...: prefers timeout(1); otherwise its own process group
# (job control), killed whole on overrun. Sets UNBOUNDED=1 if neither works.
# The fallback looks every tenth of a second, so a quick command returns as
# soon as it ends, and an overrun gets up to a second after SIGTERM before
# the group is killed.
UNBOUNDED=0
bound() {
  local secs="$1"; shift
  if command -v timeout >/dev/null 2>&1; then timeout "$secs" "$@"; return; fi
  if command -v gtimeout >/dev/null 2>&1; then gtimeout "$secs" "$@"; return; fi
  if ! set -m 2>/dev/null; then UNBOUNDED=1; "$@"; return; fi
  "$@" &
  local pid=$! ticks=0 limit=$((secs * 10)) grace=0 rc=0
  set +m
  while kill -0 "$pid" 2>/dev/null; do
    if [ "$ticks" -ge "$limit" ]; then
      kill -TERM -- "-$pid" 2>/dev/null || kill -TERM "$pid" 2>/dev/null
      while kill -0 "$pid" 2>/dev/null && [ "$grace" -lt 10 ]; do
        sleep 0.1; grace=$((grace + 1))
      done
      kill -KILL -- "-$pid" 2>/dev/null
      wait "$pid" 2>/dev/null
      return 124
    fi
    sleep 0.1; ticks=$((ticks + 1))
  done
  wait "$pid" || rc=$?
  return "$rc"
}

SYSROOT="${DEVMAP_SYSROOT:-}"
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"

# Where setup.sh may have put devmap, each with its stamp directory
# (checking waylode-devmap first, then legacy gitpulse-devmap fallback).
BINS=(); STATES=()
if [ -n "${DEVMAP_BIN_DIR:-}" ] || [ -n "${DEVMAP_STATE_DIR:-}" ]; then
  BINS+=("${DEVMAP_BIN_DIR:-${HOME:-}/.local/bin}")
  STATES+=("${DEVMAP_STATE_DIR:-${HOME:-}/.local/share/waylode-devmap}")
fi
if [ -n "${HOME:-}" ]; then
  BINS+=("$HOME/.local/bin"); STATES+=("$HOME/.local/share/waylode-devmap")
  BINS+=("$HOME/.local/bin"); STATES+=("$HOME/.local/share/gitpulse-devmap")
fi
BINS+=("$SYSROOT/usr/local/bin"); STATES+=("$SYSROOT/usr/local/share/waylode-devmap")
BINS+=("$SYSROOT/usr/local/bin"); STATES+=("$SYSROOT/usr/local/share/gitpulse-devmap")
for b in "${BINS[@]}"; do
  case ":$PATH:" in
    *":$b:"*) ;;
    *) PATH="$PATH:$b" ;;
  esac
done

# What waylode-mcp is on this host, from what is on PATH and what one bounded
# read-only probe of this repository really did. The hook never runs `trust`
# (a grant is a person's step and must never be repository-controlled), never
# says the repository is trusted, and never lets a probe that could not run
# read as available. Nothing here names the flag that skips the trust prompt.
PROBE_TIMEOUT="${WAYLODE_MCP_PROBE_TIMEOUT:-20}"
mcp="$(command -v waylode-mcp 2>/dev/null || true)"; mcp_legacy=""
if [ -z "$mcp" ]; then mcp="$(command -v gitpulse-mcp 2>/dev/null || true)"; mcp_legacy=" (legacy gitpulse-mcp)"; fi
if [ -z "$mcp" ]; then
  NOTE="waylode-mcp (legacy gitpulse-mcp) is not installed on this host, and no Linux build is published, so the waylode_* tools are unavailable; docs/CLOUD_SESSIONS.md describes a headless build from source."
else
  mcp_ver="$(bound 10 "$mcp" --version 2>&1 | head -n 1)"
  [ -n "$mcp_ver" ] || mcp_ver="$(basename "$mcp") (version unknown)"
  mcp_label="$mcp_ver$mcp_legacy"
  probe_out="$(bound "$PROBE_TIMEOUT" "$mcp" call waylode_status "repo_path=$root" --compact --timeout-ms 15000 2>&1)"
  probe_rc=$?
  if [ "$probe_rc" -eq 124 ] || [ "$probe_rc" -eq 137 ]; then
    NOTE="$mcp_label did not answer a read-only probe within ${PROBE_TIMEOUT}s: treat the waylode_* tools as UNAVAILABLE and say so."
  elif [ "$probe_rc" -ne 0 ] && printf '%s' "$probe_out" | grep -Eq 'REPOSITORY_TRUST_REQUIRED|untrusted_repository'; then
    NOTE="$mcp_label refuses this repository (REPOSITORY_TRUST_REQUIRED), so the waylode_* tools that need trust will not answer. Trusting it is the person's step, in their own terminal on this host: \`waylode-mcp trust <path>\`. You must never run \`waylode-mcp trust\` yourself; ask the person, and do not retry."
  elif [ "$probe_rc" -eq 4 ]; then
    NOTE="$mcp_label did not answer a read-only probe within its own 15s deadline: treat the waylode_* tools as UNAVAILABLE and say so."
  elif { [ "$probe_rc" -eq 0 ] || [ "$probe_rc" -eq 3 ]; } && [ -n "$probe_out" ]; then
    # Exit 3 is the CLI's "answered, and said part of the answer is incomplete":
    # the real binary exits 3 on waylode_status whenever one facet (the code
    # graph, say) is not built yet, so a server that works must not read as down.
    partial=""
    [ "$probe_rc" -eq 3 ] && partial=" (exit 3: it reported part of its answer as incomplete, as it does when a facet such as the code graph is not built yet)"
    NOTE="$mcp_label answered a read-only probe (waylode_status) for $root$partial. That is not a claim the repository is trusted: a repository whose own Git setup runs nothing answers reads without approval, and anything that runs code or writes still needs the person's trust (never run \`waylode-mcp trust\` yourself)."
  else
    probe_tail="$(printf '%s' "$probe_out" | tail -n 3 | tr '\n' '|' | cut -c1-300)"
    NOTE="$mcp_label probe failed (exit $probe_rc: ${probe_tail:-no output}): treat the waylode_* tools as UNAVAILABLE and say so."
  fi
fi

dm="$(command -v devmap 2>/dev/null || true)"
if [ -z "$dm" ]; then
  emit "DevMap is UNAVAILABLE in this session (devmap is not installed). Use source inspection (rg, Read) and say so instead of reporting graph answers. scripts/cloud/setup.sh installs devmap. $NOTE"
fi

# The pin the repo builds against, from the local ci.yml only (no network).
pin=""
if [ -f "$root/.github/workflows/ci.yml" ]; then
  pin="$(sed -n 's/^  DEVMAP_REV: \([0-9a-f]\{40\}\)[[:space:]]*$/\1/p' "$root/.github/workflows/ci.yml" | head -n 1)"
fi

# The stamp belonging to the devmap that will actually run.
stamp=""
dm_dir="$(dirname "$dm")"
for i in "${!BINS[@]}"; do
  if [ "$dm_dir" = "${BINS[$i]}" ] && [ -f "${STATES[$i]}/stamp" ]; then stamp="$(cat "${STATES[$i]}/stamp")"; break; fi
done

provenance=""
case "$stamp" in
  "source "*)
    built="${stamp#source }"
    if [ -z "$pin" ]; then provenance=" Could not read the repo's pin from .github/workflows/ci.yml, so whether this build matches it is UNVERIFIED."
    elif [ "$built" = "$pin" ]; then provenance=" Build is at the repo's pin (${pin:0:12})."
    else provenance=" WARNING: this devmap is NOT at the repo's pin (built from ${built:0:12}, repo pins ${pin:0:12}); the store schema may differ, treat graph answers as unverified. Re-run scripts/cloud/setup.sh."; fi ;;
  "archive "*)
    # setup.sh's default install. The checksum says the archive is the release's
    # own, and nothing committed here maps a release to the commit it was built
    # from, so name it and leave the match to the pin open.
    provenance=" It is the release archive ${stamp#archive }, SHA-256-checked by scripts/cloud/setup.sh; whether that release matches the repo's pin${pin:+ (${pin:0:12})} is UNVERIFIED and the store schema may differ, so treat graph answers as unverified. scripts/cloud/setup.sh --from-source builds the pin." ;;
  *) provenance=" WARNING: no install stamp for $dm, so it is NOT at the repo's pin as far as can be verified${pin:+ (${pin:0:12})}; treat graph answers as unverified." ;;
esac

ver="$(bound 10 devmap --version 2>&1 | head -n 1)"
out="$(cd "$root" && bound "${DEVMAP_BUILD_TIMEOUT:-120}" devmap build --manifest 2>&1)"
rc=$?
unb=""
[ "$UNBOUNDED" = 1 ] && unb=" (no timeout available: the build was not time-bounded)"
tail_out="$(printf '%s' "$out" | tail -n 5 | cut -c1-600)"
if [ "$rc" -eq 124 ]; then
  emit "DevMap ($ver) is installed but 'devmap build --manifest' TIMED OUT after ${DEVMAP_BUILD_TIMEOUT:-120}s. Treat DevMap answers as UNAVAILABLE and use source inspection; say so. $NOTE$provenance"
fi
if [ "$rc" -ne 0 ]; then
  emit "DevMap is installed but 'devmap build --manifest' FAILED (exit $rc): $tail_out. Treat DevMap answers as UNAVAILABLE and use source inspection; say so. $NOTE$provenance"
fi
case "$provenance" in
  *WARNING*|*UNVERIFIED*) lead="DevMap is present ($ver) and the index was built for $root, but it is not verified to match the repo." ;;
  *) lead="DevMap is available ($ver); index built for $root with 'devmap build --manifest'." ;;
esac
emit "$lead$provenance Use 'devmap search|explore|impact <name> --json' from the repo root and check truncated/walk_incomplete. $NOTE Use rg/source inspection for anything the graph cannot answer, and say so.$unb"
