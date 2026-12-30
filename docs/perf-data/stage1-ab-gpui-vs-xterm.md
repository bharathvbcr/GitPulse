# Stage 1 Live A/B Benchmark Report: GPUI vs xterm.js WebGL

- **Stage 1 Verdict**: **UNDECIDED (fail-closed)**
- **Environment**: `linux/x64` | Display surface: `linux-xvfb-software` | Live GPU verified: `false`
- **Renderer**: `vulkan:llvmpipe / opengl:llvmpipe (Xvfb DISPLAY=:99)` | Software renderer detected: `true`
- **GPUI Build**: `crates/waylode-gpui-term` (`gpui = "=0.3.0"`, build profile: `release`)
- **Terminal Host**: `waylode-ptyd` (`PROTOCOL = 6`)
- **Methodology**: Interleaved ABBA runs (`N = 7` per arm) across `redraw, flood, idle`

## Stage 1 Gate Verdict

- software-rendered or virtualized display (linux-xvfb-software, vulkan:llvmpipe / opengl:llvmpipe (Xvfb DISPLAY=:99)) cannot satisfy Stage 1 hardware-GPU gate
- calibrated idle frame_period_ms mismatch between gpui (48.00 ms) and xterm-webgl (16.00 ms): slower/faster ratio 3.00x exceeds 1.25x cadence-parity limit

## Aggregated Spread Across Interleaved Runs

| Metric | Arm | N | min | p25 | median | p75 | iqr | p95 | max |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Redraw frame time p95 (ms) | `gpui` | 7 | 48.3400 | 48.3800 | **48.4300** | 48.5100 | 0.1300 | 48.5680 | 48.5800 |
| Redraw frame time p95 (ms) | `xterm-webgl` | 7 | 27.0000 | 28.0000 | **28.0000** | 31.5000 | 3.5000 | 34.0000 | 34.0000 |
| Redraw dropped-frame fraction | `gpui` | 7 | 0.0000 | 0.0000 | **0.0000** | 0.0000 | 0.0000 | 0.0000 | 0.0000 |
| Redraw dropped-frame fraction | `xterm-webgl` | 7 | 0.1001 | 0.1263 | **0.1464** | 0.1960 | 0.0696 | 0.2597 | 0.2813 |
| Redraw input/DSR latency p95 (ms) | `gpui` | 7 | 3.3618 | 3.4680 | **4.1619** | 4.7096 | 1.2416 | 5.4945 | 5.6663 |
| Redraw input/DSR latency p95 (ms) | `xterm-webgl` | 7 | 27.6561 | 28.6839 | **31.2342** | 34.8928 | 6.2089 | 151.4874 | 201.3631 |
| Redraw main-thread CPU (s) | `gpui` | 7 | 1.2700 | 1.2850 | **1.3000** | 1.3450 | 0.0600 | 1.4900 | 1.5500 |
| Redraw main-thread CPU (s) | `xterm-webgl` | 7 | 5.0700 | 5.1500 | **5.2500** | 5.4750 | 0.3250 | 5.6380 | 5.6800 |
| Flood throughput (MiB/s) | `gpui` | 7 | 6.9380 | 7.3779 | **7.4029** | 7.4984 | 0.1205 | 7.5405 | 7.5584 |
| Flood throughput (MiB/s) | `xterm-webgl` | 7 | 5.2301 | 5.2730 | **5.2868** | 5.3305 | 0.0575 | 5.4261 | 5.4492 |
| Flood input/DSR latency p95 (ms) | `gpui` | 7 | 4.1888 | 6.7566 | **8.5530** | 9.7171 | 2.9605 | 12.1293 | 12.8873 |
| Flood input/DSR latency p95 (ms) | `xterm-webgl` | 7 | 0.4008 | 3.8057 | **41.3936** | 46.3259 | 42.5202 | 54.6145 | 56.8413 |
| Resident memory RSS (MiB) | `gpui` | 7 | 145.1367 | 145.2461 | **145.2852** | 145.5606 | 0.3144 | 145.6926 | 145.7031 |
| Resident memory RSS (MiB) | `xterm-webgl` | 7 | 339.0547 | 341.6582 | **344.1680** | 346.0391 | 4.3809 | 347.3110 | 347.7188 |
| Idle CPU (% of 1 core) | `gpui` | 7 | 1.9655 | 2.0318 | **2.0652** | 2.1485 | 0.1166 | 2.3290 | 2.3993 |
| Idle CPU (% of 1 core) | `xterm-webgl` | 7 | 15.9542 | 16.0260 | **16.0543** | 16.1772 | 0.1511 | 16.3724 | 16.4213 |

## Plain-Language GPUI Strengths and Weaknesses (Stage 1 Review)

### GPUI Strengths

- No webview workarounds: native Metal/Vulkan rendering eliminates WKWebView/WebKit process crashes, WebGL context eviction under multi-pane GPU slot pressure, and DOM/canvas fallback churn.
- No JSON IPC round-trip: connects directly to waylode-ptyd PROTOCOL = 6 over a binary Unix domain socket (raw payloads, no base64, no Tauri IPC bridge or JS main-thread marshaling).
- Path to remove the vendored Tauri fork: decoupling the terminal renderer from WKWebView removes the primary driver of custom Tauri/WebKit patches.
- Lower baseline RSS and idle CPU: avoids hosting a separate WebContent process with Svelte, @xterm/xterm, and WebGL glyph atlases per window.

### GPUI Weaknesses & Tradeoffs

- Manual AccessKit accessibility wiring: GPUI exposes low-level Element::a11y_role/write_a11y_info hooks without a built-in terminal screen-reader model, making VoiceOver/NVDA/Orca support our maintenance burden.
- Manual EntityInputHandler IME composition wiring: preedit marking, range replacement, and CJK/dead-key edge cases across macOS/Linux/Windows must be implemented and maintained by hand.
- Missing webview and Mermaid or Markdown libraries: extending GPUI beyond the terminal pane would lose mature web libraries (Mermaid, Markdown/KaTeX, CSS layout, Playwright harnesses).
- Loss of shared packages/waylode-core TypeScript used by the mobile app: non-terminal GPUI rewrites would split or duplicate domain logic shared with the mobile client.
- Pre-1.0 API churn: gpui = "=0.3.0" breaks source compatibility across minor releases and carries no formal MSRV guarantee.
- Windows waylode-ptyd transport gap: waylode-ptyd uses Unix domain sockets on main; Windows ConPTY named-pipe daemon transport is not yet shipped and is out of scope for Stage 1.

## Per-Run Measurements

| Iter | Mode | Arm | PID | Wall (s) | Main CPU (s) | Proc CPU (s) | RSS (MiB) | Idle CPU (%) | Frame p95 (ms) | Paint n | DSR p95 (ms) | Flood (MiB/s) |
| ---: | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | redraw | `gpui` | 89104 | 14.99 | 1.300 | 11.690 | 145.67 | n/a | 48.54 | 314 | 3.48 | n/a |
| 1 | redraw | `xterm-webgl` | 89374 | 15.01 | 5.680 | 36.980 | 346.36 | n/a | 28.00 | 756 | 201.36 | n/a |
| 1 | flood | `gpui` | 89448 | 6.75 | 1.120 | 7.150 | 162.94 | n/a | n/a | n/a | 8.55 | 7.40 |
| 1 | flood | `xterm-webgl` | 89591 | 9.49 | 5.190 | 19.270 | 389.90 | n/a | n/a | n/a | 49.42 | 5.27 |
| 1 | idle | `gpui` | 89671 | 30.02 | 0.480 | 0.650 | 142.41 | 2.165 | n/a | n/a | n/a | n/a |
| 1 | idle | `xterm-webgl` | 89945 | 30.02 | 1.200 | 4.930 | 337.82 | 16.421 | n/a | n/a | n/a | n/a |
| 2 | redraw | `xterm-webgl` | 90112 | 15.00 | 5.070 | 38.890 | 339.49 | n/a | 28.00 | 804 | 29.39 | n/a |
| 2 | redraw | `gpui` | 90187 | 14.99 | 1.270 | 11.340 | 145.27 | n/a | 48.43 | 312 | 5.09 | n/a |
| 2 | flood | `xterm-webgl` | 90334 | 9.18 | 5.090 | 18.390 | 388.07 | n/a | n/a | n/a | 43.23 | 5.45 |
| 2 | flood | `gpui` | 90409 | 6.77 | 1.140 | 7.160 | 165.77 | n/a | n/a | n/a | 8.21 | 7.38 |
| 2 | idle | `xterm-webgl` | 90554 | 30.02 | 1.210 | 4.790 | 338.05 | 15.954 | n/a | n/a | n/a | n/a |
| 2 | idle | `gpui` | 90634 | 30.01 | 0.500 | 0.720 | 142.37 | 2.399 | n/a | n/a | n/a | n/a |
| 3 | redraw | `gpui` | 90695 | 14.99 | 1.550 | 12.320 | 145.29 | n/a | 48.42 | 311 | 3.36 | n/a |
| 3 | redraw | `xterm-webgl` | 90855 | 15.00 | 5.150 | 38.050 | 347.72 | n/a | 28.00 | 806 | 27.66 | n/a |
| 3 | flood | `gpui` | 91038 | 6.78 | 1.140 | 7.090 | 166.32 | n/a | n/a | n/a | 12.89 | 7.37 |
| 3 | flood | `xterm-webgl` | 91183 | 9.46 | 5.320 | 19.450 | 396.72 | n/a | n/a | n/a | 6.39 | 5.29 |
| 3 | idle | `gpui` | 91260 | 30.02 | 0.430 | 0.600 | 142.66 | 1.998 | n/a | n/a | n/a | n/a |
| 3 | idle | `xterm-webgl` | 91409 | 30.02 | 1.230 | 4.820 | 335.11 | 16.054 | n/a | n/a | n/a | n/a |
| 4 | redraw | `xterm-webgl` | 91580 | 15.01 | 5.250 | 39.460 | 343.82 | n/a | 34.00 | 750 | 31.23 | n/a |
| 4 | redraw | `gpui` | 91657 | 14.99 | 1.300 | 10.850 | 145.45 | n/a | 48.34 | 312 | 3.45 | n/a |
| 4 | flood | `xterm-webgl` | 91803 | 9.31 | 5.210 | 18.950 | 398.00 | n/a | n/a | n/a | 56.84 | 5.37 |
| 4 | flood | `gpui` | 91878 | 6.62 | 1.100 | 6.960 | 165.37 | n/a | n/a | n/a | 10.36 | 7.56 |
| 4 | idle | `xterm-webgl` | 92024 | 30.02 | 1.260 | 4.880 | 332.45 | 16.258 | n/a | n/a | n/a | n/a |
| 4 | idle | `gpui` | 92101 | 30.02 | 0.450 | 0.640 | 141.91 | 2.132 | n/a | n/a | n/a | n/a |
| 5 | redraw | `gpui` | 92282 | 14.99 | 1.350 | 11.840 | 145.70 | n/a | 48.48 | 312 | 4.33 | n/a |
| 5 | redraw | `xterm-webgl` | 92432 | 15.02 | 5.540 | 38.960 | 345.72 | n/a | 29.00 | 783 | 27.98 | n/a |
| 5 | flood | `gpui` | 92505 | 6.67 | 1.100 | 7.010 | 166.05 | n/a | n/a | n/a | 9.07 | 7.50 |
| 5 | flood | `xterm-webgl` | 92650 | 9.48 | 5.360 | 19.370 | 388.14 | n/a | n/a | n/a | 0.40 | 5.28 |
| 5 | idle | `gpui` | 92723 | 30.02 | 0.440 | 0.620 | 142.84 | 2.065 | n/a | n/a | n/a | n/a |
| 5 | idle | `xterm-webgl` | 92872 | 30.02 | 1.220 | 4.810 | 332.93 | 16.021 | n/a | n/a | n/a | n/a |
| 6 | redraw | `xterm-webgl` | 93042 | 15.00 | 5.150 | 38.650 | 344.17 | n/a | 27.00 | 819 | 34.67 | n/a |
| 6 | redraw | `gpui` | 93116 | 14.99 | 1.340 | 11.890 | 145.14 | n/a | 48.58 | 311 | 4.16 | n/a |
| 6 | flood | `xterm-webgl` | 93263 | 9.56 | 5.390 | 19.880 | 393.84 | n/a | n/a | n/a | 1.22 | 5.23 |
| 6 | flood | `gpui` | 93339 | 7.21 | 1.170 | 7.400 | 166.39 | n/a | n/a | n/a | 4.19 | 6.94 |
| 6 | idle | `xterm-webgl` | 93481 | 30.01 | 1.250 | 4.830 | 326.68 | 16.096 | n/a | n/a | n/a | n/a |
| 6 | idle | `gpui` | 93683 | 30.02 | 0.440 | 0.620 | 141.98 | 2.065 | n/a | n/a | n/a | n/a |
| 7 | redraw | `gpui` | 93743 | 14.99 | 1.270 | 11.800 | 145.23 | n/a | 48.34 | 311 | 5.67 | n/a |
| 7 | redraw | `xterm-webgl` | 93888 | 15.01 | 5.410 | 39.200 | 339.05 | n/a | 34.00 | 718 | 35.11 | n/a |
| 7 | flood | `gpui` | 93966 | 6.67 | 1.130 | 7.350 | 166.80 | n/a | n/a | n/a | 5.31 | 7.50 |
| 7 | flood | `xterm-webgl` | 94110 | 9.45 | 5.210 | 19.060 | 397.95 | n/a | n/a | n/a | 41.39 | 5.29 |
| 7 | idle | `gpui` | 94184 | 30.02 | 0.420 | 0.590 | 141.80 | 1.966 | n/a | n/a | n/a | n/a |
| 7 | idle | `xterm-webgl` | 94333 | 30.00 | 1.240 | 4.810 | 331.98 | 16.031 | n/a | n/a | n/a | n/a |

## Reproducing

```bash
node scripts/stage1-ab-bench.mjs --runs 7
```
