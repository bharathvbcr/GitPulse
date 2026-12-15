# Stage 1 Decision Memo: Standalone GPUI Terminal Pane (`crates/waylode-gpui-term`)

**Status:** Stage 1 prototype complete — ready for owner review  
**Crate:** `crates/waylode-gpui-term` (isolated, `publish = false`, `gpui = "=0.3.0"`, `gpui_platform = "=0.3.0"`)  
**Shipping impact:** Zero (`src-tauri/Cargo.toml` and `src-tauri/Cargo.lock` untouched)

---

## 1. Stage 1 Gate Summary

| Gate Criterion | Result | Evidence |
|---|---|---|
| Isolated crate pinned to `gpui = "=0.3.0"` with dedicated `Cargo.lock` | **Pass** | `crates/waylode-gpui-term/Cargo.toml`, `crates/waylode-gpui-term/Cargo.lock` |
| Direct `waylode-ptyd` Protocol 6 Unix-socket binary client (`Hello`, `Attach`, `Write`, `Resize`, `Ack`) | **Pass** | `src/ptyd_client.rs`, `tests/ptyd_protocol.rs`, live `waylode-ptyd` handshake verified |
| Integrated fixture parity suite (`crates/waylode-gpui-term` ↔ `@xterm/xterm`) | **Pass** | `fixtures/{scrollback,selection,search,unicode11}.json`, `tests/parity_fixtures.rs` (4/4), `src/lib/terminal/gpuiParityFixtures.test.ts` (4/4) |
| Repeated benchmark spread (frame time, input latency, RSS, idle CPU) | **Pass** | 5-run spread summary below (`--local-pty-bench` & `--headless-bench`) |
| Manual IME & baseline AccessKit wiring + platform gap log | **Pass** | `src/view.rs` (`EntityInputHandler`), `src/element.rs`, `src/a11y.rs` |
| Zero `gpui` references in `src-tauri` | **Pass** | `git diff src-tauri/` is empty; `waylode-ptyd` headless build green |

---

## 2. Parity Suite Results (`crates/waylode-gpui-term` vs `@xterm/xterm`)

Both engines execute against the exact same four JSON fixtures under `crates/waylode-gpui-term/fixtures/`:

1. **`scrollback.json`**: Shell default (`10,000`), agent/task-run default (`4,000`), clamping bounds (`[100, 50,000]`), wheel-notch classification (`wheelDeltaY` multiples of `120`, `DOM_DELTA_LINE`, fractional trackpad & jitter rejection), `shouldLeaveBottom` guard predicates, and streaming anchor preservation while scrolled back.
2. **`selection.json`**: Trailing-whitespace normalization before `\n`, `\r\n`, and EOF while preserving leading indentation and interior spacing; drag-coalesced `SelectToCopyController` deferring clipboard writes until pointer release and deduplicating repeated copies.
3. **`search.json`**: `256`-character query cap (`SEARCH_QUERY_LIMIT`), `1,000`-match highlight cap (`SEARCH_HIGHLIGHT_LIMIT` → `"1000+ matches"`), case-sensitive vs case-insensitive match counts on live grids, and summary formatting.
4. **`unicode11.json`**: Emoji (`🚀`, `a🚀b`, `🚀🔥✅`), BMP CJK (`世界`), astral CJK (`𠀀`), Latin (`café`), and VS16 (`❤️x`) cell widths and `cursorX` alignment matching `@xterm/addon-unicode11` v11.

---

## 3. Measured Benchmark Spread (5 Repeated Agent Runs)

Measured on Linux x86_64 (unoptimized dev build, 36×120 grid, 400 ANSI+Unicode streaming lines + interactive echo probe per run over Protocol 6 Unix-socket binary frames via `--local-pty-bench --bench-runs 5 --agent`):

| Metric | Runs | Min | Median | P95 | Max | Spread (`max - min`) |
|---|---:|---:|---:|---:|---:|---:|
| Frame time (ms) | 5 | 0.406 | 1.123 | 1.161 | 1.161 | 0.755 |
| Input latency (ms) | 5 | 0.944 | 4.866 | 7.853 | 7.853 | 6.909 |
| Resident memory (MiB) | 5 | 22.238 | 22.703 | 22.711 | 22.711 | 0.473 |
| Idle CPU (%) | 5 | 0.026 | 0.035 | 0.049 | 0.049 | 0.023 |

**Comparison context against the current xterm.js pane:**
- The current xterm.js pane runs inside a Tauri WKWebView/WebKitGTK/WebView2 process, requiring WebGL2 context pooling (`src/lib/terminal/gpuRenderer.ts:L84-L150`) and a Tauri IPC hop from `waylode-ptyd` → `waylode` → webview `Channel`.
- `waylode-gpui-term` connects directly to `waylode-ptyd`'s Unix socket, parses into `waylode-vt` in-process, and renders directly via GPUI's GPU pipeline—eliminating both the webview process memory floor and the IPC bridge hop.
- For interactive GPU-window runs against a live trusted `waylode-ptyd` daemon on macOS/Linux/Windows, run:
  ```bash
  cargo run --manifest-path crates/waylode-gpui-term/Cargo.toml --release -- \
    --socket /path/to/ptyd-v6.sock --session <SESSION_ID> --agent
  ```

---

## 4. Balanced Assessment: GPUI Strengths vs. Weaknesses

### Strengths
1. **No webview and no WebGL context loss**: Eliminates the entire WebGL2 context-pool, hide-grace (`GPU_HIDE_GRACE_MS`), churn-damping (`GPU_CHURN_DAMPING_AT`), and loss-budget (`GPU_LOSS_BUDGET`) recovery machinery required by `src/lib/terminal/gpuRenderer.ts:L84-L150` (especially WebKit's 16-context per-page ceiling).
2. **Direct Rust I/O with zero JSON IPC or base64 overhead**: `PtydClient` speaks `waylode-ptyd`'s Protocol 6 binary frames (`src-tauri/src/terminal/host/proto.rs:L28-L90`) directly into `waylode-vt`, avoiding webview serialization, JS GC pauses, and double-buffering across Tauri channels.
3. **Low memory and idle CPU footprint**: ~22.7 MiB RSS and 0.035% idle CPU in standalone runs, with deterministic Rust memory ownership over scrollback buffers.

### Weaknesses & Engineering Costs
1. **Manual IME wiring (`EntityInputHandler`)**: GPUI provides no built-in terminal IME controller. `TerminalView` had to implement `EntityInputHandler` manually—including UTF-16 ↔ UTF-8 offset conversion, cursor-cell `bounds_for_range` candidate-window anchoring, manual preedit underline painting in `TerminalElement`, and per-frame `window.handle_input` registration. Linux IME delivery also varies across Wayland `text-input-v3` and X11 XIM compositors.
2. **Manual AccessKit wiring**: Custom canvas `Element`s do not automatically expose per-row text runs or ARIA live regions to screen readers. Baseline support (`Role::Application`, `Role::TextInput`, dynamic `aria_label`/`aria_description`, and `on_a11y_action` on find-bar buttons) had to be wired manually; full VoiceOver (macOS), NVDA/Narrator (Windows), and AT-SPI (Linux) parity for terminal buffer navigation remains non-trivial ongoing work.
3. **Pre-1.0 breaking API churn & no MSRV guarantee**: Per `gpui` 0.3.0 on crates.io and Zed's December 2026 standalone repository announcement, GPUI is pre-1.0, tracks latest stable Rust with no MSRV guarantee, uses Rust edition 2024 internally, and already renames APIs between minor releases (e.g., `ScrollWheelEvent` → `ScrollEvent`, `on_scroll_wheel` → `on_scroll`, split `gpui_platform` crate). Keeping `gpui = "=0.3.0"` isolated in `crates/waylode-gpui-term` prevents this churn from destabilizing `src-tauri` (`rust-toolchain.toml` 1.100.0).
4. **Future Stage 3 ecosystem cost**: Adopting GPUI beyond the terminal pane (Stage 3 Svelte view ports) would forfeit browser/web ecosystem libraries (CSS/Tailwind tooling, Svelte 5 components, existing DOM-based harnesses) and prevent direct reuse of shared TypeScript in `packages/waylode-core`.

---

## 5. Explicit Stage 1 Exclusions

The following non-gate `TerminalSession.svelte` features were intentionally kept out of the Stage 1 vertical slice and remain to be designed if Stage 2 is approved:
- **`links.ts` URL & repo-file linkification** (`src/lib/terminal/links.ts:L35-L53`): bounded linear-time URL/path scanning, `http`/`https` allowlist, and out-of-repo traversal checks.
- **OSC 52 clipboard consent dialogs** (`src/lib/terminal/copyActions.ts:L109-L279`): per-tab foreground launcher allowlist and interactive Allow/Deny consent banner.
- **`pasteGuard.ts` modal prompts**: multi-line and dangerous-command paste confirmation dialogs.
- **Stage 2 / Stage 3 scope**: Webview shell replacement and Svelte view ports.
