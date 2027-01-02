# Waylode Terminal End-to-End Release Baseline (60 Hz)

- **Runner class**: `local-linux-x86_64` (`linux/x86_64`, 4 CPUs, Intel(R) Xeon(R) CPU @ 2.30GHz)
- **Build profile**: `release` · **Refresh arm**: `60 Hz` (`highRefresh=false`)
- **Capture mode**: `harness-chrome` · **Interleaved rounds**: `N=7`
- **Commit**: `8c00a17e532c` (dirty: `true`) · **Captured at**: `2026-12-30T16:28:34.899Z`
- **Host health gate**: `PASS` — load/core start `0.42`, end `0.59` (limit `<= 0.6`), swap delta `0` pages (limit `<= 100`), control late frames `0.00%` (limit `<= 2.0%`)

## Aggregated Summary (ms, lower is better)

| Journey | Samples | min | p25 | median | p75 | IQR | p95 | max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Time to first token (TTFT) | 7 | 55.00 | 343.50 | **561.50** | 570.60 | 227.10 | 588.16 | 594.10 |
| Key-to-screen echo (idle) | 35 | 147.90 | 164.15 | **175.50** | 294.00 | 129.85 | 788.58 | 797.80 |
| Key-to-screen echo (streaming) | 35 | 157.10 | 387.60 | **527.40** | 624.95 | 237.35 | 725.84 | 921.20 |
| Local session reconnect (worker reset) | 7 | 589.30 | 604.00 | **626.70** | 634.15 | 30.15 | 641.31 | 641.70 |
| Control frame interval | 210 | 16.50 | 16.60 | **16.70** | 16.70 | 0.10 | 16.80 | 16.80 |

## Per-Round Measurements

| Round | Order | TTFT (ms) | Echo idle p50 (ms) | Echo idle p95 (ms) | Echo stream p50 (ms) | Echo stream p95 (ms) | Reconnect (ms) | Control p50 (ms) | Late frames |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | `ttft -> echo_idle -> echo_streaming -> reconnect_local` | 142.60 | 164.30 | 665.58 | 436.70 | 614.00 | 626.70 | 16.70 | 0.0% |
| 2 | `echo_idle -> echo_streaming -> reconnect_local -> ttft` | 561.50 | 189.30 | 508.34 | 392.30 | 774.84 | 596.30 | 16.70 | 0.0% |
| 3 | `echo_streaming -> reconnect_local -> ttft -> echo_idle` | 566.90 | 170.10 | 674.36 | 527.40 | 678.84 | 640.40 | 16.70 | 0.0% |
| 4 | `reconnect_local -> ttft -> echo_idle -> echo_streaming` | 544.40 | 165.60 | 673.90 | 565.50 | 647.38 | 589.30 | 16.70 | 0.0% |
| 5 | `ttft -> echo_idle -> echo_streaming -> reconnect_local` | 55.00 | 175.50 | 654.02 | 622.80 | 654.14 | 627.90 | 16.70 | 0.0% |
| 6 | `echo_idle -> echo_streaming -> reconnect_local -> ttft` | 574.30 | 192.20 | 522.94 | 397.40 | 641.00 | 611.70 | 16.70 | 0.0% |
| 7 | `echo_streaming -> reconnect_local -> ttft -> echo_idle` | 594.10 | 169.80 | 645.94 | 410.10 | 846.18 | 641.70 | 16.70 | 0.0% |
