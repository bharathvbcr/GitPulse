# Tasks: 005 - Feature Enablement, Finer Visibility & Mods

## Phase 1: Feature Enablement
- [ ] [T-01] [US3] Add `FeatureSettings` to `ToolConfig` as a lenient `features` block (`unreadable` + `raw` like `review_gate`, 64-id and 64-byte bounds, unknown ids kept), with `features()`, `feature_enabled(id)` and `set_features(disabled)` refusing while unreadable `src-tauri/src/tool_config.rs` tests: cargo test --manifest-path src-tauri/Cargo.toml --lib tool_config::features
- [ ] [T-02] [US2] Add `cmd_features` and `cmd_features_save` with ACL grants and the IPC handler count `src-tauri/src/commands/app.rs` `src-tauri/src/lib.rs` `src-tauri/capabilities/default.json` `scripts/check-ipc-contract.test.ts` depends_on: [T-01] tests: cargo test --manifest-path src-tauri/Cargo.toml --test acl_contract
- [ ] [T-03] [US2] Skip the CI-watch sweep when `bg:ci-watch` is disabled and report "turned off" health `src-tauri/src/workbench/ci_watch.rs` depends_on: [T-01] tests: cargo test --manifest-path src-tauri/Cargo.toml --lib ci_watch
- [ ] [T-04] [US2] DEFERRED to a later lane: skip the verification sweep when `bg:verification-sweep` is disabled, once cards awaiting verification can say "turned off" (Phase 1 drops the id) `src-tauri/src/workbench/verification_driver.rs` depends_on: [T-01] tests: cargo test --manifest-path src-tauri/Cargo.toml --lib verification_driver
- [ ] [T-05] [US2] Return a `skip_disabled` live-refresh decision when `bg:devmap-live-refresh` is disabled, with its TS union member `src-tauri/src/devmap/live.rs` `src/lib/codeintel/` depends_on: [T-01] tests: cargo test --manifest-path src-tauri/Cargo.toml --lib devmap::live
- [ ] [T-06] [US2] Report `features.disabled` and `features.unreadable` in `waylode_status` `src-tauri/src/mcp/` depends_on: [T-01]
- [ ] [T-07] [US1] Add the feature catalog derived from `VIEW_REGISTRY`, the pinned list, the pure `clampView`, and the store with its last-known `localStorage` copy `src/lib/features/` tests: bunx vitest run src/lib/features
- [ ] [T-08] [US1] Close every door: `setActiveTab` refusal with one notice, the restore clamp in the store projection, palette `disabledReason`, `MenuState.enabled` subtraction with tray and Go fallbacks, header, section bar, ⌥N chords, shortcut rows and product tour `src/lib/repos/viewNavigation.ts` `src/lib/palette/catalog.ts` `src/lib/desktop/menuState.ts` `src/lib/views/` depends_on: [T-07] tests: bunx vitest run src/lib/views src/lib/desktop src/lib/palette src/lib/repos
- [ ] [T-09] [US1] Add Settings → Features, with one `data-setting` row per group and pinned ids shown locked, plus the section count in the docs `src/lib/ui/settingsSections.ts` `src/lib/ui/settingsCatalog.ts` `src/lib/components/SettingsModal.svelte` `docs/FEATURES.md` depends_on: [T-07] tests: bunx vitest run src/lib/components/SettingsModal.test.ts
- [ ] [T-10] [US1] Require `section:insights:health` for the GitHub alert scan `src/App.svelte` depends_on: [T-07]
- [ ] [T-11] [US2] Add a parity test: the Rust `KNOWN_BACKGROUND_FEATURES` equals the TS background catalog `src/lib/features/` `src-tauri/src/tool_config.rs` depends_on: [T-01, T-07]

## Phase 2: Finer Visibility
- [ ] [T-12] [US4] Hide individual sections with the same pin rules (cosmetic) `src/lib/views/viewVisibility.ts` `src/lib/stores/interfaceStore.ts`
- [ ] [T-13] [US4] Add a header-order preference `src/lib/views/viewNav.ts`
- [ ] [T-14] [US4] Hide the dock, Fleet and Agents surfaces `src/lib/stores/interfaceStore.ts`
- [ ] [T-15] [US4] Add per-section reset derived from `SETTINGS_CATALOG` `src/lib/ui/settingsCatalog.ts`
- [ ] [T-16] [US4] Export and import all preferences as one validated file (themeFile pattern) `src/lib/stores/interfaceStore.ts`
- [ ] [T-17] [US4] Add presets and a first-run "choose what you use" step `src/lib/components/onboarding/` depends_on: [T-09]
- [ ] [T-18] [US2] Move `autoScanGithubAlerts`, `autoRunCoverage` and `checkForUpdates` into `tools.json` so agents can read them `src-tauri/src/tool_config.rs` `src/lib/stores/interfaceStore.ts` depends_on: [T-01]

## Phase 3: Declarative Mods (Tier 0)
- [ ] [T-19] [US5] Add a key-binding table replacing the literal checks in `App.svelte` and the Rust accelerator constants `src/App.svelte` `src-tauri/src/desktop/menu.rs`
- [ ] [T-20] [US5] Add an action-id registry for palette commands `src/lib/palette/catalog.ts`
- [ ] [T-21] [US5] Add recipes for terminal and agent sessions with exact-content consent `src/lib/terminal/tabs.ts` `src-tauri/src/engine/worktree_hooks.rs`
- [ ] [T-22] [US5] Add the `waylode-mod/1` format, validator and Settings → Mods section `src/lib/mods/` depends_on: [T-16, T-19, T-20, T-21]

## Phase 4: Sandboxed And Executable Mods
- [ ] [T-23] [US6] Write a design spec for a separate-webview panel host with its own capability file, a narrow message API and a strict CSP `src-tauri/capabilities/` `src-tauri/tauri.conf.json` depends_on: [T-22]
