// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Parity, fault-isolation, and startup-ordering tests for `cmd_boot_snapshot`
//! and deferred post-window desktop setup.

// Hermetic per-process HOME, XDG roots, git config, and trust store.
#[path = "../src/test_support/env.rs"]
mod hermetic_env;

use waylode_lib::commands::boot::{
    build_boot_snapshot_standalone, build_boot_snapshot_with, build_user_config_snapshot,
    build_user_config_snapshot_with_workbench, safe_mode_status, BootWindowStateSnapshot,
};
use waylode_lib::commands::resolve_repo_paths_batch;
use waylode_lib::desktop::{accessibility, take_pending_open_from_state, DesktopState};
use waylode_lib::host_platform::HostPlatform;
use waylode_lib::ipc_error::IpcErrorKind;
use waylode_lib::mods::ModsState;
use waylode_lib::procguard::LockedSpawn;
use waylode_lib::tool_config;
use waylode_lib::workbench::WorkbenchState;

#[test]
fn boot_snapshot_matches_individual_command_builders() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let desktop = DesktopState::default();
    let expected_safe_mode = safe_mode_status();
    let expected_pending_open = take_pending_open_from_state(&desktop);
    let expected_tool_config = tool_config::view().expect("tool_config::view succeeds");
    let expected_features = tool_config::features_view();
    let expected_window_state = BootWindowStateSnapshot {
        host_platform: HostPlatform::detect(),
        accessibility_display: accessibility::current_without_observer(),
        idle_memory: desktop.hibernation.status(),
    };
    let expected_user_config =
        build_user_config_snapshot().expect("build_user_config_snapshot succeeds");

    let snapshot = build_boot_snapshot_standalone(&desktop);

    assert!(snapshot.safe_mode.ok);
    assert_eq!(snapshot.safe_mode.error, None);
    assert_eq!(
        serde_json::to_value(&snapshot.safe_mode.data).unwrap(),
        serde_json::to_value(Some(&expected_safe_mode)).unwrap()
    );

    assert!(snapshot.pending_open.ok);
    assert_eq!(snapshot.pending_open.error, None);
    assert_eq!(snapshot.pending_open.data, expected_pending_open);

    assert!(snapshot.tool_config.ok);
    assert_eq!(snapshot.tool_config.error, None);
    assert_eq!(
        serde_json::to_value(&snapshot.tool_config.data).unwrap(),
        serde_json::to_value(Some(&expected_tool_config)).unwrap()
    );

    assert!(snapshot.features.ok);
    assert_eq!(snapshot.features.error, None);
    assert_eq!(
        serde_json::to_value(&snapshot.features.data).unwrap(),
        serde_json::to_value(Some(&expected_features)).unwrap()
    );

    assert!(snapshot.window_state.ok);
    assert_eq!(snapshot.window_state.error, None);
    let actual_window_state = snapshot
        .window_state
        .data
        .as_ref()
        .expect("window_state.data present");
    assert_eq!(
        actual_window_state.host_platform,
        expected_window_state.host_platform
    );
    assert_eq!(
        actual_window_state.idle_memory,
        expected_window_state.idle_memory
    );
    assert_eq!(
        actual_window_state
            .accessibility_display
            .reduce_transparency,
        expected_window_state
            .accessibility_display
            .reduce_transparency
    );
    assert_eq!(
        actual_window_state.accessibility_display.reason,
        expected_window_state.accessibility_display.reason
    );
    assert!(
        actual_window_state.accessibility_display.seq
            >= expected_window_state.accessibility_display.seq
    );

    assert!(snapshot.user_config.ok);
    assert_eq!(snapshot.user_config.error, None);
    assert_eq!(snapshot.user_config.data, Some(expected_user_config));
}

#[test]
fn boot_snapshot_isolates_per_section_errors() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let desktop = DesktopState::default();
    let idle_memory = desktop.hibernation.status();

    // Case 1: tool_config and user_config fail; all other sections remain healthy.
    let partial = build_boot_snapshot_with(
        || Ok(safe_mode_status()),
        || Ok(Some("/repos/pending".to_string())),
        || Err("corrupt tool_config.json".to_string()),
        || Ok(tool_config::features_view()),
        || {
            Ok(BootWindowStateSnapshot {
                host_platform: HostPlatform::detect(),
                accessibility_display: accessibility::current_without_observer(),
                idle_memory: idle_memory.clone(),
            })
        },
        || Err("corrupt user config".to_string()),
    );

    assert!(partial.safe_mode.ok);
    assert!(partial.safe_mode.data.is_some());
    assert_eq!(partial.safe_mode.error, None);

    assert!(partial.pending_open.ok);
    assert_eq!(partial.pending_open.data.as_deref(), Some("/repos/pending"));
    assert_eq!(partial.pending_open.error, None);

    assert!(!partial.tool_config.ok);
    assert!(partial.tool_config.data.is_none());
    assert_eq!(
        partial.tool_config.error.as_deref(),
        Some("corrupt tool_config.json")
    );

    assert!(partial.features.ok);
    assert!(partial.features.data.is_some());
    assert_eq!(partial.features.error, None);

    assert!(partial.window_state.ok);
    assert!(partial.window_state.data.is_some());
    assert_eq!(partial.window_state.error, None);

    assert!(!partial.user_config.ok);
    assert!(partial.user_config.data.is_none());
    assert_eq!(
        partial.user_config.error.as_deref(),
        Some("corrupt user config")
    );

    // Case 2: safe_mode, pending_open, features, window_state fail; config sections stay healthy.
    let inverse = build_boot_snapshot_with(
        || Err("safe mode probe unavailable".to_string()),
        || Err("pending open queue locked".to_string()),
        tool_config::view,
        || Err("features unavailable".to_string()),
        || Err("window state unavailable".to_string()),
        build_user_config_snapshot,
    );

    assert!(!inverse.safe_mode.ok);
    assert!(inverse.safe_mode.data.is_none());
    assert_eq!(
        inverse.safe_mode.error.as_deref(),
        Some("safe mode probe unavailable")
    );
    assert!(!inverse.pending_open.ok);
    assert!(inverse.pending_open.data.is_none());
    assert!(inverse.tool_config.ok);
    assert!(inverse.tool_config.data.is_some());
    assert!(!inverse.features.ok);
    assert!(inverse.features.data.is_none());
    assert!(!inverse.window_state.ok);
    assert!(inverse.window_state.data.is_none());
    assert!(inverse.user_config.ok);
    assert!(inverse.user_config.data.is_some());
}

#[test]
fn mods_state_deferred_avoids_sync_disk_load_until_warmed() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let dir = tempfile::tempdir().expect("tempdir for mods state test");
    let state = ModsState::empty_at(dir.path().to_path_buf());
    let loader = state.loader();
    assert!(
        !loader.is_loaded(),
        "ModsState::empty_at() must not load mod registry synchronously before window creation"
    );

    state.populate_from_disk();
    assert!(
        loader.is_loaded(),
        "ModsState::populate_from_disk() must populate the registry in post-window setup"
    );
}

#[test]
fn startup_ordering_defers_mods_agy_and_trust_migration_until_post_window() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let lib_rs = include_str!("../src/lib.rs");
    let startup_rs = include_str!("../src/startup.rs");

    let run_fn_start = lib_rs
        .find("pub fn run()")
        .expect("lib.rs defines pub fn run()");
    let build_win_pos = lib_rs[run_fn_start..]
        .find("build_main_window_with_visibility")
        .map(|off| run_fn_start + off)
        .expect("lib.rs calls build_main_window_with_visibility in run()");
    let before_window = &lib_rs[run_fn_start..build_win_pos];
    let after_window = &lib_rs[build_win_pos..];

    // Pre-window setup must use empty mods + armed trust barrier and must
    // NOT run synchronous disk-heavy startup work before the window is built.
    assert!(
        before_window.contains("ModsState::empty()"),
        "run() must manage ModsState::empty() before window creation"
    );
    assert!(
        before_window.contains("repository_trust::begin_async_migration()"),
        "run() must arm the repository_trust once-barrier before window creation"
    );
    assert!(
        !before_window.contains("ModsState::load_default"),
        "ModsState::load_default must not run synchronously before build_main_window_with_visibility"
    );
    assert!(
        !before_window.contains("agy_plugin::apply_from_settings"),
        "agy_plugin::apply_from_settings must not run synchronously before build_main_window_with_visibility"
    );
    assert!(
        !before_window.contains("ModWatcher::start"),
        "ModWatcher::start must not run synchronously before build_main_window_with_visibility"
    );
    assert!(
        !before_window.contains("repository_trust::migrate_store"),
        "repository_trust::migrate_store must not run synchronously before build_main_window_with_visibility"
    );

    // Post-window setup must be spawned after window creation and must run
    // the deferred tasks off the main thread.
    assert!(
        after_window.contains("startup::spawn_post_webview_tasks("),
        "run() must spawn post-window setup after build_main_window_with_visibility"
    );
    assert!(startup_rs.contains("agy_plugin::apply_from_settings"));
    assert!(startup_rs.contains("populate_from_disk()"));
    assert!(startup_rs.contains("ModWatcher::start"));
    assert!(startup_rs.contains("repository_trust::run_async_migration"));
    assert!(
        !lib_rs.contains("bridge_migration::run_bridge_handoff_default"),
        "lib.rs must not run bridge_migration::run_bridge_handoff_default synchronously in setup"
    );
    assert!(startup_rs.contains("bridge_migration::run_bridge_handoff_default"));

    // Non-window-critical background services must not run synchronously
    // before build_main_window_with_visibility.
    assert!(
        !before_window.contains("alerts::start("),
        "alerts::start must be deferred into startup::spawn_post_webview_tasks"
    );
    assert!(
        !before_window.contains("start_host_load_sampler(app.handle())"),
        "start_host_load_sampler must be deferred into startup::spawn_post_webview_tasks"
    );
    assert!(
        !before_window.contains("alerts::bridge::apply("),
        "alerts::bridge::apply must be deferred into startup::spawn_post_webview_tasks"
    );
    assert!(
        !before_window.contains(".start_watcher("),
        "kb_state.start_watcher must be deferred into startup::spawn_post_webview_tasks"
    );
    assert!(
        !before_window.contains("storage::hygiene::global::start_scheduler"),
        "storage::hygiene::global::start_scheduler must be deferred into startup::spawn_post_webview_tasks"
    );
    assert!(
        !before_window.contains("idle_trim::start_runtime_resource_reaper"),
        "idle_trim::start_runtime_resource_reaper must be deferred into startup::spawn_post_webview_tasks"
    );

    // Window-critical managed state and guards must remain initialized before
    // build_main_window_with_visibility.
    assert!(before_window.contains("KeybindingsState::load_default()"));
    assert!(before_window.contains("TerminalSessions::from_settings()"));
    assert!(before_window.contains("desktop::install_menu("));
    assert!(before_window.contains("repository_trust::begin_async_migration()"));

    // Deferred background services must be spawned inside spawn_post_webview_tasks,
    // and RuntimeResourceReaper must be read via try_state on exit.
    assert!(startup_rs.contains("crate::alerts::start("));
    assert!(startup_rs.contains("crate::alerts::bridge::apply("));
    assert!(startup_rs.contains("kb_state.start_watcher("));
    assert!(startup_rs.contains("crate::storage::hygiene::global::start_scheduler()"));
    assert!(startup_rs.contains("crate::idle_trim::start_runtime_resource_reaper()"));
    assert!(lib_rs.contains("app.try_state::<idle_trim::RuntimeResourceReaper>()"));
    assert!(!lib_rs.contains("app.state::<idle_trim::RuntimeResourceReaper>()"));
}

#[test]
fn boot_user_config_degrades_independently_when_workbench_store_fails() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let dir = tempfile::tempdir().expect("tempdir for corrupt workbench test");
    let corrupt_path = dir.path().join("corrupt.sqlite");
    std::fs::write(&corrupt_path, b"not a sqlite database").expect("write corrupt file");
    let broken_workbench = WorkbenchState::for_profile_path(&corrupt_path);
    let desktop = DesktopState::default();
    let idle_memory = desktop.hibernation.status();

    let snapshot = build_boot_snapshot_with(
        || Ok(safe_mode_status()),
        || Ok(None),
        tool_config::view,
        || Ok(tool_config::features_view()),
        || {
            Ok(BootWindowStateSnapshot {
                host_platform: HostPlatform::detect(),
                accessibility_display: accessibility::current_without_observer(),
                idle_memory,
            })
        },
        || build_user_config_snapshot_with_workbench(&broken_workbench),
    );

    assert!(snapshot.safe_mode.ok);
    assert!(snapshot.pending_open.ok);
    assert!(snapshot.tool_config.ok);
    assert!(snapshot.features.ok);
    assert!(snapshot.window_state.ok);
    assert!(!snapshot.user_config.ok);
    assert!(snapshot.user_config.data.is_none());
    assert!(snapshot.user_config.error.is_some());
}

#[test]
fn resolve_repo_paths_batch_preserves_order_and_classifies_failures() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let dir = tempfile::tempdir().expect("tempdir for batch resolve test");
    let repo_a = dir.path().join("alpha");
    let repo_b = dir.path().join("beta");
    let missing = dir.path().join("does-not-exist");

    for repo in [&repo_a, &repo_b] {
        std::fs::create_dir_all(repo).expect("create repo dir");
        let status = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(repo)
            .status_locked()
            .expect("git init");
        assert!(status.success(), "git init succeeded");
    }

    // Only Unix can tell that a repository is inert, so elsewhere alpha is approved.
    if !cfg!(unix) {
        use waylode_lib::repository_trust::{grant, inspect};
        let alpha = repo_a.to_str().unwrap();
        grant(alpha, &inspect(alpha).unwrap().identity, false).unwrap();
    }

    // Add a non-inert git config hook to repo_b so trust refusal is exercised.
    let status = std::process::Command::new("git")
        .args(["config", "core.fsmonitor", "/evil/hook"])
        .current_dir(&repo_b)
        .status_locked()
        .expect("git config core.fsmonitor");
    assert!(status.success());

    let inputs = vec![
        repo_a.to_string_lossy().to_string(),
        missing.to_string_lossy().to_string(),
        repo_b.to_string_lossy().to_string(),
    ];
    let results = resolve_repo_paths_batch(inputs.clone());
    assert_eq!(results.len(), 3);
    assert_eq!(results[0].input_path, inputs[0]);
    assert!(
        results[0].ok,
        "an admitted repo resolves: {:?}",
        results[0].error
    );
    assert!(results[0].resolved.is_some());
    assert_eq!(results[0].error_kind, None);

    assert_eq!(results[1].input_path, inputs[1]);
    assert!(!results[1].ok);
    assert!(results[1].resolved.is_none());
    assert!(results[1].error.is_some());

    assert_eq!(results[2].input_path, inputs[2]);
    assert!(!results[2].ok);
    assert!(results[2].resolved.is_none());
    assert_eq!(
        results[2].error_kind,
        Some(IpcErrorKind::RepositoryTrustRequired)
    );
}
