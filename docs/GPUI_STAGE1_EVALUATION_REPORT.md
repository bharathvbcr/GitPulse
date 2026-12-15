# Stage 1 GPUI Evaluation Report

- **Status**: Stage 1 Complete — Awaiting Owner Approval Before Any Stage 2 Work
- **Pinned Crate**: `gpui = "=0.3.0"` (crates.io, Rust 2024 edition, Apache-2.0, no MSRV guarantee)
- **Isolated Workspace**: `gpui-stage1/` (`waylode-gpui-facade` + `waylode-gpui-terminal` over `waylode-vt` and headless `waylode-ptyd`)
- **Shipping Tauri App**: Unmodified (`src-tauri/Cargo.toml`, `rust-toolchain.toml`, `src-tauri/deny.toml`, and `scripts/headless-build-contract.test.ts` untouched)
- **Governance Policy**: [docs/GPUI_STAGE1_PATCH_POLICY.md](./GPUI_STAGE1_PATCH_POLICY.md) and `gpui-stage1/PATCHES.json`

---

## 1. Executive Summary

Placing `gpui = "=0.3.0"` behind `waylode-gpui-facade` successfully isolates Stage 1 terminal pane code (`waylode-gpui-terminal`) from pre-1.0 GPUI input, focus, and AccessKit internals while leaving the shipping Tauri and headless `waylode-ptyd` builds untouched.

However, **7 of 8 tracked upstream GPUI 0.3.0 accessibility and IME defects remain open upstream** (only `gpui#200` is fully mitigated in Stage 1 by forbidding `.cached(...)` views in the facade). Windows UIA and Linux AT-SPI screen-reader parity remain **explicitly feature-gated and deferred** (`windows-uia-parity = false`, `linux-atspi-parity = false`).

Leadership should review the measured performance delta, the 8-issue parity ledger, and the plain strengths/weaknesses comparison below before deciding whether to approve Stage 2 (`wry` webview hosting) or hold on Tauri.

---

## 2. Reproducible Benchmark Results

Measured with:

```bash
cargo run --manifest-path gpui-stage1/Cargo.toml --release -p waylode-gpui-terminal -- --probe --bench
```

Workload: `4,000` ANSI-styled PTY chunks × `1,488 B` (`5.68 MiB` total) fed into `waylode_vt::VtCore` (`40 × 120`, `4,000` scrollback), compared against JSON-serialized IPC framing (`serde_json` encode + decode per chunk, representing the `waylode-ptyd` → JSON IPC → xterm.js boundary) plus `500` frames of facade accessibility tree registration:

| Measurement | Result | Notes |
|---|---:|---|
| Direct `waylode-vt` feed (zero JSON IPC hop) | **159.78 ms** (**35.53 MiB/s**) | Raw PTY bytes straight into `VtCore::feed` |
| Simulated JSON IPC + `waylode-vt` feed | **176.57 ms** | **+16.79 ms (+10.5%)** pure JSON framing overhead on ANSI-escaped chunks (before webview bridge copies or JS GC) |
| Facade `TerminalA11yTree` registration (500 frames) | **5,504.04 µs/frame** | Full scrollback line extraction; proves viewport-only a11y virtualization is mandatory before shipping |

---

## 3. Upstream Defect Parity Findings (8 Tracked Issues)

Output from `waylode-gpui-terminal --probe` against `gpui = "=0.3.0"` (default features: `macos_baseline=true`, `windows_uia_parity=false`, `linux_atspi_parity=false`):

| Issue | Platform(s) | Stage 1 Probe | Feature Gate / Policy | Finding |
|---|---|---|---|---|
| [gpui#274](https://github.com/zed-industries/gpui/issues/274) | macOS, Windows, Linux | **FAIL** | `windows-uia-parity=off (deferred)` | Editable text fields (`FindInput`) do not expose value, selection, or caret bounds to AccessKit in `gpui 0.3.0`. |
| [gpui#200](https://github.com/zed-industries/gpui/issues/200) | macOS, Windows, Linux | **PASS** (Mitigated) | `facade:ViewCachePolicy::UncachedRequired` | Facade enforces non-cached views and rejects `.cached(...)`, preventing dropped a11y nodes and window focus resets. |
| [gpui#201](https://github.com/zed-industries/gpui/issues/201) | macOS | **FAIL** | `macos-baseline` | `gpui_macos` reports `AXWindow` as the focused accessibility element instead of the focused terminal control. |
| [gpui#224](https://github.com/zed-industries/gpui/issues/224) | Linux | **FAIL** | `linux-atspi-parity=off (deferred)` | `gpui_linux` static text exposes no AT-SPI `Text` interface, breaking screen-reader browse mode. Deferred risk. |
| [gpui#223](https://github.com/zed-industries/gpui/issues/223) | Linux | **FAIL** | `linux-atspi-parity=off (deferred)` | `gpui_linux` accessible window frame lacks bounds and X11 screen coordinates ignore window position. Deferred risk. |
| [gpui#109](https://github.com/zed-industries/gpui/issues/109) | macOS | **FAIL** | `macos-baseline (facade IME guard active)` | Facade find-bar CJK IME guard (`isComposing \|\| keyCode === 229` + active marked text) passes, but upstream macOS menu bar flicker under Japanese/CJK IME remains open. |
| [gpui#73](https://github.com/zed-industries/gpui/issues/73) | macOS | **FAIL** | `macos-baseline` | Upstream `gpui_macos` does not display the macOS keyboard input source HUD outside text inputs. |
| [gpui#67](https://github.com/zed-industries/gpui/issues/67) | Linux | **FAIL** | `linux-ime (tracked)` | Upstream `gpui_linux` X11 dead-key sequences produce wrong characters (e.g. `ć` instead of `ç`). |

---

## 4. Divergence from Shipping Accessibility Contracts

Deferring Windows UIA and Linux AT-SPI parity creates explicit regressions relative to Waylode's current Tauri + Svelte accessibility baseline:

- **`src/lib/components/accessibility.contract.test.ts:L9-L73`**: Modal `aria-labelledby` titles and `role="group"` / `aria-pressed` segmented controls work across macOS, Windows, and Linux in the shipping webview; GPUI requires manual focus plumbing and lacks Linux AT-SPI text/bounds parity (`gpui#224`, `gpui#223`).
- **`src/lib/ui/themeAccessibility.contract.test.ts:L20-L79`**: Shipping CSS provides `@media (forced-colors: active)` (`outline: 2px solid Highlight`, `CanvasText`) and `@media (prefers-contrast: more)` focus ring thickening; GPUI 0.3.0 provides no automatic equivalent.
- **`src/lib/components/TerminalSession.svelte:L3906-L3964`**: Shipping terminal sessions provide mounted `aria-live="polite"` status announcements and an accessible `role="search"` find bar; GPUI 0.3.0 cannot expose editable find-bar value/selection/caret bounds (`gpui#274`) and misreports macOS focus as `AXWindow` (`gpui#201`).

---

## 5. Plain Statement: Where GPUI Is Stronger and Weaker

### Where GPUI Is Stronger
1. **Direct GPU terminal rendering removes webview transparency workarounds**: Eliminates WKWebView-specific CSS hacks such as `-webkit-text-fill-color` required to keep form text legible over transparent macOS vibrancy (`src/lib/ui/themeAccessibility.contract.test.ts:L81-L90`).
2. **Eliminates the JSON IPC hop between `waylode-ptyd` and xterm.js**: Raw PTY bytes feed directly into `waylode-vt` (`alacritty_terminal`) in Rust, saving at least `10.5%` serialization/deserialization overhead on ANSI-heavy streams even before counting WebView IPC copies and JS garbage collection.
3. **Creates a path to retire the vendored Tauri fork**: Eliminates long-term maintenance of the eight locally ported crates in `src-tauri/framework/` (`src-tauri/Cargo.toml:L96-L98`, `src-tauri/framework/PATCHES.json`).

### Where GPUI Is Weaker
1. **Pre-1.0 breaking APIs with no MSRV guarantee**: [zed-industries/gpui](https://github.com/zed-industries/gpui) tracks latest stable Rust and breaks APIs across pre-1.0 releases, forcing exact-pinning (`=0.3.0`), Rust 2024 edition isolation, and facade maintenance.
2. **Open AccessKit defects across all desktop platforms**: Editable text fields lack value/selection/caret bounds ([gpui#274](https://github.com/zed-industries/gpui/issues/274)), cached views drop accessibility nodes and reset focus ([gpui#200](https://github.com/zed-industries/gpui/issues/200)), macOS reports `AXWindow` instead of the focused control ([gpui#201](https://github.com/zed-industries/gpui/issues/201)), and Linux AT-SPI lacks both the `Text` interface and window-relative bounds ([gpui#224](https://github.com/zed-industries/gpui/issues/224), [gpui#223](https://github.com/zed-industries/gpui/issues/223)).
3. **Open macOS CJK and Linux dead-key IME bugs**: Japanese/CJK IMEs cause macOS menu flicker ([gpui#109](https://github.com/zed-industries/gpui/issues/109)), macOS omits the input source HUD outside text inputs ([gpui#73](https://github.com/zed-industries/gpui/issues/73)), and Linux X11 dead keys emit wrong characters ([gpui#67](https://github.com/zed-industries/gpui/issues/67)).
4. **Missing Mermaid and rich Markdown libraries**: Replacing the webview loses mature browser-based Mermaid diagramming and rich Markdown rendering ecosystems.
5. **Loss of shared `packages/waylode-core` TypeScript**: Migrating desktop views from Svelte/TypeScript to Rust/GPUI forfeits code sharing with `packages/waylode-core` used by `apps/mobile`.

---

## 6. Stage 2 Decision Gate

Stage 1 stays strictly isolated. **No Stage 2 (`wry` webview hosting) or Stage 3 (Svelte view migration) work has been started.** Owner approval is required on two explicit trade-offs before Stage 2 begins:

1. Accepting deferred Windows UIA (`windows-uia-parity`) and Linux AT-SPI (`linux-atspi-parity`) screen-reader parity as open risks until upstream fixes land for `gpui#224`, `gpui#223`, and `gpui#274`.
2. Accepting the upfront facade and patch-maintenance cost (`gpui-stage1/PATCHES.json`, `gpui-stage1/deny.toml`) for pre-1.0 `gpui` upgrades.
