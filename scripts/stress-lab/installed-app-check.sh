#!/usr/bin/env bash
# Automated installed-app sampler verification (docs/LOAD_GOVERNOR.md).
#
# Verifies:
#   1. Installed Waylode.app bundle exists and launches cleanly.
#   2. Health sampler PID in host-load.v1.json matches live `pgrep` PID.
#   3. Snapshot age is < 5 seconds while running.
#   4. Reports memguard status (green / absent).
#   5. Stopping the app leaves no live sampler writer.
set -euo pipefail

APP_PATH="${WAYLODE_APP_PATH:-/Applications/Waylode.app}"
SNAPSHOT_PATH="${WAYLODE_SNAPSHOT_PATH:-$HOME/Library/Application Support/dev.vbcr.waylode/host-load.v1.json}"
REPORT_PATH="${1:-stress-results/installed-app-check.json}"

mkdir -p "$(dirname "$REPORT_PATH")"

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "ERROR: installed-app-check.sh requires macOS (Darwin)." >&2
  exit 2
fi

if [[ ! -d "$APP_PATH" ]]; then
  echo "ERROR: Waylode.app not found at $APP_PATH" >&2
  exit 2
fi

open -a "$APP_PATH"
sleep 8

APP_PID="$(pgrep -n -f "$APP_PATH/Contents/MacOS/" || true)"
if [[ -z "$APP_PID" ]]; then
  echo "ERROR: Waylode.app failed to start or PID not found via pgrep" >&2
  exit 1
fi

if [[ ! -f "$SNAPSHOT_PATH" ]]; then
  echo "ERROR: Host-load snapshot not found at $SNAPSHOT_PATH" >&2
  exit 1
fi

CHECK_JSON="$(node -e '
  const fs = require("node:fs");
  const snapPath = process.argv[1];
  const expectedPid = Number(process.argv[2]);
  const stat = fs.statSync(snapPath);
  const ageSec = (Date.now() - stat.mtimeMs) / 1000;
  const snap = JSON.parse(fs.readFileSync(snapPath, "utf8"));
  const writerPid = snap?.writer?.pid ?? null;
  const memguard = snap?.memguard ?? null;
  const ok = writerPid === expectedPid && ageSec < 5.0;
  console.log(JSON.stringify({ ok, expectedPid, writerPid, ageSec: Number(ageSec.toFixed(3)), memguard }));
  if (!ok) process.exit(1);
' "$SNAPSHOT_PATH" "$APP_PID")"

osascript -e 'tell application "Waylode" to quit' || kill -TERM "$APP_PID" || true
sleep 5

AFTER_PID="$(pgrep -n -f "$APP_PATH/Contents/MacOS/" || true)"
STOPPED_OK="true"
if [[ -n "$AFTER_PID" ]]; then
  STOPPED_OK="false"
fi

cat >"$REPORT_PATH" <<EOF
{
  "schema": 1,
  "suite": "installed-app-check",
  "recordedAt": "$(date -u +%Y-%m-%dT%H:%M:%SZ)",
  "appPath": "$APP_PATH",
  "liveCheck": $CHECK_JSON,
  "stoppedCleanly": $STOPPED_OK
}
EOF

echo "Wrote $REPORT_PATH"
if [[ "$STOPPED_OK" != "true" ]]; then
  echo "ERROR: Waylode.app process $AFTER_PID still running after quit" >&2
  exit 1
fi
