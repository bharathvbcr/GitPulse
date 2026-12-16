# Stage 2 GPUI + `wry` Direct Bridge Benchmark Report

- **Crate**: `crates/waylode-gpui-shell` v0.2.0-beta.2 (`gpui = "=0.3.0"`, `wry = "=0.58.2"`)
- **Target**: `linux/x86_64` (release build; RSS metric: `peak_rss_vm_hwm`)
- **Methodology**: 9 repeated runs × 5,000 command round-trips + 5,000 event dispatches per run; 100 ms idle CPU window per run.
- **Raw data**: `docs/perf-data/stage2-gpui-shell-bench.json`

## Summary Spread Across Repeated Runs

| Metric | Unit | Min | p25 | Median | p75 | IQR | p95 | Max |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Direct Rust Bridge Command p50 | µs | 0.053 | 0.053 | **0.053** | 0.054 | 0.001 | 0.058 | 0.060 |
| Direct Rust Bridge Command p95 | µs | 0.372 | 0.377 | **0.390** | 0.391 | 0.014 | 0.423 | 0.437 |
| Tauri JSON IPC Baseline Command p50 | µs | 2.546 | 2.556 | **2.562** | 2.569 | 0.013 | 2.592 | 2.600 |
| Tauri JSON IPC Baseline Command p95 | µs | 4.284 | 4.337 | **4.382** | 4.650 | 0.313 | 4.715 | 4.721 |
| Direct Rust Event Channel p50 | µs | 0.089 | 0.089 | **0.090** | 0.090 | 0.001 | 0.090 | 0.090 |
| Direct Rust Event Channel p95 | µs | 0.090 | 0.092 | **0.092** | 0.094 | 0.002 | 0.109 | 0.112 |
| Tauri JSON Event Baseline p50 | µs | 2.136 | 2.150 | **2.178** | 2.183 | 0.033 | 2.257 | 2.257 |
| Tauri JSON Event Baseline p95 | µs | 2.271 | 2.306 | **2.331** | 2.363 | 0.057 | 2.415 | 2.428 |
| Peak Resident Memory (Peak RSS) | MiB | 1.637 | 1.684 | **1.723** | 1.723 | 0.039 | 1.723 | 1.723 |
| Idle CPU | % | 0.071 | 0.082 | **0.083** | 0.088 | 0.006 | 0.098 | 0.100 |

## Median Speedup (Direct Rust Bridge vs Tauri JSON IPC Baseline)

- **Command round-trip p50**: **48.34×** faster (0.053 µs direct vs 2.562 µs JSON IPC)
- **Command round-trip p95**: **11.24×** faster (0.390 µs direct vs 4.382 µs JSON IPC)
- **Event dispatch p50**: **24.20×** faster (0.090 µs direct vs 2.178 µs JSON event)
- **Event dispatch p95**: **25.34×** faster (0.092 µs direct vs 2.331 µs JSON event)

## Per-Run Samples

| Run | Direct Cmd p50 (µs) | Direct Cmd p95 (µs) | JSON Cmd p50 (µs) | JSON Cmd p95 (µs) | Direct Evt p50 (µs) | JSON Evt p50 (µs) | Peak RSS (MiB) | Idle CPU (%) |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 0.053 | 0.390 | 2.556 | 4.284 | 0.090 | 2.182 | 1.637 | 0.078 |
| 2 | 0.053 | 0.374 | 2.553 | 4.382 | 0.089 | 2.183 | 1.676 | 0.071 |
| 3 | 0.053 | 0.372 | 2.546 | 4.337 | 0.090 | 2.178 | 1.684 | 0.088 |
| 4 | 0.053 | 0.401 | 2.569 | 4.706 | 0.090 | 2.137 | 1.684 | 0.082 |
| 5 | 0.053 | 0.377 | 2.581 | 4.384 | 0.089 | 2.150 | 1.723 | 0.082 |
| 6 | 0.054 | 0.384 | 2.567 | 4.650 | 0.090 | 2.158 | 1.723 | 0.100 |
| 7 | 0.060 | 0.437 | 2.600 | 4.721 | 0.090 | 2.256 | 1.723 | 0.083 |
| 8 | 0.054 | 0.390 | 2.556 | 4.380 | 0.090 | 2.136 | 1.723 | 0.087 |
| 9 | 0.053 | 0.391 | 2.562 | 4.331 | 0.089 | 2.257 | 1.723 | 0.096 |

## Reproducing

```bash
node scripts/stage2-bridge-bench.mjs --runs 9 --iterations 5000
```
