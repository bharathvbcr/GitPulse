// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

mod common;

use std::fs;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use waylode_lib::desktop::bridge_migration::{
    classify_codesign_authority, run_bridge_handoff_in, write_bridge_receipt, KeychainProbeOutcome,
    KNOWN_KEYCHAIN_SERVICES, MIGRATION_STATE_FILE, UNIFIED_WAYLODE_DOWNLOAD_URL,
};
use waylode_lib::startup::{run_deferred_startup, PreWebViewCounters, StartupPhases};

#[test]
fn bridge_receipt_writes_0600_preserves_config_is_replay_safe_and_refuses_symlinks() {
    common::unmetered_spawns();
    let dir = tempfile::tempdir().unwrap();
    let config_dir = dir.path();

    let ui_path = config_dir.join("ui.json");
    let keys_path = config_dir.join("keys.json");
    let channel_path = config_dir.join("channel.json");
    fs::write(&ui_path, r#"{"theme":"midnight"}"#).unwrap();
    fs::write(&keys_path, r#"{"version":2}"#).unwrap();
    fs::write(&channel_path, r#"{"channel":"preview"}"#).unwrap();

    let receipt = write_bridge_receipt(config_dir, "0.2.0-beta.2", "ad-hoc", &|service| {
        if service == "com.gitpulse.remote.signing" {
            KeychainProbeOutcome::Readable
        } else {
            KeychainProbeOutcome::NotFound
        }
    })
    .expect("bridge receipt should write");

    assert_eq!(receipt.schema_version, 1);
    assert_eq!(receipt.source_app_version, "0.2.0-beta.2");
    assert_eq!(receipt.source_signing_mode, "ad-hoc");
    assert_eq!(receipt.target_download_url, UNIFIED_WAYLODE_DOWNLOAD_URL);
    assert!(receipt.handoff_notice.contains("Developer ID"));
    assert!(receipt.config_checksums.contains_key("ui.json"));
    assert!(receipt.config_checksums.contains_key("keys.json"));
    assert!(receipt.config_checksums.contains_key("channel.json"));
    assert!(receipt
        .keychain_services
        .iter()
        .any(|s| s.service == "com.gitpulse.remote.signing" && s.status == "readable"));
    assert!(receipt
        .keychain_services
        .iter()
        .any(|s| s.service == "dev.vbcr.waylode.account-session"));

    // Existing config files must never be deleted or modified.
    assert_eq!(
        fs::read_to_string(&ui_path).unwrap(),
        r#"{"theme":"midnight"}"#
    );
    assert_eq!(fs::read_to_string(&keys_path).unwrap(), r#"{"version":2}"#);
    assert_eq!(
        fs::read_to_string(&channel_path).unwrap(),
        r#"{"channel":"preview"}"#
    );

    let receipt_path = config_dir.join(MIGRATION_STATE_FILE);
    assert!(receipt_path.is_file(), "the receipt must be on disk");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&receipt_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "migration-state.json must be 0600");
    }

    // Replay safety: second call preserves original receipt without clobbering.
    let replayed = write_bridge_receipt(config_dir, "0.2.0-beta.2", "ad-hoc", &|_| {
        KeychainProbeOutcome::NotFound
    })
    .expect("replay should succeed");
    assert_eq!(replayed.created_at_unix, receipt.created_at_unix);
    assert_eq!(replayed.config_checksums, receipt.config_checksums);

    // Symlink refusal (O_NOFOLLOW).
    #[cfg(unix)]
    {
        let sym_dir = tempfile::tempdir().unwrap();
        let target = sym_dir.path().join("target.json");
        fs::write(&target, "{}").unwrap();
        std::os::unix::fs::symlink(&target, sym_dir.path().join(MIGRATION_STATE_FILE)).unwrap();
        assert!(
            write_bridge_receipt(sym_dir.path(), "0.2.0-beta.2", "ad-hoc", &|_| {
                KeychainProbeOutcome::NotFound
            })
            .is_err()
        );
    }
}

#[test]
fn classifies_codesign_authority_for_adhoc_vs_developer_id() {
    common::unmetered_spawns();
    assert_eq!(
        classify_codesign_authority("Signature=adhoc\nTeamIdentifier=not set\n"),
        "ad-hoc"
    );
    assert_eq!(
        classify_codesign_authority(
            "Authority=Developer ID Application: Example Corp (TEAM123456)\nTeamIdentifier=TEAM123456\n"
        ),
        "developer-id"
    );
    assert_eq!(classify_codesign_authority(""), "unknown");
}

#[test]
fn warm_launch_skips_detect_signing_mode_when_receipt_exists() {
    common::unmetered_spawns();
    let dir = tempfile::tempdir().unwrap();
    let config_dir = dir.path();
    fs::write(config_dir.join("ui.json"), r#"{"theme":"midnight"}"#).unwrap();

    let signing_calls = AtomicUsize::new(0);
    let probe_calls = AtomicUsize::new(0);

    let first = run_bridge_handoff_in(
        config_dir,
        "0.2.0-beta.2",
        || {
            signing_calls.fetch_add(1, Ordering::SeqCst);
            "ad-hoc"
        },
        &|_| {
            probe_calls.fetch_add(1, Ordering::SeqCst);
            KeychainProbeOutcome::NotFound
        },
    )
    .expect("first-launch handoff should succeed");

    assert_eq!(signing_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        probe_calls.load(Ordering::SeqCst),
        KNOWN_KEYCHAIN_SERVICES.len()
    );

    let warm = run_bridge_handoff_in(
        config_dir,
        "0.2.0-beta.2",
        || {
            signing_calls.fetch_add(1, Ordering::SeqCst);
            "developer-id"
        },
        &|_| {
            probe_calls.fetch_add(1, Ordering::SeqCst);
            KeychainProbeOutcome::Readable
        },
    )
    .expect("warm-launch handoff should succeed");

    assert_eq!(signing_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        probe_calls.load(Ordering::SeqCst),
        KNOWN_KEYCHAIN_SERVICES.len()
    );
    assert_eq!(warm, first);
}

#[test]
fn deferred_startup_defers_bridge_handoff_after_window_creation() {
    common::unmetered_spawns();
    let bridge_ran = Arc::new(AtomicUsize::new(0));
    let window_built = Arc::new(AtomicBool::new(false));
    let done = Arc::new((Mutex::new(0usize), Condvar::new()));

    let mark_done = |done: &Arc<(Mutex<usize>, Condvar)>| {
        let (lock, cvar) = &**done;
        let mut count = lock.lock().unwrap();
        *count += 1;
        cvar.notify_all();
    };

    let b_c = Arc::clone(&bridge_ran);
    let win_c = Arc::clone(&window_built);
    let d1 = Arc::clone(&done);
    let d2 = Arc::clone(&done);
    let d3 = Arc::clone(&done);
    let d4 = Arc::clone(&done);
    let d5 = Arc::clone(&done);

    let mut observed = PreWebViewCounters::default();
    let pre = run_deferred_startup(StartupPhases {
        load_mods: move || mark_done(&d1),
        arm_trust_barrier: || {},
        migrate_trust: move || mark_done(&d2),
        apply_agy_plugin: move || mark_done(&d3),
        start_mod_watcher: move || mark_done(&d4),
        run_bridge_handoff: move || {
            b_c.fetch_add(1, Ordering::SeqCst);
            mark_done(&d5);
        },
        build_main_window: || {
            observed.bridge_handoff_sync = bridge_ran.load(Ordering::SeqCst);
            win_c.store(true, Ordering::SeqCst);
        },
    });

    assert!(window_built.load(Ordering::SeqCst));
    assert_eq!(pre.bridge_handoff_sync, 0);
    assert_eq!(observed.bridge_handoff_sync, 0);

    let (lock, cvar) = &*done;
    let mut count = lock.lock().unwrap();
    while *count < 5 {
        count = cvar.wait(count).unwrap();
    }
    assert_eq!(bridge_ran.load(Ordering::SeqCst), 1);
}
