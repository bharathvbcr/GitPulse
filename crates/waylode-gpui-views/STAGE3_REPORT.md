# Stage 3 Native GPUI View Migration Report

> **Merge gate**: `crates/waylode-gpui-views` is intentionally isolated (it is **not** wired into `src-tauri/Cargo.toml`) and integration is **gated on owner sign-off of Stages 1 & 2**. The embedded browser pane remains untouched on `wry`. The Svelte `LappiSettings` Tauri UI and its 2 IPC commands (`cmd_lappi_settings`, `cmd_lappi_settings_save`) remain active on `main` so desktop releases stay shippable until Stages 1 & 2 are signed off and `LappiSettingsView` is mounted in the desktop app with a production `LappiBackend` reading/writing `src-tauri/src/tool_config.rs` and live `src-tauri/src/lappi/record` status.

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

Executed in release mode on `linux-x86_64` using the headless benchmark harness (`TestAppContext` + `VisualTestContext` + `InMemoryLappiBackend`, with idle CPU sampled around `std::thread::sleep(80ms)`) via:

```bash
cargo run --release --manifest-path crates/waylode-gpui-views/Cargo.toml -- --bench-view --runs 7 \
  --json-out docs/perf-data/stage3-gpui-view-bench.json \
  --md-out docs/perf-data/stage3-gpui-view-bench.md
```

| Metric | min | p25 | median (p50) | p75 | IQR | p95 | max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Initial render/layout (ms) | 0.3945 | 0.4375 | 0.5088 | 0.6106 | 0.1730 | 0.6653 | 0.6837 |
| State-update frame (ms) | 0.0853 | 0.0899 | 0.0936 | 0.1059 | 0.0160 | 0.1628 | 0.4840 |
| Current resident memory (VmRSS MiB) | 5.5195 | 5.6836 | 5.7070 | 5.7207 | 0.0371 | 5.7320 | 5.7344 |
| Peak resident memory (ru_maxrss MiB) | 74.4648 | 74.4648 | 74.4648 | 74.4648 | 0.0000 | 74.4648 | 74.4648 |
| Harness idle CPU (%) | 0.0785 | 0.0903 | 0.0972 | 0.1065 | 0.0162 | 0.1374 | 0.1482 |

Full per-run samples are recorded in `docs/perf-data/stage3-gpui-view-bench.json` and `docs/perf-data/stage3-gpui-view-bench.md`.

## 4. GPUI Strengths (Observed in Stage 3)

1. **Direct Rust state binding**: `LappiSettingsView` binds directly to the Rust `LappiBackend` trait (`LappiSettings`, `StoreStatus`, `LappiViewState`), eliminating duplicate TypeScript interfaces (`lappiStore.ts`), `check-coverage-types.mjs` drift contracts, and capability allowlist entries.
2. **Zero JSON IPC round-trip**: Toggling a switch calls directly into Rust state without serializing/deserializing JSON across a WebView IPC bridge, yielding sub-100 µs median state-update frames in the headless harness (`0.0936 ms` p50, `0.1628 ms` p95).
3. **Low headless-harness overhead**: In the isolated headless benchmark harness (`TestAppContext` + `InMemoryLappiBackend`), the benchmark process settles at `5.71 MiB` median current RSS (`VmRSS`; `74.46 MiB` process peak `ru_maxrss`), `0.51 ms` median initial layout/render time, and `< 0.10%` median idle CPU (sampled around `thread::sleep`). These figures measure the headless harness only and do not establish full native-application resource usage or a direct WebView comparison.
4. **Deterministic headless UI testing**: `gpui 0.3.0`'s `TestAppContext` / `VisualTestContext` lets unit tests exercise real layout, focus handles, and action dispatch without spinning up a browser or WebView.

## 5. GPUI Weaknesses & Tradeoffs (Plain Assessment)

1. **Loss of shared `packages/waylode-core` TypeScript used by mobile**: Any UI state, copy, or view-model logic ported to Rust/GPUI can no longer be shared with `apps/mobile` via `packages/waylode-core`. Migrating views that share business logic with mobile risks duplicating rules across Rust and TypeScript.
2. **Manual AccessKit & IME wiring**: Unlike HTML/Svelte where semantic `<button>`, `<input type="checkbox">`, `<label>`, focus rings, screen-reader announcements, and OS IME composition come from the browser engine for free, GPUI requires explicitly attaching `.role(...)`, `.aria_label(...)`, `.aria_toggled(...)`, `.on_a11y_action(...)`, `.focusable()`, `.tab_stop(true)`, and custom keybindings (`FocusNext`, `FocusPrev`, `ToggleFocused`) for every control. Text-heavy views will also require explicit IME/text-input handler integration.
3. **Missing web ecosystem libraries for future rich views**: Views that rely on Mermaid diagram rendering, rich Markdown/GFM/LaTeX/HTML sanitization, or `@xterm/xterm` add-ons (search, unicode11, webgl, serialize) have no drop-in equivalents in GPUI 0.3.0. Those views would either require substantial bespoke Rust rendering work or must remain on WebView / `wry` (as the browser pane does today).
4. **Separate crate & build-graph weight**: Pinning `gpui = "=0.3.0"` adds a large Rust dependency tree (taffy, harfrust, skrifa, accesskit, resvg, etc.) and ~3–4 minutes of cold release compile time, which is why `src-tauri/Cargo.toml` stays free of `gpui` until Stages 1 & 2 receive owner sign-off.

## 6. Production `LappiBackend` Wiring & Desktop Shell Mount Verification

- **Production backend adapter (`crates/waylode-gpui-views/src/waylode_backend.rs`)**:
  - Gated behind the non-default `waylode-backend` Cargo feature on `crates/waylode-gpui-views`, depending on `waylode = { path = "../../src-tauri", default-features = false }` (`waylode_lib`) so no Tauri, GTK, or WebKit crates enter the graph and `src-tauri/Cargo.toml` remains completely free of `gpui`.
  - `WaylodeLappiBackend` implements `LappiBackend`:
    - `load()` validates `tools.json` readability via `waylode_lib::tool_config::load()?` (preventing corrupt configs from silently presenting `false` defaults) and maps live state from `waylode_lib::lappi::view()` (`settings`, `collect_forced_off`, `socket`, `store`, `transport_supported`).
    - `save()` atomically persists switch updates to `tools.json` via `waylode_lib::tool_config::set_lappi_settings(...)` and returns the refreshed `LappiViewState`.
  - Bidirectional `From` conversions between `waylode_lib` (`tool_config::LappiSettings`, `lappi::record::StoreStatus`, `lappi::LappiView`) and `waylode_gpui_views` types use exhaustive struct destructuring so any field drift fails at compile time.
- **Desktop mount surface (`crates/waylode-gpui-shell`)**:
  - `crates/waylode-gpui-shell` mounts `LappiSettingsView` backed by `WaylodeLappiBackend` in `ShellRoot::with_production_lappi_settings` and exposes `mount_lappi_settings`, `mount_production_lappi_settings`, `mount_shell_with_production_lappi`, and the `--headless-lappi` CLI verification mode (with `bind_keys` registered for `Tab`, `Shift-Tab`, `Up`, `Down`, `Space`, `Enter`, and `r`, plus AccessKit `Role::Switch` / `Role::Button` roles).
- **Integration test verification**:
  - `crates/waylode-gpui-views/tests/waylode_backend_integration.rs` verifies reading `LAPPI_COLLECT=0`, persisting both boolean switches to a temporary `tools.json` directory, reloading persisted state, surfacing both corrupt-config load errors and unwritable-path save errors through the Retry flow, and lossless `StoreStatus` / `LappiView` conversions.
  - `crates/waylode-gpui-shell/tests/lappi_mount_integration.rs` verifies mounting `LappiSettingsView` inside `ShellRoot` and as a standalone production window with keyboard navigation and disk persistence.
  - Headless build contract verified unchanged: `cargo check --manifest-path src-tauri/Cargo.toml --no-default-features` and `scripts/headless-build-contract.test.ts` remain free of `gpui` and GUI crates.
- **Remaining sign-off blockers**:
  - Explicit owner sign-off on **Stage 1** (`crates/waylode-gpui-term` macOS Metal live-window A/B against WebKit/WebGL) and **Stage 2** (`crates/waylode-gpui-shell` GPUI + `wry` shell evaluation) is still required before enabling GPUI in the default shipping `src-tauri` desktop build. Until then, the production GPUI Lappi mount remains opt-in and non-shipping in `crates/waylode-gpui-shell` / `crates/waylode-gpui-views --features waylode-backend`.

