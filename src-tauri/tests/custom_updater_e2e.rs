//! End-to-end integration tests for the custom Rust updater engine:
//! - Production Ed25519 minisign key (rejecting synthetic WAYLODE1 key)
//! - Signed 4-channel manifests (`oss-stable`, `oss-beta`, `labs-stable`, `labs-beta`)
//! - Same-track upgrades, entitled OSS-to-Labs upgrades, unentitled Labs refusal
//! - Track-aware downgrade policy (explicit/revoked Labs-to-OSS allowed, same-track refused)
//! - Private staging (`0700`/`0600`, `O_NOFOLLOW`, disk-space pre-check, SHA-256 + minisign)
//! - In-place swap of the headless Linux suite + automatic rollback
//! - Refusal of every other install kind, with nothing moved on disk
//! - Enterprise `policy.json` fail-closed + `waylode-ptyd` busy-gated restart readiness
//! - `rustls` HTTPS client initialization

mod common;

use base64::Engine;
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::time::Duration;
use waylode_lib::desktop::updater::{
    apply_staged_update_with_health_check, assert_not_placeholder_pubkey,
    compiled_updater_endpoints, compiled_updater_keyring, compiled_updater_pubkey,
    evaluate_channel_manifest_with_keyring, evaluate_channel_manifest_with_options,
    load_swap_journal, preflight_verify_channel_manifest_with_options, rollback_last_swap,
    set_channel_with_policy_and_entitlement, stage_verified_payload,
    stage_verified_payload_with_keyring, stage_verified_payload_with_space_check,
    updater_http_client, BusyWorkloadSnapshot, ChannelCheckMode, ChannelManifest,
    ChannelUpdateDecision, DowngradePolicy, DowngradeReason, InstallKind, LabsEntitlementState,
    PlatformTarget, PreflightDecision, ReleaseChannel, RolloutConfig, SignedPlatformHash,
    SignedUpdateMeta, UpdaterError, UpdaterKeyring, VerifiedUpdaterTarget, WaylodeManifestBlock,
    EMBEDDED_UPDATER_PUBKEY,
};
use waylode_lib::enterprise_policy::{EnterprisePolicy, PolicyLoadOutcome};

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn test_minisign_keypair() -> (SigningKey, [u8; 8], String) {
    let signing = SigningKey::from_bytes(&[0x5Au8; 32]);
    let key_id: [u8; 8] = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88];
    let mut raw_pub = Vec::with_capacity(42);
    raw_pub.extend_from_slice(b"Ed");
    raw_pub.extend_from_slice(&key_id);
    raw_pub.extend_from_slice(signing.verifying_key().as_bytes());
    let pub_body = base64::engine::general_purpose::STANDARD.encode(&raw_pub);
    let pub_text = format!("untrusted comment: minisign public key: e2e-test\n{pub_body}\n");
    let pubkey_b64 = base64::engine::general_purpose::STANDARD.encode(pub_text.as_bytes());
    (signing, key_id, pubkey_b64)
}

/// A headless-suite archive whose one program is `wl`.
fn suite_archive(wl: &[u8]) -> Vec<u8> {
    use std::io::Write as _;
    let mut header = [0u8; 512];
    header[..2].copy_from_slice(b"wl");
    header[100..107].copy_from_slice(b"0000755");
    header[108..115].copy_from_slice(b"0000000");
    header[116..123].copy_from_slice(b"0000000");
    header[124..135].copy_from_slice(format!("{:011o}", wl.len()).as_bytes());
    header[136..147].copy_from_slice(b"00000000000");
    header[148..156].fill(b' ');
    header[156] = b'0';
    header[257..263].copy_from_slice(b"ustar\0");
    header[263..265].copy_from_slice(b"00");
    let sum: u32 = header.iter().map(|&b| u32::from(b)).sum();
    header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    let mut tar = header.to_vec();
    tar.extend_from_slice(wl);
    tar.resize(tar.len().next_multiple_of(512) + 1024, 0);
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(&tar).unwrap();
    gz.finish().unwrap()
}

/// Every path under `root`, with each file's bytes.
fn tree(root: &std::path::Path) -> BTreeMap<std::path::PathBuf, Option<Vec<u8>>> {
    let mut found = BTreeMap::new();
    let mut open = vec![root.to_path_buf()];
    while let Some(dir) = open.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                open.push(path.clone());
                found.insert(path, None);
            } else {
                let bytes = std::fs::read(&path).unwrap();
                found.insert(path, Some(bytes));
            }
        }
    }
    found
}

fn minisign_ed(
    signing: &SigningKey,
    key_id: &[u8; 8],
    file_name: &str,
    version: &str,
    data: &[u8],
) -> String {
    let sig = signing.sign(data);
    let mut sig_body = Vec::with_capacity(74);
    sig_body.extend_from_slice(b"Ed");
    sig_body.extend_from_slice(key_id);
    sig_body.extend_from_slice(&sig.to_bytes());
    let sig_body_b64 = base64::engine::general_purpose::STANDARD.encode(&sig_body);

    let trusted = format!("timestamp:1700000000\tfile:{file_name}\tversion:{version}");
    let mut global_msg = Vec::with_capacity(64 + trusted.len());
    global_msg.extend_from_slice(&sig.to_bytes());
    global_msg.extend_from_slice(trusted.as_bytes());
    let global_sig = signing.sign(&global_msg);
    let global_b64 = base64::engine::general_purpose::STANDARD.encode(global_sig.to_bytes());

    let box_text = format!(
        "untrusted comment: signature from e2e test\n{sig_body_b64}\ntrusted comment: {trusted}\n{global_b64}\n"
    );
    base64::engine::general_purpose::STANDARD.encode(box_text.as_bytes())
}

#[allow(clippy::too_many_arguments)]
fn build_signed_manifest(
    signing: &SigningKey,
    key_id: &[u8; 8],
    version: &str,
    channel: &str,
    meta_channels: &[&str],
    platform_key: &str,
    installer_name: &str,
    installer_bytes: &[u8],
    base_url: &str,
) -> ChannelManifest {
    let notes = format!("Waylode {version} release notes");
    let notes_sha = sha256_hex(notes.as_bytes());
    let installer_sha = sha256_hex(installer_bytes);
    let installer_sig = minisign_ed(signing, key_id, installer_name, version, installer_bytes);

    let mut meta_platforms = BTreeMap::new();
    meta_platforms.insert(
        platform_key.to_string(),
        SignedPlatformHash {
            file: installer_name.to_string(),
            sha256: installer_sha,
        },
    );

    let meta = SignedUpdateMeta {
        schema: 1,
        version: version.to_string(),
        channels: meta_channels.iter().map(|s| s.to_string()).collect(),
        min_supported: None,
        critical: false,
        notes_sha256: notes_sha,
        notes_url: Some(format!("{base_url}/releases/tag/v{version}")),
        platforms: meta_platforms,
    };
    let meta_text = serde_json::to_string_pretty(&meta).unwrap();
    let meta_name = format!("Waylode_{version}_update-meta.json");
    let meta_sig = minisign_ed(signing, key_id, &meta_name, version, meta_text.as_bytes());

    let mut platforms = BTreeMap::new();
    platforms.insert(
        platform_key.to_string(),
        PlatformTarget {
            url: format!("{base_url}/releases/download/v{version}/{installer_name}"),
            signature: installer_sig,
        },
    );

    ChannelManifest {
        version: version.to_string(),
        notes,
        pub_date: "2026-12-19T00:00:00Z".to_string(),
        platforms,
        waylode: WaylodeManifestBlock {
            schema: 1,
            channel: channel.to_string(),
            halted: false,
            halt_reason: String::new(),
            rollout: RolloutConfig { percent: 100 },
            notes_url: format!("{base_url}/releases/tag/v{version}"),
            meta: base64::engine::general_purpose::STANDARD.encode(meta_text.as_bytes()),
            meta_sig,
        },
    }
}

#[test]
fn production_pubkey_and_rustls_client_initialize_cleanly() {
    common::unmetered_spawns();
    let pubkey = compiled_updater_pubkey().expect("production pubkey must load");
    assert_eq!(pubkey, EMBEDDED_UPDATER_PUBKEY);
    assert!(assert_not_placeholder_pubkey(&pubkey).is_ok());

    let placeholder = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDU3NDE1OTRDNEY0NDQ1MzEKUldSWFFWbE1UMFJGTVEwZnhUQTBFZW5lbUNiSFpyRFVxMjd6Q0c2NjgrUnFWYTRVb0NLNlRjamYK";
    assert!(assert_not_placeholder_pubkey(placeholder).is_err());

    let _client = updater_http_client(Duration::from_secs(10))
        .expect("rustls HTTPS client must initialize cleanly");
}

#[test]
fn four_channel_entitlement_and_track_aware_downgrade_matrix() {
    common::unmetered_spawns();
    let (signing, key_id, pubkey) = test_minisign_keypair();
    let base_url = "https://github.com/bharathvbcr/GitPulse";
    let payload = b"verified-appimage-payload";

    let entitled = LabsEntitlementState::Entitled {
        subject: Some("acct:labs-user".to_string()),
        expires_at_unix: Some(u64::MAX),
    };
    let not_entitled = LabsEntitlementState::NotEntitled {
        reason: "free OSS tier".to_string(),
    };
    let revoked = LabsEntitlementState::Revoked {
        reason: "subscription ended".to_string(),
    };

    // 1. Same-track OSS upgrade succeeds without Labs entitlement.
    let oss_manifest = build_signed_manifest(
        &signing,
        &key_id,
        "0.3.0",
        "oss-stable",
        &["oss-stable", "oss-beta", "labs-stable", "labs-beta"],
        "linux-x86_64-appimage",
        "Waylode_0.3.0_amd64.AppImage",
        payload,
        base_url,
    );
    let oss_json = serde_json::to_string(&oss_manifest).unwrap();
    let ok_oss = evaluate_channel_manifest_with_options(
        &oss_json,
        "0.2.0",
        ReleaseChannel::OssStable,
        ReleaseChannel::OssStable,
        "linux-x86_64-appimage",
        &pubkey,
        "install-1",
        ChannelCheckMode::Automatic,
        &PolicyLoadOutcome::Absent,
        &not_entitled,
        DowngradePolicy::Disallow,
    )
    .expect("same-track OSS upgrade must succeed");
    assert!(ok_oss.offer_update);
    assert!(!ok_oss.is_downgrade);

    // 2. Entitled OSS-to-Labs upgrade succeeds.
    let labs_manifest = build_signed_manifest(
        &signing,
        &key_id,
        "0.4.0-labs.1",
        "labs-stable",
        &["labs-stable", "labs-beta"],
        "linux-x86_64-appimage",
        "Waylode_0.4.0-labs.1_amd64.AppImage",
        payload,
        base_url,
    );
    let labs_json = serde_json::to_string(&labs_manifest).unwrap();
    let ok_labs = evaluate_channel_manifest_with_options(
        &labs_json,
        "0.3.0",
        ReleaseChannel::OssStable,
        ReleaseChannel::LabsStable,
        "linux-x86_64-appimage",
        &pubkey,
        "install-1",
        ChannelCheckMode::Manual,
        &PolicyLoadOutcome::Absent,
        &entitled,
        DowngradePolicy::Disallow,
    )
    .expect("entitled OSS-to-Labs upgrade must succeed");
    assert!(ok_labs.offer_update);

    // 3. Unentitled Labs access is refused on manifest eval AND channel switch.
    let err_unentitled = evaluate_channel_manifest_with_options(
        &labs_json,
        "0.3.0",
        ReleaseChannel::OssStable,
        ReleaseChannel::LabsStable,
        "linux-x86_64-appimage",
        &pubkey,
        "install-1",
        ChannelCheckMode::Manual,
        &PolicyLoadOutcome::Absent,
        &not_entitled,
        DowngradePolicy::Disallow,
    );
    assert!(matches!(
        err_unentitled,
        Err(UpdaterError::EntitlementRequired {
            channel: ReleaseChannel::LabsStable,
            ..
        })
    ));

    let tmp = tempfile::tempdir().unwrap();
    let chan_path = tmp.path().join("channel.json");
    assert!(matches!(
        set_channel_with_policy_and_entitlement(
            &chan_path,
            ReleaseChannel::LabsBeta,
            &PolicyLoadOutcome::Absent,
            &not_entitled,
        ),
        Err(UpdaterError::EntitlementRequired { .. })
    ));

    // 4. Track-aware downgrade policy:
    //    - Unconfirmed Labs -> OSS downgrade refused.
    assert!(matches!(
        evaluate_channel_manifest_with_options(
            &oss_json,
            "0.4.0-labs.1",
            ReleaseChannel::LabsStable,
            ReleaseChannel::OssStable,
            "linux-x86_64-appimage",
            &pubkey,
            "install-1",
            ChannelCheckMode::Manual,
            &PolicyLoadOutcome::Absent,
            &revoked,
            DowngradePolicy::Disallow,
        ),
        Err(UpdaterError::DowngradeRefused { .. })
    ));

    //    - UserConfirmed Labs -> OSS downgrade allowed.
    let confirmed_downgrade = evaluate_channel_manifest_with_options(
        &oss_json,
        "0.4.0-labs.1",
        ReleaseChannel::LabsStable,
        ReleaseChannel::OssStable,
        "linux-x86_64-appimage",
        &pubkey,
        "install-1",
        ChannelCheckMode::Manual,
        &PolicyLoadOutcome::Absent,
        &entitled,
        DowngradePolicy::AllowLabsToOss {
            reason: DowngradeReason::UserConfirmed,
        },
    )
    .expect("user-confirmed Labs-to-OSS downgrade must succeed");
    assert!(confirmed_downgrade.offer_update);
    assert!(confirmed_downgrade.is_downgrade);

    //    - EntitlementRevoked Labs -> OSS downgrade allowed.
    let revoked_downgrade = evaluate_channel_manifest_with_options(
        &oss_json,
        "0.4.0-labs.1",
        ReleaseChannel::LabsBeta,
        ReleaseChannel::OssStable,
        "linux-x86_64-appimage",
        &pubkey,
        "install-1",
        ChannelCheckMode::Manual,
        &PolicyLoadOutcome::Absent,
        &revoked,
        DowngradePolicy::AllowLabsToOss {
            reason: DowngradeReason::EntitlementRevoked,
        },
    )
    .expect("entitlement-revoked Labs-to-OSS downgrade must succeed");
    assert!(revoked_downgrade.is_downgrade);

    //    - Same-track downgrade is ALWAYS refused even with AllowLabsToOss.
    assert!(matches!(
        evaluate_channel_manifest_with_options(
            &oss_json,
            "0.5.0",
            ReleaseChannel::OssStable,
            ReleaseChannel::OssStable,
            "linux-x86_64-appimage",
            &pubkey,
            "install-1",
            ChannelCheckMode::Manual,
            &PolicyLoadOutcome::Absent,
            &entitled,
            DowngradePolicy::AllowLabsToOss {
                reason: DowngradeReason::UserConfirmed,
            },
        ),
        Err(UpdaterError::DowngradeRefused { .. })
    ));
}

#[test]
fn private_staging_verification_atomic_swap_and_automatic_rollback() {
    common::unmetered_spawns();
    let (signing, key_id, pubkey) = test_minisign_keypair();
    let base_url = "https://github.com/bharathvbcr/GitPulse";
    let new_wl = b"#!/bin/sh\necho waylode-0.3.0\n";
    let archive = suite_archive(new_wl);
    let new_bytes = archive.as_slice();
    let old_bytes = b"#!/bin/sh\necho waylode-0.2.0\n";

    let manifest = build_signed_manifest(
        &signing,
        &key_id,
        "0.3.0",
        "oss-stable",
        &["oss-stable"],
        "linux-x86_64-appimage",
        "Waylode_0.3.0_amd64.AppImage",
        new_bytes,
        base_url,
    );

    let not_entitled = LabsEntitlementState::NotEntitled {
        reason: "OSS user".to_string(),
    };
    let decision = preflight_verify_channel_manifest_with_options(
        &manifest,
        "0.2.0",
        ReleaseChannel::OssStable,
        ReleaseChannel::OssStable,
        "linux-x86_64-appimage",
        "install-swap",
        true,
        &UpdaterKeyring::single(&pubkey).unwrap(),
        &PolicyLoadOutcome::Absent,
        &not_entitled,
        DowngradePolicy::Disallow,
    )
    .expect("preflight must pass");
    let PreflightDecision::Eligible(target) = decision else {
        panic!("expected Eligible target");
    };

    let tmp = tempfile::tempdir().unwrap();
    let staging_dir = tmp.path().join("staging");

    // 1. Insufficient disk space fails before staging.
    assert!(matches!(
        stage_verified_payload_with_space_check(
            &staging_dir,
            &target,
            new_bytes,
            &pubkey,
            &not_entitled,
            false,
            Some(1024),
        ),
        Err(UpdaterError::InsufficientDiskSpace { .. })
    ));

    // 2. Tampered payload fails SHA-256 verification before touching disk.
    assert!(matches!(
        stage_verified_payload(
            &staging_dir,
            &target,
            b"tampered-bytes",
            &pubkey,
            &not_entitled,
            false,
        ),
        Err(UpdaterError::PayloadDigestMismatch { .. })
    ));

    // 3. Valid payload stages privately with 0700 dir and 0600 files.
    let staged = stage_verified_payload(
        &staging_dir,
        &target,
        new_bytes,
        &pubkey,
        &not_entitled,
        false,
    )
    .expect("valid payload must stage");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir_mode = std::fs::metadata(&staging_dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let file_mode = std::fs::metadata(&staged.staged_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);
    }

    // 4. Every install kind but the headless suite is refused, and nothing on
    //    disk changes: not the install, not a backup, not the staging folder.
    let keyring = UpdaterKeyring::single(&pubkey).expect("valid test keyring");
    let app = tmp.path().join("Waylode.app/Contents/MacOS");
    std::fs::create_dir_all(&app).unwrap();
    std::fs::write(app.join("waylode"), old_bytes).unwrap();
    std::fs::write(app.join("waylode.rollback"), b"an earlier backup").unwrap();
    std::fs::write(tmp.path().join("Waylode.AppImage"), old_bytes).unwrap();
    let before = tree(tmp.path());
    for refused_kind in [
        InstallKind::MacOsAppBundle,
        InstallKind::MacOsTranslocated,
        InstallKind::WindowsNsis,
        InstallKind::WindowsMsi,
        InstallKind::LinuxAppImage,
        InstallKind::PackageManagedDeb,
        InstallKind::PackageManagedRpm,
        InstallKind::Unknown,
    ] {
        for target in [app.join("waylode"), tmp.path().join("Waylode.AppImage")] {
            let err = apply_staged_update_with_health_check(
                &staging_dir,
                &staged,
                refused_kind,
                &target,
                "0.2.0",
                &keyring,
                &BusyWorkloadSnapshot::default(),
                &PolicyLoadOutcome::Absent,
                |_| Ok(()),
            );
            assert!(
                matches!(err, Err(UpdaterError::UnsupportedInstallMethod(_))),
                "{refused_kind:?}: {err:?}"
            );
            assert_eq!(
                tree(tmp.path()),
                before,
                "{refused_kind:?} changed the disk"
            );
        }
    }

    // 5. Busy workspace defers swap, while live waylode-ptyd terminals allow swap.
    let bin_dir = tmp.path().join("suite-bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let wl = bin_dir.join("wl");
    std::fs::write(&wl, old_bytes).unwrap();
    let busy_err = apply_staged_update_with_health_check(
        &staging_dir,
        &staged,
        InstallKind::LinuxHeadlessSuite,
        &bin_dir,
        "0.2.0",
        &keyring,
        &BusyWorkloadSnapshot {
            active_build_leases: 1,
            active_agent_runs: 0,
            active_git_mutations: 0,
            ptyd_preserved_terminals: 2,
        },
        &PolicyLoadOutcome::Absent,
        |_| Ok(()),
    );
    assert!(matches!(busy_err, Err(UpdaterError::DeferredBusy(_))));
    assert_eq!(std::fs::read(&wl).unwrap(), old_bytes);

    // 6. Enterprise policy updates_disabled fails closed.
    let disabled_policy = PolicyLoadOutcome::Loaded {
        policy: EnterprisePolicy {
            updates_disabled: Some(true),
            ..Default::default()
        },
        path: tmp.path().join("policy.json"),
    };
    assert!(matches!(
        apply_staged_update_with_health_check(
            &staging_dir,
            &staged,
            InstallKind::LinuxHeadlessSuite,
            &bin_dir,
            "0.2.0",
            &keyring,
            &BusyWorkloadSnapshot::default(),
            &disabled_policy,
            |_| Ok(()),
        ),
        Err(UpdaterError::UpdatesDisabledByPolicy(_))
    ));

    // 7. Launch health check failure triggers automatic rollback restoring original bytes.
    let idle = BusyWorkloadSnapshot {
        ptyd_preserved_terminals: 3,
        ..Default::default()
    };
    let rollback_err = apply_staged_update_with_health_check(
        &staging_dir,
        &staged,
        InstallKind::LinuxHeadlessSuite,
        &bin_dir,
        "0.2.0",
        &keyring,
        &idle,
        &PolicyLoadOutcome::Absent,
        |_| Err("simulated crash on launch".to_string()),
    );
    assert!(matches!(
        rollback_err,
        Err(UpdaterError::SwapRolledBack {
            rollback_succeeded: true,
            ..
        })
    ));
    assert_eq!(std::fs::read(&wl).unwrap(), old_bytes);
    assert_eq!(
        load_swap_journal(&staging_dir).unwrap().unwrap().state,
        "rolled_back"
    );

    // 8. A swap that passes sets 0755 and keeps the backup.
    let outcome = apply_staged_update_with_health_check(
        &staging_dir,
        &staged,
        InstallKind::LinuxHeadlessSuite,
        &bin_dir,
        "0.2.0",
        &keyring,
        &idle,
        &PolicyLoadOutcome::Absent,
        |_| Ok(()),
    )
    .expect("suite swap must succeed");
    assert!(outcome.applied);
    assert!(!outcome.rolled_back);
    assert!(outcome.ptyd_preserves_terminals);
    assert_eq!(std::fs::read(&wl).unwrap(), new_wl);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&wl).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755);
    }

    // 9. Explicit rollback restores previous binary.
    let rb = rollback_last_swap(&staging_dir).expect("manual rollback must succeed");
    assert!(rb.restored);
    assert_eq!(rb.restored_version, "0.2.0");
    assert_eq!(std::fs::read(&wl).unwrap(), old_bytes);
}

#[test]
fn keyring_rotation_and_compiled_endpoints_contract() {
    common::unmetered_spawns();
    let keyring = compiled_updater_keyring().expect("production keyring must load");
    assert_eq!(keyring.active, EMBEDDED_UPDATER_PUBKEY);

    let endpoints = compiled_updater_endpoints().expect("compiled endpoints must load");
    assert!(
        endpoints.len() >= 4,
        "expected canonical 4-channel HTTPS endpoints"
    );
    for ep in &endpoints {
        assert!(ep.starts_with("https://"), "endpoint must be HTTPS: {ep}");
    }

    // Active + next key rotation: manifest signed with the `next` key verifies seamlessly.
    let (active_signing, active_key_id, active_pub) = test_minisign_keypair();
    let next_signing = SigningKey::from_bytes(&[0x7Cu8; 32]);
    let next_key_id: [u8; 8] = [0x99, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22];
    let mut next_raw_pub = Vec::with_capacity(42);
    next_raw_pub.extend_from_slice(b"Ed");
    next_raw_pub.extend_from_slice(&next_key_id);
    next_raw_pub.extend_from_slice(next_signing.verifying_key().as_bytes());
    let next_pub_body = base64::engine::general_purpose::STANDARD.encode(&next_raw_pub);
    let next_pub_text =
        format!("untrusted comment: minisign public key: e2e-next\n{next_pub_body}\n");
    let next_pub = base64::engine::general_purpose::STANDARD.encode(next_pub_text.as_bytes());

    let rotated_keyring = UpdaterKeyring::new(&active_pub, Some(next_pub.clone()))
        .expect("rotated keyring with active + next must construct");

    let base_url = "https://github.com/bharathvbcr/GitPulse";
    let program = b"rotated-key-wl";
    let archive = suite_archive(program);
    let payload = archive.as_slice();

    // Signed with `next` key -> accepted by keyring, rejected by single active key.
    let next_manifest = build_signed_manifest(
        &next_signing,
        &next_key_id,
        "0.5.0",
        "oss-stable",
        &["oss-stable", "oss-beta"],
        "linux-x86_64-appimage",
        "Waylode_0.5.0_amd64.AppImage",
        payload,
        base_url,
    );
    let next_json = serde_json::to_string(&next_manifest).unwrap();
    let not_entitled = LabsEntitlementState::NotEntitled {
        reason: "free OSS tier".to_string(),
    };

    let decision = evaluate_channel_manifest_with_keyring(
        &next_json,
        "0.4.0",
        ReleaseChannel::OssStable,
        ReleaseChannel::OssStable,
        "linux-x86_64-appimage",
        &rotated_keyring,
        "install-rot-1",
        ChannelCheckMode::Manual,
        &PolicyLoadOutcome::Absent,
        &not_entitled,
        DowngradePolicy::Disallow,
    )
    .expect("manifest signed with rotated `next` key must verify");
    assert!(decision.offer_update);
    assert_eq!(decision.validated.version, "0.5.0");

    // Signed with `active` key -> also accepted by the same keyring.
    let active_manifest = build_signed_manifest(
        &active_signing,
        &active_key_id,
        "0.5.1",
        "oss-stable",
        &["oss-stable", "oss-beta"],
        "linux-x86_64-appimage",
        "Waylode_0.5.1_amd64.AppImage",
        payload,
        base_url,
    );
    let active_json = serde_json::to_string(&active_manifest).unwrap();
    let active_decision = evaluate_channel_manifest_with_keyring(
        &active_json,
        "0.5.0",
        ReleaseChannel::OssStable,
        ReleaseChannel::OssStable,
        "linux-x86_64-appimage",
        &rotated_keyring,
        "install-rot-1",
        ChannelCheckMode::Manual,
        &PolicyLoadOutcome::Absent,
        &not_entitled,
        DowngradePolicy::Disallow,
    )
    .expect("manifest signed with `active` key must also verify");
    assert!(active_decision.offer_update);
    assert_eq!(active_decision.validated.version, "0.5.1");

    // Stage and apply payloads signed by BOTH the `next` rotation key and the `active` key.
    let tmp = tempfile::TempDir::new().unwrap();
    let staging_dir = tmp.path().join("staging");
    let bin_dir = tmp.path().join("suite-bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::write(bin_dir.join("wl"), b"old-wl").unwrap();

    for (label, decision) in [
        (
            "next",
            next_decision_target(
                decision,
                next_manifest.platforms["linux-x86_64-appimage"]
                    .signature
                    .clone(),
            ),
        ),
        (
            "active",
            next_decision_target(
                active_decision,
                active_manifest.platforms["linux-x86_64-appimage"]
                    .signature
                    .clone(),
            ),
        ),
    ] {
        let staged = stage_verified_payload_with_keyring(
            &staging_dir,
            &decision,
            payload,
            &rotated_keyring,
            &not_entitled,
            false,
            None,
        )
        .unwrap_or_else(|e| panic!("staging payload signed by {label} key must succeed: {e}"));

        let applied = apply_staged_update_with_health_check(
            &staging_dir,
            &staged,
            InstallKind::LinuxHeadlessSuite,
            &bin_dir,
            "0.4.0",
            &rotated_keyring,
            &BusyWorkloadSnapshot::default(),
            &PolicyLoadOutcome::Absent,
            |_| Ok(()),
        )
        .unwrap_or_else(|e| panic!("apply payload signed by {label} key must succeed: {e}"));
        assert!(applied.applied);
        assert_eq!(std::fs::read(bin_dir.join("wl")).unwrap(), program);
    }

    // Verify both staging AND applying payloads signed by either the active OSS key
    // or the peer/next Labs key succeed with the dual-key keyring.
    let labs_program = b"signed-labs-upgrade-wl";
    let labs_archive = suite_archive(labs_program);
    let labs_payload = labs_archive.as_slice();
    let labs_sig = minisign_ed(
        &next_signing,
        &next_key_id,
        "Waylode_0.5.0-labs.1_amd64.AppImage",
        "0.5.0-labs.1",
        labs_payload,
    );
    let labs_target = waylode_lib::desktop::updater::VerifiedUpdaterTarget {
        version: "0.5.0-labs.1".to_string(),
        channel: ReleaseChannel::LabsStable,
        platform: "linux-x86_64-appimage".to_string(),
        file_name: "Waylode_0.5.0-labs.1_amd64.AppImage".to_string(),
        url: "https://broker.example.test/v1/updates/download/labs-0.5.0-labs.1/Waylode_0.5.0-labs.1_amd64.AppImage?exp=9999999999&sub=u1&sig=abcd".to_string(),
        sha256: sha256_hex(labs_payload),
        signature: labs_sig,
        critical: false,
        notes_url: String::new(),
    };
    let entitled = LabsEntitlementState::Entitled {
        subject: Some("acct-1".to_string()),
        expires_at_unix: None,
    };
    let staged_labs =
        waylode_lib::desktop::updater::stage_verified_payload_with_keyring_and_space_check(
            &staging_dir,
            &labs_target,
            labs_payload,
            &rotated_keyring,
            &entitled,
            false,
            None,
        )
        .expect("peer/next key payload must stage with dual-key keyring");

    let applied_labs = apply_staged_update_with_health_check(
        &staging_dir,
        &staged_labs,
        InstallKind::LinuxHeadlessSuite,
        &bin_dir,
        "0.4.0",
        &rotated_keyring,
        &BusyWorkloadSnapshot::default(),
        &PolicyLoadOutcome::Absent,
        |_| Ok(()),
    )
    .expect("peer/next key payload must apply with dual-key keyring");
    assert!(applied_labs.applied);
    assert_eq!(std::fs::read(bin_dir.join("wl")).unwrap(), labs_program);

    // Downgrade back to OSS binary signed by the active key.
    let oss_program = b"signed-oss-downgrade-wl";
    let oss_archive = suite_archive(oss_program);
    let oss_payload = oss_archive.as_slice();
    let oss_sig = minisign_ed(
        &active_signing,
        &active_key_id,
        "Waylode_0.4.1_amd64.AppImage",
        "0.4.1",
        oss_payload,
    );
    let oss_target = waylode_lib::desktop::updater::VerifiedUpdaterTarget {
        version: "0.4.1".to_string(),
        channel: ReleaseChannel::OssStable,
        platform: "linux-x86_64-appimage".to_string(),
        file_name: "Waylode_0.4.1_amd64.AppImage".to_string(),
        url: "https://github.com/bharathvbcr/waylode-releases/releases/download/v0.4.1/Waylode_0.4.1_amd64.AppImage".to_string(),
        sha256: sha256_hex(oss_payload),
        signature: oss_sig,
        critical: false,
        notes_url: String::new(),
    };
    let staged_oss =
        waylode_lib::desktop::updater::stage_verified_payload_with_keyring_and_space_check(
            &staging_dir,
            &oss_target,
            oss_payload,
            &rotated_keyring,
            &not_entitled,
            true,
            None,
        )
        .expect("active key payload must stage with dual-key keyring");

    let applied_oss = apply_staged_update_with_health_check(
        &staging_dir,
        &staged_oss,
        InstallKind::LinuxHeadlessSuite,
        &bin_dir,
        "0.5.0-labs.1",
        &rotated_keyring,
        &BusyWorkloadSnapshot::default(),
        &PolicyLoadOutcome::Absent,
        |_| Ok(()),
    )
    .expect("active key payload must apply with dual-key keyring");
    assert!(applied_oss.applied);
    assert_eq!(std::fs::read(bin_dir.join("wl")).unwrap(), oss_program);
}

fn next_decision_target(
    decision: ChannelUpdateDecision,
    signature: String,
) -> VerifiedUpdaterTarget {
    VerifiedUpdaterTarget {
        version: decision.validated.version,
        channel: decision.validated.channel,
        platform: "linux-x86_64-appimage".to_string(),
        url: decision.validated.url,
        signature,
        sha256: decision.validated.sha256,
        file_name: decision.installer_file,
        notes_url: decision.notes_url,
        critical: decision.critical,
    }
}

#[test]
fn oss_with_valid_signed_labs_entitlement_token_upgrades_to_labs_stable() {
    common::unmetered_spawns();
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use waylode_lib::desktop::labs_entitlement::verify_labs_entitlement_token_with_key;

    let (signing, key_id, pubkey) = test_minisign_keypair();
    let keyring = UpdaterKeyring::single(&pubkey).expect("keyring must construct");

    // Sign a short-lived Labs entitlement JWS token and verify it offline.
    let ent_sk = SigningKey::from_bytes(&[0x5Au8; 32]);
    let ent_vk = ent_sk.verifying_key();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let h = URL_SAFE_NO_PAD.encode(br#"{"alg":"EdDSA","kid":"labs-v1"}"#);
    let payload_json = format!(
        r#"{{"sub":"acct_oss_upgrade_123456","labs_entitled":true,"iat":{},"exp":{}}}"#,
        now.saturating_sub(60),
        now + 3600
    );
    let p = URL_SAFE_NO_PAD.encode(payload_json.as_bytes());
    let sig = ent_sk.sign(format!("{h}.{p}").as_bytes());
    let s = URL_SAFE_NO_PAD.encode(sig.to_bytes());
    let token = format!("{h}.{p}.{s}");

    let entitlement = verify_labs_entitlement_token_with_key(&token, &ent_vk, now);
    assert!(entitlement.is_entitled(now));

    let tmp = tempfile::TempDir::new().unwrap();
    let chan_path = tmp.path().join("channel.json");
    set_channel_with_policy_and_entitlement(
        &chan_path,
        ReleaseChannel::LabsStable,
        &PolicyLoadOutcome::Absent,
        &entitlement,
    )
    .expect("entitled OSS install must be able to select labs-stable");

    let labs_program = b"waylode-labs-binary-bytes";
    let labs_archive = suite_archive(labs_program);
    let labs_payload = labs_archive.as_slice();
    let manifest = build_signed_manifest(
        &signing,
        &key_id,
        "0.6.0-labs.1",
        "labs-stable",
        &["labs-stable"],
        "linux-x86_64-appimage",
        "Waylode_0.6.0-labs.1_amd64.AppImage",
        labs_payload,
        "https://github.com/bharathvbcr/GitPulse",
    );
    let decision = evaluate_channel_manifest_with_keyring(
        &serde_json::to_string(&manifest).unwrap(),
        "0.5.0",
        ReleaseChannel::OssStable,
        ReleaseChannel::LabsStable,
        "linux-x86_64-appimage",
        &keyring,
        "install-oss-to-labs",
        ChannelCheckMode::Manual,
        &PolicyLoadOutcome::Absent,
        &entitlement,
        DowngradePolicy::Disallow,
    )
    .expect("entitled OSS install must verify labs-stable manifest");
    assert!(decision.offer_update);

    let staging_dir = tmp.path().join("staging");
    let bin_dir = tmp.path().join("suite-bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::write(bin_dir.join("wl"), b"old-oss-wl").unwrap();
    let staged = stage_verified_payload_with_keyring(
        &staging_dir,
        &next_decision_target(
            decision,
            manifest.platforms["linux-x86_64-appimage"]
                .signature
                .clone(),
        ),
        labs_payload,
        &keyring,
        &entitlement,
        false,
        None,
    )
    .expect("labs-stable payload must stage");
    let applied = apply_staged_update_with_health_check(
        &staging_dir,
        &staged,
        InstallKind::LinuxHeadlessSuite,
        &bin_dir,
        "0.5.0",
        &keyring,
        &BusyWorkloadSnapshot::default(),
        &PolicyLoadOutcome::Absent,
        |_| Ok(()),
    )
    .expect("labs-stable payload must apply");
    assert!(applied.applied);
    assert_eq!(std::fs::read(bin_dir.join("wl")).unwrap(), labs_program);
}

#[test]
fn notes_url_binding_preflight_hardening_and_apply_downgrade_refusal_e2e() {
    let (sk1, id1, pub1) = test_minisign_keypair();
    let sk2 = SigningKey::from_bytes(&[0xA5u8; 32]);
    let id2: [u8; 8] = [0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11];
    let pub2 = {
        let mut raw_pub = Vec::with_capacity(42);
        raw_pub.extend_from_slice(b"Ed");
        raw_pub.extend_from_slice(&id2);
        raw_pub.extend_from_slice(sk2.verifying_key().as_bytes());
        let pub_body = base64::engine::general_purpose::STANDARD.encode(&raw_pub);
        let pub_text = format!("untrusted comment: minisign public key: next-e2e\n{pub_body}\n");
        base64::engine::general_purpose::STANDARD.encode(pub_text.as_bytes())
    };
    let keyring = UpdaterKeyring::new(pub1.clone(), Some(pub2)).expect("valid dual keyring");
    let not_entitled = LabsEntitlementState::NotEntitled {
        reason: "test".to_string(),
    };

    // 1. Tampered attacker waylode.notes_url with valid waylode.meta_sig is rejected by both
    //    evaluate_channel_manifest_with_keyring and preflight_verify_channel_manifest_with_options.
    let payload = b"payload-0.6.0";
    let mut tampered = build_signed_manifest(
        &sk1,
        &id1,
        "0.6.0",
        "oss-stable",
        &["oss-stable", "stable"],
        "linux-x86_64-appimage",
        "Waylode_0.6.0_amd64.AppImage",
        payload,
        "https://github.com/bharathvbcr/GitPulse",
    );
    tampered.waylode.notes_url = "https://evil.example/releases/tag/v0.6.0".to_string();
    let eval_err = evaluate_channel_manifest_with_keyring(
        &serde_json::to_string(&tampered).unwrap(),
        "0.5.0",
        ReleaseChannel::OssStable,
        ReleaseChannel::OssStable,
        "linux-x86_64-appimage",
        &keyring,
        "install-tamper",
        ChannelCheckMode::Manual,
        &PolicyLoadOutcome::Absent,
        &not_entitled,
        DowngradePolicy::Disallow,
    )
    .unwrap_err();
    assert!(matches!(eval_err, UpdaterError::InsecureUrl(_)));

    let preflight_err = preflight_verify_channel_manifest_with_options(
        &tampered,
        "0.5.0",
        ReleaseChannel::OssStable,
        ReleaseChannel::OssStable,
        "linux-x86_64-appimage",
        "install-tamper",
        true,
        &keyring,
        &PolicyLoadOutcome::Absent,
        &not_entitled,
        DowngradePolicy::Disallow,
    )
    .unwrap_err();
    assert!(matches!(preflight_err, UpdaterError::InsecureUrl(_)));

    // 2. Mismatched waylode.notes_url (even on allowlisted GitHub origin) is rejected.
    let mut mismatched = build_signed_manifest(
        &sk1,
        &id1,
        "0.6.0",
        "oss-stable",
        &["oss-stable", "stable"],
        "linux-x86_64-appimage",
        "Waylode_0.6.0_amd64.AppImage",
        payload,
        "https://github.com/bharathvbcr/GitPulse",
    );
    mismatched.waylode.notes_url =
        "https://github.com/bharathvbcr/GitPulse/releases/tag/v0.9.9".to_string();
    assert!(matches!(
        preflight_verify_channel_manifest_with_options(
            &mismatched,
            "0.5.0",
            ReleaseChannel::OssStable,
            ReleaseChannel::OssStable,
            "linux-x86_64-appimage",
            "install-mismatch",
            true,
            &keyring,
            &PolicyLoadOutcome::Absent,
            &not_entitled,
            DowngradePolicy::Disallow,
        ),
        Err(UpdaterError::InvalidSignature(_))
    ));

    // 3. Preflight accepts manifests signed by nextPubkey in UpdaterKeyring, rejects
    //    non-allowlisted platform.url, and rejects non-empty garbage platform.signature.
    let next_manifest = build_signed_manifest(
        &sk2,
        &id2,
        "0.6.0",
        "oss-stable",
        &["oss-stable", "stable"],
        "linux-x86_64-appimage",
        "Waylode_0.6.0_amd64.AppImage",
        payload,
        "https://github.com/bharathvbcr/GitPulse",
    );
    let next_ok = preflight_verify_channel_manifest_with_options(
        &next_manifest,
        "0.5.0",
        ReleaseChannel::OssStable,
        ReleaseChannel::OssStable,
        "linux-x86_64-appimage",
        "install-next",
        true,
        &keyring,
        &PolicyLoadOutcome::Absent,
        &not_entitled,
        DowngradePolicy::Disallow,
    )
    .expect("nextPubkey manifest must pass preflight");
    assert!(matches!(next_ok, PreflightDecision::Eligible(_)));

    let mut bad_url = next_manifest.clone();
    bad_url
        .platforms
        .get_mut("linux-x86_64-appimage")
        .unwrap()
        .url = "https://evil.example/Waylode_0.6.0_amd64.AppImage".to_string();
    assert!(matches!(
        preflight_verify_channel_manifest_with_options(
            &bad_url,
            "0.5.0",
            ReleaseChannel::OssStable,
            ReleaseChannel::OssStable,
            "linux-x86_64-appimage",
            "install-bad-url",
            true,
            &keyring,
            &PolicyLoadOutcome::Absent,
            &not_entitled,
            DowngradePolicy::Disallow,
        ),
        Err(UpdaterError::InsecureUrl(_))
    ));

    let mut garbage_sig = next_manifest.clone();
    garbage_sig
        .platforms
        .get_mut("linux-x86_64-appimage")
        .unwrap()
        .signature = "not-a-valid-minisign-box".to_string();
    assert!(matches!(
        preflight_verify_channel_manifest_with_options(
            &garbage_sig,
            "0.5.0",
            ReleaseChannel::OssStable,
            ReleaseChannel::OssStable,
            "linux-x86_64-appimage",
            "install-garbage-sig",
            true,
            &keyring,
            &PolicyLoadOutcome::Absent,
            &not_entitled,
            DowngradePolicy::Disallow,
        ),
        Err(UpdaterError::InvalidSignature(_))
    ));

    // 4. Apply-time downgrade protection refuses staged.version < previous_version when
    //    staged.is_downgrade is false.
    let tmp = tempfile::tempdir().unwrap();
    let staging_dir = tmp.path().join("staging");
    let bin_dir = tmp.path().join("suite-bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::write(bin_dir.join("wl"), b"current-0.5.0").unwrap();
    let older_program = b"older-0.2.0";
    let older_payload = suite_archive(older_program);
    let older_manifest = build_signed_manifest(
        &sk1,
        &id1,
        "0.2.0",
        "oss-stable",
        &["oss-stable", "stable"],
        "linux-x86_64-appimage",
        "Waylode_0.2.0_amd64.AppImage",
        &older_payload,
        "https://github.com/bharathvbcr/GitPulse",
    );
    let older_target = VerifiedUpdaterTarget {
        version: "0.2.0".to_string(),
        channel: ReleaseChannel::OssStable,
        platform: "linux-x86_64-appimage".to_string(),
        file_name: "Waylode_0.2.0_amd64.AppImage".to_string(),
        url: older_manifest.platforms["linux-x86_64-appimage"]
            .url
            .clone(),
        sha256: sha256_hex(&older_payload),
        signature: older_manifest.platforms["linux-x86_64-appimage"]
            .signature
            .clone(),
        notes_url: older_manifest.waylode.notes_url.clone(),
        critical: false,
    };
    let staged = stage_verified_payload_with_keyring(
        &staging_dir,
        &older_target,
        &older_payload,
        &keyring,
        &not_entitled,
        false,
        None,
    )
    .expect("stage older payload");
    let downgrade_err = apply_staged_update_with_health_check(
        &staging_dir,
        &staged,
        InstallKind::LinuxHeadlessSuite,
        &bin_dir,
        "0.5.0",
        &keyring,
        &BusyWorkloadSnapshot::default(),
        &PolicyLoadOutcome::Absent,
        |_| Ok(()),
    )
    .unwrap_err();
    assert!(matches!(
        downgrade_err,
        UpdaterError::DowngradeRefused { .. }
    ));
    assert_eq!(std::fs::read(bin_dir.join("wl")).unwrap(), b"current-0.5.0");
}
