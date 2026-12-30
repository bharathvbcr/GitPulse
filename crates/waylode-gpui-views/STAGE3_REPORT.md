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

## 7. File Explorer (`ExplorerView`)

The file explorer is the second native view. The Svelte explorer still ships; nothing was removed from it, and `gpui` is still absent from `src-tauri/Cargo.toml`.

### What is ported

The tree, tab groups, text buffer, diff rows and structured previews come from `src-tauri/crates/waylode-explorer`, the headless crate the app itself uses. `src/explorer/` draws them and turns input into calls on that model.

- **Tree**: virtualized rows, folding, substring and fuzzy filter with a count, status colours and letters, arrow keys, Home, End, Enter and Space, `Tree`/`TreeItem` roles with level, state and active descendant. Paths the model refuses are counted under the tree.
- **Tabs**: up to three side-by-side groups, preview tabs, dirty dot, close, middle-click close, reopen, drag to reorder or move, split, resizable dividers. Closing unsaved work asks first.
- **Editor**: virtualized lines, pinned line numbers, highlighting that follows edits, selection by mouse and keyboard, clipboard, undo, auto indent, comment toggle, moving and duplicating lines, and platform input methods with marked text. Two halves of a split share one draft and keep their own cursors.
- **Saving**: every save names the version it was made from. If the file changed on disk, nothing is written and the pane offers Reload or Overwrite; Overwrite covers only the version that was shown.
- **Language checks**: the rules of `waylode_explorer::guards` run about a third of a second after typing stops. Findings are marked in the gutter with a sign as well as a colour, and listed under the editor with a jump to each line and a fix that can be undone in one step. Marks and fixes work only while the text is the one that was checked. Checks can be turned off; a check that was skipped, cut short or broke says so. Previews, old versions and read-only files are not checked.
- **Margin and overview**: left of the code, nothing, the changes since the last commit, or blame as a colour strip or with author and age; right of it, the whole file at a glance with its changes and findings. A card names the change and shows the lines it replaced, or the commit behind a line. Alt+F5 and Alt+Shift+F5 step through changes. The comparison is in `waylode_explorer::margin`, bounded to 80,000 lines and to 1,200 differing lines per stretch, and says when it stops at either. Marks follow the typing at once up to 2,000 lines and at most every 200 ms above that.
- **History**: a list of the commits that changed the file, across renames, with Older and Newer (Alt+Shift+[ and Alt+Shift+]). An old version opens read-only in the editor's place under a banner that names its commit, near the line that was being read. The current file's draft, undo and cursor are left alone.
- **Changes**: side-by-side staged and unstaged patches with changed words, next and previous change, and a banner when a patch is cut short.
- **Previews**: tables, archives, notebooks with their pictures, and images. A table or notebook can be switched to its text.
- **Agents**: the selection is sent with its path and lines, to the session chosen from a list. Nothing is sent without that choice.

Host work runs on background tasks. An answer for a file that was closed or read again is dropped.

### Host: `WaylodeExplorerBackend`

Behind `waylode-backend`, it reads through `GitReader`, `file_commits`, `syntax::highlight` and `agent_bus`. **It saves through `engine::file_save::save_file`**, the same guarded save the app uses: it asks the write gate, records the write and refuses to replace bytes the draft was not made from. The adapter also refuses a save that names no version, which the engine would accept. In a repository the person has not approved, the gate refuses the save, the reason is shown and the draft is kept. The window has no way to approve one. When no gate was available to ask, the save goes ahead as it does in the app, and the window says it was not checked. The integration tests save, meet a file that changed on disk, overwrite an agreed version, and read history, blame and old versions in temporary repositories.

Messages to agents are posted as `MessageOrigin::Person`, because the view sends only from a person's click. `agent_bus` documents that origin as reserved for the app's own commands, so this needs the owner's agreement before the view ships.

### Benchmark (`--bench-explorer --runs 7`)

100,000 files in 1,100 folders, release build, `linux-x86_64`, on a shared 4-core machine with other builds running:

| Metric | median | p95 | max |
| --- | ---: | ---: | ---: |
| Build the tree model (ms) | 16.45 | 18.23 | 18.82 |
| Open the window, first tree (ms) | 21.88 | 24.06 | 24.83 |
| Scroll frame, all folders open (ms) | 0.64 | 0.77 | 4.24 |
| Fold or open a folder of 1,000 files (ms) | 0.66 | 0.75 | 0.79 |
| Filter keystroke (ms) | 4.55 | 5.00 | 7.21 |
| Refresh with one new file (ms) | 25.40 | 27.76 | 28.39 |
| Keystroke in a file of 2,000 lines (ms) | 1.12 | 1.23 | 1.43 |
| Keystroke in a file of 50,000 lines (ms) | 1.35 | 1.55 | 1.71 |
| Editor scroll frame, 50,000 lines (ms) | 1.09 | 1.27 | 1.68 |
| Background work after a pause, 50,000 lines (ms) | 37.59 | 41.94 | 43.35 |
| Resident memory (MiB) | 87.37 | 88.79 | 88.79 |

The editor's rows are new. They use Go files with every tenth line changed since the last commit, and the margin, overview and language checks on. The work after a pause (colours, checks and lining the file up with the commit) runs off the main thread apart from copying the text, and no keystroke figure includes it. Memory is not comparable with the earlier 54 MiB: each run now also opens the two files.

The harness runs the real view, layout and scene, but its text system does not shape or rasterise text, no GPU draws anything and files come from memory. These are not frame times on a display, they exclude Git and disk time, and there is no matching measurement of the Svelte explorer, so they do not show that this view is faster. The full spread is in `docs/perf-data/stage3-gpui-explorer-bench.md`, and every sample in the `.json` beside it.

### Mounting

- `waylode-gpui-shell --headless-explorer [REPO]` mounts the view over a real repository without a display, opens its first text file and that file's changes.
- `waylode-gpui-shell --explorer REPO [--open PATH]...` opens a window. On Linux this needs the new non-default feature `native-window`, which adds X11 and Wayland but no WebKit. The default Linux build is unchanged.
- The window was opened under Xvfb with software Vulkan (lavapipe) and checked by screenshot: tree, highlighted editor, selection, split, changes, table, image, filter and the agent bar; and later the language findings with a fix, the margin as changes and as blame with its cards, the overview, and the history with an old version open. It has not been run on a real display, on macOS or Windows, or with a screen reader or a real input method.

### Missing compared with the Svelte explorer

- Creating, renaming, moving or deleting files.
- Git actions and context menus on rows, and revealing a file in other parts of the app.
- Find in file, glob, regex, `is:` and `ext:` filters, and multiple cursors.
- Coverage marks, and comparing any two versions of a file.
- In the history: a filter, day headings, a commit's own changes, and actions on a commit. Dates are in UTC, not local time.
- The margin and language check choices are not kept between runs.
- Colours, icons and themes from VS Code extensions.
- Rendered Markdown, PDF, audio, video and hex views. Markdown opens as text, and binary files show their type and size.
- Syntax colours in the changes view, and staging from it.
- Watching the disk: Refresh or F5 reads it again. A commit made elsewhere shows in the margin and the history only then. Open tabs and sizes are not kept between runs.
- Keyboard resizing of the dividers, and keyboard scrolling of tables, archives and notebooks.

### Gate

The sign-off gate in section 6 applies to this view unchanged: it stays in these two crates until Stages 1 and 2 are signed off.

## 8. Native Diff Viewer (Rust, Rune, GPUI)

A third view, chosen because its engine is hot code and its TypeScript is pure and well tested. It follows the same gate: nothing here is wired into `src-tauri`, and `DiffViewer.svelte` with `src/lib/diff/*.ts` stays the shipping implementation.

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

## 9. Repository Strip (`RepoTabsView`)

A fourth view, under the same gate: `RepoTabBar.svelte` stays the shipping strip, and its TypeScript rules are deleted only when this view replaces it.

**Why.** On macOS, WebKit scrolls an `overflow: auto` box in the app's process while a separate web process paints it. On a loaded machine the strip moved past what had been painted, and its tabs were blank until the web process ran again. GPUI scrolls and paints in one process.

| Layer | Where | Ported from |
| --- | --- | --- |
| Rules, no GPUI | `src/repo_tabs/model.rs`, `arrange.rs`, `color.rs`, `logo.rs` | `tabGroups.ts`, `repoFamily.ts`, `paths.ts`, `activationStops` in `stripNav.ts`, and the moving, colour and logo rules beside them |
| View | `src/repo_tabs/view.rs`, `menu.rs` | the strip, its "N more" menu and its context menus in `RepoTabBar.svelte` |
| Scrolling, shared with the explorer's file tabs | `src/strip.rs` | the reveal rule of `RepoTabBar.svelte` |
| Real repositories (`waylode-backend`) | `src/repo_tabs/waylode.rs` | - |

The view draws a `StripState` and reports what was chosen as a `RepoTabsEvent`. It owns no tabs: open repositories, their groups and their order are only in the Svelte store today, and moving that to Rust is a separate step that the shipping switch needs.

**Ported**: tabs with branch, conflicts, terminals and changes; groups and their collapses; several checkouts under one head; close by button, middle click and Delete; the active tab brought into view when it changes and not otherwise; "N more" with a menu, counted after layout so that it follows the window and the wheel. Keys: arrows, Home, End, Enter or Space, Delete, `+`/`-` to unfold or fold, Ctrl+Shift+arrows to move, `p` to pin, Shift+F10 for the menu, Tab to the "N more" button. Dragging a tab or a stack to either side of another, onto a group, or over a collapsed group until it opens. A context menu on tabs, stacks and groups. Tab and group colours. The repository's own logo, or its letters.

**Not ported**: Fleet, Agents and Tasks tabs; the hover card; logos picked by hand, which only the Svelte store holds; "Revoke repository trust…"; agent requests; the Open button with recent repositories; the window drag zone. Closing a group does not ask first: its row says how many tabs go.

**Parity.** `src/lib/repos/repoTabsParityFixtures.test.ts` writes `fixtures/repo-tabs-parity-fixtures.json` (300 generated strips, moves and drops on every sixth of them, names, paths, labels, colours and logo choices) and `tests/repo_tabs_parity.rs` runs it. The Rust half is not in CI, like the rest of this crate. The two known differences are at the top of `model.rs`.

**Mounting.** `waylode-gpui-shell --repo-tabs REPO...` opens a window with the strip over the explorer. It was opened on macOS over 15 real repositories and checked by screenshot. That showed two faults the headless tests cannot see, which also affected `--explorer`: the shell did not start on macOS for want of the Swift runtime path, and no text was drawn without `gpui_platform`'s `font-kit` feature. Logos and stacks were seen in a real window on 2026-12-30; dragging and the context menus only in headless tests. Not checked: scrolling with a real trackpad, a screen reader, Windows, Linux, and frame times.

## 10. Sidebar (`SidebarView`)

A fifth view, under the same gate: `Sidebar.svelte` and `BranchList.svelte` stay the shipping sidebar. It is native for the reason in section 9: the web list went blank in the same way.

| Layer | Where | Ported from |
| --- | --- | --- |
| Rules, no GPUI | `src/sidebar/model.rs` | `groupBranches.ts`, `flattenRows.ts`, `hasUnstagedChanges` in `fileStatus.ts` |
| View | `src/sidebar/view.rs` | the changed files of `Sidebar.svelte`, the list of `BranchList.svelte` |
| Real repositories (`waylode-backend`) | `src/sidebar/waylode.rs` | - |

**Ported**: staged and unstaged files with their counts; local, remote, pinned and tag sections with folders; the text filter and the branch tabs; ahead, behind, default, gone, age, author, summary and size of a branch. Only the rows in sight are made. New rows above do not move what is being read. The three reads fail apart and each says so. A branch that is not measured yet is kept apart from one with no changes, but both are drawn without a size. Keys: arrows, Home, End, Enter or Space, `p` to pin, `/` to filter.

**It only reads.** Checkout, stage, discard, create, delete, merge and push go through the app's guard and are not here, and neither is the commit composer. Choosing a file opens its changes in the explorer, whose diff is the same one from "Staged" and from "Changes". Choosing a branch only marks it: this window has no history to narrow.

**Not ported**: context menus; pull request chips; freshness and signature badges; the worktrees panel; row density and layout settings; keeping pins, which the Svelte app stores in the web view.

**Parity.** `src/lib/branches/sidebarParityFixtures.test.ts` writes `fixtures/sidebar-parity-fixtures.json` (80 generated lists, six views of each) and `tests/sidebar_parity.rs` runs it. One difference is known: names outside ASCII sort by code point, not by the browser's collation tables.

**Mounting.** `waylode-gpui-shell --repo-tabs REPO...` shows it beside the explorer. The active repository is read every five seconds, and never while a read is still running. It was seen on macOS over real repositories, by screenshot. Not checked: a real trackpad, a screen reader, Windows, Linux, and frame times.
