# Research: 005 - Feature Enablement, Finer Visibility & Mods

## Verified in source (2026-11-28)

- **Hiding is header-only:** `hiddenViews` is read only by `ViewTabBar.svelte:67` and `SettingsModal.svelte`. The palette (`src/lib/palette/catalog.ts:185`) never reads it.
- **Panes mount on demand:** an exclusive `{#if activeTab === …}` chain (`src/App.svelte:1536-1556`) means a hidden, inactive view costs nothing.
- **The native menu already supports disable:**
  - the frontend sends `MenuState.enabled` (`src/lib/desktop/menuState.ts`);
  - Rust applies it with `set_enabled` (`src-tauri/src/desktop/menu.rs:570,587`);
  - Rust refuses actions that are not enabled (`src-tauri/src/desktop/mod.rs:110`).
- **The menu projection is checked:** the native section list is a hand-maintained projection of `viewRegistry.ts`, checked both ways by `view-menu-contract.test.ts` (`src-tauri/src/desktop/actions.rs:96-97`).
- **The page-switch seam:** `setActiveTab` (`src/lib/repos/viewNavigation.ts:234`). DevMap reports 51 depth-1 dependents of `setActiveTab`. That count includes files and tests, and its truncation flags were unchecked.
- **Webview-only toggles:**
  - `autoScanGithubAlerts`, `autoRunCoverage` and `checkForUpdates` are stored under `localStorage` key `gitpulse_interface_prefs` (`interfaceStore.ts:475`). `rg -uu` over `src-tauri/src` finds no reader.
  - `cmd_check_app_update` is called only by `src/lib/updates/updateCheck.ts:236`, and the alert scan only from `src/App.svelte:1134`, so "off" already means no request.
- **Rust-owned switches:** `tools.json` blocks `review_gate` (lenient, `unreadable` + `raw`), `verify_status` and `host_load.enabled` (`src-tauri/src/tool_config.rs:1716-1790, 3229-3260`). The read-modify-write is `tool_config::update` (`:2880`).
- **Background loops:**
  - CI watch: `spawn_service("workbench-ci-watch")` (`src-tauri/src/workbench/ci_watch.rs:1003-1017`).
  - Verification sweep: `spawn_service("workbench-verification")`, 3 s period (`src-tauri/src/workbench/verification_driver.rs:67,1149-1182`).
  - DevMap live refresh: `cmd_devmap_maybe_refresh` → `devmap::live::start_refresh` (`src-tauri/src/commands/intel.rs:186`).
- **No mod system:** `rg -uu` over `src`, `src-tauri/src`, `crates`, `docs` and `plugins` finds none. `plugins/waylode` is the agent-client plugin.
- **Declarative-input precedent:** the theme validator (`src/lib/ui/appearance/themeFile.ts`): 64 KiB cap, allow-list, never throws.
- **Consent precedent:** worktree hooks need exact-content approval (`src-tauri/src/engine/worktree_hooks.rs:1-14`).
- **Mod security surface:**
  - CSP allows `img-src https:` (`src-tauri/tauri.conf.json:40`).
  - `capabilities/default.json` grants 381 `allow-cmd-*` entries to the single `main` window.

## Reported by audit lanes (not re-verified)

- **Unread files:** Rust startup of remote/relay, Manvi, AI commit brief and the ingest catch-up thread were not read.
- **Health surfaces:** where the CI-watch health is shown to the user, and whether cards awaiting verification name the sweep.
