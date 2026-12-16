# Stage 2 GPUI + `wry` Direct Bridge Benchmark Report

- **Crate**: `crates/waylode-gpui-shell` v0.2.0-beta.2 (`gpui = "=0.3.0"`, `wry = "=0.58.2"`)
- **Target**: `linux/x86_64` (release build)
- **Methodology**: 9 repeated runs × 5,000 command round-trips + 5,000 event dispatches per run; 100 ms idle CPU window per run.
- **Raw data**: `docs/perf-data/stage2-gpui-shell-bench.json`

## Summary Spread Across Repeated Runs

| Metric | Unit | Min | p25 | Median | p75 | IQR | p95 | Max |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Direct Rust Bridge Command p50 | µs | 0.053 | 0.054 | **0.054** | 0.054 | 0.000 | 0.055 | 0.056 |
| Direct Rust Bridge Command p95 | µs | 0.382 | 0.386 | **0.388** | 0.394 | 0.008 | 0.401 | 0.401 |
| Tauri JSON IPC Baseline Command p50 | µs | 2.576 | 2.581 | **2.585** | 2.589 | 0.008 | 2.593 | 2.595 |
| Tauri JSON IPC Baseline Command p95 | µs | 4.460 | 4.549 | **4.580** | 4.734 | 0.185 | 5.027 | 5.042 |
| Direct Rust Event Channel p50 | µs | 0.089 | 0.089 | **0.089** | 0.089 | 0.000 | 0.089 | 0.089 |
| Direct Rust Event Channel p95 | µs | 0.090 | 0.090 | **0.091** | 0.092 | 0.002 | 0.105 | 0.105 |
| Tauri JSON Event Baseline p50 | µs | 2.643 | 2.679 | **2.710** | 2.765 | 0.086 | 2.786 | 2.795 |
| Tauri JSON Event Baseline p95 | µs | 2.783 | 2.812 | **2.855** | 2.899 | 0.087 | 2.916 | 2.918 |
| Resident Memory (RSS) | MiB | 1.637 | 1.688 | **1.723** | 1.723 | 0.035 | 1.723 | 1.723 |
| Idle CPU | % | 0.058 | 0.068 | **0.070** | 0.072 | 0.004 | 0.074 | 0.076 |

## Median Speedup (Direct Rust Bridge vs Tauri JSON IPC Baseline)

- **Command round-trip p50**: **47.87×** faster (0.054 µs direct vs 2.585 µs JSON IPC)
- **Command round-trip p95**: **11.80×** faster (0.388 µs direct vs 4.580 µs JSON IPC)
- **Event dispatch p50**: **30.45×** faster (0.089 µs direct vs 2.710 µs JSON event)
- **Event dispatch p95**: **31.37×** faster (0.091 µs direct vs 2.855 µs JSON event)

## Per-Run Samples

| Run | Direct Cmd p50 (µs) | Direct Cmd p95 (µs) | JSON Cmd p50 (µs) | JSON Cmd p95 (µs) | Direct Evt p50 (µs) | JSON Evt p50 (µs) | RSS (MiB) | Idle CPU (%) |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 0.053 | 0.388 | 2.579 | 4.460 | 0.089 | 2.687 | 1.637 | 0.060 |
| 2 | 0.054 | 0.386 | 2.591 | 4.580 | 0.089 | 2.710 | 1.680 | 0.070 |
| 3 | 0.054 | 0.400 | 2.588 | 4.603 | 0.089 | 2.722 | 1.688 | 0.076 |
| 4 | 0.054 | 0.401 | 2.583 | 4.734 | 0.089 | 2.643 | 1.688 | 0.072 |
| 5 | 0.056 | 0.387 | 2.589 | 4.549 | 0.089 | 2.650 | 1.723 | 0.072 |
| 6 | 0.054 | 0.385 | 2.585 | 4.541 | 0.089 | 2.765 | 1.723 | 0.072 |
| 7 | 0.054 | 0.394 | 2.581 | 4.564 | 0.089 | 2.679 | 1.723 | 0.068 |
| 8 | 0.054 | 0.388 | 2.576 | 5.005 | 0.089 | 2.773 | 1.723 | 0.070 |
| 9 | 0.054 | 0.382 | 2.595 | 5.042 | 0.089 | 2.795 | 1.723 | 0.058 |

## Reproducing

```bash
node scripts/stage2-bridge-bench.mjs --runs 9 --iterations 5000
```
