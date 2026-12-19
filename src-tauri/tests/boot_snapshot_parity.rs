//! Parity, fault-isolation, and startup-ordering tests for `cmd_boot_snapshot`
//! and deferred post-window desktop setup.

// Hermetic per-process HOME, XDG roots, git config, and trust store.
#[path = "../src/test_support/env.rs"]
mod hermetic_env;

use std::sync::Arc;
use waylode_lib::commands::boot::{
    build_boot_snapshot_standalone, build_boot_snapshot_with, build_user_config_snapshot,
    safe_mode_status, BootWindowStateSnapshot,
};
use waylode_lib::desktop::{accessibility, take_pending_open_from_state, DesktopState};
use waylode_lib::host_platform::HostPlatform;
use waylode_lib::mods::ModsState;
use waylode_lib::repository_trust::{
    arm_deferred_migration, ensure_migrated_if_armed, is_deferred_migration_armed,
    reset_deferred_migration_for_test,
};
use waylode_lib::tool_config;

#[test]
fn boot_snapshot_matches_individual_command_builders() {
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
    let state = ModsState::deferred();
    assert!(
        !state.is_loaded(),
        "ModsState::deferred() must not load mod registry synchronously before window creation"
    );

    let root = state.warm();
    assert!(
        state.is_loaded(),
        "ModsState::warm() must populate the registry on demand / in post-window setup"
    );
    assert!(!root.as_os_str().is_empty());
}

#[test]
fn startup_ordering_defers_mods_agy_and_trust_migration_until_post_window() {
    let lib_rs = include_str!("../src/lib.rs");

    let run_fn_start = lib_rs
        .find("pub fn run()")
        .expect("lib.rs defines pub fn run()");
    let build_win_pos = lib_rs[run_fn_start..]
        .find("build_main_window_with_visibility")
        .map(|off| run_fn_start + off)
        .expect("lib.rs calls build_main_window_with_visibility in run()");
    let before_window = &lib_rs[run_fn_start..build_win_pos];
    let after_window = &lib_rs[build_win_pos..];

    // Pre-window setup must use deferred mods + armed trust barrier and must
    // NOT run synchronous disk-heavy startup work before the window is built.
    assert!(
        before_window.contains("ModsState::deferred()"),
        "run() must manage ModsState::deferred() before window creation"
    );
    assert!(
        before_window.contains("repository_trust::arm_deferred_migration()"),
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
        after_window.contains("spawn_post_window_setup("),
        "run() must spawn post-window setup after build_main_window_with_visibility"
    );
    let post_fn_start = lib_rs
        .find("fn spawn_post_window_setup")
        .expect("lib.rs defines spawn_post_window_setup");
    let post_fn_body = &lib_rs[post_fn_start..];
    assert!(post_fn_body.contains("agy_plugin::apply_from_settings()"));
    assert!(post_fn_body.contains(".warm()"));
    assert!(post_fn_body.contains("ModWatcher::start"));
    assert!(post_fn_body.contains("repository_trust::persistent_root()"));
}

#[test]
fn repository_trust_once_barrier_synchronizes_concurrent_callers() {
    reset_deferred_migration_for_test();
    assert!(!is_deferred_migration_armed());

    let tmp = tempfile::tempdir().expect("tempdir for trust barrier test");
    let root = Arc::new(tmp.path().join("trust-root"));
    std::fs::create_dir_all(root.as_ref()).expect("create trust root");

    // Unarmed calls are strict no-ops (headless read-only invariant).
    ensure_migrated_if_armed(root.as_ref());
    assert!(!is_deferred_migration_armed());

    // Arm the barrier and race 4 threads through ensure_migrated_if_armed.
    arm_deferred_migration();
    assert!(is_deferred_migration_armed());

    let mut handles = Vec::new();
    for _ in 0..4 {
        let dir = Arc::clone(&root);
        handles.push(std::thread::spawn(move || {
            ensure_migrated_if_armed(dir.as_ref());
        }));
    }
    for handle in handles {
        handle.join().expect("barrier thread joins cleanly");
    }

    // Subsequent calls return immediately via the fast-path atomic check.
    ensure_migrated_if_armed(root.as_ref());
    reset_deferred_migration_for_test();
}
