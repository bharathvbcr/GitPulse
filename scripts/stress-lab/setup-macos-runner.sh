#!/usr/bin/env bash
# Provisioning script for a dedicated, isolated Apple Silicon macOS stress-lab
# GitHub Actions runner (`[self-hosted, macOS, ARM64, stress-lab]`).
#
# Run with `sudo bash scripts/stress-lab/setup-macos-runner.sh` ONLY on a
# dedicated headless Mac Mini / Mac Studio isolated from developer workstations.
set -euo pipefail

if [[ "$(uname -s)" != "Darwin" ]] || [[ "$(uname -m)" != "arm64" ]]; then
  echo "ERROR: setup-macos-runner.sh is intended for Apple Silicon macOS (Darwin arm64)." >&2
  exit 2
fi

if [[ "${EUID:-$(id -u)}" -ne 0 ]]; then
  echo "ERROR: run with sudo on the dedicated runner host." >&2
  exit 2
fi

MARKER_FILE="/etc/waylode-stress-lab-runner"
WATCHDOG_PLIST="/Library/LaunchDaemons/dev.vbcr.waylode.stress-watchdog.plist"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

echo "[setup] Configuring power management and automatic reboot recovery..."
pmset -a sleep 0 disksleep 0 displaysleep 0 autorestart 1 womp 1

echo "[setup] Writing isolated runner marker at $MARKER_FILE..."
cat >"$MARKER_FILE" <<EOF
# Waylode dedicated Apple Silicon stress-lab runner marker.
# Presence of this file authorizes consented real memory-pressure tests.
provisioned_at=$(date -u +%Y-%m-%dT%H:%M:%SZ)
host=$(hostname)
arch=$(uname -m)
EOF
chmod 0644 "$MARKER_FILE"

echo "[setup] Installing watchdog recovery LaunchDaemon at $WATCHDOG_PLIST..."
cat >"$WATCHDOG_PLIST" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>dev.vbcr.waylode.stress-watchdog</string>
  <key>ProgramArguments</key>
  <array>
    <string>/bin/bash</string>
    <string>${SCRIPT_DIR}/watchdog-recovery.sh</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>StartInterval</key>
  <integer>300</integer>
  <key>StandardOutPath</key>
  <string>/var/log/waylode-stress-watchdog.log</string>
  <key>StandardErrorPath</key>
  <string>/var/log/waylode-stress-watchdog.log</string>
</dict>
</plist>
EOF
chmod 0644 "$WATCHDOG_PLIST"
launchctl bootstrap system "$WATCHDOG_PLIST" 2>/dev/null || launchctl kickstart -k system/dev.vbcr.waylode.stress-watchdog

echo "[setup] Done. Next: register the GitHub Actions runner with labels: self-hosted,macOS,ARM64,stress-lab"
