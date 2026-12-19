# Stage 1 Decision Memo: Standalone GPUI Terminal Pane (`crates/waylode-gpui-term`)

**Status:** Stage 1 prototype & parity evaluation complete (strictly isolated outside `src-tauri/`).
**Pinned GPUI:** `gpui = "=0.3.0"`, `gpui_platform = "=0.3.0"`.
**Terminal Host Protocol:** `waylode-ptyd` `PROTOCOL = 6` (`ptyd-v6.sock`).
**Benchmark Data:** `docs/perf-data/stage1-gpui-terminal-bench.json` & `docs/perf-data/stage1-gpui-terminal-bench.md`.

---

## 1. Executive Summary

Stage 1 built a standalone, strictly isolated GPUI terminal pane (`crates/waylode-gpui-term`) backed by `waylode-vt` (`alacritty_terminal` + Waylode's 6 VT wrapper fixes) and direct `waylode-ptyd` `PROTOCOL = 6` Unix-socket framing, without touching `src-tauri/Cargo.toml` or `src-tauri/Cargo.lock`.

The shared cross-engine parity fixture corpus (`crates/waylode-gpui-term/fixtures/stage1-parity-fixtures.json`) passes identically in both `crates/waylode-gpui-term` (`cargo test`) and `@xterm/xterm` (`src/lib/terminal/gpuiParityFixtures.test.ts` via Vitest) with zero unattributed divergences across scrollback policy/bottom-pinning, selection/copy normalization, soft-wrap search caps, and Unicode 11 wide/combining widths.

`scripts/tui-redraw-bench.mjs` now supports the native `gpui` arm alongside `dom` and `webgl`, accepts `--renderer-pid <pid>` (retaining `--webcontent-pid` as a compatible alias), samples resident memory (`rss_mib` via `ps -o rss=`) alongside main-thread and process CPU time, evaluates configurable `--baseline` / `--candidate` arm pairs (defaulting to `dom` vs `webgl`), and prints repeated-run spread statistics (`min`, `p25`, `median`, `p75`, `iqr`, `p95`, `max`) with fail-closed gates. In `crates/waylode-gpui-term`, the `waylode-ptyd` reader thread now wakes `TerminalPaneView` on incoming PTY bytes and session status transitions via `PtyWakeSignal`, and `TerminalGridElement::paint` drives continuous animation frames (`window.request_animation_frame()`) while the `OSC 7700` `FrameProbe` is active so live paint-to-paint intervals are recorded cleanly without stale pre-probe idle gaps.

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

### 2.2 Live-Window macOS Metal A/B (`webgl` vs `gpui`, `N >= 7` Interleaved Runs)

**Status:** Harness and GPUI live repaint wiring complete; live macOS Metal capture pending on an attended macOS host (cannot be executed from headless Linux `x86_64`).

**Capture procedure (on macOS, same machine and display, release `waylode-gpui-term` vs shipping xterm.js WebGL pane):**

```bash
# 1. Build release waylode-gpui-term (isolated outside src-tauri/)
cargo build --release --manifest-path crates/waylode-gpui-term/Cargo.toml

# 2. Run 7 interleaved rounds (A B, B A, ...) for redraw, flood, and idle inside each live terminal session
node scripts/tui-redraw-bench.mjs --mode redraw --arm webgl --transparency true \
  --renderer-pid <webcontent_pid> --out tmp/stage1-ab.jsonl
node scripts/tui-redraw-bench.mjs --mode redraw --arm gpui \
  --renderer-pid <gpui_pid> --out tmp/stage1-ab.jsonl
# Repeat with --mode flood and --mode idle for 7 interleaved rounds per arm

# 3. Evaluate Stage 1 gate verdict and full spread (exits 0=ships, 1=misses, 2=undecided)
node scripts/tui-redraw-bench.mjs --summarize tmp/stage1-ab.jsonl --baseline webgl --candidate gpui
```

| Metric (Arm) | min | p25 | median | p75 | iqr | p95 | max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Redraw main-thread CPU (s) — `webgl` | *pending* | *pending* | *pending* | *pending* | *pending* | *pending* | *pending* |
| Redraw main-thread CPU (s) — `gpui` | *pending* | *pending* | *pending* | *pending* | *pending* | *pending* | *pending* |
| Redraw frame p95 (ms) — `webgl` | *pending* | *pending* | *pending* | *pending* | *pending* | *pending* | *pending* |
| Redraw frame p95 (ms) — `gpui` | *pending* | *pending* | *pending* | *pending* | *pending* | *pending* | *pending* |
| Redraw dropped-frame fraction — `webgl` | *pending* | *pending* | *pending* | *pending* | *pending* | *pending* | *pending* |
| Redraw dropped-frame fraction — `gpui` | *pending* | *pending* | *pending* | *pending* | *pending* | *pending* | *pending* |
| DSR input latency proxy p95 (ms) — `webgl` | *pending* | *pending* | *pending* | *pending* | *pending* | *pending* | *pending* |
| DSR input latency proxy p95 (ms) — `gpui` | *pending* | *pending* | *pending* | *pending* | *pending* | *pending* | *pending* |
| Resident memory RSS (MiB) — `webgl` | *pending* | *pending* | *pending* | *pending* | *pending* | *pending* | *pending* |
| Resident memory RSS (MiB) — `gpui` | *pending* | *pending* | *pending* | *pending* | *pending* | *pending* | *pending* |
| Flood throughput (MiB/s) — `webgl` | *pending* | *pending* | *pending* | *pending* | *pending* | *pending* | *pending* |
| Flood throughput (MiB/s) — `gpui` | *pending* | *pending* | *pending* | *pending* | *pending* | *pending* | *pending* |
| Idle CPU (% of 1 core) — `webgl` | *pending* | *pending* | *pending* | *pending* | *pending* | *pending* | *pending* |
| Idle CPU (% of 1 core) — `gpui` | *pending* | *pending* | *pending* | *pending* | *pending* | *pending* | *pending* |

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
1. Execute the `N >= 7` interleaved live-window macOS Metal A/B runs (`redraw`, `flood`, and `idle`) using `scripts/tui-redraw-bench.mjs --arm webgl|gpui --renderer-pid <pid>` and `--summarize ... --baseline webgl --candidate gpui`, populate Section 2.2 with the measured spread table, and verify an exit-0 verdict.
2. Validate macOS Japanese/Chinese/Korean IME composition (`EntityInputHandler`) and VoiceOver AccessKit navigation in a live window.
3. Resolve the Windows `waylode-ptyd` transport story (named pipes + ConPTY) or explicitly scope GPUI terminal hosting to Unix first.
4. Keep non-terminal workbench panes (Markdown/Mermaid/Code/Diff/Tasks) in the existing Svelte + `packages/waylode-core` architecture unless a separate Stage 3 cost/benefit review justifies replacing them.
