# Stage 1 GPUI Terminal Local-PTY Benchmark

- **Crate**: `crates/waylode-gpui-term` (GPUI `=0.3.0`, `waylode-ptyd` protocol `v6`)
- **Environment**: `linux` / `x86_64` (`debug` build profile)
- **Mode**: `agent_mode=true`, scrollback `4000`, grid `80x24`, repeated runs `N=7`

## Aggregated Spread Across Runs

| Metric | min | p25 | median | p75 | iqr | p95 | max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| PTY-chunk processing p50 (ms) | 0.7552 | 0.7618 | 0.7626 | 0.7668 | 0.0050 | 0.8127 | 0.8322 |
| PTY-chunk processing p95 (ms) | 0.8227 | 0.8463 | 0.8562 | 0.9702 | 0.1239 | 1.0810 | 1.0905 |
| Input/DSR latency p50 (ms) | 4.5006 | 4.9379 | 4.9642 | 4.9903 | 0.0524 | 5.4351 | 5.6201 |
| Input/DSR latency p95 (ms) | 5.1935 | 5.2458 | 5.2799 | 5.7943 | 0.5485 | 6.4113 | 6.5277 |
| Resident memory RSS (MiB) | 11.0586 | 11.5313 | 11.5391 | 11.5391 | 0.0078 | 11.5446 | 11.5469 |
| Idle CPU (% of 1 core) | 0.0160 | 0.0199 | 0.0215 | 0.0278 | 0.0079 | 0.0363 | 0.0382 |

## Per-Run Measurements

| Run | PTY-chunk p50 (ms) | PTY-chunk p95 (ms) | DSR p50 (ms) | DSR p95 (ms) | DSR n | OSC 7700 | RSS (MiB) | Idle CPU (%) |
| ---: | ---: | ---: | ---: | ---: | ---: | :---: | ---: | ---: |
| 1 | 0.7619 | 0.8814 | 4.5006 | 5.2186 | 15 | ok | 11.06 | 0.0185 |
| 2 | 0.7552 | 0.8562 | 4.9306 | 5.2799 | 15 | ok | 11.52 | 0.0212 |
| 3 | 0.7626 | 1.0590 | 4.9452 | 6.5277 | 15 | ok | 11.54 | 0.0235 |
| 4 | 0.7617 | 0.8227 | 5.0036 | 5.2729 | 15 | ok | 11.54 | 0.0382 |
| 5 | 0.7672 | 0.8436 | 4.9642 | 5.4488 | 15 | ok | 11.54 | 0.0320 |
| 6 | 0.7664 | 0.8490 | 4.9770 | 5.1935 | 15 | ok | 11.54 | 0.0160 |
| 7 | 0.8322 | 1.0905 | 5.6201 | 6.1398 | 15 | ok | 11.55 | 0.0215 |
