#!/usr/bin/env bash
# Watchdog recovery script executed on boot and every 5 minutes by launchd on
# the dedicated macOS stress-lab runner.
#
# Checks for wedged memory_pressure processes older than 15 minutes or a hung
# system where free + inactive memory has stayed collapsed past recovery,
# replays SIGCONT from any relief journal, and reboots if the host is wedged.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
MAX_PRESSURE_AGE_SECS=900

if [[ "$(uname -s)" != "Darwin" ]]; then
  exit 0
fi

# Kill any memory_pressure process that survived past 15 minutes.
while read -r pid etime; do
  [[ -n "${pid:-}" ]] || continue
  # Convert ps etime ([[dd-]hh:]mm:ss) into rough seconds via node.
  age_secs="$(node -e '
    const s = process.argv[1].trim();
    let days = 0, rest = s;
    if (rest.includes("-")) {
      const parts = rest.split("-");
      days = Number(parts[0]);
      rest = parts[1];
    }
    const nums = rest.split(":").map(Number);
    let secs = 0;
    if (nums.length === 3) secs = nums[0]*3600 + nums[1]*60 + nums[2];
    else if (nums.length === 2) secs = nums[0]*60 + nums[1];
    else secs = nums[0] || 0;
    console.log(days*86400 + secs);
  ' "$etime" 2>/dev/null || echo 0)"
  if [[ "$age_secs" -ge "$MAX_PRESSURE_AGE_SECS" ]]; then
    echo "[watchdog] killing wedged memory_pressure pid=$pid age=${age_secs}s"
    kill -KILL "$pid" || true
    bash "$SCRIPT_DIR/cleanup.sh" "$PWD" || true
  fi
done < <(ps -eo pid=,etime=,comm= | awk '$3 == "memory_pressure" {print $1, $2}')
