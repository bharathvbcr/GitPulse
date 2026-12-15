# GPUI Stage-Gate Tradeoff Ledger

This ledger is the single decision record for evaluating whether Waylode should move past Stage 1 (an isolated GPUI terminal spike in `experiments/gpui-terminal/`) into broader GPUI desktop adoption. It records both the real architectural gains GPUI would unlock and the concrete ecosystem, accessibility, rendering, and cross-platform costs it introduces.

## Stage-Gate Status

| Stage | Scope | Status | Gate Owner |
| --- | --- | --- | --- |
| **Stage 1** | Isolated GPUI terminal spike in [`experiments/gpui-terminal/`](../experiments/gpui-terminal/Cargo.toml) on top of [`waylode-vt`](../src-tauri/crates/waylode-vt/Cargo.toml) and [`waylode-ptyd`](../src-tauri/src/bin/waylode-ptyd.rs) | **Active** | Repository owner |
| **Stage 2** | GPUI desktop shell or porting non-terminal views | **BLOCKED** — pending Stage 1 benchmarks, parity verification, and explicit owner sign-off | Repository owner |
| **Stage 3** | Replacing the shipping Tauri desktop shell (`waylode`) | **BLOCKED** — pending Stage 1 and Stage 2 owner sign-off | Repository owner |

> **Hard boundary during Stage 1:** Do not add `gpui`, `gpui_platform`, or any GPUI transitive crate to [`src-tauri/Cargo.toml`](../src-tauri/Cargo.toml) or [`src-tauri/Cargo.lock`](../src-tauri/Cargo.lock). Do not wrap Svelte in `wry` or port non-terminal views. CI enforces this boundary via [`scripts/gpui-isolation-contract.test.ts`](../scripts/gpui-isolation-contract.test.ts).

---

## GPUI Strengths (What Waylode Would Remove)

1. **Eliminates the 8-crate vendored Tauri fork and 49,142-byte patch**
   - Today `src-tauri` carries 8 locally vendored framework crates (`tauri`, `tauri-runtime`, `tauri-runtime-wry`, `wry`, `tao`, `muda`, `notify`, `libappindicator-sys`) tracking 22 changed files in [`src-tauri/framework/PATCHES.json`](../src-tauri/framework/PATCHES.json) alongside the 49,142-byte patch in [`src-tauri/framework/changes.patch`](../src-tauri/framework/changes.patch), pinned via `[patch.crates-io]` in [`src-tauri/Cargo.toml`](../src-tauri/Cargo.toml) (`L575-L594`).
   - Replacing the Tauri shell removes the ongoing GTK3 0.19 / GLib 0.22 consumer port and macOS native lifecycle fork maintenance burden.

2. **Eliminates `macos-private-api` vibrancy and private 120 Hz WebKit workarounds**
   - Today `src-tauri/Cargo.toml:L98` enables `tauri`'s `macos-private-api` feature so `wry/transparent` compiles `setOpaque(false)` for macOS glass/vibrancy ([`docs/MACOS_APPEARANCE.md` `L188-L233`](./MACOS_APPEARANCE.md)). As documented there, enabling `macos-private-api` **forfeits Mac App Store acceptance**.
   - Achieving 120 Hz rendering inside `WKWebView` currently requires runtime private Objective-C selector lookups (`+[WKPreferences _features]`, `-[WKPreferences _setEnabled:forFeature:]`) to disable `PreferPageRenderingUpdatesNear60FPSEnabled` ([`docs/MACOS_APPEARANCE.md` `L328-L369`](./MACOS_APPEARANCE.md)).
   - A native GPU-accelerated renderer (GPUI on Metal/DirectX/Vulkan) renders at native display refresh rates without private WebKit APIs or `WKWebView` transparency hacks.

3. **Eliminates the 473-command JSON IPC bridge and frontend event subscriptions**
   - The current Tauri desktop app registers **473** `#[tauri::command]` handlers in `tauri::generate_handler![]` ([`src-tauri/src/lib.rs` `L673-L1149`](../src-tauri/src/lib.rs)) plus **35** frontend `listen` event subscription sites across the webview/frontend surface, requiring JSON serialization, capability ACL maintenance, and Rust/TypeScript contract checks on every boundary change.
   - Native Rust UI calls Rust state and services directly without JSON IPC round-trips.

---

## GPUI Weaknesses and Ecosystem Gaps (What Waylode Would Pay or Lose)

1. **Pre-1.0 crate maturity, no MSRV guarantee, and `[patch.crates-io]` collision risk**
   - [`gpui` on crates.io](https://crates.io/crates/gpui) is pre-1.0 with breaking API changes, no MSRV guarantee, and optional `[patch.crates-io]` dependency forks.
   - Merging GPUI into `src-tauri/Cargo.toml` before Stage 1 sign-off risks colliding with the existing `[patch.crates-io]` table (`src-tauri/Cargo.toml:L575-L594`) and forcing a toolchain bump away from the pinned `1.100.0` in [`rust-toolchain.toml`](../rust-toolchain.toml).

2. **Early-stage screen-reader accessibility (AccessKit)**
   - GPUI's screen-reader accessibility support via AccessKit is still early-stage across Windows, Linux, and macOS VoiceOver — tracked in [Zed accessibility issue #41138](https://github.com/zed-industries/zed/issues/41138).
   - By contrast, the shipping WebView + Svelte shell inherits mature OS accessibility trees from WebKit/WebView2/WebKitGTK.

3. **Custom native IME composition wiring**
   - GPUI does not provide turnkey browser-grade IME text input; applications must explicitly implement and wire `EntityInputHandler` and platform text-input traits ([`gpui` docs on docs.rs](https://docs.rs/gpui)) for CJK composition, dead keys, accent popups, and marked-text ranges.

4. **Embedded browser panes still require `wry`**
   - Waylode's loopback browser preview embeds up to 8 incognito loopback `WKWebView` panes via raw `wry::WebViewBuilder` in [`src-tauri/src/browser/pane.rs`](../src-tauri/src/browser/pane.rs) (`L43-L144`).
   - GPUI has no native embedded webview; adopting GPUI does **not** eliminate `wry` unless browser panes are dropped or hosted via a separate `wry`/platform webview bridge.

5. **Rich Markdown HTML rendering and Mermaid gap**
   - Waylode renders rich Markdown documents via `cmd_markdown_render` (`markdev-html`), injecting sanitized HTML directly into [`src/lib/components/MarkdownContent.svelte`](../src/lib/components/MarkdownContent.svelte) (`L99`: `{@html prepared}`).
   - [`package.json`](../package.json) (`L77-L101`) currently ships **0** Mermaid JS renderers — `markdev-html` styles Mermaid code blocks with CSS labels only ([`src-tauri/vendored/markdev-html/src/lib.rs`](../src-tauri/vendored/markdev-html/src/lib.rs) `L2802`).
   - GPUI has no HTML renderer; replacing the WebView shell requires building or adopting a native GPUI Markdown/table/math/diagram layout renderer.

6. **Drops TypeScript sharing with `apps/mobile`**
   - The Expo mobile companion (`apps/mobile`) depends directly on the shared TypeScript package `@waylode/core` ([`apps/mobile/package.json`](../apps/mobile/package.json) `L19`, [`packages/waylode-core/package.json`](../packages/waylode-core/package.json) `L1-L27`, watched by Metro in [`apps/mobile/metro.config.js`](../apps/mobile/metro.config.js) `L10-L11`).
   - Mobile consumes `@waylode/core/client` in [`apps/mobile/src/client/ControlPlaneClient.ts`](../apps/mobile/src/client/ControlPlaneClient.ts) (`L1-L6`) and `@waylode/core/diff` in [`apps/mobile/src/diff/mobileDiff.ts`](../apps/mobile/src/diff/mobileDiff.ts) (`L7-L14`).
   - Moving desktop UI to Rust/GPUI removes shared TypeScript presentation/client logic between desktop and `apps/mobile` unless `packages/waylode-core` is maintained separately or replaced with UniFFI bindings.

---

## Stage 1 Entry Criteria

All Stage 1 entry criteria are enforced by automated checks:

- [x] Standalone Cargo workspace exists at [`experiments/gpui-terminal/Cargo.toml`](../experiments/gpui-terminal/Cargo.toml) with its own [`Cargo.lock`](../experiments/gpui-terminal/Cargo.lock), excluded from `src-tauri/Cargo.toml`.
- [x] `experiments/gpui-terminal/` links [`src-tauri/crates/waylode-vt`](../src-tauri/crates/waylode-vt/Cargo.toml) by local path and speaks the existing [`waylode-ptyd`](../src-tauri/src/bin/waylode-ptyd.rs) Unix socket protocol (`src-tauri/src/terminal/host/proto.rs`).
- [x] [`scripts/gpui-isolation-contract.test.ts`](../scripts/gpui-isolation-contract.test.ts) runs in CI (`Frontend` job in [`.github/workflows/ci.yml`](../.github/workflows/ci.yml)) and rejects any `gpui` crate in `src-tauri/Cargo.toml` or `src-tauri/Cargo.lock`.
- [x] Shipping build invariants remain intact: `bun run check:headless`, `bun run check:headless-tests`, `bun run check:ipc`, root [`rust-toolchain.toml`](../rust-toolchain.toml) (`1.100.0`), `src-tauri/Cargo.toml` `[patch.crates-io]`, and `packages/waylode-core` exports for `apps/mobile` are untouched.

## Stage 1 Exit Criteria (Required Before Unblocking Stage 2 or Stage 3)

Stage 2 and Stage 3 remain **BLOCKED** until every item below is measured, documented, and explicitly signed off by the repository owner:

- [ ] **Measured terminal benchmarks:** Side-by-side latency, throughput, scroll FPS, and memory footprint comparison of the GPUI terminal spike (`experiments/gpui-terminal/`) against the shipping `xterm.js` + `WKWebView` terminal on identical `waylode-vt` + `waylode-ptyd` workloads.
- [ ] **Protocol & VT parity:** End-to-end attach, output streaming, flow-control `ack`, resize, keystroke input, and scrollback extraction over `waylode-ptyd` with zero regressions to `waylode-vt` invariants.
- [ ] **IME & accessibility assessment:** Verified `EntityInputHandler` IME composition prototype (CJK + dead keys + clipboard) and explicit owner decision accepting or mitigating GPUI's AccessKit accessibility status ([Zed #41138](https://github.com/zed-industries/zed/issues/41138)).
- [ ] **Mitigation plan for non-terminal gaps:** Concrete decision on embedded browser panes (`wry`), rich Markdown rendering (`markdev-html`), and mobile code sharing (`packages/waylode-core` / `apps/mobile`).
- [ ] **Explicit owner sign-off:** Written approval from the repository owner recorded in this ledger before any `gpui` dependency is allowed into `src-tauri/Cargo.toml` or any Stage 2 work begins.
