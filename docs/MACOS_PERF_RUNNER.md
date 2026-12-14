# Dedicated Apple Silicon macOS Performance Runner

This runbook documents provisioning, security guardrails, and operations for the
self-hosted Apple Silicon macOS GitHub Actions runner (`[self-hosted, macOS, ARM64, perf-lab]`)
used by `.github/workflows/benches.yml` and `.github/workflows/perf-release-gate.yml`.

## 1. Host Requirements

- Dedicated Apple Silicon Mac (`arm64`) connected to AC power.
- Active interactive GUI login session (Aqua): the GitHub Actions runner MUST be
  installed as a user LaunchAgent (`./svc.sh install` while logged into the GUI
  session), never as a headless root LaunchDaemon, so `Waylode.app` can open a
  real `WKWebView` window and hydrate cleanly.
- Automatic macOS software updates, Time Machine backups, iCloud Drive sync, and
  Spotlight indexing on fixture paths disabled during benchmark windows.

## 2. Provisioning

Run the idempotent provisioning script on the Mac:

```bash
bash scripts/perf-lab/provision-macos-runner.sh --apply \
  --fixture-root "$HOME/waylode-perf-fixtures" \
  --runner-user "$(id -un)"
```

Verify readiness before registering the runner:

```bash
bash scripts/perf-lab/provision-macos-runner.sh --check \
  --fixture-root "$HOME/waylode-perf-fixtures"
```

Register the runner with labels:

```text
self-hosted,macOS,ARM64,perf-lab
```

## 3. Security Guardrails

- **Protected refs only**: Both `benches.yml` (`self-hosted-macos-perf`) and
  `perf-release-gate.yml` reject any ref other than `refs/heads/main` and
  `refs/tags/v*` in an explicit fail-closed guard step before executing any
  repository code.
- **No fork pull requests**: Neither workflow triggers on `pull_request` or
  `pull_request_target`.
- **Minimal sudo scope**: `/etc/sudoers.d/waylode-perf-purge` grants passwordless
  execution only for `/usr/sbin/purge` (used to drop unified buffer caches
  between cold-boot launches).
- **Read-only tokens**: Workflows declare `permissions: contents: read` and
  `persist-credentials: false` on every checkout.

## 4. Quiet-Host Policy & Quarantine

Every packaged benchmark run records:

- `os_version` (`sw_vers`)
- `hardware_model` (`sysctl -n hw.model`)
- `thermal_state` (`pmset -g therm`)
- `cpu_count` (`sysctl -n hw.ncpu`)
- `load_avg_1m` and `load_per_core`

If `load_per_core > 0.3` (for example, during a background macOS update or
Spotlight index rebuild), `scripts/perf-lab/packaged-bench.mjs` retries up to
`--max-load-retries` times with backoff and quarantines the run (`quarantined: true`,
non-zero exit) rather than publishing noisy numbers.

## 5. Falsification Thresholds

Enforced by `scripts/bench-compare.mjs --enforce-metric-gates`:

| Metric | Threshold | Source |
| --- | --- | --- |
| Warm hydrated startup p50 | `<= 2.0 s` | `packaged_macos / startup_warm` |
| Cold hydrated startup p50 (`sudo purge`) | `<= 4.0 s` | `packaged_macos / startup_cold` |
| Waylode RSS vs pinned Electron (95% CI) | Waylode strictly lower (`rss_beats_electron_ci95 == 1`) | `packaged_macos / electron_paired_rss` |
| Hibernation `phys_footprint` drop (`Balanced` vs `Off`, 10m) | `>= 30%` | `packaged_macos / hibernation_balanced_vs_off` |
| Dirty `WebContent + GPU` footprint | `<= 150 MiB` | `packaged_macos / hibernation_balanced_vs_off` |
| Hidden CPU | `<= 0.5%` core | `packaged_macos / hibernation_balanced_vs_off` |
| Idle wakeups (packaged & `idle_wakeups.rs`) | `<= 5.0 /s` | `idle_wakeups` + `packaged_macos` |
| Weekly 8-hour soak crashes | `0` | `packaged_macos / soak_8h` |
