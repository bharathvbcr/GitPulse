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


## 7. Native Diff Viewer (Rust, Rune, GPUI)

A second view, chosen because its engine is hot code and its TypeScript is pure and well tested. It follows the same gate: nothing here is wired into `src-tauri`, and `DiffViewer.svelte` with `src/lib/diff/*.ts` stays the shipping implementation.

| Layer | Where | Ported from |
| --- | --- | --- |
| Engine (Rust) | `src/diff/{parse,word_diff,row_model,outline,git_paths,minimap}.rs` | the matching files in `src/lib/diff/` |
| Wording and tones (Rune) | `src/diff/presentation.rn`, run by `presentation.rs` | `outline.ts`, `emptyDiffCopy` |
| View (GPUI) | `src/diff/view.rs` | the read-only core of `DiffViewer.svelte` |

Open one in a window (Linux also needs `libxkbcommon-dev` and `libxkbcommon-x11-dev`):

```bash
git diff HEAD~1 > /tmp/change.diff
cargo run --release --manifest-path crates/waylode-gpui-views/Cargo.toml --features window -- --diff /tmp/change.diff
```

Keys: `n`/`p` next and previous change, `]`/`[` next and previous file, `s` unified or split, arrows, Page Up/Down, Home, End. Clicking the minimap jumps.

**Not ported**: staging and line selection, search, syntax colours, context expansion, word wrap, image and LFS diffs, blast-radius badges. In split layout a line wider than its half is clipped.

**Parity.** `src/lib/diff/diffParityFixtures.test.ts` writes `fixtures/diff-parity-fixtures.json` and `tests/diff_parity.rs` runs it, so a change on either side that the other does not follow fails. The Rust half is not in CI, like the rest of this crate. Two known differences are pinned in `git_paths.rs`: inside a quoted path, `gitPaths.ts` cuts a raw non-ASCII character to one byte and reads `\a`, `\b`, `\v` and `\f` as letters. A one-off fuzz of 110,000 generated diffs found no others in anything git writes.

**Why Rune only words and colours.** The script runs once per diff, never per row, so a slow script cannot slow scrolling. It is compiled into the binary, has no I/O, and each call is capped in instructions and memory. Rune adds 26 crates to the lockfile.

**Measured** with `bun scripts/diff-engine-bench.ts` on linux-x64: medians of 15 runs, in ms, with the TypeScript under Bun's JavaScriptCore. This was a shared four-core sandbox, so read the ratios rather than the absolute times.

| Input | Step | TypeScript | Rust | Ratio |
| --- | --- | ---: | ---: | ---: |
| Typical commit, 1,680 lines | parse | 0.555 | 0.057 | 9.8× |
| | derive rows, outline, minimap | 0.105 | 0.032 | 3.3× |
| | word diff, first screen | 0.189 | 0.031 | 6.2× |
| Large commit, 252,000 lines | parse | 64.654 | 4.946 | 13.1× |
| | derive | 21.291 | 9.635 | 2.2× |
| | word diff, first screen | 0.185 | 0.046 | 4.0× |
| Long changed lines, 2,401 lines | parse | 0.945 | 0.482 | 2.0× |
| | derive | 0.145 | 0.045 | 3.2× |
| | word diff, first screen | 109.638 | 20.828 | 5.3× |

The native view alone, headless, takes 2.1, 25.6 and 26.7 ms to open those three and 1.1, 1.3 and 23.5 ms per page down. That excludes the GPU and text shaping, so a real window costs more. On long changed lines a page down does not fit a 60 Hz frame. There is no measurement against `DiffViewer.svelte` itself.
