# Stage 1 Decision Memo: Standalone GPUI Terminal Pane (`crates/waylode-gpui-term`)

**Status:** Stage 1 prototype & parity evaluation complete (strictly isolated outside `src-tauri/`).
**Pinned GPUI:** `gpui = "=0.3.0"`, `gpui_platform = "=0.3.0"`.
**Terminal Host Protocol:** `waylode-ptyd` `PROTOCOL = 6` (`ptyd-v6.sock`).
**Benchmark Data:** `docs/perf-data/stage1-gpui-terminal-bench.json` & `docs/perf-data/stage1-gpui-terminal-bench.md`.

---

## 1. Executive Summary

Stage 1 built a standalone, strictly isolated GPUI terminal pane (`crates/waylode-gpui-term`) backed by `waylode-vt` (`alacritty_terminal` + Waylode's 6 VT wrapper fixes) and direct `waylode-ptyd` `PROTOCOL = 6` Unix-socket framing, without touching `src-tauri/Cargo.toml` or `src-tauri/Cargo.lock`.

The shared cross-engine parity fixture corpus (`crates/waylode-gpui-term/fixtures/stage1-parity-fixtures.json`) passes identically in both `crates/waylode-gpui-term` (`cargo test`) and `@xterm/xterm` (`src/lib/terminal/gpuiParityFixtures.test.ts` via Vitest) with zero unattributed divergences across scrollback policy/bottom-pinning, selection/copy normalization, soft-wrap search caps, and Unicode 11 wide/combining widths.

**Recommendation:** **Keep GPUI isolated in `crates/waylode-gpui-term` for now; do NOT merge GPUI into `src-tauri` yet.** Proceed to a macOS Metal live-window A/B against WebKit/WebGL (after extending `scripts/tui-redraw-bench.mjs` with a native GPUI arm that samples the native renderer PID rather than a WebContent PID) before deciding on Stage 2, and treat any Stage 3 full-shell rewrite as high-risk due to web library and `packages/waylode-core` TypeScript loss.

---

## 2. Measured Stage 1 Benchmark Results (7 Repeated Local-PTY Runs)

Executed via `./target/debug/waylode-gpui-term --local-pty-bench --bench-runs 7 --agent` on Linux `x86_64` (`debug` build profile, 80×24 grid, agent scrollback `4,000` rows, 120 full-screen redraws + 15 synchronous `ESC[6n` DSR round-trips + `OSC 7700` protocol handshake verified on 7/7 runs):

| Metric | min | p25 | median | p75 | iqr | p95 | max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| PTY-chunk processing p50 (ms) | 0.7552 | 0.7618 | **0.7626** | 0.7668 | 0.0050 | 0.8127 | 0.8322 |
| PTY-chunk processing p95 (ms) | 0.8227 | 0.8463 | **0.8562** | 0.9702 | 0.1239 | 1.0810 | 1.0905 |
| Input/DSR latency p50 (ms) | 4.5006 | 4.9379 | **4.9642** | 4.9903 | 0.0524 | 5.4351 | 5.6201 |
| Input/DSR latency p95 (ms) | 5.1935 | 5.2458 | **5.2799** | 5.7943 | 0.5485 | 6.4113 | 6.5277 |
| Resident memory RSS (MiB) | 11.0586 | 11.5313 | **11.5391** | 11.5391 | 0.0078 | 11.5446 | 11.5469 |
| Idle CPU (% of 1 core) | 0.0160 | 0.0199 | **0.0215** | 0.0278 | 0.0079 | 0.0363 | 0.0382 |

> **Measurement Caveat:** These sandbox numbers measure the real OS PTY → `waylode-vt` → reply/probe pipeline in a `debug` build without an active GPU display swapchain. The chunk timing reflects `TerminalPaneState::feed(chunk)` processing per PTY read rather than GPU paint-to-paint frame intervals (`FrameProbe::record_frame_ms` is reserved for actual paint boundaries in `TerminalGridElement::paint`, so the headless `OSC 7700` check verifies protocol handshake only). Release builds will reduce VT parse time further, while adding a live Metal/Vulkan window surface will add GPU rasterization and atlas memory overhead. Final Stage 2 go/no-go requires extending `scripts/tui-redraw-bench.mjs` (which currently only runs DOM and WebGL arms and samples a WebContent PID) with a native GPUI arm and running interleaved live-window A/B measurements on macOS.

---

## 3. GPUI Strengths (What Worked Well)

1. **No webview or WebGL context loss:** Native rendering eliminates WKWebView/WebKit process crashes, WebGL context eviction under multi-pane GPU slot pressure (`gpuSlots.cap.test.ts`), and DOM/canvas fallback churn.
2. **No JSON IPC or base64 round-trip:** `crates/waylode-gpui-term/src/ptyd.rs` speaks `waylode-ptyd` `PROTOCOL = 6` (`ptyd-v6.sock`) directly over a Unix domain socket with raw binary payloads (4-byte BE header length + JSON header + 4-byte BE payload length + raw bytes), bypassing the Tauri webview IPC bridge and JS main-thread marshaling.
3. **Significantly lower RSS and idle CPU:** Resident memory stayed flat at **~11.54 MiB** across all 7 runs (IQR `0.0078 MiB`) and idle CPU averaged **0.0215% of one core**, compared to the baseline overhead of a WebContent process hosting Svelte + `@xterm/xterm` + WebGL atlases.
4. **Shared VT state core (`waylode-vt`):** Reusing `src-tauri/crates/waylode-vt` directly in Rust gives the terminal pane all 6 Waylode VT correctness fixes (`keep_wrap_flag`, `ed2_in_place`, `sgr21_double_underline`, `ed1_first_row`, `end_pending_wrap`, `dch_clamp_count`) with zero JS/Rust state duplication.

---

## 4. GPUI Weaknesses, Risks, and Gaps (What Hurts)

1. **Pre-1.0 API churn (`gpui = "=0.3.0"`):** GPUI is still pre-1.0 and breaks source compatibility between minor releases. Even within `0.3.0`, `ScrollWheelEvent` / `on_scroll_wheel` were deprecated for `ScrollEvent` / `on_scroll`, and `ShapedLine::paint` changed from 4 to 6 arguments (`TextAlign` + `Option<Pixels>`). Pinning `=0.3.0` prevents silent breakage today but increases upgrade friction.
2. **No MSRV guarantee:** Upstream GPUI tracks recent Rust toolchains without a formal MSRV policy, creating potential toolchain-pin friction against Waylode's pinned `rust-toolchain.toml` (`1.100.0`) and `src-tauri` dependency graph.
3. **Manual IME composition wiring:** Unlike a browser `<textarea>` or xterm's hidden composition input, GPUI requires manually implementing `gpui::EntityInputHandler` (`text_for_range`, `selected_text_range`, `marked_text_range`, `unmark_text`, `replace_text_in_range`, `replace_and_mark_text_in_range`, `bounds_for_range`, `character_index_for_point`) and painting preedit underlines ourselves. CJK/dead-key IME edge cases across macOS/Linux/Windows become our maintenance burden.
4. **Manual AccessKit accessibility wiring:** GPUI 0.3.0 exposes `Element::a11y_role`, `Element::write_a11y_info`, and `a11y_synthetic_children`, but provides no built-in terminal screen-reader model. Exposing live output, scrollback navigation, cursor tracking, selection announcements, and find-bar focus to VoiceOver/NVDA/Orca requires maintaining a custom AccessKit tree.
5. **Windows `waylode-ptyd` transport gap:** On `main`, `waylode-ptyd` communicates over Unix domain sockets (`ptyd-v6.sock`). Until Windows named-pipe / ConPTY daemon transport is shipped and verified on `main`, a direct `waylode-ptyd` GPUI client cannot run on Windows without falling back to an in-process ConPTY backend.
6. **Future Stage 3 web-ecosystem & `packages/waylode-core` loss:** Stage 1 only replaces the *terminal pane*. Extending GPUI to Stage 3 (non-terminal workbench views) would lose mature web libraries currently used in the Tauri/Svelte shell (Mermaid diagrams, Markdown/KaTeX rendering, rich CSS layout, browser devtools/Playwright harnesses) and would force rewriting or bridging the shared `packages/waylode-core` TypeScript domain logic.
7. **Heavy native build footprint:** Even isolated, `gpui = "=0.3.0"` + `gpui_platform = "=0.3.0"` pulls ~400 crates (wgpu, naga, cosmic-text, skrifa, harfrust, xkbcommon/wayland/x11 on Linux) and requires `libxkbcommon-dev` / `libxkbcommon-x11-dev` on Linux CI runners.

---

## 5. Stage 2 Exit Criteria (Before Any `src-tauri` Integration)

Before promoting GPUI beyond this isolated crate:
1. Extend `scripts/tui-redraw-bench.mjs` (currently DOM and WebGL arms only, sampling a WebContent PID) with a native GPUI arm that samples the native renderer process and consumes live paint-to-paint `OSC 7700` frame intervals, then run `redraw`, `flood`, and `idle` (`N >= 7` interleaved runs) on macOS Metal comparing `waylode-gpui-term` against the shipping WebKit/WebGL terminal pane.
2. Validate macOS Japanese/Chinese/Korean IME composition (`EntityInputHandler`) and VoiceOver AccessKit navigation in a live window.
3. Resolve the Windows `waylode-ptyd` transport story (named pipes + ConPTY) or explicitly scope GPUI terminal hosting to Unix first.
4. Keep non-terminal workbench panes (Markdown/Mermaid/Code/Diff/Tasks) in the existing Svelte + `packages/waylode-core` architecture unless a separate Stage 3 cost/benefit review justifies replacing them.
