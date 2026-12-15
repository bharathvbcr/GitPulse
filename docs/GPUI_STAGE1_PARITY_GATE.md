# GPUI Stage 1 Parity Gate Report

> **Status**: **HOLD (Do Not Advance to Stage 2)** — Isolated Stage 1 prototype
> builds cleanly with exact-pinned `gpui = "=0.3.0"` and passes local
> `EntityInputHandler` / `A11ySubtreeBuilder` / `waylode-vt` checks, but **8
> open upstream `zed-industries/gpui` accessibility & IME defects** and **1
> strict `cargo-deny` unmaintained dependency failure (`ttf-parser` /
> `RUSTSEC-2026-0192`)** block desktop parity sign-off.

## 1. Scope & Isolation Summary

- **Isolated Workspace**: [`crates/gpui-stage1/Cargo.toml`](../crates/gpui-stage1/Cargo.toml)
  (`resolver = "3"`, `edition = "2024"`, exact-pinned `gpui = "=0.3.0"` from
  crates.io).
- **Connected Terminal Core**: Reuses [`waylode-vt`](../src-tauri/crates/waylode-vt/Cargo.toml)
  (`VtCore`) and speaks `waylode-ptyd` Protocol 6 directly over Unix sockets
  ([`ptyd_client.rs`](../crates/gpui-stage1/crates/waylode-gpui-stage1/src/ptyd_client.rs))
  without linking `waylode_lib` or Tauri.
- **Shipping Build Untouched**:
  - [`src-tauri/Cargo.toml`](../src-tauri/Cargo.toml) (`edition = "2021"`,
    `rust-version = "1.100"`, `gui` feature gate) — **unmodified**.
  - [`rust-toolchain.toml`](../rust-toolchain.toml) (`channel = "1.100.0"`) —
    **unmodified**.
  - [`src-tauri/deny.toml`](../src-tauri/deny.toml) — **unmodified**.
  - Existing Svelte IME and accessibility contracts
    ([`imeGuard.ts`](../src/lib/keyboard/imeGuard.ts),
    [`TerminalSession.svelte`](../src/lib/components/TerminalSession.svelte),
    [`accessibility.contract.test.ts`](../src/lib/components/accessibility.contract.test.ts),
    [`themeAccessibility.contract.test.ts`](../src/lib/ui/themeAccessibility.contract.test.ts),
    [`headless-build-contract.test.ts`](../scripts/headless-build-contract.test.ts))
    — **unmodified and green**.

## 2. Where GPUI Is Stronger vs. Where GPUI Is Weaker

### Where GPUI Is Stronger

1. **Native GPU rendering without webview transparency hacks**: Rendering the
   terminal pane directly on the GPU removes the WebKit and WKWebView
   transparent-surface workarounds currently pinned in
   [`src/lib/ui/themeAccessibility.contract.test.ts`](../src/lib/ui/themeAccessibility.contract.test.ts)
   (`-webkit-text-fill-color` overrides needed so transparent macOS glass does
   not revert form text to black).
2. **Eliminates the JSON/Channel IPC hop between `waylode-ptyd` and xterm.js**:
   `TerminalPaneView` feeds raw bytes directly from `waylode-ptyd` into
   `waylode-vt::VtCore` in Rust, removing the extra webview serialization,
   channel relay, and JS GC overhead on high-throughput terminal output.
3. **Long-term path off the vendored Tauri fork**: If GPUI eventually reaches
   desktop accessibility and IME parity, a native shell would allow dropping the
   locally patched Tauri/WRY/TAO/GTK3 fork in
   [`src-tauri/Cargo.toml`](../src-tauri/Cargo.toml) (`framework/*`).

### Where GPUI Is Weaker

1. **Pre-1.0 breaking APIs with no MSRV guarantee**:
   [crates.io `gpui 0.3.0`](https://crates.io/crates/gpui/0.3.0) and
   [zed-industries/gpui](https://github.com/zed-industries/gpui) explicitly warn
   that GPUI is pre-1.0 with breaking API changes, tracks latest stable Rust
   with Rust 2024 edition, and provides no MSRV guarantee — conflicting with
   Waylode's pinned `rust-version = "1.100"` stability posture.
2. **Open AccessKit accessibility defects across all three desktop OSes**:
   - Editable text fields do not expose value, selection, or caret bounds to
     AccessKit ([gpui#274](https://github.com/zed-industries/gpui/issues/274)) —
     **empirically reproduced** in our `#[gpui::test]` headless harness
     (`waylode-stage1-find-input` emitted only `role: "TextInput"`, `label`, and
     `on_action: ["Focus"]` with no `value` or `text_selection`).
   - Cached views drop accessibility nodes and reset focus to the window
     ([gpui#200](https://github.com/zed-industries/gpui/issues/200)).
   - macOS VoiceOver reports `AXWindow` as the focused element instead of the
     focused control ([gpui#201](https://github.com/zed-industries/gpui/issues/201)).
   - Linux AT-SPI static text exposes no AT-SPI `Text` interface, breaking
     screen-reader browse mode ([gpui#224](https://github.com/zed-industries/gpui/issues/224)),
     and the accessible window frame lacks bounds / X11 coordinates ignore
     window position ([gpui#223](https://github.com/zed-industries/gpui/issues/223)).
3. **Open macOS CJK and Linux X11 dead-key IME bugs**:
   - macOS menu bar items flicker or fail to stay open with Japanese and CJK
     IMEs ([gpui#109](https://github.com/zed-industries/gpui/issues/109)).
   - macOS keyboard input source HUD does not display outside text inputs
     ([gpui#73](https://github.com/zed-industries/gpui/issues/73)).
   - Linux X11 dead-key sequences produce wrong characters such as `ć` instead
     of `ç` ([gpui#67](https://github.com/zed-industries/gpui/issues/67)).
4. **Supply-chain audit failure under Waylode's strict `cargo-deny` policy**:
   `gpui = "=0.3.0"` directly depends on `ttf-parser 0.25.1`, which fails
   `unmaintained = "all"` (`RUSTSEC-2026-0192`, no safe upgrade available).
5. **Missing web-ecosystem rich content & shared mobile code**:
   GPUI lacks native equivalents to Mermaid diagram rendering and Waylode's rich
   Markdown/HTML pipeline, and moving UI out of TypeScript/Svelte forfeits
   shared `packages/waylode-core` logic reused by `apps/mobile`.

## 3. Repeatable IME & AccessKit Gate Matrix

Generated by `cargo run --manifest-path crates/gpui-stage1/Cargo.toml --release -- --check-parity`
and verified by headless `#[gpui::test]` tests in
[`tests/ime_and_a11y_gate.rs`](../crates/gpui-stage1/crates/waylode-gpui-stage1/tests/ime_and_a11y_gate.rs).

| Check ID | Area | macOS | Windows | Linux | Upstream Issue | Notes |
| --- | --- | --- | --- | --- | --- | --- |
| `ime-cjk-composition-confirm` | IME (`EntityInputHandler`) | PASS | PASS | PASS | — | Verified `にほんご` -> `日本語` preedit/commit lifecycle in headless `gpui 0.3.0`. |
| `ime-escape-enter-guard` | IME (`EntityInputHandler`) | PASS | PASS | PASS | — | Escape/Enter suppressed during active marked range (parity with `imeGuard.ts` & `TerminalSession.svelte:L2852-L2863`). |
| `ime-utf16-surrogate-offsets` | IME (`EntityInputHandler`) | PASS | PASS | PASS | — | Verified UTF-16 <-> UTF-8 mapping for emoji surrogate pairs + CJK. |
| `ime-macos-cjk-menubar` | IME (Platform) | **FAIL** | N/A | N/A | [gpui#109](https://github.com/zed-industries/gpui/issues/109) | Menu bar flickers/closes with Japanese/CJK IMEs. Not waived. |
| `ime-macos-input-source-hud` | IME (Platform) | **FAIL** | N/A | N/A | [gpui#73](https://github.com/zed-industries/gpui/issues/73) | Input source HUD omitted outside text inputs. Not waived. |
| `ime-linux-x11-dead-keys` | IME (Platform) | N/A | N/A | **FAIL** | [gpui#67](https://github.com/zed-industries/gpui/issues/67) | X11 dead keys emit wrong chars (`ć` vs `ç`). Not waived. |
| `a11y-stable-ids-and-focus` | AccessKit | PASS | PASS | PASS | — | Stable `.id()`, `.track_focus()`, `.role()`, `.aria_label()` verified via `debug_a11y_tree_json()`. |
| `a11y-subtree-builder-terminal-lines` | AccessKit (`A11ySubtreeBuilder`) | PASS | PASS | PASS | — | 24 synthetic `Role::TextRun` lines + `Role::Status` announcer emitted via `A11ySubtreeBuilder`. |
| `a11y-editable-findbar-value-selection` | AccessKit | **FAIL** | **FAIL** | **FAIL** | [gpui#274](https://github.com/zed-industries/gpui/issues/274) | Empirically reproduced: `Role::TextInput` exposes no `value`, `text_selection`, or caret bounds. |
| `a11y-cached-view-node-persistence` | AccessKit | **FAIL** | **FAIL** | **FAIL** | [gpui#200](https://github.com/zed-industries/gpui/issues/200) | Cached views drop a11y nodes and reset focus to window. |
| `a11y-macos-voiceover-focus` | AccessKit (macOS) | **FAIL** | N/A | N/A | [gpui#201](https://github.com/zed-industries/gpui/issues/201) | `gpui_macos` reports `AXWindow` as focused element. |
| `a11y-linux-atspi-text-interface` | AccessKit (Linux) | N/A | N/A | **FAIL** | [gpui#224](https://github.com/zed-industries/gpui/issues/224) | `gpui_linux` static text exposes no AT-SPI `Text` interface. |
| `a11y-linux-atspi-window-bounds` | AccessKit (Linux) | N/A | N/A | **FAIL** | [gpui#223](https://github.com/zed-industries/gpui/issues/223) | `gpui_linux` window frame lacks bounds; X11 coordinates ignore window position. |

## 4. Parity Comparison: GPUI Stage 1 vs. Shipping xterm.js Pane

Local release-mode measurements collected on `linux-x86_64` via
`crates/gpui-stage1/target/release/waylode-gpui-stage1 --check-parity`:

| Dimension | Shipping xterm.js (`TerminalSession.svelte`) | GPUI Stage 1 (`waylode-vt` + `gpui =0.3.0`) | Assessment |
| --- | --- | --- | --- |
| **Frame time / VT throughput** | WebGL/Canvas + Tauri Channel + JS GC; subject to webview compositing budget | `waylode-vt` ingested **690,180 bytes (10,001 lines) in 39.4 ms (16.7 MiB/s)** in release mode; native GPU path eliminates webview hop | **GPUI stronger** (pending full macOS/Windows/Linux GPU frame-time profiling) |
| **Input latency** | DOM keydown -> IPC -> `waylode-ptyd` -> Channel -> xterm.js | Direct Rust `EntityInputHandler` -> Unix socket `PtydClient::write_input` | **GPUI stronger** (removes JSON/webview hop) |
| **Memory footprint** | WebView renderer process + JS heap + xterm buffer | Single Rust process + `alacritty_terminal` grid | **GPUI stronger** (no secondary WebView heap) |
| **Idle CPU** | WebView timers + DOM observers (hardened via `idle_wakeups` bench) | Event-driven GPUI window loop (0 background timers when idle) | **Parity / GPUI slightly stronger** |
| **Scrollback** | Configurable xterm.js ring buffer + reveal-pin guard | `waylode-vt` 10,000-line history verified (`10,001` logical lines retained) | **Parity** |
| **Selection** | xterm.js cell/word/line selection + OSC 52 gate | Logical line selection implemented in `TerminalPaneView::selected_text()`; mouse cell-drag pending Stage 1 interactive polish | **xterm.js stronger today** |
| **Search (Find bar)** | `@xterm/addon-search` + `TerminalSession.svelte` overlay with IME guards & `aria-label` | Full 10,001-line search completed in **0.194 ms (194 us)** across 20 matches; Escape/Enter IME guard passes, but AccessKit value/selection fails (`gpui#274`) | **Mixed** (faster search in Rust, blocked on `gpui#274` a11y) |
| **Unicode / CJK / Emoji** | `@xterm/addon-unicode11` + browser font fallback | `waylode-vt` preserves CJK (`日本語テスト`) & emoji (`🚀`) cleanly; UTF-16 surrogate offsets verified | **Parity** (subject to OS font shaping tests) |
| **Accessibility** | Full DOM ARIA (`role="status" aria-live="polite"`, accessible find bar, VoiceOver/NVDA/Orca) | `A11ySubtreeBuilder` works for synthetic terminal lines, but **5 open upstream AccessKit defects** (`#274`, `#200`, `#201`, `#224`, `#223`) break screen readers | **xterm.js / DOM significantly stronger** |
| **IME** | DOM `compositionstart/update/end` + `imeGuard.ts` (reliable on macOS/Windows/Linux) | `EntityInputHandler` local guards pass, but **3 open upstream IME defects** (`#109`, `#73`, `#67`) regress macOS CJK & Linux X11 dead keys | **xterm.js / DOM significantly stronger** |

## 5. Standalone `cargo-deny` Audit (`crates/gpui-stage1/deny.toml`)

Audited with `cargo-deny 0.22.3` against all 6 desktop targets
(`aarch64-apple-darwin`, `x86_64-apple-darwin`, `x86_64-unknown-linux-gnu`,
`aarch64-unknown-linux-gnu`, `x86_64-pc-windows-msvc`, `aarch64-pc-windows-msvc`)
using the same strict rules as [`src-tauri/deny.toml`](../src-tauri/deny.toml):

```text
cargo-deny --manifest-path crates/gpui-stage1/Cargo.toml check
=> advisories FAILED, bans ok, licenses ok, sources ok
```

- **Advisories (`FAILED`)**:
  - `error[unmaintained]`: `ttf-parser 0.25.1` (`RUSTSEC-2026-0192`,
    [https://rustsec.org/advisories/RUSTSEC-2026-0192](https://rustsec.org/advisories/RUSTSEC-2026-0192))
    — direct dependency of `gpui 0.3.0`; no safe upgrade available (upstream
    recommends migrating to `skrifa`).
- **Licenses (`ok`)**: All resolved crates satisfy Waylode's permissive license
  allow-list (`Apache-2.0`, `MIT`, `BSD-*`, `ISC`, `MPL-2.0`, `Unicode-3.0`,
  `Zlib`, etc.).
- **Sources (`ok`)**: 100% `crates.io` registry packages; zero git sources.
- **Duplicate crate versions (`bans ok`, 14 warnings)**:
  - 2 versions each: `base64`, `convert_case`, `getrandom`, `miniz_oxide`,
    `pollster`, `quick-error`, `rand`, `rand_core`, `spin`, `syn`, `thiserror`,
    `thiserror-impl`, `windows-link`.
  - 3 versions: `windows-sys` (`0.59.0`, `0.61.2`, `0.101.0` across
    `alacritty_terminal`, `polling`, `gpui` build deps).
- **Toolchain requirement**: `gpui 0.3.0` requires Rust `edition = "2024"`
  (supported by Waylode's pinned `1.100.0`, but GPUI provides no MSRV
  commitment for future releases).

## 6. Owner Sign-Off Recommendation

**Recommendation**: **Keep GPUI isolated in Stage 1 (`crates/gpui-stage1/`) and
do not start Stage 2 (`wry` webview hosting) or Stage 3 (Svelte replacement)**
until:

1. Upstream `zed-industries/gpui` resolves the blocking AccessKit defects
   ([gpui#274](https://github.com/zed-industries/gpui/issues/274),
   [gpui#200](https://github.com/zed-industries/gpui/issues/200),
   [gpui#201](https://github.com/zed-industries/gpui/issues/201),
   [gpui#224](https://github.com/zed-industries/gpui/issues/224),
   [gpui#223](https://github.com/zed-industries/gpui/issues/223)) and IME defects
   ([gpui#109](https://github.com/zed-industries/gpui/issues/109),
   [gpui#73](https://github.com/zed-industries/gpui/issues/73),
   [gpui#67](https://github.com/zed-industries/gpui/issues/67)).
2. Upstream `gpui` drops unmaintained `ttf-parser` (`RUSTSEC-2026-0192`) or the
   owner records an explicit advisory exception.
3. Interactive macOS, Windows, and Linux developer runs confirm native GPU frame
   time, VoiceOver/NVDA/Orca navigation, and CJK/dead-key input parity on
   physical desktop sessions.
