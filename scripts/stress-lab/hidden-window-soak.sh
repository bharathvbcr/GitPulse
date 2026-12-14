#!/usr/bin/env bash
# Automated 4-hour hidden-window soak against an installed Waylode.app bundle
# (docs/LOAD_GOVERNOR.md).
#
# Launches Waylode.app, hides its window via AppleScript so macOS App Nap would
# engage if the sampler lacked its NSProcessInfo activity assertion, and polls
# snapshot freshness, RSS, missed ticks, and overruns every 30 seconds.
#
# Usage:
#   bash scripts/stress-lab/hidden-window-soak.sh [--duration-secs 14400] [--output stress-results/hidden-window-soak.json]
set -euo pipefail

DURATION_SECS="${WAYLODE_SOAK_SECS:-14400}"
SAMPLE_SECS=30
APP_PATH="${WAYLODE_APP_PATH:-/Applications/Waylode.app}"
SNAPSHOT_PATH="${WAYLODE_SNAPSHOT_PATH:-$HOME/Library/Application Support/dev.vbcr.waylode/host-load.v1.json}"
REPORT_PATH="stress-results/hidden-window-soak.json"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --duration-secs)
      DURATION_SECS="$2"
      shift 2
      ;;
    --output)
      REPORT_PATH="$2"
      shift 2
      ;;
    *)
      echo "Unknown argument: $1" >&2
      exit 2
      ;;
  esac
done

mkdir -p "$(dirname "$REPORT_PATH")"

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "ERROR: hidden-window-soak.sh requires macOS (Darwin)." >&2
  exit 2
fi

if [[ ! -d "$APP_PATH" ]]; then
  echo "ERROR: Waylode.app not found at $APP_PATH" >&2
  exit 2
fi

cleanup() {
  osascript -e 'tell application "Waylode" to quit' >/dev/null 2>&1 || true
}
trap cleanup EXIT

open -a "$APP_PATH"
sleep 8
osascript -e 'tell application "System Events" to set visible of process "Waylode" to false' || true

APP_PID="$(pgrep -n -f "$APP_PATH/Contents/MacOS/" || true)"
if [[ -z "$APP_PID" ]]; then
  echo "ERROR: Waylode.app PID not found after launch" >&2
  exit 1
fi

TRACE_FILE="$(dirname "$REPORT_PATH")/hidden-window-soak.jsonl"
: >"$TRACE_FILE"

START_EPOCH="$(date +%s)"
END_EPOCH=$((START_EPOCH + DURATION_SECS))
MAX_AGE_SEC="0"
STALE_COUNT=0
SAMPLES=0

while [[ "$(date +%s)" -lt "$END_EPOCH" ]]; do
  NOW_EPOCH="$(date +%s)"
  ELAPSED=$((NOW_EPOCH - START_EPOCH))
  RSS_KB="$(ps -o rss= -p "$APP_PID" 2>/dev/null | tr -d ' ' || echo 0)"
  if [[ "$RSS_KB" == "0" ]]; then
    echo "ERROR: Waylode.app exited prematurely at ${ELAPSED}s" >&2
    exit 1
  fi
  LINE="$(node -e '
    const fs = require("node:fs");
    const snapPath = process.argv[1];
    const elapsed = Number(process.argv[2]);
    const rssKb = Number(process.argv[3]);
    const stat = fs.statSync(snapPath);
    const ageSec = Number(((Date.now() - stat.mtimeMs) / 1000).toFixed(3));
    const snap = JSON.parse(fs.readFileSync(snapPath, "utf8"));
    const missed = snap?.tick?.missed ?? 0;
    const overruns = snap?.tick?.overruns ?? 0;
    console.log(JSON.stringify({ t_sec: elapsed, rss_kb: rssKb, age_sec: ageSec, missed, overruns }));
  ' "$SNAPSHOT_PATH" "$ELAPSED" "$RSS_KB")"
  echo "$LINE" >>"$TRACE_FILE"
  SAMPLES=$((SAMPLES + 1))

  IS_STALE="$(node -e 'const r = JSON.parse(process.argv[1]); console.log(r.age_sec > 10 ? 1 : 0);' "$LINE")"
  if [[ "$IS_STALE" == "1" ]]; then
    STALE_COUNT=$((STALE_COUNT + 1))
  fi
  MAX_AGE_SEC="$(node -e 'const r = JSON.parse(process.argv[1]); console.log(Math.max(Number(process.argv[2]), r.age_sec));' "$LINE" "$MAX_AGE_SEC")"

  sleep "$SAMPLE_SECS"
done

cat >"$REPORT_PATH" <<EOF
{
  "schema": 1,
  "suite": "hidden-window-soak",
  "recordedAt": "$(date -u +%Y-%m-%dT%H:%M:%SZ)",
  "durationSecs": $DURATION_SECS,
  "samples": $SAMPLES,
  "maxSnapshotAgeSec": $MAX_AGE_SEC,
  "staleSamplesOver10s": $STALE_COUNT,
  "passed": $( [[ "$STALE_COUNT" -eq 0 ]] && echo "true" || echo "false" )
}
EOF

echo "Wrote $REPORT_PATH"
if [[ "$STALE_COUNT" -ne 0 ]]; then
  echo "ERROR: observed $STALE_COUNT stale snapshot samples (>10s) during hidden-window soak" >&2
  exit 1
fi
