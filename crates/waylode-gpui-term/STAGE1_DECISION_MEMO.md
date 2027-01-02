# Stage 1 Decision Memo: Standalone GPUI Terminal Pane (`crates/waylode-gpui-term`)

**Status:** Stage 1 prototype & parity evaluation complete (strictly isolated outside `src-tauri/`).
**Pinned GPUI:** `gpui = "=0.3.0"`, `gpui_platform = "=0.3.0"`.
**Terminal Host Protocol:** `waylode-ptyd` `PROTOCOL = 6` (`ptyd-v6.sock`).
**Benchmark Data:** `docs/perf-data/stage1-ab-gpui-vs-xterm.{json,md}` (non-gating Linux Xvfb A/B reference) & `docs/perf-data/stage1-gpui-terminal-bench.{json,md}` (headless local-PTY baseline).

---

## 1. Executive Summary

Stage 1 built a standalone, strictly isolated GPUI terminal pane (`crates/waylode-gpui-term`) backed by `waylode-vt` (`alacritty_terminal` + Waylode's 6 VT wrapper fixes) and direct `waylode-ptyd` `PROTOCOL = 6` Unix-socket framing, without touching `src-tauri/Cargo.toml` or `src-tauri/Cargo.lock`.

The shared cross-engine parity fixture corpus (`crates/waylode-gpui-term/fixtures/stage1-parity-fixtures.json`) passes identically in both `crates/waylode-gpui-term` (`cargo test`) and `@xterm/xterm` (`src/lib/terminal/gpuiParityFixtures.test.ts` via Vitest) with zero unattributed divergences across scrollback policy/bottom-pinning, selection/copy normalization, soft-wrap search caps, and Unicode 11 wide/combining widths.

`scripts/tui-redraw-bench.mjs` now supports the native `gpui` arm alongside `dom` and `webgl`, accepts `--renderer-pid <pid>` (retaining `--webcontent-pid` as a compatible alias), samples resident memory (`rss_mib` via `ps -o rss=`) alongside main-thread and process CPU time, evaluates configurable `--baseline` / `--candidate` arm pairs (defaulting to `dom` vs `webgl`), and prints repeated-run spread statistics (`min`, `p25`, `median`, `p75`, `iqr`, `p95`, `max`) with fail-closed gates. In `crates/waylode-gpui-term`, the `waylode-ptyd` reader thread now wakes `TerminalPaneView` on incoming PTY bytes and session status transitions via `RepaintSignal`, and `TerminalGridElement::paint` drives continuous animation frames (`window.request_animation_frame()`) while the `OSC 7700` `FrameProbe` is active so live paint-to-paint intervals are recorded cleanly without stale pre-probe idle gaps.

**Recommendation:** **Keep GPUI isolated in `crates/waylode-gpui-term` for now; do NOT merge GPUI into `src-tauri` yet.** Run the 7 interleaved live-window macOS Metal A/B rounds comparing the release `waylode-gpui-term` binary against the shipping xterm.js WebGL pane using the commands in Section 2.2 before deciding on Stage 2, and treat any Stage 3 full-shell rewrite as high-risk due to web library and `packages/waylode-core` TypeScript loss.

---

## 2. Measured Stage 1 Benchmark Results

### 2.1 Headless Linux Local-PTY Baseline (7 Repeated Runs — Debug Build)

Executed via `./target/debug/waylode-gpui-term --local-pty-bench --bench-runs 7 --agent` on Linux `x86_64` (`debug` build profile, 80×24 grid, agent scrollback `4,000` rows, 120 full-screen redraws + 15 synchronous `ESC[6n` DSR round-trips + `OSC 7700` protocol handshake verified on 7/7 runs):

| Metric | min | p25 | median | p75 | iqr | p95 | max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| PTY-chunk processing p50 (ms) | 0.7552 | 0.7618 | **0.7626** | 0.7668 | 0.0050 | 0.8127 | 0.8322 |
| PTY-chunk processing p95 (ms) | 0.8227 | 0.8463 | **0.8562** | 0.9702 | 0.1239 | 1.0810 | 1.0905 |
| Input/DSR latency p50 (ms) | 4.5006 | 4.9379 | **4.9642** | 4.9903 | 0.0524 | 5.4351 | 5.6201 |
| Input/DSR latency p95 (ms) | 5.1935 | 5.2458 | **5.2799** | 5.7943 | 0.5485 | 6.4113 | 6.5277 |
| Resident memory RSS (MiB) | 11.0586 | 11.5313 | **11.5391** | 11.5391 | 0.0078 | 11.5446 | 11.5469 |
| Idle CPU (% of 1 core) | 0.0160 | 0.0199 | **0.0215** | 0.0278 | 0.0079 | 0.0363 | 0.0382 |

> **Measurement Caveat:** These sandbox numbers measure the real OS PTY → `waylode-vt` → reply/probe pipeline in a `debug` build without an active GPU display swapchain. The chunk timing reflects `TerminalPaneState::feed(chunk)` processing per PTY read rather than GPU paint-to-paint frame intervals. Release builds reduce VT parse time further, while a live Metal window surface adds GPU rasterization and atlas memory overhead.

### 2.2 Live-Window A/B (`xterm-webgl` vs `gpui`, `N >= 7` Interleaved Runs)

**Status:** Unified cross-platform A/B harness (`scripts/stage1-ab-bench.mjs`) and GPUI live repaint wiring are complete. A 42-run release A/B capture (`7` interleaved ABBA rounds × `3` modes × `2` arms) was executed on Linux `x86_64` under `DISPLAY=:99` (`Xvfb` + software Vulkan/OpenGL `llvmpipe`, PR `#2279`) and is archived in `docs/perf-data/stage1-ab-gpui-vs-xterm.{json,md}` as **non-gating `UNDECIDED (fail-closed)`**. Hardware-GPU sign-off on an attended macOS Metal or hardware-accelerated Linux GPU host remains **pending** before Stage 2 approval.

**Hardware-GPU capture procedure (same machine and hardware-accelerated display, release `waylode-gpui-term` vs shipping xterm.js WebGL pane):**

```bash
# 1. Run 7 interleaved ABBA rounds across redraw, flood, and idle on a verified hardware GPU
#    (builds release waylode-gpui-term outside src-tauri/ unless --skip-build is passed;
#     exits 0=pass, 1=fail, 2=undecided/fail-closed)
node scripts/stage1-ab-bench.mjs --runs 7

# 2. Re-summarize a saved report or JSONL log with fail-closed GPU & cadence-parity gating
node scripts/stage1-ab-bench.mjs --summarize docs/perf-data/stage1-ab-gpui-vs-xterm.json \
  --json-out docs/perf-data/stage1-ab-gpui-vs-xterm.json \
  --md-out docs/perf-data/stage1-ab-gpui-vs-xterm.md
```

> **Non-Gating Linux Xvfb Reference (`UNDECIDED (fail-closed)` — `docs/perf-data/stage1-ab-gpui-vs-xterm.json`):**
> On the Linux `x86_64` VM (`DISPLAY=:99`, Xvfb + software Vulkan/OpenGL `llvmpipe`), GPUI wins **7 of 8** metrics (`0.00%` vs `14.64%` dropped frames, `4.16 ms` vs `31.23 ms` redraw DSR p95, `1.30 s` vs `5.25 s` main-thread CPU, `7.40` vs `5.29 MiB/s` flood throughput, `8.55 ms` vs `41.39 ms` flood DSR p95, `145.29` vs `344.17 MiB` RSS, and `2.07%` vs `16.05%` idle CPU).
> On `redraw_frame_p95_ms` (`48.43 ms` vs `28.00 ms`), GPUI's idle calibrated `frame_period_ms` is already **`48.00 ms`** (`47.96–48.01 ms`, `0.00%` dropped frames) under software Vulkan on Xvfb, whereas WebKitGTK `requestAnimationFrame` paces `xterm-webgl` on a **`16.00 ms`** timer (`3.00x` cadence mismatch, exceeding the `1.25x` cadence-parity gate). Because both the display surface (`linux-xvfb-software`) and calibrated cadence fail closed, this run is recorded as **`UNDECIDED (fail-closed)`** (non-gating context only) until a verified hardware-GPU capture is run.

| Metric (Arm) — Non-Gating Linux Xvfb Reference | min | p25 | median | p75 | iqr | p95 | max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Redraw main-thread CPU (s) — `xterm-webgl` | 5.0700 | 5.1500 | **5.2500** | 5.4750 | 0.3250 | 5.6380 | 5.6800 |
| Redraw main-thread CPU (s) — `gpui` | 1.2700 | 1.2850 | **1.3000** | 1.3450 | 0.0600 | 1.4900 | 1.5500 |
| Redraw frame p95 (ms) — `xterm-webgl` *(16.00 ms idle rAF)* | 27.0000 | 28.0000 | **28.0000** | 31.5000 | 3.5000 | 34.0000 | 34.0000 |
| Redraw frame p95 (ms) — `gpui` *(48.00 ms software-Vulkan floor)* | 48.3400 | 48.3800 | **48.4300** | 48.5100 | 0.1300 | 48.5680 | 48.5800 |
| Redraw dropped-frame fraction — `xterm-webgl` | 0.1001 | 0.1263 | **0.1464** | 0.1960 | 0.0696 | 0.2597 | 0.2813 |
| Redraw dropped-frame fraction — `gpui` | 0.0000 | 0.0000 | **0.0000** | 0.0000 | 0.0000 | 0.0000 | 0.0000 |
| Redraw DSR input latency p95 (ms) — `xterm-webgl` | 27.6561 | 28.6839 | **31.2342** | 34.8928 | 6.2089 | 151.4874 | 201.3631 |
| Redraw DSR input latency p95 (ms) — `gpui` | 3.3618 | 3.4680 | **4.1619** | 4.7096 | 1.2416 | 5.4945 | 5.6663 |
| Resident memory RSS (MiB) — `xterm-webgl` | 339.0547 | 341.6582 | **344.1680** | 346.0391 | 4.3809 | 347.3110 | 347.7188 |
| Resident memory RSS (MiB) — `gpui` | 145.1367 | 145.2461 | **145.2852** | 145.5606 | 0.3144 | 145.6926 | 145.7031 |
| Flood throughput (MiB/s) — `xterm-webgl` | 5.2301 | 5.2730 | **5.2868** | 5.3305 | 0.0575 | 5.4261 | 5.4492 |
| Flood throughput (MiB/s) — `gpui` | 6.9380 | 7.3779 | **7.4029** | 7.4984 | 0.1205 | 7.5405 | 7.5584 |
| Flood DSR input latency p95 (ms) — `xterm-webgl` | 0.4008 | 3.8057 | **41.3936** | 46.3259 | 42.5202 | 54.6145 | 56.8413 |
| Flood DSR input latency p95 (ms) — `gpui` | 4.1888 | 6.7566 | **8.5530** | 9.7171 | 2.9605 | 12.1293 | 12.8873 |
| Idle CPU (% of 1 core) — `xterm-webgl` | 15.9542 | 16.0260 | **16.0543** | 16.1772 | 0.1511 | 16.3724 | 16.4213 |
| Idle CPU (% of 1 core) — `gpui` | 1.9655 | 2.0318 | **2.0652** | 2.1485 | 0.1166 | 2.3290 | 2.3993 |

---

## 3. GPUI Strengths (What Worked Well)

1. **No webview workarounds or WebGL context loss:** Native rendering eliminates WKWebView/WebKit process crashes, webview transparency/focus quirks, WebGL context eviction under multi-pane GPU slot pressure (`gpuSlots.cap.test.ts`), and DOM/canvas fallback churn.
2. **No JSON IPC or base64 round-trip:** `crates/waylode-gpui-term/src/ptyd.rs` speaks `waylode-ptyd` `PROTOCOL = 6` (`ptyd-v6.sock`) directly over a Unix domain socket with raw binary payloads (4-byte BE header length + JSON header + 4-byte BE payload length + raw bytes), bypassing the Tauri webview IPC bridge and JS main-thread marshaling.
3. **Path to remove the vendored Tauri fork:** Moving terminal hosting onto native Rust/GPUI provides a long-term path to shed custom WKWebView/Tauri workarounds and eventually remove the vendored Tauri fork if later stages justify it.
4. **Lower baseline RSS and idle CPU:** Headless resident memory stayed flat at **~11.54 MiB** across all 7 runs (IQR `0.0078 MiB`) and idle CPU averaged **0.0215% of one core**, compared to the baseline overhead of a WebContent process hosting Svelte + `@xterm/xterm` + WebGL atlases.
5. **Shared VT state core (`waylode-vt`):** Reusing `src-tauri/crates/waylode-vt` directly in Rust gives the terminal pane all 6 Waylode VT correctness fixes (`keep_wrap_flag`, `ed2_in_place`, `sgr21_double_underline`, `ed1_first_row`, `end_pending_wrap`, `dch_clamp_count`) with zero JS/Rust state duplication.

---

## 4. GPUI Weaknesses, Risks, and Gaps (What Hurts)

1. **Pre-1.0 API churn (`gpui = "=0.3.0"`):** GPUI is still pre-1.0 and breaks source compatibility between minor releases. Even within `0.3.0`, `ScrollWheelEvent` / `on_scroll_wheel` were deprecated for `ScrollEvent` / `on_scroll`, and `ShapedLine::paint` changed from 4 to 6 arguments (`TextAlign` + `Option<Pixels>`). Pinning `=0.3.0` prevents silent breakage today but increases upgrade friction.
2. **No MSRV guarantee:** Upstream GPUI tracks recent Rust toolchains without a formal MSRV policy, creating potential toolchain-pin friction against Waylode's pinned `rust-toolchain.toml` (`1.100.0`) and `src-tauri` dependency graph.
3. **Manual `EntityInputHandler` IME composition wiring:** Unlike a browser `<textarea>` or xterm's hidden composition input, GPUI requires manually implementing `gpui::EntityInputHandler` (`text_for_range`, `selected_text_range`, `marked_text_range`, `unmark_text`, `replace_text_in_range`, `replace_and_mark_text_in_range`, `bounds_for_range`, `character_index_for_point`) and painting preedit underlines ourselves. CJK/dead-key IME edge cases across macOS/Linux/Windows become our maintenance burden.
4. **Manual AccessKit accessibility wiring:** GPUI 0.3.0 exposes `Element::a11y_role`, `Element::write_a11y_info`, and `a11y_synthetic_children`, but provides no built-in terminal screen-reader model. Exposing live output, scrollback navigation, cursor tracking, selection announcements, and find-bar focus to VoiceOver/NVDA/Orca requires maintaining a custom AccessKit tree.
5. **No built-in webview or Mermaid and Markdown libraries:** GPUI has no embedded webview and no mature equivalents to the web libraries currently used in the Tauri/Svelte workbench (Mermaid diagrams, Markdown/KaTeX rendering, rich CSS layout, browser devtools/Playwright harnesses).
6. **Loss of shared `packages/waylode-core` TypeScript used by the mobile app:** Stage 1 only replaces the *terminal pane*. Extending GPUI to Stage 3 (non-terminal workbench views) would sever shared `packages/waylode-core` TypeScript domain logic currently reused across desktop and mobile, forcing duplicate Rust/TS implementations or a bridge.
7. **Windows `waylode-ptyd` transport gap:** On `main`, `waylode-ptyd` communicates over Unix domain sockets (`ptyd-v6.sock`). Until Windows named-pipe / ConPTY daemon transport is shipped and verified on `main`, a direct `waylode-ptyd` GPUI client cannot run on Windows without falling back to an in-process ConPTY backend.
8. **Heavy native build footprint:** Even isolated, `gpui = "=0.3.0"` + `gpui_platform = "=0.3.0"` pulls ~400 crates (wgpu, naga, cosmic-text, skrifa, harfrust, xkbcommon/wayland/x11 on Linux) and requires `libxkbcommon-dev` / `libxkbcommon-x11-dev` on Linux CI runners.

---

## 5. Stage 2 Exit Criteria (Before Any `src-tauri` Integration)

Before promoting GPUI beyond this isolated crate:
1. Execute the `N >= 7` interleaved live-window hardware-GPU A/B runs (`redraw`, `flood`, and `idle`) via `node scripts/stage1-ab-bench.mjs --runs 7` on an attended macOS Metal or hardware-accelerated Linux GPU host, verify `live_display_verified: true` with matched idle cadences (ratio <= `1.25`), and confirm an exit-0 (`PASS`) verdict.
2. Validate macOS Japanese/Chinese/Korean IME composition (`EntityInputHandler`) and VoiceOver AccessKit navigation in a live window.
3. Resolve the Windows `waylode-ptyd` transport story (named pipes + ConPTY) or explicitly scope GPUI terminal hosting to Unix first.
4. Keep non-terminal workbench panes (Markdown/Mermaid/Code/Diff/Tasks) in the existing Svelte + `packages/waylode-core` architecture unless a separate Stage 3 cost/benefit review justifies replacing them.
