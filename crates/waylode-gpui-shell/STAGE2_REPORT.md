# Stage 2 GPUI + `wry` Shell Evaluation Report

## 1. Scope & Isolation

`crates/waylode-gpui-shell` is an isolated, non-shipping Stage 2 prototype of the
GPUI migration. It carries its own `Cargo.toml` and `Cargo.lock`, pins
`gpui = "=0.3.0"` and `wry = "=0.58.2"`, and has **zero** dependency on
`src-tauri/`, `tauri`, or the vendored `src-tauri/framework/` fork. The shipping
Tauri desktop app (`src-tauri/Cargo.toml` and `src-tauri/Cargo.lock`) remains
untouched and 100% shippable.

### Architecture

1. **GPUI Root + `wry` Child WebView (`src/handle.rs`, `src/shell.rs`)**:
   - `ShellRoot` implements `gpui::Render`.
   - `HostHandle::from_gpui_window` extracts a `raw_window_handle::WindowHandle`
     from `&gpui::Window` (which implements `HasWindowHandle` in `gpui 0.3.0`)
     and classifies it (`AppKit`, `Win32`, `X11`, `Wayland`, or `Headless`).
   - `attach_wry_webview` builds a `wry::WebView` child via
     `wry::WebViewBuilder::build_as_child(&host_handle)`, injecting
     `window.__WAYLODE_GPUI_BRIDGE__` before the Svelte bundle loads.
   - `HeadlessShell` (`--headless-bridge`) exercises the full command/event
     bridge, `wry` init script, and IPC envelope handler in display-less Linux
     CI sandboxes without requiring X11, Wayland, or `libwebkit2gtk-4.1-dev`.
2. **Direct Rust Command & Event Bridge (`src/bridge.rs`, `src/lib/ipc/gpuiBridge.ts`)**:
   - First migrated command family: **Diagnostics, Health & Platform** (12
     commands: `cmd_host_platform`, `cmd_get_accessibility_display`,
     `cmd_diagnostic_log_tail`, `cmd_diagnostic_persisted_log`,
     `cmd_diagnostic_log_files`, `cmd_diagnostic_log_forward`,
     `cmd_diagnostic_set_detailed`, `cmd_degraded_subsystems`,
     `cmd_daemon_status`, `cmd_crash_safe_mode_status`,
     `cmd_idle_memory_settings`, `cmd_idle_memory_settings_save`).
   - Two typed event channels: `gitpulse-accessibility-display`
     (`AccessibilityDisplay`) and `host-load-pulse` (`HostLoadPulseEvent`).
   - `src/lib/ipc/gpuiBridge.ts` feature-detects `window.__WAYLODE_GPUI_BRIDGE__`
     and transparently routes bridged commands to `bridge.dispatch` when running
     inside `waylode-gpui-shell`, falling back with zero arity change to Tauri
     `invoke` in the shipping app.

---

## 2. Measured Repeated-Run Benchmark Results

Full raw data and per-run samples are stored in
[`docs/perf-data/stage2-gpui-shell-bench.json`](../../docs/perf-data/stage2-gpui-shell-bench.json)
and
[`docs/perf-data/stage2-gpui-shell-bench.md`](../../docs/perf-data/stage2-gpui-shell-bench.md)
(9 repeated runs × 5,000 command round-trips + 5,000 event dispatches per run,
`linux/x86_64` release build, 100 ms idle CPU window per run):

| Metric | Direct Rust Bridge (Median, IQR) | Tauri JSON IPC Baseline (Median, IQR) | Speedup |
| --- | ---: | ---: | ---: |
| Command round-trip `p50` | **0.053 µs** (IQR 0.001) | **2.562 µs** (IQR 0.013) | **48.34×** |
| Command round-trip `p95` | **0.390 µs** (IQR 0.014) | **4.382 µs** (IQR 0.313) | **11.24×** |
| Event dispatch `p50` | **0.090 µs** (IQR 0.001) | **2.178 µs** (IQR 0.033) | **24.20×** |
| Event dispatch `p95` | **0.092 µs** (IQR 0.002) | **2.331 µs** (IQR 0.057) | **25.34×** |
| Peak Resident Memory (`Peak RSS`) | **1.723 MiB** (IQR 0.039) | — (headless process, `peak_rss_vm_hwm`; excludes live WebView renderer) | — |
| Idle CPU | **0.083%** (IQR 0.006) | — | — |

> **Measurement caveat**: The direct Rust bridge numbers measure native GPUI
> view ↔ Rust backend calls (zero JSON). Calls originating inside the hosted
> Svelte `wry` webview still pay `wry::ipc` string framing until individual
> views migrate to native GPUI. Likewise, the 1.72 MiB RSS reflects the
> headless shell process; embedding a live WKWebView/WebView2/WebKit2GTK
> renderer adds the platform webview's own memory footprint.

---

## 3. Strengths of GPUI + `wry`

1. **Eliminates the vendored Tauri fork (`src-tauri/framework/`)**:
   - The shipping Tauri build currently carries locally patched copies of
     `tauri`, `tauri-runtime`, `tauri-runtime-wry`, `tao`, `wry`, `muda`,
     `notify`, and `libappindicator-sys` (plus `framework/PATCHES.json`) to
     reconcile GTK3 0.19 / GLib 0.22 and macOS vibrancy details.
   - `crates/waylode-gpui-shell` builds cleanly from upstream crates.io
     (`gpui = "=0.3.0"`, `wry = "=0.58.2"`) with zero `[patch.crates-io]`
     overrides and zero `tauri*` crates in `Cargo.lock`.
2. **Eliminates `generate_handler![]` macro bloat and JSON IPC overhead for bridged families**:
   - `src-tauri/src/lib.rs` registers 473 commands inside a single
     `tauri::generate_handler![...]` macro invocation, coupled to
     `capabilities/default.json` ACL generation in `build.rs`.
   - `DirectBridge::dispatch` replaces macro-generated string routing and
     request/response JSON serialization with an exhaustive Rust `match` over
     typed `BridgeCommand` / `BridgeResponse` enums (~48× lower p50 latency for
     native callers, ~24× lower p50 for typed events).
3. **Incremental strangler-fig migration path**:
   - Hosting the existing Svelte frontend inside `wry` while moving one command
     family at a time onto `DirectBridge` (and later native GPUI panels) avoids
     a risky big-bang rewrite and keeps the shipping Tauri app unaffected.
4. **Clean headless CI story**:
   - `gpui = "=0.3.0"` compiles on Linux without GTK/WebKit2GTK system headers,
     allowing fast headless Rust unit tests, clippy, and bridge benchmarks in
     standard Linux CI containers.

---

## 4. Weaknesses, Risks, and Operational Quirks

1. **Embedding `wry` inside a GPUI window introduces windowing, focus, IME, and z-order quirks**:
   - **Focus stealing**: Clicking inside the child `WKWebView` / `WebView2` /
     `WebKitWebView` hands OS first-responder / HWND focus to the native
     webview control, bypassing GPUI's `FocusHandle` dispatch tree. Global
     GPUI keyboard shortcuts and command-palette triggers require explicit
     key-event forwarding or native responder interception.
   - **IME & dead-key composition**: CJK / accent composition inside the child
     webview is handled by the OS webview rather than GPUI's `EntityInputHandler`,
     creating split IME state when native GPUI chrome (e.g., titlebar search or
     status strips) sits alongside the embedded webview.
   - **Z-order (airspace) problem**: Native child webviews (`NSView` / `HWND` /
     GTK child) always composite **above** GPUI's Metal/DirectX/Vulkan surface.
     GPUI overlays (modals, popovers, dropdown menus, toasts) cannot draw on
     top of the `wry` child rect without hiding/clipping the webview or hosting
     those overlays in separate native child windows.
   - **Resize synchronization**: Synchronizing `wry::WebView::set_bounds` with
     GPUI layout frames can exhibit 1-frame rubber-banding during live window
     resizes unless bounds updates are throttled/committed inside the platform
     display-link tick.
2. **Pre-1.0 GPUI API churn (`gpui = "=0.3.0"`)**:
   - GPUI is explicitly pre-1.0 and tracks Zed's internal cadence; recent 0.2 →
     0.3 changes split `gpui_platform` out of `gpui`, changed `App`/`Window`
     context signatures, and shifted async executor/render traits. Pinning
     `=0.3.0` insulates Stage 2 from surprise breakage, but upgrading GPUI will
     require dedicated migration passes and cannot assume SemVer stability.
3. **AccessKit accessibility tree bridging across the webview boundary**:
   - GPUI 0.3.0 integrates `accesskit = "0.24"` for native GPUI elements, while
     the embedded `wry` webview exposes its own OS-native accessibility tree
     (`NSAccessibility` / UIA / AT-SPI2). Bridging these two trees into one
     coherent screen-reader navigation order — without breaking VoiceOver/NVDA
     focus announcements when tabbing between GPUI chrome and Svelte DOM — is
     non-trivial and not handled automatically by either `gpui` or `wry`.
4. **Linux `wry` embedding friction (Wayland vs X11 + GTK3/WebKit2GTK)**:
   - On Linux, `wry = "0.58.2"` unconditionally requires `gtk` (GTK3) and
     `webkit2gtk` whenever compiled, and does not support attaching a child
     webview directly to a raw Wayland surface (`WaylandWindowHandle`) without
     a GTK container or XWayland bridge. Stage 2 gates `wry` on Linux behind
     `--features native-webview` so headless CI stays green, which means Linux
     desktop parity remains the highest-risk target for hybrid GPUI+`wry`.

---

## 5. Stage 3 Go / No-Go Criteria

Before promoting any GPUI shell code toward a shipping binary:
1. Validate macOS (`NSView` + `WKWebView`) focus handoff, global shortcut
   interception, IME composition, and resize-bound synchronization on a real
   macOS host.
2. Decide the airspace strategy for overlays (either keep all overlays inside
   the Svelte DOM until full GPUI replacement, or host GPUI overlays in
   borderless child windows).
3. Verify VoiceOver / AccessKit traversal across the GPUI ↔ `wry` boundary.
4. Expand `DirectBridge` to high-frequency streaming families (terminal PTY
   output and git status/diff reads) where eliminating JSON IPC yields the
   largest end-user responsiveness gain.
