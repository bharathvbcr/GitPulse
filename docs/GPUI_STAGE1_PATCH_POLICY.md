# Stage 1 GPUI Patch and Feature-Gate Policy

This document defines the governance, upstream-patch, `cargo-deny`, rebase, and platform feature-gate rules for Waylode's isolated Stage 1 GPUI evaluation workspace (`gpui-stage1/`).

It is modeled on Waylode's existing framework-patch precedent (`src-tauri/framework/PATCHES.json`, referenced in `src-tauri/Cargo.toml:L96-L98`) and security/license policy (`src-tauri/deny.toml:L13-L28,L51-L82`), while keeping the shipping Tauri application completely untouched.

---

## 1. Isolation and Scope Guardrails

1. **Isolated workspace only**: `gpui = "=0.3.0"` lives exclusively inside `gpui-stage1/Cargo.toml` (Rust 2024 edition) and is depended on **only** by `gpui-stage1/crates/waylode-gpui-facade`.
2. **Facade boundary**: Stage 1 terminal pane code (`waylode-gpui-terminal`) interacts with input/IME, focus, and accessibility exclusively through `waylode-gpui-facade` traits (`TerminalTextInput`, `TerminalFocusable`, `TerminalFocusPolicy`, `TerminalA11yTree`, `A11yNodeSink`). Direct `gpui::` imports outside `waylode-gpui-facade` are forbidden and rejected by unit contract tests.
3. **Shipping build untouched**:
   - `rust-toolchain.toml` (`channel = "1.100.0"`) is unchanged.
   - `src-tauri/Cargo.toml` (`edition = "2021"`, `rust-version = "1.100"`, `[features].gui`) is unchanged.
   - `src-tauri/deny.toml` (`unknown-git = "deny"`) is unchanged and must **never** be relaxed for Stage 1 GPUI experiments.
   - `scripts/headless-build-contract.test.ts` (`GUI_CRATES` and headless binary checks for `wayloded`, `waylode-mcp`, `waylode-hook`, `waylode-ptyd`) is unchanged.
4. **Stage 1 ceiling**: Do not add a general-purpose widget toolkit to `waylode-gpui-facade`, do not begin Stage 2 `wry` webview hosting, and do not begin Stage 3 Svelte migration until the Stage 1 evaluation report is approved by the owner.

---

## 2. Exact Pinning and Upgrade Procedure

`gpui` is pre-1.0 with breaking API changes across minor releases and no MSRV guarantee ([crates.io gpui 0.3.0](https://crates.io/crates/gpui/0.3.0), [zed-industries/gpui](https://github.com/zed-industries/gpui)).

- `gpui-stage1/Cargo.toml` must always exact-pin `gpui = "=0.3.0"` (never a caret range such as `"0.3"`).
- Upgrading across pre-1.0 releases follows one controlled path:
  1. Update the exact pin in `gpui-stage1/Cargo.toml` and `gpui-stage1/PATCHES.json`.
  2. Adapt `waylode-gpui-facade` (`GpuiInputBridge`, `FocusBridge`, `GpuiA11ySink`) without changing `waylode-gpui-terminal` trait call sites.
  3. Re-run `cargo deny --manifest-path gpui-stage1/Cargo.toml check`.
  4. Re-run `waylode-gpui-terminal --probe` and update pass/fail status for all 8 tracked issues.

---

## 3. Upstream-Patch Admission, Rebase, and Retirement Criteria

Currently `gpui-stage1/PATCHES.json` carries **zero** local patches (`"patches": []`). A temporary local patch or git override for a blocking Stage 1 defect (such as [gpui#274](https://github.com/zed-industries/gpui/issues/274), [gpui#200](https://github.com/zed-industries/gpui/issues/200), [gpui#201](https://github.com/zed-industries/gpui/issues/201), [gpui#109](https://github.com/zed-industries/gpui/issues/109), or [gpui#67](https://github.com/zed-industries/gpui/issues/67)) may be admitted **only** if all of the following conditions are satisfied:

### 3.1 Mandatory Admission Gate
1. **Blocking upstream issue**: The patch must cite an open `zed-industries/gpui` issue URL and explain why the defect cannot be mitigated inside `waylode-gpui-facade` (unlike `gpui#200`, which is already mitigated via `ViewCachePolicy::UncachedRequired`).
2. **Explicit `cargo-deny` advisory and license check**:
   - Must pass `cargo deny --manifest-path gpui-stage1/Cargo.toml check` against `gpui-stage1/deny.toml`, which mirrors `src-tauri/deny.toml:L13-L28,L51-L82`:
     - All 6 desktop targets audited (`aarch64-apple-darwin`, `x86_64-apple-darwin`, `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `x86_64-pc-windows-msvc`, `aarch64-pc-windows-msvc`).
     - `[advisories]`: `unmaintained = "all"`, `yanked = "deny"`.
     - `[licenses]`: same permissive + unmodified MPL-2.0 allow list (`confidence-threshold = 0.9`).
     - `[sources]`: `unknown-registry = "deny"`, `unknown-git = "deny"`.
   - Any temporary git source override may be added **only** to `gpui-stage1/deny.toml` `[sources].allow-git` pinned to a full 40-character commit SHA (never a branch name), and **never** to `src-tauri/deny.toml`.
   - Because `cargo-deny` does not match RustSec advisories against local path dependencies, any locally vendored GPUI crate must also undergo a manual RustSec check matching `src-tauri/framework/README.md`.
3. **Provenance manifest (`gpui-stage1/PATCHES.json`)**:
   - Record `name`, `origin` (`repo`, exact 40-char `commit` or crates.io archive SHA-256, `path`), `blocking_issue`, `cargo_deny_verified`, `license_verified`, `rewrites`, full per-file SHA-256 `files` map, `changes` (`upstream` vs. `patched` SHA-256), and `retirement_criteria`.
   - Never spoof package versions.

### 3.2 Rebase Criteria
- When advancing `gpui` to a newer crates.io release or upstream commit:
  1. Re-apply each entry in `gpui-stage1/PATCHES.json` cleanly onto the new upstream revision and recompute all `files` and `changes` SHA-256 hashes.
  2. Re-run `cargo deny --manifest-path gpui-stage1/Cargo.toml check` across all 6 desktop targets.
  3. Re-run `cargo test --manifest-path gpui-stage1/Cargo.toml --workspace` and `waylode-gpui-terminal --probe`.
  4. If a patch cannot be rebased cleanly within one release cycle, record it as a Stage 1 blocker rather than carrying a diverging fork.

### 3.3 Retirement Criteria
- Remove a local patch or temporary git override immediately once:
  1. An upstream crates.io `gpui` release includes the fix, **and**
  2. `waylode-gpui-terminal --probe` verifies the corresponding issue transitions to `PASS` against the unpatched release, **and**
  3. `gpui-stage1/deny.toml` `[sources].allow-git` is restored to `[]`.

---

## 4. Platform Feature-Gate Policy and Deferred Accessibility Risks

Stage 1 separates **macOS baseline verification** from **Windows UIA** and **Linux AT-SPI** screen-reader parity. Every deferred item below is an **explicit open risk**, never a completed requirement.

| Platform / Scope | Cargo Feature (`waylode-gpui-facade`) | Default | Status | Blocking Upstream Issues |
|---|---|---|---|---|
| macOS baseline | `default` | On | Baseline evaluation (partial — open focus & IME bugs) | `gpui#274`, `gpui#201`, `gpui#109`, `gpui#73` |
| Windows UIA screen-reader parity | `windows-uia-parity` | **Off (Deferred)** | **Open Risk — Deferred** | `gpui#274` |
| Linux AT-SPI screen-reader parity | `linux-atspi-parity` | **Off (Deferred)** | **Open Risk — Deferred** | `gpui#224`, `gpui#223`, `gpui#274` |

### 4.1 Explicit Divergence from Shipping Webview Accessibility Contracts

Deferring Windows UIA and Linux AT-SPI parity diverges from the accessibility guarantees currently enforced in the shipping Tauri + Svelte frontend:

1. **Modal & Segmented-Control ARIA Contracts (`src/lib/components/accessibility.contract.test.ts:L9-L73`)**:
   - Shipping webviews expose `aria-labelledby` dialog titles and `role="group"` / `aria-pressed` segmented controls natively through Chromium (Windows UIA) and WebKit (macOS VoiceOver / Linux AT-SPI).
   - In GPUI 0.3.0, every role requires manual keyboard focus handling and stable element IDs, and cached views drop accessibility nodes (`gpui#200`).
2. **System Focus Rings, Forced Colors, and Contrast Media Queries (`src/lib/ui/themeAccessibility.contract.test.ts:L20-L79`)**:
   - Shipping CSS restores a real `outline: 2px solid Highlight` under `@media (forced-colors: active)` (Windows High Contrast), uses `CanvasText` system keywords, and thickens `--ring-focus` under `@media (prefers-contrast: more)`.
   - GPUI 0.3.0 does not automatically inherit CSS `forced-colors` or `prefers-contrast` rules; Stage 1 has no Windows High Contrast parity.
3. **Terminal Live Regions & Find-Bar Controls (`src/lib/components/TerminalSession.svelte:L3906-L3964`)**:
   - Shipping `TerminalSession.svelte` mounts `<span class="sr-only" role="status" aria-live="polite" data-terminal-announcer>` from initial mount and exposes a full `role="search"` find bar with `aria-label`ed input and `aria-pressed` toggle buttons.
   - Stage 1 models these nodes in `waylode-gpui-facade::a11y`, but in `gpui = "=0.3.0"`:
     - Editable find input value, selection, and caret bounds are not exposed to AccessKit (`gpui#274`).
     - macOS reports `AXWindow` instead of the focused control (`gpui#201`).
     - Linux AT-SPI static text exposes no Text interface (`gpui#224`) and lacks accessible window frame bounds / X11 window-relative coordinates (`gpui#223`).
4. **Non-Cached View Policy (`gpui#200`)**:
   - `waylode-gpui-facade::focus::TerminalFocusPolicy` enforces `ViewCachePolicy::UncachedRequired` and rejects `.cached(...)` views so AccessKit nodes are not dropped mid-session.
5. **CJK IME & Find-Bar Key Guards**:
   - `waylode-gpui-facade::input::is_ime_composition` and `guard_find_bar_key` mirror `src/lib/keyboard/imeGuard.ts:L1-L11` (`isComposing || keyCode === 229`) and `src/lib/components/TerminalSession.svelte:L2852-L2863,L2941-L2962` so `Escape` and `Enter` cannot fire while CJK composition or marked preedit text is active. Upstream macOS menu flicker (`gpui#109`), macOS input source HUD (`gpui#73`), and Linux X11 dead keys (`gpui#67`) remain open platform defects.
