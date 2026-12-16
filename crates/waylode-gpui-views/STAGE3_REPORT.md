# Stage 3 Native GPUI View Migration Report

> **Merge gate**: This PR is intentionally isolated (`crates/waylode-gpui-views` is **not** wired into `src-tauri/Cargo.toml`) and merge is **gated on owner sign-off of Stages 1 & 2**. The embedded browser pane remains untouched on `wry`.

## 1. Migrated View

- **Migrated view**: `LappiSettings`
  - **Deleted Svelte component**: `src/lib/components/LappiSettings.svelte`
  - **Deleted frontend IPC wrapper & store**: `src/lib/stores/lappiStore.ts` (+ `src/lib/stores/lappiStore.test.ts`, `src/lib/components/LappiSettings.copy.test.ts`, `src/lib/components/adv_l5_lappi_copy.test.ts`)
  - **Native GPUI replacement**: `crates/waylode-gpui-views/src/lappi_settings.rs` (`LappiSettingsView`, pinned to `gpui = "=0.3.0"`)
- **Why this view was selected**:
  - Completely self-contained desktop settings surface with zero Mermaid, zero rich Markdown rendering, zero xterm add-on dependencies, and zero browser-pane coupling.
  - Dedicated two-command Tauri IPC seam (`cmd_lappi_settings`, `cmd_lappi_settings_save`) backed by `src-tauri/src/lappi/` and `src-tauri/src/tool_config.rs`.
  - Small enough to validate the full GPUI ergonomics surface (state binding, keyboard navigation, AccessKit metadata, error/retry semantics, and headless benchmarking) in one PR without destabilizing core Git/terminal workflows.

## 2. Deleted Tauri IPC Commands

- **Exact number of deleted Tauri IPC commands**: **2**
  1. `cmd_lappi_settings` (removed from `src-tauri/src/lib.rs` `generate_handler![]`, `src-tauri/src/commands/app.rs`, `src-tauri/capabilities/default.json`, `src-tauri/capabilities/popout.json`)
  2. `cmd_lappi_settings_save` (removed from `src-tauri/src/lib.rs` `generate_handler![]`, `src-tauri/src/commands/app.rs`, `src-tauri/capabilities/default.json`, `src-tauri/capabilities/popout.json`)
- **`tauri-ipc-commands-remaining`**: reduced from **473 → 471** (verified by `node scripts/check-ipc-contract.mjs` with 0 orphaned handlers, 0 missing commands, and 0 ungranted commands).
- **Removed IPC wire-type contracts**: `lappi` (`LappiView`) and `lappi-store` (`StoreStatus`) removed from `scripts/check-coverage-types.mjs` because those structs no longer cross the Tauri JSON IPC boundary.

## 3. Repeated-Run Benchmark Summary (`--bench-view --runs 7`)

Executed in release mode on `linux-x86_64` via:

```bash
cargo run --release --manifest-path crates/waylode-gpui-views/Cargo.toml -- --bench-view --runs 7 \
  --json-out docs/perf-data/stage3-gpui-view-bench.json \
  --md-out docs/perf-data/stage3-gpui-view-bench.md
```

| Metric | min | p25 | median (p50) | p75 | IQR | p95 | max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Initial render/layout (ms) | 0.4293 | 0.4452 | 0.4819 | 0.6116 | 0.1664 | 0.7086 | 0.7489 |
| State-update frame (ms) | 0.0837 | 0.0877 | 0.0935 | 0.1045 | 0.0168 | 0.1601 | 0.2754 |
| Resident memory (RSS MiB) | 5.2852 | 5.5117 | 5.5313 | 5.5410 | 0.0293 | 5.5539 | 5.5586 |
| Idle CPU (%) | 0.0835 | 0.0897 | 0.0947 | 0.1383 | 0.0485 | 0.1747 | 0.1753 |

Full per-run samples are recorded in `docs/perf-data/stage3-gpui-view-bench.json` and `docs/perf-data/stage3-gpui-view-bench.md`.

## 4. GPUI Strengths (Observed in Stage 3)

1. **Direct Rust state binding**: `LappiSettingsView` binds directly to the Rust `LappiBackend` trait (`LappiSettings`, `StoreStatus`, `LappiViewState`), eliminating duplicate TypeScript interfaces (`lappiStore.ts`), `check-coverage-types.mjs` drift contracts, and capability allowlist entries.
2. **Zero JSON IPC round-trip**: Toggling a switch calls directly into Rust state without serializing/deserializing JSON across a WebView IPC bridge, yielding sub-100 µs median state-update frames (`0.0935 ms` p50, `0.1601 ms` p95).
3. **Smaller resident memory & fast initial layout**: The isolated GPUI view process settles at `5.53 MiB` median RSS with `0.48 ms` median initial layout/render time and `< 0.10%` median idle CPU — orders of magnitude smaller than hosting a WebView process.
4. **Deterministic headless UI testing**: `gpui 0.3.0`'s `TestAppContext` / `VisualTestContext` lets unit tests exercise real layout, focus handles, and action dispatch without spinning up a browser or WebView.

## 5. GPUI Weaknesses & Tradeoffs (Plain Assessment)

1. **Loss of shared `packages/waylode-core` TypeScript used by mobile**: Any UI state, copy, or view-model logic ported to Rust/GPUI can no longer be shared with `apps/mobile` via `packages/waylode-core`. Migrating views that share business logic with mobile risks duplicating rules across Rust and TypeScript.
2. **Manual AccessKit & IME wiring**: Unlike HTML/Svelte where semantic `<button>`, `<input type="checkbox">`, `<label>`, focus rings, screen-reader announcements, and OS IME composition come from the browser engine for free, GPUI requires explicitly attaching `.role(...)`, `.aria_label(...)`, `.aria_toggled(...)`, `.on_a11y_action(...)`, `.focusable()`, `.tab_stop(true)`, and custom keybindings (`FocusNext`, `FocusPrev`, `ToggleFocused`) for every control. Text-heavy views will also require explicit IME/text-input handler integration.
3. **Missing web ecosystem libraries for future rich views**: Views that rely on Mermaid diagram rendering, rich Markdown/GFM/LaTeX/HTML sanitization, or `@xterm/xterm` add-ons (search, unicode11, webgl, serialize) have no drop-in equivalents in GPUI 0.3.0. Those views would either require substantial bespoke Rust rendering work or must remain on WebView / `wry` (as the browser pane does today).
4. **Separate crate & build-graph weight**: Pinning `gpui = "=0.3.0"` adds a large Rust dependency tree (taffy, harfrust, skrifa, accesskit, resvg, etc.) and ~3–4 minutes of cold release compile time, which is why `src-tauri/Cargo.toml` stays free of `gpui` until Stages 1 & 2 receive owner sign-off.
