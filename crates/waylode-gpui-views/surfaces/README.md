# Surfaces

Each folder is one part of the app as a crate of native views. They are members of the workspace in [`../Cargo.toml`](../Cargo.toml), share its lockfile, and are built from the widgets in [`../src/kit`](../src/kit/mod.rs). The Svelte views in `src/` are still what ships; see the gate in [`../STAGE3_REPORT.md`](../STAGE3_REPORT.md).

| Crate | What it draws | Ported from |
| --- | --- | --- |
| `history` | commit graph, commit details, HEAD moves, suspects, rebase | `HistoryView`, `CommitTable`, `CommitDetails`, `ReflogViewer`, `SuspectsList`, `RebaseModal` |
| `changes` | the diff viewer with staging, search, comments and images | `DiffViewer`, `UnifiedPatchView`, `DiffFileRail`, `DiffHistoryGraph`, `ImageDiffViewer` |
| `branches` | the sidebar with its Git actions and the commit composer | `Sidebar`, `BranchList`, `CommitComposer`, `BranchCleanupModal`, `RemoteOpCancelPill` |
| `files` | file operations, search in files, blame, previews | `src/lib/components/files`, `FileViewer`, `BlameViewer`, `ContentSearch` |
| `work` | dashboard, worktrees, conflicts, branch chains, campaigns | `WorkView`, `WorktreesPanel`, `ConflictEditor`, `CodeStackViewer`, `campaigns` |
| `github` | pull requests, issues, runs, releases, local checks, deploys | `GitHubPanel`, `src/lib/components/github`, `FirebasePanel`, `ForgeImportModal` |
| `tasks` | task board, editor, agents on tasks | `TaskBoard`, `TaskEditor` and the other `Task*` |
| `insights` | activity, coverage, health, secrets, storage | `PulseView`, `CoverageViewer`, `HealthPanel`, `StoragePanel` |
| `manvi` | conversations with coding agents | `src/lib/components/mavi` |
| `agents` | agents plane, inbox, fleet, policy, runners | `AgentsView`, `AgentInbox`, `FleetView`, `PolicyActivity`, `runners` |
| `dock` | terminals, splits, console | `TerminalDock`, `TerminalPanel`, `TerminalSession`, `Dock*` |
| `map` | code map, graphs, doc search, browser pane | `RepoMapPanel`, `CodeGraphCanvas`, `BrowserSession` |
| `settings` | settings, first run, diagnostics, updates | `SettingsModal` and its sections, `onboarding`, `DiagnosticsModal` |
| `frame` | view bar, status bar, palette, shortcuts, notifications | `App`, `ViewTabBar`, `StatusBar`, `CommandPalette`, `ShortcutsModal` |

`PARITY.md` in each folder lists what is ported and what is missing. A gap is written down, never implied to be done.

## Rules for a view

**Layers.** Keep them in separate files.

1. `model` (or several): rules, no GPUI. Ported from the TypeScript modules, with the cases of their tests. This is most of the work and where the bugs are.
2. `wire`: what the host answers. The field names are those of the Rust types behind the commands in `src-tauri/src`, so the host adapter is a plain conversion.
3. `backend`: an object-safe trait (`Send + Sync`), one method per command the Svelte view calls, each documented with its `cmd_*` name. Methods block and return `Result<T, String>`. An in-memory implementation serves tests and examples.
4. `view`: GPUI. Calls the backend in `cx.background_spawn`, never on the main thread, and drops answers to old questions (`kit::load::Turn`).
5. `waylode`: the real backend, behind the feature `waylode-backend`. It calls `waylode_lib::commands::cmd_*`, so every guard the app has stays in the path.

**What the app promises, kept.**

- A read that failed is never an empty list, and a check that did not run is never a pass. Use `kit::Load` and `widgets::failure`; say when a list was cut.
- An action that destroys work asks first, says what goes, and names the exact target that was on screen when it was pressed. Two presses never run it twice.
- Text from a repository, a pull request or an agent is data: it is drawn, never run, and an address in it opens only when it is pressed.
- Words come from the Svelte view. Change them only where they name a control that is not there.

**Controls.** Every control comes from `kit::widgets`, or has a role, a name, a Tab stop, a focus ring and a `debug_selector` of its own. Lists of unknown length are virtual (`uniform_list` or `list`). A whole view works from the keyboard.

An element takes one tooltip: a second `.tooltip(...)` panics in GPUI, and so does a second hover style. `icon_button` already has one; use `icon_button_with_tip` for other words. Keep the keyboard alive when a focused control goes away with `kit::drag::keep_focus`. Panes are resized with `kit::drag::{splitter, on_split}`, lists of choices are `widgets::select` with `menu::OpenMenu`.

**Going elsewhere.** A view emits `kit::SurfaceEvent` and does not know the other views.

**Tests.** Drive the view through `kit::testing` (real clicks and keys) as well as testing the model. Test what a person would notice: what a press sends to the backend, that a failure is shown, that a stale answer is dropped.

## Building

```bash
cargo test --manifest-path crates/waylode-gpui-views/Cargo.toml -p waylode-gpui-history --features waylode-backend
```
