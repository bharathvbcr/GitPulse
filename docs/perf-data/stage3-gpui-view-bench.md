# Stage 3 Native GPUI View Benchmark (`LappiSettingsView`)

- **View**: `LappiSettingsView` (migrated from `src/lib/components/LappiSettings.svelte`)
- **GPUI version**: `0.3.0`
- **Platform**: `linux-x86_64`
- **Harness**: `headless TestAppContext + VisualTestContext + InMemoryLappiBackend`
- **Runs**: `7` (`25` state-update frames/run, `80 ms` idle sleep window/run)
- **Command**: `cargo run --release --manifest-path crates/waylode-gpui-views/Cargo.toml -- --bench-view --runs 7`

> **Scope note**: These figures measure the isolated headless GPUI benchmark harness (`TestAppContext` + `InMemoryLappiBackend`, with idle CPU sampled around `thread::sleep`) and do not represent full native desktop application resource usage.

## Summary Spread

| Metric | min | p25 | median (p50) | p75 | IQR | p95 | max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Initial render/layout (ms) | 0.3945 | 0.4375 | 0.5088 | 0.6106 | 0.1730 | 0.6653 | 0.6837 |
| State-update frame (ms) | 0.0853 | 0.0899 | 0.0936 | 0.1059 | 0.0160 | 0.1628 | 0.4840 |
| Current resident memory (VmRSS MiB) | 5.5195 | 5.6836 | 5.7070 | 5.7207 | 0.0371 | 5.7320 | 5.7344 |
| Peak resident memory (ru_maxrss MiB) | 74.4648 | 74.4648 | 74.4648 | 74.4648 | 0.0000 | 74.4648 | 74.4648 |
| Harness idle CPU (%) | 0.0785 | 0.0903 | 0.0972 | 0.1065 | 0.0162 | 0.1374 | 0.1482 |

## Per-Run Samples

| Run | Initial render (ms) | Update frame p50 (ms) | Update frame p95 (ms) | Current RSS (MiB) | Peak RSS (MiB) | Idle CPU (%) |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 0.5988 | 0.0935 | 0.1518 | 5.5195 | 74.4648 | 0.0785 |
| 2 | 0.6837 | 0.0940 | 0.1497 | 5.6719 | 74.4648 | 0.0972 |
| 3 | 0.6223 | 0.0915 | 0.1660 | 5.6953 | 74.4648 | 0.0885 |
| 4 | 0.3945 | 0.0962 | 0.1500 | 5.7070 | 74.4648 | 0.1482 |
| 5 | 0.4105 | 0.0941 | 0.1546 | 5.7148 | 74.4648 | 0.1009 |
| 6 | 0.5088 | 0.0955 | 0.1570 | 5.7266 | 74.4648 | 0.1121 |
| 7 | 0.4645 | 0.0935 | 0.1586 | 5.7344 | 74.4648 | 0.0922 |
