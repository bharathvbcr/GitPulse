#!/usr/bin/env bash
# Provision or verify a dedicated Apple Silicon macOS self-hosted GitHub Actions
# runner for continuous Waylode packaged startup, hibernation, Electron baseline,
# and 8-hour soak benchmarks.
#
# Usage:
#   bash scripts/perf-lab/provision-macos-runner.sh --check [--fixture-root /path]
#   bash scripts/perf-lab/provision-macos-runner.sh --apply [--fixture-root /path] [--runner-user <user>]
#
# Guardrails:
# - Must run on Apple Silicon macOS (arm64) in an active GUI login session
#   (LaunchAgent under the logged-in Aqua session, never a headless LaunchDaemon).
# - Disables Spotlight indexing on fixture paths so mds/mdworker never inflates
#   startup or soak measurements.
# - Grants scoped, passwordless `sudo -n /usr/sbin/purge` for cold-boot runs,
#   validated with `visudo -cf` before installation.
# - Sets a fixed AC power profile (no sleep, no display sleep, no Power Nap,
#   no Low Power Mode) so thermal/power transitions do not skew results.
set -euo pipefail

MODE="check"
FIXTURE_ROOT="${WAYLODE_PERF_FIXTURE_ROOT:-$HOME/waylode-perf-fixtures}"
RUNNER_USER="${SUDO_USER:-$(id -un)}"
SUDOERS_FILE="/etc/sudoers.d/waylode-perf-purge"
RUNNER_LABELS="self-hosted,macOS,ARM64,perf-lab"

usage() {
  cat <<'EOF'
Usage: provision-macos-runner.sh [--check | --apply] [--fixture-root <dir>] [--runner-user <user>]

Options:
  --check                 Verify host readiness without mutating system config (default)
  --apply                 Apply power profile, Spotlight exclusion, and purge sudoers rule
  --fixture-root <dir>    Directory used for isolated benchmark fixtures and profiles
  --runner-user <user>    macOS account that owns the GitHub Actions runner LaunchAgent
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --check) MODE="check"; shift ;;
    --apply) MODE="apply"; shift ;;
    --fixture-root) FIXTURE_ROOT="$2"; shift 2 ;;
    --runner-user) RUNNER_USER="$2"; shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *) echo "Unknown argument: $1" >&2; usage >&2; exit 2 ;;
  esac
done

failures=0
pass() { echo "[OK]   $1"; }
warn() { echo "[WARN] $1"; }
fail() { echo "[FAIL] $1" >&2; failures=$((failures + 1)); }

# 1. Verify macOS Apple Silicon host
if [[ "$(uname -s)" != "Darwin" ]]; then
  fail "Host OS is $(uname -s), expected Darwin (macOS)"
else
  pass "Host OS is macOS ($(sw_vers -productVersion 2>/dev/null || echo unknown))"
fi

if [[ "$(uname -m)" != "arm64" ]]; then
  fail "Host architecture is $(uname -m), expected arm64 (Apple Silicon)"
else
  pass "Host architecture is arm64"
fi

# 2. Verify active GUI login session (Aqua)
if [[ "$(uname -s)" == "Darwin" ]]; then
  console_user="$(stat -f '%Su' /dev/console 2>/dev/null || true)"
  if [[ -z "$console_user" || "$console_user" == "root" || "$console_user" == "_windowserver" ]]; then
    fail "No interactive GUI console user logged in (console user: '${console_user:-none}'). Waylode.app benchmarks require an active Aqua login session."
  else
    pass "Active GUI console user: $console_user"
  fi
fi

# 3. Fixture root + Spotlight exclusion
if [[ "$MODE" == "apply" ]]; then
  mkdir -p "$FIXTURE_ROOT"
  touch "$FIXTURE_ROOT/.metadata_never_index"
  if command -v mdutil >/dev/null 2>&1; then
    sudo mdutil -i off "$FIXTURE_ROOT" >/dev/null 2>&1 || warn "mdutil -i off returned non-zero (per-folder .metadata_never_index marker installed)"
  fi
fi

if [[ -d "$FIXTURE_ROOT" && -f "$FIXTURE_ROOT/.metadata_never_index" ]]; then
  pass "Fixture root exists with Spotlight exclusion marker: $FIXTURE_ROOT/.metadata_never_index"
else
  fail "Fixture root missing or not Spotlight-excluded: $FIXTURE_ROOT/.metadata_never_index"
fi

# 4. Fixed AC power profile (no sleep / powernap / lowpowermode)
if [[ "$(uname -s)" == "Darwin" ]] && command -v pmset >/dev/null 2>&1; then
  if [[ "$MODE" == "apply" ]]; then
    sudo pmset -a sleep 0 displaysleep 0 disksleep 0 powernap 0 lowpowermode 0
    pass "Applied fixed pmset power profile (sleep=0, displaysleep=0, disksleep=0, powernap=0, lowpowermode=0)"
  else
    pmset_out="$(pmset -g 2>/dev/null || true)"
    for key in "sleep" "displaysleep" "powernap"; do
      val="$(awk -v k="$key" '$1 == k { print $2; exit }' <<<"$pmset_out")"
      if [[ "$val" == "0" ]]; then
        pass "pmset $key = 0"
      else
        fail "pmset $key is '${val:-unknown}', expected 0"
      fi
    done
  fi
fi

# 5. Scoped passwordless /usr/sbin/purge sudoers entry
if [[ "$MODE" == "apply" ]]; then
  tmp_sudoers="$(mktemp)"
  trap 'rm -f "$tmp_sudoers"' EXIT
  printf '%s ALL=(root) NOPASSWD: /usr/sbin/purge\n' "$RUNNER_USER" > "$tmp_sudoers"
  chmod 0440 "$tmp_sudoers"
  if sudo visudo -cf "$tmp_sudoers" >/dev/null; then
    sudo cp "$tmp_sudoers" "$SUDOERS_FILE"
    sudo chmod 0440 "$SUDOERS_FILE"
    sudo chown root:wheel "$SUDOERS_FILE"
    pass "Installed validated sudoers rule at $SUDOERS_FILE"
  else
    fail "visudo validation failed for $SUDOERS_FILE"
  fi
fi

if sudo -n /usr/sbin/purge -h >/dev/null 2>&1 || sudo -n -l /usr/sbin/purge >/dev/null 2>&1; then
  pass "Passwordless sudo /usr/sbin/purge is permitted for $(id -un)"
else
  fail "Passwordless sudo /usr/sbin/purge is not configured ($SUDOERS_FILE)"
fi

# 6. Quiet-host load check (< 0.3 per core)
if [[ "$(uname -s)" == "Darwin" ]]; then
  cpus="$(sysctl -n hw.ncpu 2>/dev/null || echo 1)"
  load1="$(sysctl -n vm.loadavg 2>/dev/null | awk '{print $2}')"
  if awk -v l="${load1:-99}" -v c="${cpus:-1}" 'BEGIN { exit !(l / c <= 0.3) }'; then
    pass "Host load is quiet: load1=${load1} on ${cpus} cores (<= 0.30/core)"
  else
    warn "Host load is currently elevated: load1=${load1:-unknown} on ${cpus} cores (> 0.30/core)"
  fi
fi

echo ""
echo "Expected GitHub Actions runner labels: ${RUNNER_LABELS}"
echo "Runner security policy: register as a repository runner restricted to protected branches (main, v* tags); never allow fork PRs."

if [[ "$failures" -gt 0 ]]; then
  echo "Provision check finished with ${failures} failure(s)." >&2
  exit 1
fi
echo "Provision check passed."
