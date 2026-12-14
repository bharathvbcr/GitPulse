# Dedicated macOS Stress Lab

Waylode's Host-Load Governor (`docs/LOAD_GOVERNOR.md`) and AIMD Land Queue (`src-tauri/src/engine/land_queue.rs`) make stability and throughput claims that cannot be validated on shared GitHub-hosted runners or developer laptops:

- Real kernel memory pressure (`memory_pressure -S -l critical`) is forbidden on developer workstations and wherever `memguard` is active.
- 4-hour hidden-window App Nap soaks require an installed `Waylode.app` bundle.
- Interleaved 4-build and 8-build parallel Cargo waves require isolated Apple Silicon hardware with deterministic background load and automatic reboot recovery.

This document specifies how to provision the dedicated self-hosted runner, run the weekly/pre-release stress suites, calibrate `src-tauri/src/sysload/relief.rs` thresholds, and commit runner baselines.

## 1. Runner Provisioning & Watchdog Recovery

Target hardware: dedicated headless Apple Silicon Mac (Mac Mini or Mac Studio, macOS 15+, 16–64 GiB unified memory), isolated from any developer account or interactive IDE session.

1. Install Xcode Command Line Tools, Rust (`stable`), Node.js 22, Bun, and the signed `Waylode.app` release bundle in `/Applications/Waylode.app`.
2. Provision power management, the isolated-runner marker (`/etc/waylode-stress-lab-runner`), and the `launchd` watchdog recovery daemon:

   ```bash
   sudo bash scripts/stress-lab/setup-macos-runner.sh
   ```

   This configures `pmset -a sleep 0 disksleep 0 displaysleep 0 autorestart 1 womp 1`, writes `/etc/waylode-stress-lab-runner`, and installs `/Library/LaunchDaemons/dev.vbcr.waylode.stress-watchdog.plist` which runs `scripts/stress-lab/watchdog-recovery.sh` on boot and every 5 minutes to kill any wedged `memory_pressure` process older than 15 minutes and replay `SIGCONT` from the relief journal.
3. Register the GitHub Actions self-hosted runner with labels:

   ```text
   self-hosted,macOS,ARM64,stress-lab
   ```

## 2. Fail-Closed Safety Guardrails

`scripts/stress-lab/guards.mjs` (`assertIsolatedMacRunner`) enforces five fail-closed checks before `scripts/stress-lab/real-pressure-test.mjs` can invoke `memory_pressure`:

1. `process.platform === "darwin"` (Linux and Windows are out of scope; the Linux sensor is advisory only).
2. `WAYLODE_STRESS_LAB_CONSENT=isolated-runner` is explicitly set.
3. `/etc/waylode-stress-lab-runner` (or `WAYLODE_STRESS_LAB_MARKER`) exists.
4. No live `memguard` process is running (`pgrep -x memguard` exits 1; any probe error fails closed).
5. No interactive developer terminal (`TERM_PROGRAM` in `Apple_Terminal`, `iTerm.app`, `vscode`, `cursor`, `WarpTerminal`, `zed`, `Ghostty`, `WezTerm`) or unapproved interactive SSH TTY is attached.

Every job in `.github/workflows/stress-soak.yml` enforces strict `timeout-minutes` and runs `scripts/stress-lab/cleanup.sh` under `if: always()` to replay `SIGCONT` to any PID in `relief/journal.v1.json`, stop leftover `memory_pressure` processes, and prune temporary stress worktrees.

## 3. Suites & Workflow Cadence

`.github/workflows/stress-soak.yml` runs weekly (Sunday 03:19 UTC) and on manual `workflow_dispatch` (never on pull requests):

| Job | Script | What it measures | Timeout |
| --- | --- | --- | --- |
| `cargo-waves` | `scripts/stress-lab/cargo-wave-stress.mjs` | Interleaved governed-vs-ungoverned 4-build and 8-build Cargo waves (`n >= 5` rotating AB/BA pairs) across separate worktrees: `vm_stat`, `sysctl vm.swapusage`, compressor segments, build-lease queue waits, and installed `Waylode.app` `performance:ui` frame-stall p95. | 120 min |
| `installed-app-and-soak` | `scripts/stress-lab/installed-app-check.sh` + `scripts/stress-lab/hidden-window-soak.sh` | Verifies installed `Waylode.app` sampler PID matches `pgrep`, snapshot age `< 5 s`, clean stop, and runs the 4-hour (`14400 s`) hidden-window App Nap soak. | 300 min |
| `real-memory-pressure` | `scripts/stress-lab/real-pressure-test.mjs` | Consented kernel memory-pressure scenario measuring Rung A (`PRIO_DARWIN_BG`) and Rung B (`SIGSTOP`) recovery latency against `FREEZE_CAP` (600 s) and emitting calibrated recommendations for `SEVERE_SAMPLES`, `SWAP_RISE_BYTES`, `SEGMENT_RISE_POINTS`, and `FLAT_SAMPLES`. | 45 min |

## 4. Benchmarks (`benches.yml`)

Both `host_load` (migrated onto `src-tauri/benches/common/mod.rs`) and `merge_train` (`src-tauri/benches/merge_train.rs`) run in `.github/workflows/benches.yml` and compare against committed runner baselines via `scripts/bench-compare.mjs`:

```bash
# Seed or refresh a runner-class baseline from downloaded bench artifacts:
node scripts/bench-compare.mjs --results bench-results \
  --write-baseline src-tauri/benches/baselines/<runner-class>.json

# Verify a run against the committed baseline:
node scripts/bench-compare.mjs --results bench-results \
  --baseline src-tauri/benches/baselines/<runner-class>.json
```

## 5. Calibrating `relief.rs` Thresholds from Trace Data

After `real-memory-pressure` completes on the dedicated Apple Silicon runner:

1. Download the `stress-real-pressure` artifact (`pressure-report.json` and `pressure-trace.jsonl`).
2. Confirm `summary.recoveredWithinFreezeCap` (`true` if `SIGSTOP` lowered kernel pressure within `FREEZE_CAP` = 600 s; if `false`, revise the relief design rather than tuning constants).
3. Review `calibration.recommended` (`SEVERE_SAMPLES`, `SWAP_RISE_BYTES`, `SEGMENT_RISE_POINTS`, `FLAT_SAMPLES`) and update `src-tauri/src/sysload/relief.rs` and `docs/LOAD_GOVERNOR.md` with the runner hardware provenance and run date.
