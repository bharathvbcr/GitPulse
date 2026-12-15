# Stage 1 Cross-Engine Terminal Replay Benchmark (`waylode-ptyd`)

`scripts/stage1-terminal-bench.mjs` is the standalone Stage 1 orchestrator for comparing the shipping `xterm.js` terminal pane (`xterm-webgl` or `xterm-dom`) against the isolated standalone GPUI terminal pane (`gpui`) under identical captured agent transcripts.

> **Separation from `docs/PERFORMANCE.md`:** Existing `xterm-dom` vs `xterm-webgl` benchmarks (`scripts/tui-redraw-bench.mjs` and the undecided table in `docs/PERFORMANCE.md`) remain unchanged and runnable. Stage 1 GPUI results are written directly to `docs/perf-data/stage1-<date>.json` and `docs/perf-data/stage1-<date>.md` and should not be merged into `docs/PERFORMANCE.md` until full interleaved runs complete.

## Usage

Run an automated 7-round `A B B A` interleaved comparison:

```bash
node scripts/stage1-terminal-bench.mjs \
  --transcript scripts/fixtures/stage1-agent-transcript.jsonl \
  --rounds 7 \
  --xterm-arm xterm-webgl \
  --ptyd-socket /path/to/waylode-ptyd.sock \
  --xterm-pids <tauriAppPid>,<webcontentPid>,<gpuHelperPid> \
  --gpui-pid <gpuiPid> \
  --gpui-telemetry /tmp/gpui-telemetry.ndjson \
  --display-hz 120 \
  --out docs/perf-data/stage1-2026-12-14.json
```

Summarize an existing JSONL run log into versioned JSON and Markdown reports:

```bash
node scripts/stage1-terminal-bench.mjs \
  --summarize tmp/stage1-runs.jsonl \
  --out docs/perf-data/stage1-2026-12-14.json
```

## Phases & Metrics

Every round executes both arms in `A B B A` order (`MIN_RUNS = 7` rounds per arm) with cooldown pauses and host-load checks between rounds. Each arm executes three phases:

1. `active_replay`: deterministic timed replay of a captured agent transcript (timed JSONL or raw `waylode-ptyd` `.log`).
2. `burst`: deterministic high-throughput coloured ANSI stream.
3. `idle_soak`: 60-second idle soak.

Every run records:

- Frame time (`p50`, `p95`, `dropped_frame_fraction`) via `OSC 7700` (`src/lib/diagnostics/frameProbe.ts`) for xterm.js and either the GPUI telemetry pipe or `OSC 7700` for GPUI.
- End-to-end keystroke-to-paint latency (`p50`, `p95`) via paint hooks, falling back to DSR round-trip latency only when paint hooks are unavailable (explicitly flagged in the JSON and Markdown reports).
- 1 Hz full process-tree memory attribution: `tauri_app + webcontent + gpu_helper` (`RSS` and macOS `phys_footprint`) vs the single standalone `gpui_app` binary. On Linux, `/proc/<pid>/status` and `/proc/<pid>/task/*/stat` are read directly.
- 60-second idle CPU percentage.

Reports include `n`, `min`, `p25`, `median`, `p75`, `iqr`, `p95`, and `max` spread statistics for every metric, and **fail closed with exit code 2** (`decided: false`) if any required metric, arm, probe integrity check, or interleaving rule is violated.

## OS-Level Automation Prerequisites

### macOS

- **Accessibility permissions:** Synthetic keystroke injection and window focus switching between the Tauri app and standalone GPUI binary require granting Accessibility permissions to the runner in **System Settings > Privacy & Security > Accessibility**.
- **Attended desktop session:** Must run inside an active interactive macOS GUI session (not headless SSH or a background launchd agent) so Metal/WebKit compositing and display vsync pacing reflect real usage.
- **Footprint attribution:** `footprint -v` for `phys_footprint` accounting requires permission to inspect the target PIDs. Unreadable values are recorded as `null` (never `0`) and fail closed on macOS gates.

### Linux

- Readable `/proc/<pid>/status` and `/proc/<pid>/task/*/stat` for target renderer PIDs.
- Active X11 or Wayland compositor session for native frame presentation timestamps.

## Reporting GPUI Tradeoffs & Weaknesses

Pass `--weakness "<description>"` (repeatable) when running or summarizing so non-performance gaps observed during replay (such as IME composition, accessibility tree support, or selection/clipboard differences) are documented directly alongside the performance numbers in the generated report.
