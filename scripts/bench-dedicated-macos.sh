#!/usr/bin/env bash
# Dedicated quiet macOS Apple Silicon benchmark runner orchestrator.
#
# Enforces benchmark exclusivity before measuring:
#   1. Verifies 1-minute host load average is strictly below 0.25 * cpu_count.
#   2. Verifies no concurrent background Rust/Swift/compiler builds are running.
#   3. Mounts a fresh APFS sparse image per run (detached and removed on exit)
#      so `df -k` measures exact APFS copy-on-write physical block deltas without
#      interference from host disk activity.
#   4. Runs two back-to-back `n=5` runs of `worktree_create` against the pinned
#      real-scale `GITPULSE_BENCH_REPO` snapshot and verifies < 5% spread on min
#      and p50 wall time.
#   5. Runs `multi_agent_replay` (n=5 interleaved rounds across N=4, 8, 10 and
#      all three arms: waylode, plain_worktree, shared_checkout).
#   6. Validates baselines, repeatability, and falsification thresholds via
#      `scripts/bench-compare.mjs`, emitting a versioned JSON artifact and
#      Markdown scorecard.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_DIR="${GITPULSE_BENCH_JSON_DIR:-$REPO_ROOT/bench-results-dedicated}"
BASELINE="${GITPULSE_BENCH_BASELINE:-$REPO_ROOT/src-tauri/benches/baselines/dedicated-macos-aarch64.json}"
SOURCE_BENCH_REPO="${GITPULSE_BENCH_REPO:-}"
SPARSE_SIZE_GB="${GITPULSE_BENCH_SPARSE_GB:-64}"
MAX_LOAD_RATIO="${GITPULSE_BENCH_MAX_LOAD_RATIO:-0.25}"
MAX_SPREAD="${GITPULSE_BENCH_MAX_SPREAD:-0.05}"
REPLAY_LANES="${GITPULSE_REPLAY_LANES:-4,8,10}"
DRY_RUN="${GITPULSE_BENCH_DRY_RUN:-0}"

die() {
  echo "bench-dedicated-macos: ERROR: $*" >&2
  exit 1
}

read_cpu_count() {
  if [[ -n "${GITPULSE_BENCH_CPU_COUNT_OVERRIDE:-}" ]]; then
    echo "$GITPULSE_BENCH_CPU_COUNT_OVERRIDE"
    return
  fi
  if command -v sysctl >/dev/null 2>&1; then
    sysctl -n hw.ncpu
  else
    nproc
  fi
}

read_load1() {
  if [[ -n "${GITPULSE_BENCH_LOAD1_OVERRIDE:-}" ]]; then
    echo "$GITPULSE_BENCH_LOAD1_OVERRIDE"
    return
  fi
  if command -v sysctl >/dev/null 2>&1 && sysctl -n vm.loadavg >/dev/null 2>&1; then
    # macOS `sysctl -n vm.loadavg` prints `{ 1.23 1.45 1.67 }`
    sysctl -n vm.loadavg | awk '{ gsub(/[{}]/, ""); print $1 }'
  elif [[ -r /proc/loadavg ]]; then
    awk '{ print $1 }' /proc/loadavg
  else
    die "cannot determine 1-minute host load average"
  fi
}

check_quiet_host() {
  local cpus load1
  cpus="$(read_cpu_count)"
  load1="$(read_load1)"
  if ! awk -v l="$load1" -v c="$cpus" -v r="$MAX_LOAD_RATIO" 'BEGIN { exit !(l < c * r) }'; then
    local limit
    limit="$(awk -v c="$cpus" -v r="$MAX_LOAD_RATIO" 'BEGIN { printf "%.2f", c * r }')"
    die "host is too noisy for quiet benchmarking: load1=${load1} on ${cpus} CPUs (must be < ${limit}, i.e. ${MAX_LOAD_RATIO} * cpu_count)"
  fi
  echo "bench-dedicated-macos: quiet host check passed (load1=${load1} on ${cpus} CPUs, limit < ${MAX_LOAD_RATIO} * cpu_count)"
}

check_no_concurrent_builds() {
  if [[ "${GITPULSE_BENCH_SKIP_PROC_CHECK:-0}" == "1" ]]; then
    return
  fi
  local busy=""
  if [[ -n "${GITPULSE_BENCH_PROCS_OVERRIDE:-}" ]]; then
    busy="$(printf '%s\n' "$GITPULSE_BENCH_PROCS_OVERRIDE" | grep -E '(^|/)(cargo|rustc|swiftc|xcodebuild)([[:space:]]|$)' || true)"
  else
    busy="$(pgrep -fl '(^|/)(cargo|rustc|swiftc|xcodebuild)([[:space:]]|$)' 2>/dev/null || true)"
  fi
  if [[ -n "$busy" ]]; then
    die "concurrent background build processes detected; refusing noisy measurement:\n${busy}"
  fi
  echo "bench-dedicated-macos: no concurrent background builds detected"
}

check_quiet_host
check_no_concurrent_builds

[[ -n "$SOURCE_BENCH_REPO" ]] || die "GITPULSE_BENCH_REPO must point to the pinned real-scale repository snapshot"
[[ -d "$SOURCE_BENCH_REPO/.git" ]] || die "GITPULSE_BENCH_REPO=$SOURCE_BENCH_REPO is not a git repository"

mkdir -p "$OUT_DIR"

if [[ "$DRY_RUN" == "1" ]]; then
  echo "bench-dedicated-macos: dry-run complete (repo=$SOURCE_BENCH_REPO out=$OUT_DIR lanes=$REPLAY_LANES)"
  exit 0
fi

[[ "$(uname -s)" == "Darwin" ]] || die "APFS sparse volume benchmarking requires macOS (Darwin)"
command -v hdiutil >/dev/null 2>&1 || die "hdiutil is required on macOS"

SPARSE_WORK="$(mktemp -d "${TMPDIR:-/tmp}/waylode-apfs-bench.XXXXXX")"
SPARSE_IMAGE="$SPARSE_WORK/bench.sparseimage"
MOUNT_POINT="$SPARSE_WORK/vol"
mkdir -p "$MOUNT_POINT"

cleanup() {
  set +e
  if mount | grep -q "on $MOUNT_POINT "; then
    hdiutil detach "$MOUNT_POINT" -force >/dev/null 2>&1 || true
  fi
  rm -rf "$SPARSE_WORK"
}
trap cleanup EXIT

echo "bench-dedicated-macos: creating ${SPARSE_SIZE_GB}g APFS sparse image at $SPARSE_IMAGE"
hdiutil create -size "${SPARSE_SIZE_GB}g" -type SPARSE -fs APFS -volname "WaylodeBench" "$SPARSE_IMAGE" >/dev/null
hdiutil attach "$SPARSE_IMAGE" -mountpoint "$MOUNT_POINT" -nobrowse -owners on >/dev/null

ISOLATED_REPO="$MOUNT_POINT/bench-repo"
echo "bench-dedicated-macos: seeding isolated APFS snapshot from $SOURCE_BENCH_REPO -> $ISOLATED_REPO"
# `cp -c -R` clones on same APFS volume or copies cleanly across volumes into the fresh sparse image.
cp -R "$SOURCE_BENCH_REPO" "$ISOLATED_REPO"

export CARGO_NET_OFFLINE=true
export GITPULSE_BENCH_RUNNER_CLASS="${GITPULSE_BENCH_RUNNER_CLASS:-dedicated-macos-aarch64}"
export GITPULSE_BENCH_REPO="$ISOLATED_REPO"
export GITPULSE_REPLAY_LANES="$REPLAY_LANES"

# Back-to-back n=5 worktree_create runs to verify quiet-runner repeatability (< 5% spread).
RUN_A="$OUT_DIR/worktree_create_run1.json"
RUN_B="$OUT_DIR/worktree_create_run2.json"

echo "bench-dedicated-macos: worktree_create run 1/2 (n=5)"
cargo bench --manifest-path "$REPO_ROOT/src-tauri/Cargo.toml" --locked --offline --bench worktree_create -- --json "$RUN_A"

echo "bench-dedicated-macos: worktree_create run 2/2 (n=5)"
cargo bench --manifest-path "$REPO_ROOT/src-tauri/Cargo.toml" --locked --offline --bench worktree_create -- --json "$RUN_B"

cp "$RUN_B" "$OUT_DIR/worktree_create.json"

echo "bench-dedicated-macos: multi_agent_replay (lanes=$REPLAY_LANES, n=5 interleaved rounds)"
cargo bench --manifest-path "$REPO_ROOT/src-tauri/Cargo.toml" --locked --offline --bench multi_agent_replay -- --lanes "$REPLAY_LANES" --json "$OUT_DIR/multi_agent_replay.json"

# Isolate the canonical per-bench reports for bench-compare.mjs
COMPARE_DIR="$SPARSE_WORK/compare-results"
mkdir -p "$COMPARE_DIR"
cp "$OUT_DIR/worktree_create.json" "$COMPARE_DIR/worktree_create.json"
cp "$OUT_DIR/multi_agent_replay.json" "$COMPARE_DIR/multi_agent_replay.json"

COMPARE_ARGS=(
  --results "$COMPARE_DIR"
  --repeatability-a "$RUN_A"
  --repeatability-b "$RUN_B"
  --max-spread "$MAX_SPREAD"
  --check-falsification
  --scorecard "$OUT_DIR/scorecard.md"
  --summary-json "$OUT_DIR/scorecard.json"
)
if [[ -f "$BASELINE" ]]; then
  COMPARE_ARGS+=(--baseline "$BASELINE")
else
  echo "bench-dedicated-macos: notice: no committed baseline at $BASELINE yet; enforcing repeatability + falsification thresholds only"
fi

node "$REPO_ROOT/scripts/bench-compare.mjs" "${COMPARE_ARGS[@]}"
