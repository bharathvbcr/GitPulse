#!/usr/bin/env bash
# Post-run cleanup for the dedicated macOS stress-lab runner.
#
# Always runs (`if: always()`) at the end of every stress-soak job and on boot
# via watchdog recovery:
#   1. Replays SIGCONT to any PID listed in Waylode's relief journal so no
#      stopped build subtree ever poisons subsequent runs.
#   2. Stops any leftover `memory_pressure` stimulus process.
#   3. Removes temporary stress worktrees and runs `git worktree prune`.
set -euo pipefail

REPO_DIR="${1:-$PWD}"
JOURNAL_PATH="${WAYLODE_RELIEF_JOURNAL:-$HOME/Library/Application Support/dev.vbcr.waylode/relief/journal.v1.json}"
STRESS_DIR="${WAYLODE_STRESS_RESULTS_DIR:-$REPO_DIR/stress-results}"

echo "[stress-cleanup] starting post-run cleanup in $REPO_DIR"

# 1. Stop any leftover memory_pressure stimulus.
pkill -TERM -x memory_pressure >/dev/null 2>&1 || true

# 2. Replay SIGCONT from relief journal if present.
if [[ -f "$JOURNAL_PATH" ]]; then
  node -e '
    const fs = require("node:fs");
    try {
      const data = JSON.parse(fs.readFileSync(process.argv[1], "utf8"));
      const entries = Array.isArray(data?.entries) ? data.entries : [];
      let resumed = 0;
      for (const e of entries) {
        if (e && typeof e.pid === "number" && e.pid > 1) {
          try {
            process.kill(e.pid, "SIGCONT");
            resumed += 1;
          } catch {}
        }
      }
      console.log(`[stress-cleanup] replayed SIGCONT to ${resumed} journaled process(es)`);
    } catch (err) {
      console.error(`[stress-cleanup] could not parse journal: ${err}`);
    }
  ' "$JOURNAL_PATH"
fi

# 3. Remove stress worktrees and prune git worktree metadata.
if [[ -d "$STRESS_DIR/cargo-waves/worktrees" ]]; then
  for wt in "$STRESS_DIR"/cargo-waves/worktrees/wave-wt-*; do
    [[ -e "$wt" ]] || continue
    git -C "$REPO_DIR" worktree remove --force "$wt" >/dev/null 2>&1 || rm -rf "$wt"
  done
fi

if git -C "$REPO_DIR" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
  git -C "$REPO_DIR" worktree prune >/dev/null 2>&1 || true
fi

echo "[stress-cleanup] completed cleanly"
