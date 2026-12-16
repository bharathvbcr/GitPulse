# Stage 1 GPUI Terminal Local-PTY Benchmark

- **Crate**: `crates/waylode-gpui-term` (GPUI `=0.3.0`, `waylode-ptyd` protocol `v6`)
- **Environment**: `linux` / `x86_64` (`debug` build profile)
- **Mode**: `agent_mode=true`, scrollback `4000`, grid `80x24`, repeated runs `N=7`

## Aggregated Spread Across Runs

| Metric | min | p25 | median | p75 | iqr | p95 | max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Frame time p50 (ms) | 0.6385 | 0.6593 | 0.6747 | 0.6802 | 0.0209 | 0.6870 | 0.6879 |
| Frame time p95 (ms) | 0.7437 | 0.7820 | 0.7890 | 0.8244 | 0.0424 | 0.9012 | 0.9283 |
| Input/DSR latency p50 (ms) | 4.0223 | 4.1974 | 4.3415 | 4.3577 | 0.1603 | 4.4266 | 4.4560 |
| Input/DSR latency p95 (ms) | 4.4671 | 4.5636 | 4.6118 | 4.7018 | 0.1382 | 4.8576 | 4.9178 |
| Resident memory RSS (MiB) | 11.3516 | 11.7247 | 11.7305 | 11.7364 | 0.0117 | 11.7410 | 11.7422 |
| Idle CPU (% of 1 core) | 0.0160 | 0.0186 | 0.0190 | 0.0199 | 0.0013 | 0.0262 | 0.0287 |

## Per-Run Measurements

| Run | Frame p50 (ms) | Frame p95 (ms) | DSR p50 (ms) | DSR p95 (ms) | DSR n | OSC 7700 | RSS (MiB) | Idle CPU (%) |
| ---: | ---: | ---: | ---: | ---: | ---: | :---: | ---: | ---: |
| 1 | 0.6726 | 0.7890 | 4.1912 | 4.6118 | 15 | ok | 11.35 | 0.0287 |
| 2 | 0.6747 | 0.8107 | 4.4560 | 4.5982 | 15 | ok | 11.72 | 0.0205 |
| 3 | 0.6460 | 0.7437 | 4.2036 | 4.4671 | 15 | ok | 11.73 | 0.0190 |
| 4 | 0.6385 | 0.9283 | 4.0223 | 4.9178 | 15 | ok | 11.73 | 0.0182 |
| 5 | 0.6755 | 0.8381 | 4.3580 | 4.7172 | 15 | ok | 11.73 | 0.0160 |
| 6 | 0.6879 | 0.7845 | 4.3575 | 4.6864 | 15 | ok | 11.74 | 0.0190 |
| 7 | 0.6849 | 0.7796 | 4.3415 | 4.5290 | 15 | ok | 11.74 | 0.0192 |
