# Stage 3 Native GPUI View Benchmark (`LappiSettingsView`)

- **View**: `LappiSettingsView` (migrated from `src/lib/components/LappiSettings.svelte`)
- **GPUI version**: `0.3.0`
- **Platform**: `linux-x86_64`
- **Runs**: `7` (`25` state-update frames/run, `80 ms` idle window/run)
- **Command**: `cargo run --release --manifest-path crates/waylode-gpui-views/Cargo.toml -- --bench-view --runs 7`

## Summary Spread

| Metric | min | p25 | median (p50) | p75 | IQR | p95 | max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Initial render/layout (ms) | 0.4293 | 0.4452 | 0.4819 | 0.6116 | 0.1664 | 0.7086 | 0.7489 |
| State-update frame (ms) | 0.0837 | 0.0877 | 0.0935 | 0.1045 | 0.0168 | 0.1601 | 0.2754 |
| Resident memory (RSS MiB) | 5.2852 | 5.5117 | 5.5313 | 5.5410 | 0.0293 | 5.5539 | 5.5586 |
| Idle CPU (%) | 0.0835 | 0.0897 | 0.0947 | 0.1383 | 0.0485 | 0.1747 | 0.1753 |

## Per-Run Samples

| Run | Initial render (ms) | Update frame p50 (ms) | Update frame p95 (ms) | RSS (MiB) | Idle CPU (%) |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 0.7489 | 0.0932 | 0.1567 | 5.2852 | 0.0885 |
| 2 | 0.4580 | 0.0937 | 0.1668 | 5.5000 | 0.0910 |
| 3 | 0.4819 | 0.0941 | 0.1646 | 5.5234 | 0.0835 |
| 4 | 0.6146 | 0.0947 | 0.1548 | 5.5313 | 0.1034 |
| 5 | 0.6085 | 0.0953 | 0.1363 | 5.5391 | 0.1731 |
| 6 | 0.4323 | 0.0934 | 0.1463 | 5.5430 | 0.1753 |
| 7 | 0.4293 | 0.0926 | 0.1516 | 5.5586 | 0.0947 |
