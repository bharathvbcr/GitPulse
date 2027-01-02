// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Headless-safe integration tests for the native Linux suite updater and
//! `wl update` CLI (`check`, `apply`, `status`, `doctor`, `--help`).

#[path = "../src/test_support/env.rs"]
mod hermetic_env;

use base64::Engine;
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Write;
use std::process::Command;
use waylode_lib::enterprise_policy::PolicyLoadOutcome;
use waylode_lib::procguard::LockedSpawn;
use waylode_lib::updates::{
    apply_staged_update_with_health_check, check_readonly_fallback_from_manifest,
    detect_linux_install_method_with, detect_linux_install_method_with_bin_dir,
    evaluate_channel_manifest_with_keyring_and_broker, extract_suite_tar_gz_safe,
    load_swap_journal, parse_and_validate_suite_lockfile, resolve_verified_suite_lockfile_asset,
    rollback_last_swap, stage_verified_payload, updater_target_for, BusyWorkloadSnapshot,
    ChannelCheckMode, ChannelManifest, DowngradePolicy, InstallKind, LabsEntitlementState,
    PlatformTarget, ReleaseChannel, RolloutConfig, SignedPlatformHash, SignedUpdateMeta,
    StagedUpdate, UpdaterError, UpdaterKeyring, VerifiedUpdaterTarget, WaylodeManifestBlock,
};
#[cfg(unix)]
use waylode_lib::updates::{
    stage_and_extract_verified_suite_archive, suite_lockfile_workflow_identity,
    verify_suite_lockfile_with_cosign_binary, SuiteLockAsset, SIGSTORE_GITHUB_OIDC_ISSUER,
};

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn test_minisign_keypair() -> (SigningKey, [u8; 8], String) {
    let signing = SigningKey::from_bytes(&[0x6Bu8; 32]);
    let key_id: [u8; 8] = *b"SUITETST";
    let mut raw_pub = Vec::with_capacity(42);
    raw_pub.extend_from_slice(b"Ed");
    raw_pub.extend_from_slice(&key_id);
    raw_pub.extend_from_slice(signing.verifying_key().as_bytes());
    let pub_body = base64::engine::general_purpose::STANDARD.encode(&raw_pub);
    let pub_text = format!("untrusted comment: minisign public key: suite-test\n{pub_body}\n");
    let pubkey_b64 = base64::engine::general_purpose::STANDARD.encode(pub_text.as_bytes());
    (signing, key_id, pubkey_b64)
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
        "untrusted comment: signature from suite test\n{sig_body_b64}\ntrusted comment: {trusted}\n{global_b64}\n"
    );
    base64::engine::general_purpose::STANDARD.encode(box_text.as_bytes())
}

fn build_tar_gz(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut tar = Vec::new();
    for (name, data) in entries {
        let mut header = [0u8; 512];
        let name_bytes = name.as_bytes();
        header[..name_bytes.len()].copy_from_slice(name_bytes);
        header[100..107].copy_from_slice(b"0000755");
        header[108..115].copy_from_slice(b"0000000");
        header[116..123].copy_from_slice(b"0000000");
        let size_oct = format!("{:011o}", data.len());
        header[124..135].copy_from_slice(size_oct.as_bytes());
        header[136..147].copy_from_slice(b"00000000000");
        header[148..156].fill(b' ');
        header[156] = b'0';
        header[257..263].copy_from_slice(b"ustar\0");
        header[263..265].copy_from_slice(b"00");
        let cksum: u32 = header.iter().map(|&b| u32::from(b)).sum();
        let cksum_str = format!("{cksum:06o}\0 ");
        header[148..156].copy_from_slice(cksum_str.as_bytes());
        tar.extend_from_slice(&header);
        tar.extend_from_slice(data);
        let rem = data.len() % 512;
        if rem != 0 {
            tar.resize(tar.len() + (512 - rem), 0);
        }
    }
    tar.resize(tar.len() + 1024, 0);
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(&tar).unwrap();
    enc.finish().unwrap()
}

/// A signed channel manifest whose one platform is `linux-{arch}-headless-suite`.
/// Tests that run the `wl` binary pass the host's `std::env::consts::ARCH`,
/// because `wl` resolves its target from the host.
fn build_headless_manifest(
    arch: &str,
    signing: &SigningKey,
    key_id: &[u8; 8],
    version: &str,
    archive_name: &str,
    archive_bytes: &[u8],
) -> (ChannelManifest, String) {
    let platform_key = format!("linux-{arch}-headless-suite");
    let notes = format!("Waylode headless suite {version}");
    let archive_sha = sha256_hex(archive_bytes);
    let archive_sig = minisign_ed(signing, key_id, archive_name, version, archive_bytes);

    let mut meta_platforms = BTreeMap::new();
    meta_platforms.insert(
        platform_key.clone(),
        SignedPlatformHash {
            file: archive_name.to_string(),
            sha256: archive_sha,
        },
    );
    let base_url = "https://github.com/bharathvbcr/WayLode";
    let meta = SignedUpdateMeta {
        schema: 1,
        version: version.to_string(),
        channels: vec!["oss-stable".to_string()],
        min_supported: None,
        critical: false,
        notes_sha256: sha256_hex(notes.as_bytes()),
        notes_url: Some(format!("{base_url}/releases/tag/v{version}")),
        platforms: meta_platforms,
    };
    let meta_json = serde_json::to_string_pretty(&meta).unwrap();
    let meta_sig = minisign_ed(
        signing,
        key_id,
        &format!("Waylode_{version}_update-meta.json"),
        version,
        meta_json.as_bytes(),
    );

    let mut platforms = BTreeMap::new();
    platforms.insert(
        platform_key,
        PlatformTarget {
            url: format!("{base_url}/releases/download/v{version}/{archive_name}"),
            signature: archive_sig.clone(),
        },
    );
    let manifest = ChannelManifest {
        version: version.to_string(),
        notes,
        pub_date: "2026-12-20T00:00:00Z".to_string(),
        platforms,
        waylode: WaylodeManifestBlock {
            schema: 1,
            channel: "oss-stable".to_string(),
            halted: false,
            halt_reason: String::new(),
            rollout: RolloutConfig { percent: 100 },
            notes_url: format!("{base_url}/releases/tag/v{version}"),
            meta: base64::engine::general_purpose::STANDARD.encode(meta_json.as_bytes()),
            meta_sig,
        },
    };
    (manifest, archive_sig)
}

#[test]
fn wl_help_status_and_doctor_document_update_and_report_install_method() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let wl_bin = env!("CARGO_BIN_EXE_wl");

    let help = Command::new(wl_bin)
        .env(
            waylode_lib::logging::LOG_DIR_ENV,
            hermetic_env::hermetic::root().join("logs"),
        )
        .arg("--help")
        .output_locked()
        .unwrap();
    assert!(help.status.success());
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(
        help_text.contains("update check") && help_text.contains("update apply"),
        "wl --help must document update subcommands, got:\n{help_text}"
    );

    let status_out = Command::new(wl_bin)
        .env(
            waylode_lib::logging::LOG_DIR_ENV,
            hermetic_env::hermetic::root().join("logs"),
        )
        .args(["status", "--json"])
        .output_locked()
        .unwrap();
    assert!(status_out.status.success());
    let status_json: serde_json::Value =
        serde_json::from_slice(&status_out.stdout).expect("valid status JSON");
    assert!(
        status_json["install_method"].is_string(),
        "wl status --json must include install_method: {status_json}"
    );
    assert_ne!(status_json["install_method"], "linux_rpm");

    let doctor_out = Command::new(wl_bin)
        .env(
            waylode_lib::logging::LOG_DIR_ENV,
            hermetic_env::hermetic::root().join("logs"),
        )
        .args(["doctor", "--json"])
        .output_locked()
        .unwrap();
    let doctor_json: serde_json::Value =
        serde_json::from_slice(&doctor_out.stdout).expect("valid doctor JSON");
    assert!(
        doctor_json["install_method"].is_string(),
        "wl doctor --json must include install_method: {doctor_json}"
    );
    assert_ne!(doctor_json["install_method"], "linux_rpm");
}

/// Every spelling of each test-only `wl update` override (`--manifest`,
/// `--pubkey`, `--payload`), which only a debug build of `wl` honours.
#[cfg(not(debug_assertions))]
const OVERRIDE_FORMS: [&[&str]; 10] = [
    &["check", "--manifest", "m.json"],
    &["check", "--manifest=m.json"],
    &["check", "--pubkey", "KEY"],
    &["check", "--pubkey=KEY"],
    &["apply", "--manifest", "m.json"],
    &["apply", "--manifest=m.json"],
    &["apply", "--pubkey", "KEY"],
    &["apply", "--pubkey=KEY"],
    &["apply", "--payload", "p.tar.gz"],
    &["apply", "--payload=p.tar.gz"],
];

/// A release `wl` refuses every test-only override before it reads a file or
/// a key: verification stays pinned to the compiled-in updater trust root.
#[cfg(not(debug_assertions))]
#[test]
fn release_wl_update_refuses_test_only_overrides_fail_closed() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let wl_bin = env!("CARGO_BIN_EXE_wl");
    for form in OVERRIDE_FORMS {
        let out = Command::new(wl_bin)
            .env(
                waylode_lib::logging::LOG_DIR_ENV,
                hermetic_env::hermetic::root().join("logs"),
            )
            .arg("update")
            .args(form)
            .arg("--json")
            .output_locked()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{form:?}: stderr={stderr}");
        let flag = form[1].split('=').next().unwrap();
        assert!(
            stderr.contains(flag) && stderr.contains("test-only") && stderr.contains("trust root"),
            "{form:?}: stderr={stderr}"
        );
        assert!(out.stdout.is_empty(), "{form:?} printed a report");
    }
}

/// Drives `wl update check` with a test key through the debug-only overrides.
#[cfg(debug_assertions)]
#[test]
fn wl_update_check_verifies_signed_manifest_and_rejects_tampered_fail_closed() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let wl_bin = env!("CARGO_BIN_EXE_wl");
    let tmp = tempfile::tempdir().unwrap();
    let (sk, key_id, pubkey) = test_minisign_keypair();
    let archive_name = "waylode-headless-v9.9.0-x86_64-unknown-linux-gnu.tar.gz";
    let archive_bytes = build_tar_gz(&[("bin/wl", b"#!/bin/sh\necho wl 9.9.0\n")]);
    let (manifest, _) = build_headless_manifest(
        std::env::consts::ARCH,
        &sk,
        &key_id,
        "9.9.0",
        archive_name,
        &archive_bytes,
    );

    let manifest_path = tmp.path().join("oss-stable.json");
    std::fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();

    // 1. Valid signed manifest succeeds.
    let ok_out = Command::new(wl_bin)
        .env(
            waylode_lib::logging::LOG_DIR_ENV,
            hermetic_env::hermetic::root().join("logs"),
        )
        .args([
            "update",
            "check",
            "--json",
            "--manifest",
            manifest_path.to_str().unwrap(),
            "--pubkey",
            &pubkey,
        ])
        .output_locked()
        .unwrap();
    assert!(
        ok_out.status.success(),
        "wl update check failed: stdout={} stderr={}",
        String::from_utf8_lossy(&ok_out.stdout),
        String::from_utf8_lossy(&ok_out.stderr)
    );
    let ok_json: serde_json::Value =
        serde_json::from_slice(&ok_out.stdout).expect("valid check JSON");
    assert_eq!(ok_json["ok"], true);
    assert_eq!(ok_json["update_available"], true);
    assert_eq!(ok_json["latest_version"], "9.9.0");
    assert_eq!(ok_json["recommended_asset"], archive_name);

    // 2. Tampered manifest is rejected fail-closed.
    let mut tampered = manifest.clone();
    tampered.notes = "TAMPERED NOTES".to_string();
    let tampered_path = tmp.path().join("tampered.json");
    std::fs::write(
        &tampered_path,
        serde_json::to_string_pretty(&tampered).unwrap(),
    )
    .unwrap();
    let bad_out = Command::new(wl_bin)
        .env(
            waylode_lib::logging::LOG_DIR_ENV,
            hermetic_env::hermetic::root().join("logs"),
        )
        .args([
            "update",
            "check",
            "--json",
            "--manifest",
            tampered_path.to_str().unwrap(),
            "--pubkey",
            &pubkey,
        ])
        .output_locked()
        .unwrap();
    assert!(
        !bad_out.status.success(),
        "tampered manifest must fail closed"
    );
    let bad_json: serde_json::Value =
        serde_json::from_slice(&bad_out.stdout).expect("valid error JSON");
    assert_eq!(bad_json["ok"], false);
    assert!(bad_json["error"].as_str().is_some_and(|e| !e.is_empty()));

    // 3. Unsigned / wrong-signature manifest is rejected fail-closed.
    let mut unsigned = manifest;
    unsigned.waylode.meta_sig = "not-a-valid-signature".to_string();
    let unsigned_path = tmp.path().join("unsigned.json");
    std::fs::write(
        &unsigned_path,
        serde_json::to_string_pretty(&unsigned).unwrap(),
    )
    .unwrap();
    let unsigned_out = Command::new(wl_bin)
        .env(
            waylode_lib::logging::LOG_DIR_ENV,
            hermetic_env::hermetic::root().join("logs"),
        )
        .args([
            "update",
            "check",
            "--json",
            "--manifest",
            unsigned_path.to_str().unwrap(),
            "--pubkey",
            &pubkey,
        ])
        .output_locked()
        .unwrap();
    assert!(
        !unsigned_out.status.success(),
        "unsigned manifest must fail closed"
    );
    let unsigned_json: serde_json::Value =
        serde_json::from_slice(&unsigned_out.stdout).expect("valid error JSON");
    assert_eq!(unsigned_json["ok"], false);
}

/// Drives `wl update apply` with a test key and local payload through the
/// debug-only overrides.
#[cfg(all(unix, debug_assertions))]
#[test]
fn wl_update_apply_atomically_swaps_suite_and_rolls_back_on_health_check_failure() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    use std::os::unix::fs::PermissionsExt;

    let wl_bin = env!("CARGO_BIN_EXE_wl");
    let tmp = tempfile::tempdir().unwrap();
    let bin_dir = tmp.path().join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();

    // Seed original suite binaries + an unrelated tool that must remain untouched.
    let old_wl = b"#!/bin/sh\necho wl 0.2.0\n";
    let old_wayloded = b"#!/bin/sh\necho wayloded 0.2.0\n";
    let unrelated = b"#!/bin/sh\necho other-tool\n";
    for (name, content) in [
        ("wl", old_wl.as_slice()),
        ("wayloded", old_wayloded.as_slice()),
        ("other-tool", unrelated.as_slice()),
    ] {
        let p = bin_dir.join(name);
        std::fs::write(&p, content).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let (sk, key_id, pubkey) = test_minisign_keypair();

    // 1. Failing health check (`wl --version` exits 1) -> automatic rollback restores ALL binaries.
    let bad_wl = b"#!/bin/sh\nexit 1\n";
    let bad_wayloded = b"#!/bin/sh\necho wayloded 9.9.1-broken\n";
    let bad_archive_name = "waylode-headless-v9.9.1-x86_64-unknown-linux-gnu.tar.gz";
    let bad_archive = build_tar_gz(&[
        ("waylode-headless-v9.9.1/wl", bad_wl.as_slice()),
        ("waylode-headless-v9.9.1/wayloded", bad_wayloded.as_slice()),
        (
            "waylode-headless-v9.9.1/waylode-mcp",
            b"#!/bin/sh\necho mcp\n",
        ),
    ]);
    let (bad_manifest, _) = build_headless_manifest(
        std::env::consts::ARCH,
        &sk,
        &key_id,
        "9.9.1",
        bad_archive_name,
        &bad_archive,
    );
    let bad_manifest_path = tmp.path().join("bad-manifest.json");
    let bad_archive_path = tmp.path().join(bad_archive_name);
    std::fs::write(
        &bad_manifest_path,
        serde_json::to_string_pretty(&bad_manifest).unwrap(),
    )
    .unwrap();
    std::fs::write(&bad_archive_path, &bad_archive).unwrap();

    let fail_out = Command::new(wl_bin)
        .env(
            waylode_lib::logging::LOG_DIR_ENV,
            hermetic_env::hermetic::root().join("logs"),
        )
        .args([
            "update",
            "apply",
            "--yes",
            "--json",
            "--manifest",
            bad_manifest_path.to_str().unwrap(),
            "--payload",
            bad_archive_path.to_str().unwrap(),
            "--pubkey",
            &pubkey,
            "--bin-dir",
            bin_dir.to_str().unwrap(),
        ])
        .output_locked()
        .unwrap();
    assert!(
        !fail_out.status.success(),
        "apply with failing health check must exit non-zero"
    );
    let fail_json: serde_json::Value =
        serde_json::from_slice(&fail_out.stdout).expect("valid apply failure JSON");
    assert_eq!(fail_json["ok"], false);
    assert_eq!(fail_json["rolled_back"], true);
    // Original binaries restored byte-for-byte, newly added binary removed, unrelated untouched.
    assert_eq!(std::fs::read(bin_dir.join("wl")).unwrap(), old_wl);
    assert_eq!(
        std::fs::read(bin_dir.join("wayloded")).unwrap(),
        old_wayloded
    );
    assert!(!bin_dir.join("waylode-mcp").exists());
    assert_eq!(
        std::fs::read(bin_dir.join("other-tool")).unwrap(),
        unrelated
    );

    // 2. Healthy update (`wl --version` exits 0) -> atomic swap succeeds.
    let new_wl = b"#!/bin/sh\necho wl 9.9.2\n";
    let new_wayloded = b"#!/bin/sh\necho wayloded 9.9.2\n";
    let new_mcp = b"#!/bin/sh\necho waylode-mcp 9.9.2\n";
    let good_archive_name = "waylode-headless-v9.9.2-x86_64-unknown-linux-gnu.tar.gz";
    let good_archive = build_tar_gz(&[
        ("waylode-headless-v9.9.2/wl", new_wl.as_slice()),
        ("waylode-headless-v9.9.2/wayloded", new_wayloded.as_slice()),
        ("waylode-headless-v9.9.2/waylode-mcp", new_mcp.as_slice()),
    ]);
    let (good_manifest, _) = build_headless_manifest(
        std::env::consts::ARCH,
        &sk,
        &key_id,
        "9.9.2",
        good_archive_name,
        &good_archive,
    );
    let good_manifest_path = tmp.path().join("good-manifest.json");
    let good_archive_path = tmp.path().join(good_archive_name);
    std::fs::write(
        &good_manifest_path,
        serde_json::to_string_pretty(&good_manifest).unwrap(),
    )
    .unwrap();
    std::fs::write(&good_archive_path, &good_archive).unwrap();

    let ok_out = Command::new(wl_bin)
        .env(
            waylode_lib::logging::LOG_DIR_ENV,
            hermetic_env::hermetic::root().join("logs"),
        )
        .args([
            "update",
            "apply",
            "--yes",
            "--json",
            "--manifest",
            good_manifest_path.to_str().unwrap(),
            "--payload",
            good_archive_path.to_str().unwrap(),
            "--pubkey",
            &pubkey,
            "--bin-dir",
            bin_dir.to_str().unwrap(),
        ])
        .output_locked()
        .unwrap();
    assert!(
        ok_out.status.success(),
        "healthy apply must succeed: stdout={} stderr={}",
        String::from_utf8_lossy(&ok_out.stdout),
        String::from_utf8_lossy(&ok_out.stderr)
    );
    let ok_json: serde_json::Value =
        serde_json::from_slice(&ok_out.stdout).expect("valid apply JSON");
    assert_eq!(ok_json["ok"], true);
    assert_eq!(ok_json["applied"], true);
    assert_eq!(ok_json["rolled_back"], false);
    assert_eq!(std::fs::read(bin_dir.join("wl")).unwrap(), new_wl);
    assert_eq!(
        std::fs::read(bin_dir.join("wayloded")).unwrap(),
        new_wayloded
    );
    assert_eq!(std::fs::read(bin_dir.join("waylode-mcp")).unwrap(), new_mcp);
    assert_eq!(
        std::fs::read(bin_dir.join("other-tool")).unwrap(),
        unrelated
    );
}

#[test]
fn api_headless_suite_swap_and_manual_rollback_restore_previous_binaries() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let tmp = tempfile::tempdir().unwrap();
    let staging_dir = tmp.path().join("staging");
    let bin_dir = tmp.path().join("suite-bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::write(bin_dir.join("wl"), b"old-wl").unwrap();
    std::fs::write(bin_dir.join("wayloded"), b"old-wayloded").unwrap();

    let (sk, key_id, pubkey) = test_minisign_keypair();
    let archive_name = "waylode-headless-v1.0.0-x86_64-unknown-linux-gnu.tar.gz";
    let archive_bytes = build_tar_gz(&[
        ("bin/wl", b"new-wl"),
        ("bin/wayloded", b"new-wayloded"),
        ("bin/waylode-hook", b"new-hook"),
    ]);
    let (_, sig) = build_headless_manifest(
        "x86_64",
        &sk,
        &key_id,
        "1.0.0",
        archive_name,
        &archive_bytes,
    );
    let target = VerifiedUpdaterTarget {
        version: "1.0.0".to_string(),
        channel: ReleaseChannel::OssStable,
        platform: "linux-x86_64-headless-suite".to_string(),
        url: format!(
            "https://github.com/bharathvbcr/WayLode/releases/download/v1.0.0/{archive_name}"
        ),
        signature: sig,
        sha256: sha256_hex(&archive_bytes),
        file_name: archive_name.to_string(),
        notes_url: "https://github.com/bharathvbcr/WayLode/releases/tag/v1.0.0".to_string(),
        critical: false,
    };
    let entitlement = LabsEntitlementState::NotEntitled {
        reason: "oss".to_string(),
    };
    let staged = stage_verified_payload(
        &staging_dir,
        &target,
        &archive_bytes,
        &pubkey,
        &entitlement,
        false,
    )
    .expect("stage suite archive");

    let keyring = UpdaterKeyring::new(pubkey.clone(), None).expect("valid test keyring");

    // Failed health check rolls back automatically.
    let err = apply_staged_update_with_health_check(
        &staging_dir,
        &staged,
        InstallKind::LinuxHeadlessSuite,
        &bin_dir,
        "0.2.0",
        &keyring,
        &BusyWorkloadSnapshot::default(),
        &PolicyLoadOutcome::Absent,
        |_| Err("simulated health check failure".to_string()),
    );
    assert!(matches!(
        err,
        Err(UpdaterError::SwapRolledBack {
            rollback_succeeded: true,
            ..
        })
    ));
    assert_eq!(std::fs::read(bin_dir.join("wl")).unwrap(), b"old-wl");
    assert_eq!(
        std::fs::read(bin_dir.join("wayloded")).unwrap(),
        b"old-wayloded"
    );
    assert!(!bin_dir.join("waylode-hook").exists());

    // Passing health check swaps cleanly and allows manual rollback_last_swap().
    let out = apply_staged_update_with_health_check(
        &staging_dir,
        &staged,
        InstallKind::LinuxHeadlessSuite,
        &bin_dir,
        "0.2.0",
        &keyring,
        &BusyWorkloadSnapshot::default(),
        &PolicyLoadOutcome::Absent,
        |dir| {
            if dir.join("wl").is_file() {
                Ok(())
            } else {
                Err("missing wl".into())
            }
        },
    )
    .expect("suite swap succeeds");
    assert!(out.applied);
    assert_eq!(out.install_kind, InstallKind::LinuxHeadlessSuite);
    assert_eq!(std::fs::read(bin_dir.join("wl")).unwrap(), b"new-wl");
    assert_eq!(
        std::fs::read(bin_dir.join("waylode-hook")).unwrap(),
        b"new-hook"
    );
    assert_eq!(
        load_swap_journal(&staging_dir).unwrap().unwrap().state,
        "verified"
    );

    let rb = rollback_last_swap(&staging_dir).expect("manual suite rollback succeeds");
    assert!(rb.restored);
    assert_eq!(rb.restored_version, "0.2.0");
    assert_eq!(std::fs::read(bin_dir.join("wl")).unwrap(), b"old-wl");
    assert_eq!(
        std::fs::read(bin_dir.join("wayloded")).unwrap(),
        b"old-wayloded"
    );
    assert!(!bin_dir.join("waylode-hook").exists());
}

/// The previous version is deleted only once the new one passed its check, so a
/// second click after an update that was never checked loses nothing.
#[test]
fn an_earlier_backup_outlives_every_update_that_did_not_pass_its_check() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let tmp = tempfile::tempdir().unwrap();
    let staging_dir = tmp.path().join("staging");
    let bin_dir = tmp.path().join("suite-bin");
    let backup = bin_dir.join(".waylode-suite-rollback");
    std::fs::create_dir_all(&backup).unwrap();
    std::fs::write(bin_dir.join("wl"), b"never-checked-wl").unwrap();
    std::fs::write(backup.join("wl"), b"last-good-wl").unwrap();

    let (sk, key_id, pubkey) = test_minisign_keypair();
    let keyring = UpdaterKeyring::new(pubkey, None).expect("valid test keyring");
    let archive_bytes = build_tar_gz(&[("wl", b"new-wl")]);
    let archive_sha = sha256_hex(&archive_bytes);
    let archive_name = "waylode-linux-x86_64-headless-suite-1.0.0.tar.gz";
    let asset = SuiteLockAsset {
        name: archive_name.to_string(),
        url: format!(
            "https://github.com/bharathvbcr/WayLode/releases/download/v1.0.0/{archive_name}"
        ),
        sha256: archive_sha.clone(),
        format: "tar.gz".to_string(),
        binaries: vec!["wl".to_string()],
    };
    let extracted = stage_and_extract_verified_suite_archive(&staging_dir, &asset, &archive_bytes)
        .expect("stage verified suite archive");
    let archive_sig = minisign_ed(&sk, &key_id, archive_name, "1.0.0", &archive_bytes);
    let staged = StagedUpdate {
        version: "1.0.0".to_string(),
        channel: ReleaseChannel::OssStable,
        platform: "linux-x86_64-headless-suite".to_string(),
        file_name: archive_name.to_string(),
        sha256: archive_sha,
        signature: archive_sig,
        staged_path: extracted,
        size_bytes: archive_bytes.len() as u64,
        staged_at_unix: 0,
        is_downgrade: false,
    };
    let apply = |healthy: bool| {
        apply_staged_update_with_health_check(
            &staging_dir,
            &staged,
            InstallKind::LinuxHeadlessSuite,
            &bin_dir,
            "0.2.0",
            &keyring,
            &BusyWorkloadSnapshot::default(),
            &PolicyLoadOutcome::Absent,
            |_| {
                if healthy {
                    Ok(())
                } else {
                    Err("does not start".to_string())
                }
            },
        )
    };
    let last_good_kept = || {
        std::fs::read_dir(&bin_dir).unwrap().any(|entry| {
            std::fs::read(entry.unwrap().path().join("wl")).is_ok_and(|wl| wl == b"last-good-wl")
        })
    };

    for _ in 0..2 {
        assert!(apply(false).is_err());
        assert_eq!(
            std::fs::read(bin_dir.join("wl")).unwrap(),
            b"never-checked-wl"
        );
        assert!(
            last_good_kept(),
            "a failed update deleted the earlier backup"
        );
    }
    apply(true).expect("a healthy update applies");
    assert_eq!(
        std::fs::read(backup.join("wl")).unwrap(),
        b"never-checked-wl"
    );
    assert!(
        !last_good_kept(),
        "a checked update cleans up older backups"
    );
}

#[test]
fn install_method_detection_and_manifest_target_resolution_matrix() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    use std::path::Path;

    let home = Some(Path::new("/home/alice"));

    // RPM DB present without Waylode RPM ownership must NOT misclassify as linux_rpm.
    assert_eq!(
        detect_linux_install_method_with(
            None,
            false,
            true,
            false,
            Some(Path::new("/usr/local/bin/wl")),
            home,
        ),
        "linux_headless_suite"
    );
    assert_eq!(
        detect_linux_install_method_with(
            None,
            false,
            true,
            false,
            Some(Path::new("/home/alice/.local/bin/wl")),
            home,
        ),
        "linux_headless_suite"
    );
    assert_eq!(
        detect_linux_install_method_with(
            None,
            false,
            true,
            false,
            Some(Path::new("/opt/waylode/bin/wl")),
            home,
        ),
        "linux_headless_suite"
    );
    assert_eq!(
        InstallKind::from_install_method("linux_headless_suite"),
        InstallKind::LinuxHeadlessSuite
    );
    assert!(InstallKind::LinuxHeadlessSuite.supports_self_swap());

    // Confirmed Waylode RPM ownership preserves linux_rpm (no self-swap).
    assert_eq!(
        detect_linux_install_method_with(
            None,
            false,
            true,
            true,
            Some(Path::new("/usr/bin/wl")),
            home,
        ),
        "linux_rpm"
    );
    assert!(!InstallKind::from_install_method("linux_rpm").supports_self_swap());

    // Confirmed AppImage and .deb installs remain unchanged.
    assert_eq!(
        detect_linux_install_method_with(
            Some("/tmp/Waylode.AppImage"),
            false,
            false,
            false,
            Some(Path::new("/usr/local/bin/wl")),
            home,
        ),
        "linux_appimage"
    );
    assert_eq!(
        detect_linux_install_method_with(
            None,
            true,
            false,
            false,
            Some(Path::new("/usr/local/bin/wl")),
            home,
        ),
        "linux_deb"
    );
    assert_eq!(
        detect_linux_install_method_with(
            None,
            false,
            false,
            false,
            Some(Path::new("/tmp/target/debug/wl")),
            home,
        ),
        "unknown"
    );

    // Target resolution for headless Linux suite selects suite archive instead of .rpm / .AppImage.
    assert_eq!(
        updater_target_for("linux", "x86_64", InstallKind::LinuxHeadlessSuite),
        "linux-x86_64-headless-suite"
    );
    assert_eq!(
        updater_target_for("linux", "aarch64", InstallKind::LinuxHeadlessSuite),
        "linux-aarch64-headless-suite"
    );
    // Each architecture resolves its own suite archive from a manifest labelled
    // for that architecture, whatever the host running the test is.
    let (sk, key_id, pubkey) = test_minisign_keypair();
    for arch in ["x86_64", "aarch64"] {
        let archive_name = format!("waylode-headless-v9.9.0-{arch}-unknown-linux-gnu.tar.gz");
        let archive_bytes = build_tar_gz(&[("bin/wl", b"#!/bin/sh\necho 9.9.0\n")]);
        let (manifest, _) =
            build_headless_manifest(arch, &sk, &key_id, "9.9.0", &archive_name, &archive_bytes);
        let check = check_readonly_fallback_from_manifest(
            &manifest,
            "0.2.0",
            ReleaseChannel::OssStable,
            "linux",
            arch,
            "linux_headless_suite",
            "install-test-1",
            true,
            &pubkey,
            &PolicyLoadOutcome::Absent,
        );
        assert!(check.update_available, "{arch}: {check:?}");
        assert_eq!(check.install_method, "linux_headless_suite", "{arch}");
        assert_eq!(
            check.recommended_asset.as_deref(),
            Some(archive_name.as_str()),
            "{arch}"
        );
    }
}

#[test]
fn archive_extraction_and_suite_lockfile_reject_unsafe_inputs() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let tmp = tempfile::tempdir().unwrap();

    // Path traversal entry in tar.gz is rejected.
    let traversal = build_tar_gz(&[("../evil", b"boom")]);
    let err = extract_suite_tar_gz_safe(&traversal, tmp.path()).unwrap_err();
    assert!(
        err.to_string().contains("traversal"),
        "unexpected error: {err}"
    );

    // Symlink entry in tar.gz is rejected.
    let mut tar_buf = Vec::new();
    let mut header = [0u8; 512];
    let name = b"wl";
    header[..name.len()].copy_from_slice(name);
    header[100..108].copy_from_slice(b"0000777\0");
    header[108..116].copy_from_slice(b"0000000\0");
    header[116..124].copy_from_slice(b"0000000\0");
    header[124..136].copy_from_slice(b"00000000000\0");
    header[136..148].copy_from_slice(b"00000000000\0");
    header[148..156].copy_from_slice(b"        ");
    header[156] = b'2'; // SYMTYPE
    header[157..166].copy_from_slice(b"/etc/pass");
    header[257..263].copy_from_slice(b"ustar\0");
    header[263..265].copy_from_slice(b"00");
    let checksum: u32 = header.iter().map(|&b| b as u32).sum();
    header[148..156].copy_from_slice(format!("{checksum:06o}\0 ").as_bytes());
    tar_buf.extend_from_slice(&header);
    tar_buf.extend_from_slice(&[0u8; 1024]);
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    enc.write_all(&tar_buf).unwrap();
    let sym_gz = enc.finish().unwrap();
    let sym_err = extract_suite_tar_gz_safe(&sym_gz, tmp.path()).unwrap_err();
    assert!(
        matches!(sym_err, UpdaterError::SymlinkRefused(_)),
        "expected SymlinkRefused, got: {sym_err}"
    );

    // Non-HTTPS URL in suite-lock.json is rejected fail-closed. The schema
    // numbers are fixed on purpose: only their agreement inside the file counts.
    let bad_lock = r#"{
        "schema_version": 1,
        "suite_version": "0.3.0",
        "schemas": { "devmap_store_schema": 45, "dc_store_schema": 11, "workbench_schema": 19 },
        "components": { "wl": { "version": "0.3.0" } },
        "targets": {
            "x86_64-unknown-linux-gnu": {
                "archive": {
                    "name": "waylode-headless-v0.3.0-x86_64-unknown-linux-gnu.tar.gz",
                    "url": "http://insecure.example.com/suite.tar.gz",
                    "sha256": "0000000000000000000000000000000000000000000000000000000000000000"
                }
            }
        }
    }"#;
    assert!(parse_and_validate_suite_lockfile(bad_lock).is_err());

    // Symlink target binary inside bin_dir is refused during swap.
    #[cfg(unix)]
    {
        let staging_dir = tmp.path().join("staging");
        let bin_dir = tmp.path().join("bin");
        std::fs::create_dir_all(&staging_dir).unwrap();
        std::fs::create_dir_all(&bin_dir).unwrap();
        let outside = tmp.path().join("outside-file");
        std::fs::write(&outside, b"untouched").unwrap();
        std::os::unix::fs::symlink(&outside, bin_dir.join("wl")).unwrap();

        let (sk, key_id, pubkey) = test_minisign_keypair();
        let archive_name = "waylode-headless-v1.0.0-x86_64-unknown-linux-gnu.tar.gz";
        let archive_bytes = build_tar_gz(&[("wl", b"new-wl")]);
        let sig = minisign_ed(&sk, &key_id, archive_name, "1.0.0", &archive_bytes);
        let verified = VerifiedUpdaterTarget {
            version: "1.0.0".to_string(),
            channel: ReleaseChannel::OssStable,
            platform: "linux-x86_64-headless-suite".to_string(),
            url: format!(
                "https://github.com/bharathvbcr/WayLode/releases/download/v1.0.0/{archive_name}"
            ),
            signature: sig,
            sha256: sha256_hex(&archive_bytes),
            file_name: archive_name.to_string(),
            notes_url: "https://github.com/bharathvbcr/WayLode/releases/tag/v1.0.0".to_string(),
            critical: false,
        };
        let staged = stage_verified_payload(
            &staging_dir,
            &verified,
            &archive_bytes,
            &pubkey,
            &LabsEntitlementState::NotEntitled {
                reason: "oss".to_string(),
            },
            false,
        )
        .unwrap();
        let keyring = UpdaterKeyring::new(pubkey.clone(), None).expect("valid test keyring");
        let swap_err = apply_staged_update_with_health_check(
            &staging_dir,
            &staged,
            InstallKind::LinuxHeadlessSuite,
            &bin_dir,
            "0.2.0",
            &keyring,
            &BusyWorkloadSnapshot::default(),
            &PolicyLoadOutcome::Absent,
            |_| Ok(()),
        );
        assert!(swap_err.is_err(), "symlink target binary must be refused");
        assert_eq!(std::fs::read(&outside).unwrap(), b"untouched");
    }
}

/// Builds a desktop-only signed channel manifest (containing only desktop
/// installer keys such as `linux-x86_64-appimage`, matching live releases).
fn build_desktop_only_manifest(
    signing: &SigningKey,
    key_id: &[u8; 8],
    version: &str,
    halted: bool,
    rollout_percent: u8,
) -> (ChannelManifest, String) {
    let notes = format!("Desktop-only signed release {version}");
    let appimage_file = format!("Waylode_{version}_amd64.AppImage");
    let appimage_bytes = b"fake-appimage-bytes";
    let mut meta_platforms = BTreeMap::new();
    meta_platforms.insert(
        "linux-x86_64-appimage".to_string(),
        SignedPlatformHash {
            file: appimage_file.clone(),
            sha256: sha256_hex(appimage_bytes),
        },
    );
    let meta = SignedUpdateMeta {
        schema: 1,
        version: version.to_string(),
        channels: vec!["oss-stable".to_string()],
        min_supported: None,
        critical: false,
        notes_sha256: sha256_hex(notes.as_bytes()),
        notes_url: Some(format!(
            "https://github.com/bharathvbcr/WayLode/releases/tag/v{version}"
        )),
        platforms: meta_platforms,
    };
    let meta_json = serde_json::to_string(&meta).unwrap();
    let meta_sig = minisign_ed(
        signing,
        key_id,
        &format!("Waylode_{version}_update-meta.json"),
        version,
        meta_json.as_bytes(),
    );

    let mut platforms = BTreeMap::new();
    platforms.insert(
        "linux-x86_64-appimage".to_string(),
        PlatformTarget {
            url: format!(
                "https://github.com/bharathvbcr/WayLode/releases/download/v{version}/{appimage_file}"
            ),
            signature: minisign_ed(signing, key_id, &appimage_file, version, appimage_bytes),
        },
    );

    let manifest = ChannelManifest {
        version: version.to_string(),
        notes,
        pub_date: "2026-12-20T00:00:00Z".to_string(),
        platforms,
        waylode: WaylodeManifestBlock {
            schema: 1,
            channel: "oss-stable".to_string(),
            halted,
            halt_reason: if halted {
                "halted for test".to_string()
            } else {
                String::new()
            },
            rollout: RolloutConfig {
                percent: rollout_percent,
            },
            notes_url: format!("https://github.com/bharathvbcr/WayLode/releases/tag/v{version}"),
            meta: base64::engine::general_purpose::STANDARD.encode(meta_json.as_bytes()),
            meta_sig,
        },
    };
    let raw = serde_json::to_string(&manifest).unwrap();
    (manifest, raw)
}

#[test]
fn desktop_only_manifest_routes_headless_suite_through_sigstore_verified_lockfile() {
    let (sk, key_id, pubkey) = test_minisign_keypair();
    let keyring = UpdaterKeyring::new(pubkey.clone(), None).unwrap();
    let not_entitled = LabsEntitlementState::NotEntitled {
        reason: String::new(),
    };

    // 1. Desktop-only manifest evaluates cleanly for x86_64 and aarch64 headless suites
    //    without returning MissingPlatform, while preserving desktop MissingPlatform behavior.
    let (manifest, manifest_json) = build_desktop_only_manifest(&sk, &key_id, "0.9.0", false, 100);
    assert!(!manifest
        .platforms
        .contains_key("linux-x86_64-headless-suite"));
    assert!(!manifest
        .platforms
        .contains_key("linux-aarch64-headless-suite"));

    let dec_x64 = evaluate_channel_manifest_with_keyring_and_broker(
        &manifest_json,
        "0.2.0",
        ReleaseChannel::OssStable,
        ReleaseChannel::OssStable,
        "linux-x86_64-headless-suite",
        &keyring,
        "install-x64",
        ChannelCheckMode::Automatic,
        &PolicyLoadOutcome::Absent,
        &not_entitled,
        DowngradePolicy::Disallow,
        None,
    )
    .expect("x86_64 headless suite must evaluate desktop-only manifest");
    assert!(dec_x64.offer_update);
    assert_eq!(
        dec_x64.installer_file,
        "waylode-suite-0.9.0-x86_64-unknown-linux-musl.tar.gz"
    );
    assert_eq!(
        dec_x64.validated.url,
        "https://github.com/bharathvbcr/WayLode/releases/download/v0.9.0/suite-lock.json"
    );
    assert!(dec_x64.validated.sha256.is_empty());

    let dec_arm = evaluate_channel_manifest_with_keyring_and_broker(
        &manifest_json,
        "0.2.0",
        ReleaseChannel::OssStable,
        ReleaseChannel::OssStable,
        "linux-aarch64-headless-suite",
        &keyring,
        "install-arm",
        ChannelCheckMode::Automatic,
        &PolicyLoadOutcome::Absent,
        &not_entitled,
        DowngradePolicy::Disallow,
        None,
    )
    .expect("aarch64 headless suite must evaluate desktop-only manifest");
    assert!(dec_arm.offer_update);
    assert_eq!(
        dec_arm.installer_file,
        "waylode-suite-0.9.0-aarch64-unknown-linux-musl.tar.gz"
    );

    // Desktop target absent from manifest still fails with MissingPlatform.
    let missing_desktop = evaluate_channel_manifest_with_keyring_and_broker(
        &manifest_json,
        "0.2.0",
        ReleaseChannel::OssStable,
        ReleaseChannel::OssStable,
        "linux-aarch64-appimage",
        &keyring,
        "install-desk",
        ChannelCheckMode::Automatic,
        &PolicyLoadOutcome::Absent,
        &not_entitled,
        DowngradePolicy::Disallow,
        None,
    );
    assert!(matches!(
        missing_desktop,
        Err(UpdaterError::MissingPlatform(_))
    ));

    // Halt state, rollout 0%, and downgrade refusal remain enforced.
    let (_, halted_json) = build_desktop_only_manifest(&sk, &key_id, "0.9.0", true, 100);
    let halted = evaluate_channel_manifest_with_keyring_and_broker(
        &halted_json,
        "0.2.0",
        ReleaseChannel::OssStable,
        ReleaseChannel::OssStable,
        "linux-x86_64-headless-suite",
        &keyring,
        "install-x64",
        ChannelCheckMode::Automatic,
        &PolicyLoadOutcome::Absent,
        &not_entitled,
        DowngradePolicy::Disallow,
        None,
    )
    .unwrap();
    assert!(halted.halted);
    assert!(!halted.offer_update);

    let (_, rollout0_json) = build_desktop_only_manifest(&sk, &key_id, "0.9.0", false, 0);
    let rollout0 = evaluate_channel_manifest_with_keyring_and_broker(
        &rollout0_json,
        "0.2.0",
        ReleaseChannel::OssStable,
        ReleaseChannel::OssStable,
        "linux-x86_64-headless-suite",
        &keyring,
        "install-x64",
        ChannelCheckMode::Automatic,
        &PolicyLoadOutcome::Absent,
        &not_entitled,
        DowngradePolicy::Disallow,
        None,
    )
    .unwrap();
    assert!(!rollout0.offer_update);

    // 2. Read-only fallback recommends the published musl suite archive name.
    let fallback_x64 = check_readonly_fallback_from_manifest(
        &manifest,
        "0.2.0",
        ReleaseChannel::OssStable,
        "linux",
        "x86_64",
        "linux_headless_suite",
        "install-x64",
        true,
        &pubkey,
        &PolicyLoadOutcome::Absent,
    );
    assert!(fallback_x64.checked);
    assert!(fallback_x64.update_available);
    assert_eq!(
        fallback_x64.recommended_asset.as_deref(),
        Some("waylode-suite-0.9.0-x86_64-unknown-linux-musl.tar.gz")
    );

    let fallback_arm = check_readonly_fallback_from_manifest(
        &manifest,
        "0.2.0",
        ReleaseChannel::OssStable,
        "linux",
        "aarch64",
        "linux_headless_suite",
        "install-arm",
        true,
        &pubkey,
        &PolicyLoadOutcome::Absent,
    );
    assert!(fallback_arm.checked);
    assert!(fallback_arm.update_available);
    assert_eq!(
        fallback_arm.recommended_asset.as_deref(),
        Some("waylode-suite-0.9.0-aarch64-unknown-linux-musl.tar.gz")
    );
}

#[test]
fn sigstore_lockfile_verification_sha256_staging_and_atomic_swap_e2e() {
    let archive_bytes = build_tar_gz(&[
        ("waylode-suite-0.9.0/wl", b"#!/bin/sh\necho wl-0.9.0\n"),
        ("waylode-suite-0.9.0/wayloded", b"#!/bin/sh\necho d-0.9.0\n"),
    ]);
    let archive_sha = sha256_hex(&archive_bytes);
    let arm_sha = "b2c3d4e5f60718293a4b5c6d7e8f90123456789abcdef0123456789abcdef0a1";

    let valid_lock = serde_json::json!({
        "schema_version": 1,
        "suite_version": "v0.9.0",
        "repo": "bharathvbcr/WayLode",
        "schemas": {
            "devmap_store_schema": 45,
            "dc_store_schema": 1,
            "workbench_schema": 1
        },
        "components": {
            "waylode": { "repo": "bharathvbcr/WayLode", "tag": "v0.9.0", "schemas": { "devmap_store_schema": 45, "dc_store_schema": 1, "workbench_schema": 1 } },
            "devcouncil": { "repo": "bharathvbcr/DevCouncil", "rev": "16e0926224bb537b1d18ffaee1f6bcc63293dc6a", "schemas": { "devmap_store_schema": 45, "dc_store_schema": 1, "workbench_schema": 1 } },
            "manvi": { "repo": "bharathvbcr/Manvi", "rev": "5260fa88a6c67c52204b2b6436bb780f1164a9aa", "schemas": { "devmap_store_schema": 45, "dc_store_schema": 1, "workbench_schema": 1 } }
        },
        "targets": {
            "x86_64-unknown-linux-musl": {
                "assets": [{
                    "name": "waylode-suite-0.9.0-x86_64-unknown-linux-musl.tar.gz",
                    "url": "https://github.com/bharathvbcr/WayLode/releases/download/v0.9.0/waylode-suite-0.9.0-x86_64-unknown-linux-musl.tar.gz",
                    "sha256": archive_sha,
                    "format": "tar.gz",
                    "binaries": ["wl", "wayloded"]
                }]
            },
            "aarch64-unknown-linux-musl": {
                "assets": [{
                    "name": "waylode-suite-0.9.0-aarch64-unknown-linux-musl.tar.gz",
                    "url": "https://github.com/bharathvbcr/WayLode/releases/download/v0.9.0/waylode-suite-0.9.0-aarch64-unknown-linux-musl.tar.gz",
                    "sha256": arm_sha,
                    "format": "tar.gz",
                    "binaries": ["wl", "wayloded"]
                }]
            }
        }
    });
    let lock_bytes = serde_json::to_vec(&valid_lock).unwrap();
    let digest_b64 = base64::engine::general_purpose::STANDARD.encode(Sha256::digest(&lock_bytes));
    let bundle_bytes = serde_json::to_vec(&serde_json::json!({
        "mediaType": "application/vnd.dev.sigstore.bundle+json;version=0.3",
        "verificationMaterial": { "certificate": { "rawBytes": "AA==" } },
        "messageSignature": {
            "messageDigest": { "algorithm": "SHA2_256", "digest": digest_b64 },
            "signature": "AQ=="
        }
    }))
    .unwrap();

    // 1. Tampered lockfile fails closed before verifier runs.
    let mut tampered = lock_bytes.clone();
    tampered.push(b'\n');
    let tampered_err = resolve_verified_suite_lockfile_asset(
        &tampered,
        &bundle_bytes,
        "0.9.0",
        "x86_64",
        ReleaseChannel::OssStable,
        None,
        None,
        |_, _, _, _| panic!("verifier must not run when messageDigest mismatches"),
    );
    assert!(matches!(
        tampered_err,
        Err(UpdaterError::InvalidSignature(_))
    ));

    // 2. Incompatible cross-repo schema fails closed before any archive download.
    let mut bad_schema = valid_lock.clone();
    bad_schema["components"]["manvi"]["schemas"]["devmap_store_schema"] = serde_json::json!(999);
    let bad_schema_bytes = serde_json::to_vec(&bad_schema).unwrap();
    let bad_schema_digest =
        base64::engine::general_purpose::STANDARD.encode(Sha256::digest(&bad_schema_bytes));
    let bad_schema_bundle = serde_json::to_vec(&serde_json::json!({
        "mediaType": "application/vnd.dev.sigstore.bundle+json;version=0.3",
        "verificationMaterial": { "certificate": { "rawBytes": "AA==" } },
        "messageSignature": {
            "messageDigest": { "algorithm": "SHA2_256", "digest": bad_schema_digest },
            "signature": "AQ=="
        }
    }))
    .unwrap();
    let schema_err = resolve_verified_suite_lockfile_asset(
        &bad_schema_bytes,
        &bad_schema_bundle,
        "0.9.0",
        "x86_64",
        ReleaseChannel::OssStable,
        None,
        None,
        |_, _, _, _| Ok(()),
    );
    assert!(matches!(
        schema_err,
        Err(UpdaterError::InvalidManifestJson(_))
    ));

    // 3. Non-allowlisted URL anywhere in lockfile fails closed.
    let mut evil_lock = valid_lock.clone();
    evil_lock["targets"]["aarch64-unknown-linux-musl"]["assets"][0]["url"] =
        serde_json::json!("https://evil.example.com/waylode-suite.tar.gz");
    let evil_bytes = serde_json::to_vec(&evil_lock).unwrap();
    let evil_digest = base64::engine::general_purpose::STANDARD.encode(Sha256::digest(&evil_bytes));
    let evil_bundle = serde_json::to_vec(&serde_json::json!({
        "mediaType": "application/vnd.dev.sigstore.bundle+json;version=0.3",
        "verificationMaterial": { "certificate": { "rawBytes": "AA==" } },
        "messageSignature": {
            "messageDigest": { "algorithm": "SHA2_256", "digest": evil_digest },
            "signature": "AQ=="
        }
    }))
    .unwrap();
    let url_err = resolve_verified_suite_lockfile_asset(
        &evil_bytes,
        &evil_bundle,
        "0.9.0",
        "x86_64",
        ReleaseChannel::OssStable,
        None,
        None,
        |_, _, _, _| Ok(()),
    );
    assert!(matches!(url_err, Err(UpdaterError::InsecureUrl(_))));

    // 4. Cosign binary invocation passes pinned identity & issuer, fails closed on error/missing.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let args_log = dir.path().join("cosign-args.log");
        let stub = dir.path().join("cosign-stub");
        std::fs::write(
            &stub,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\nexit 0\n",
                args_log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();

        let asset = resolve_verified_suite_lockfile_asset(
            &lock_bytes,
            &bundle_bytes,
            "0.9.0",
            "x86_64",
            ReleaseChannel::OssStable,
            None,
            None,
            |lock, bundle, identity, issuer| {
                verify_suite_lockfile_with_cosign_binary(
                    stub.to_str().unwrap(),
                    lock,
                    bundle,
                    identity,
                    issuer,
                )
            },
        )
        .expect("stub cosign verification must resolve x86_64 musl asset");
        assert_eq!(asset.sha256, archive_sha);

        let lines: Vec<String> = std::fs::read_to_string(&args_log)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        assert_eq!(lines[0], "verify-blob");
        assert_eq!(lines[1], "--bundle");
        assert_eq!(lines[3], "--certificate-identity");
        assert_eq!(lines[4], suite_lockfile_workflow_identity("v0.9.0"));
        assert_eq!(lines[5], "--certificate-oidc-issuer");
        assert_eq!(lines[6], SIGSTORE_GITHUB_OIDC_ISSUER);

        // Missing cosign binary fails closed.
        let missing = dir.path().join("no-such-cosign");
        let missing_err = verify_suite_lockfile_with_cosign_binary(
            missing.to_str().unwrap(),
            &lock_bytes,
            &bundle_bytes,
            &suite_lockfile_workflow_identity("v0.9.0"),
            SIGSTORE_GITHUB_OIDC_ISSUER,
        );
        assert!(matches!(
            missing_err,
            Err(UpdaterError::InvalidSignature(_))
        ));

        // 5. SHA-256 mismatch fails closed before extraction; valid SHA-256 extracts & swaps.
        let staging_dir = dir.path().join("staging");
        let bad_asset = SuiteLockAsset {
            sha256: "0000000000000000000000000000000000000000000000000000000000000000".to_string(),
            ..asset.clone()
        };
        let digest_err =
            stage_and_extract_verified_suite_archive(&staging_dir, &bad_asset, &archive_bytes)
                .unwrap_err();
        assert!(matches!(
            digest_err,
            UpdaterError::PayloadDigestMismatch { .. }
        ));
        assert!(!staging_dir.join("suite-lock-extracted").exists());

        let extracted_dir =
            stage_and_extract_verified_suite_archive(&staging_dir, &asset, &archive_bytes)
                .expect("matching sha256 must extract safely");
        assert!(extracted_dir.join("wl").is_file());
        assert!(extracted_dir.join("wayloded").is_file());

        let bin_dir = dir.path().join("custom-bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::write(bin_dir.join("wl"), b"#!/bin/sh\necho wl-0.2.0\n").unwrap();
        std::fs::write(bin_dir.join("wayloded"), b"#!/bin/sh\necho d-0.2.0\n").unwrap();
        std::fs::set_permissions(bin_dir.join("wl"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        std::fs::set_permissions(
            bin_dir.join("wayloded"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();

        let (_, _, pubkey) = test_minisign_keypair();
        let keyring = UpdaterKeyring::new(pubkey, None).unwrap();
        let staged = StagedUpdate {
            version: "0.9.0".to_string(),
            channel: ReleaseChannel::OssStable,
            platform: "linux-x86_64-headless-suite".to_string(),
            file_name: asset.name,
            sha256: asset.sha256,
            signature: String::new(),
            staged_path: extracted_dir,
            size_bytes: archive_bytes.len() as u64,
            staged_at_unix: 0,
            is_downgrade: false,
        };
        apply_staged_update_with_health_check(
            &staging_dir,
            &staged,
            InstallKind::LinuxHeadlessSuite,
            &bin_dir,
            "0.2.0",
            &keyring,
            &BusyWorkloadSnapshot::default(),
            &PolicyLoadOutcome::Absent,
            |_| Ok(()),
        )
        .expect("verified lockfile extraction must swap atomically");
        assert_eq!(
            std::fs::read_to_string(bin_dir.join("wl")).unwrap(),
            "#!/bin/sh\necho wl-0.9.0\n"
        );
    }
}

#[test]
fn custom_prefix_detection_uses_absolute_waylode_bin_dir_or_colocated_companions() {
    let dir = tempfile::tempdir().unwrap();
    let custom_bin = dir.path().join("srv/waylode/bin");
    std::fs::create_dir_all(&custom_bin).unwrap();
    let exe = custom_bin.join("wl");
    std::fs::write(&exe, b"bin").unwrap();

    // Matching absolute WAYLODE_BIN_DIR -> linux_headless_suite.
    assert_eq!(
        detect_linux_install_method_with_bin_dir(
            None,
            false,
            false,
            false,
            Some(&exe),
            None,
            Some(&custom_bin),
        ),
        "linux_headless_suite"
    );

    // Relative WAYLODE_BIN_DIR must be ignored.
    assert_eq!(
        detect_linux_install_method_with_bin_dir(
            None,
            false,
            false,
            false,
            Some(&exe),
            None,
            Some(std::path::Path::new("srv/waylode/bin")),
        ),
        "unknown"
    );

    // Co-located suite companion binary -> linux_headless_suite.
    std::fs::write(custom_bin.join("wayloded"), b"bin").unwrap();
    assert_eq!(
        detect_linux_install_method_with_bin_dir(None, false, false, false, Some(&exe), None, None,),
        "linux_headless_suite"
    );

    // Cargo target/<profile> directory with sibling binaries -> unknown.
    let cargo_target = dir.path().join("target/debug");
    std::fs::create_dir_all(cargo_target.join(".fingerprint")).unwrap();
    std::fs::create_dir_all(cargo_target.join("deps")).unwrap();
    let cargo_exe = cargo_target.join("wl");
    std::fs::write(&cargo_exe, b"bin").unwrap();
    std::fs::write(cargo_target.join("wayloded"), b"bin").unwrap();
    assert_eq!(
        detect_linux_install_method_with_bin_dir(
            None,
            false,
            false,
            false,
            Some(&cargo_exe),
            None,
            None,
        ),
        "unknown"
    );

    /// Proves that a non-nightly channel manifest carrying both desktop keys and
    /// `linux-{arch}-headless-suite` pointing to `waylode-suite-<ver>-<arch>-unknown-linux-musl.tar.gz`
    /// is verified and applied end-to-end by `wl update check` and `wl update apply`
    /// using only the built-in minisign keyring, with `cosign` and `gh` absent from `PATH`.
    #[cfg(all(unix, debug_assertions))]
    #[test]
    fn wl_update_verifies_and_swaps_minisigned_musl_suite_without_cosign_or_gh() {
        waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
        use std::os::unix::fs::PermissionsExt;

        let wl_bin = env!("CARGO_BIN_EXE_wl");
        let tmp = tempfile::tempdir().unwrap();
        let empty_path = tmp.path().join("empty-path");
        let bin_dir = tmp.path().join("bin");
        std::fs::create_dir_all(&empty_path).unwrap();
        std::fs::create_dir_all(&bin_dir).unwrap();

        let old_wl = b"#!/bin/sh\necho wl 0.2.0\n";
        let old_wayloded = b"#!/bin/sh\necho wayloded 0.2.0\n";
        let unrelated = b"#!/bin/sh\necho keep-me\n";
        for (name, content) in [
            ("wl", old_wl.as_slice()),
            ("wayloded", old_wayloded.as_slice()),
            ("keep-me", unrelated.as_slice()),
        ] {
            let p = bin_dir.join(name);
            std::fs::write(&p, content).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let (sk, key_id, pubkey) = test_minisign_keypair();
        let arch = std::env::consts::ARCH;
        let version = "9.9.3";
        let archive_name = format!("waylode-suite-{version}-{arch}-unknown-linux-musl.tar.gz");
        let new_wl = b"#!/bin/sh\necho wl 9.9.3\n";
        let new_wayloded = b"#!/bin/sh\necho wayloded 9.9.3\n";
        let new_mcp = b"#!/bin/sh\necho waylode-mcp 9.9.3\n";
        let archive_bytes = build_tar_gz(&[
            ("waylode-suite-9.9.3/wl", new_wl.as_slice()),
            ("waylode-suite-9.9.3/wayloded", new_wayloded.as_slice()),
            ("waylode-suite-9.9.3/waylode-mcp", new_mcp.as_slice()),
        ]);

        // Build a full channel manifest containing both a desktop installer key and
        // the minisign-signed `linux-{arch}-headless-suite` entry, mirroring `stable.json`.
        let platform_key = format!("linux-{arch}-headless-suite");
        let appimage_file = format!("Waylode_{version}_amd64.AppImage");
        let appimage_bytes = b"fake-appimage-bytes";
        let notes = format!("Waylode {version} with minisign headless suite");
        let mut meta_platforms = BTreeMap::new();
        meta_platforms.insert(
            "linux-x86_64-appimage".to_string(),
            SignedPlatformHash {
                file: appimage_file.clone(),
                sha256: sha256_hex(appimage_bytes),
            },
        );
        meta_platforms.insert(
            platform_key.clone(),
            SignedPlatformHash {
                file: archive_name.clone(),
                sha256: sha256_hex(&archive_bytes),
            },
        );
        let meta = SignedUpdateMeta {
            schema: 1,
            version: version.to_string(),
            channels: vec!["oss-stable".to_string()],
            min_supported: None,
            critical: false,
            notes_sha256: sha256_hex(notes.as_bytes()),
            notes_url: Some(format!(
                "https://github.com/bharathvbcr/WayLode/releases/tag/v{version}"
            )),
            platforms: meta_platforms,
        };
        let meta_json = serde_json::to_string_pretty(&meta).unwrap();
        let meta_sig = minisign_ed(
            &sk,
            &key_id,
            &format!("Waylode_{version}_update-meta.json"),
            version,
            meta_json.as_bytes(),
        );

        let base_url = "https://github.com/bharathvbcr/WayLode";
        let mut platforms = BTreeMap::new();
        platforms.insert(
            "linux-x86_64-appimage".to_string(),
            PlatformTarget {
                url: format!("{base_url}/releases/download/v{version}/{appimage_file}"),
                signature: minisign_ed(&sk, &key_id, &appimage_file, version, appimage_bytes),
            },
        );
        platforms.insert(
            platform_key,
            PlatformTarget {
                url: format!("{base_url}/releases/download/v{version}/{archive_name}"),
                signature: minisign_ed(&sk, &key_id, &archive_name, version, &archive_bytes),
            },
        );
        let manifest = ChannelManifest {
            version: version.to_string(),
            notes,
            pub_date: "2026-12-20T00:00:00Z".to_string(),
            platforms,
            waylode: WaylodeManifestBlock {
                schema: 1,
                channel: "oss-stable".to_string(),
                halted: false,
                halt_reason: String::new(),
                rollout: RolloutConfig { percent: 100 },
                notes_url: format!("{base_url}/releases/tag/v{version}"),
                meta: base64::engine::general_purpose::STANDARD.encode(meta_json.as_bytes()),
                meta_sig,
            },
        };

        let manifest_path = tmp.path().join("stable.json");
        let archive_path = tmp.path().join(&archive_name);
        std::fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
        std::fs::write(&archive_path, &archive_bytes).unwrap();

        // 1. `wl update check` resolves the minisigned musl suite archive with empty PATH (no cosign/gh).
        let check_out = Command::new(wl_bin)
            .env("PATH", &empty_path)
            .env(
                waylode_lib::logging::LOG_DIR_ENV,
                hermetic_env::hermetic::root().join("logs"),
            )
            .args([
                "update",
                "check",
                "--json",
                "--manifest",
                manifest_path.to_str().unwrap(),
                "--pubkey",
                &pubkey,
            ])
            .output_locked()
            .unwrap();
        assert!(
            check_out.status.success(),
            "wl update check failed with empty PATH: stdout={} stderr={}",
            String::from_utf8_lossy(&check_out.stdout),
            String::from_utf8_lossy(&check_out.stderr)
        );
        let check_json: serde_json::Value =
            serde_json::from_slice(&check_out.stdout).expect("valid check JSON");
        assert_eq!(check_json["ok"], true);
        assert_eq!(check_json["update_available"], true);
        assert_eq!(check_json["latest_version"], version);
        assert_eq!(check_json["recommended_asset"], archive_name);

        // 2. Tampered archive payload fails closed before touching `bin_dir`.
        let mut tampered_bytes = archive_bytes.clone();
        tampered_bytes[0] ^= 0xff;
        let tampered_path = tmp.path().join("tampered-suite.tar.gz");
        std::fs::write(&tampered_path, &tampered_bytes).unwrap();
        let tampered_out = Command::new(wl_bin)
            .env("PATH", &empty_path)
            .env(
                waylode_lib::logging::LOG_DIR_ENV,
                hermetic_env::hermetic::root().join("logs"),
            )
            .args([
                "update",
                "apply",
                "--yes",
                "--json",
                "--manifest",
                manifest_path.to_str().unwrap(),
                "--payload",
                tampered_path.to_str().unwrap(),
                "--pubkey",
                &pubkey,
                "--bin-dir",
                bin_dir.to_str().unwrap(),
            ])
            .output_locked()
            .unwrap();
        assert!(
            !tampered_out.status.success(),
            "tampered archive must fail closed"
        );
        let tampered_json: serde_json::Value =
            serde_json::from_slice(&tampered_out.stdout).expect("valid error JSON");
        assert_eq!(tampered_json["ok"], false);
        assert_eq!(std::fs::read(bin_dir.join("wl")).unwrap(), old_wl);
        assert!(!bin_dir.join("waylode-mcp").exists());

        // 3. Valid minisigned archive verifies and swaps atomically with empty PATH (no cosign/gh).
        let apply_out = Command::new(wl_bin)
            .env("PATH", &empty_path)
            .env(
                waylode_lib::logging::LOG_DIR_ENV,
                hermetic_env::hermetic::root().join("logs"),
            )
            .args([
                "update",
                "apply",
                "--yes",
                "--json",
                "--manifest",
                manifest_path.to_str().unwrap(),
                "--payload",
                archive_path.to_str().unwrap(),
                "--pubkey",
                &pubkey,
                "--bin-dir",
                bin_dir.to_str().unwrap(),
            ])
            .output_locked()
            .unwrap();
        assert!(
            apply_out.status.success(),
            "wl update apply failed with empty PATH: stdout={} stderr={}",
            String::from_utf8_lossy(&apply_out.stdout),
            String::from_utf8_lossy(&apply_out.stderr)
        );
        let apply_json: serde_json::Value =
            serde_json::from_slice(&apply_out.stdout).expect("valid apply JSON");
        assert_eq!(apply_json["ok"], true);
        assert_eq!(apply_json["applied"], true);
        assert_eq!(apply_json["rolled_back"], false);
        assert_eq!(std::fs::read(bin_dir.join("wl")).unwrap(), new_wl);
        assert_eq!(
            std::fs::read(bin_dir.join("wayloded")).unwrap(),
            new_wayloded
        );
        assert_eq!(std::fs::read(bin_dir.join("waylode-mcp")).unwrap(), new_mcp);
        assert_eq!(std::fs::read(bin_dir.join("keep-me")).unwrap(), unrelated);

        // 4. Legacy desktop-only manifest (omitting headless-suite keys) still checks cleanly
        //    and recommends the published musl suite archive name.
        let (_, legacy_raw) = build_desktop_only_manifest(&sk, &key_id, "9.9.4", false, 100);
        let legacy_path = tmp.path().join("legacy-desktop-only.json");
        std::fs::write(&legacy_path, legacy_raw).unwrap();
        let legacy_check = Command::new(wl_bin)
            .env("PATH", &empty_path)
            .env(
                waylode_lib::logging::LOG_DIR_ENV,
                hermetic_env::hermetic::root().join("logs"),
            )
            .args([
                "update",
                "check",
                "--json",
                "--manifest",
                legacy_path.to_str().unwrap(),
                "--pubkey",
                &pubkey,
            ])
            .output_locked()
            .unwrap();
        assert!(
            legacy_check.status.success(),
            "legacy desktop-only check failed: stdout={} stderr={}",
            String::from_utf8_lossy(&legacy_check.stdout),
            String::from_utf8_lossy(&legacy_check.stderr)
        );
        let legacy_json: serde_json::Value =
            serde_json::from_slice(&legacy_check.stdout).expect("valid legacy check JSON");
        assert_eq!(legacy_json["ok"], true);
        assert_eq!(legacy_json["update_available"], true);
        assert_eq!(
            legacy_json["recommended_asset"],
            format!("waylode-suite-9.9.4-{arch}-unknown-linux-musl.tar.gz")
        );
    }
}

#[cfg(unix)]
#[test]
fn headless_suite_apply_rejects_tampered_staged_binary_without_modifying_install_target() {
    let dir = tempfile::tempdir().unwrap();
    let staging_dir = dir.path().join("staging");
    let bin_dir = dir.path().join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::write(bin_dir.join("wl"), b"original-wl").unwrap();
    std::fs::write(bin_dir.join("wayloded"), b"original-wayloded").unwrap();

    let (sk, key_id, pubkey) = test_minisign_keypair();
    let keyring = UpdaterKeyring::new(pubkey, None).unwrap();
    let archive_bytes = build_tar_gz(&[("wl", b"good-new-wl"), ("wayloded", b"good-new-d")]);
    let archive_sha = sha256_hex(&archive_bytes);
    let archive_name = "waylode-linux-x86_64-headless-suite-1.0.0.tar.gz";
    let asset = SuiteLockAsset {
        name: archive_name.to_string(),
        url: format!(
            "https://github.com/bharathvbcr/WayLode/releases/download/v1.0.0/{archive_name}"
        ),
        sha256: archive_sha.clone(),
        format: "tar.gz".to_string(),
        binaries: vec!["wl".to_string(), "wayloded".to_string()],
    };
    let extracted = stage_and_extract_verified_suite_archive(&staging_dir, &asset, &archive_bytes)
        .expect("stage verified suite archive");
    let archive_sig = minisign_ed(&sk, &key_id, archive_name, "1.0.0", &archive_bytes);

    // Tamper with one binary in the staged directory after extraction.
    std::fs::write(extracted.join("wl"), b"evil-tampered-wl").unwrap();

    let staged = StagedUpdate {
        version: "1.0.0".to_string(),
        channel: ReleaseChannel::OssStable,
        platform: "linux-x86_64-headless-suite".to_string(),
        file_name: archive_name.to_string(),
        sha256: archive_sha,
        signature: archive_sig,
        staged_path: extracted,
        size_bytes: archive_bytes.len() as u64,
        staged_at_unix: 0,
        is_downgrade: false,
    };

    let err = apply_staged_update_with_health_check(
        &staging_dir,
        &staged,
        InstallKind::LinuxHeadlessSuite,
        &bin_dir,
        "0.2.0",
        &keyring,
        &BusyWorkloadSnapshot::default(),
        &PolicyLoadOutcome::Absent,
        |_| Ok(()),
    )
    .unwrap_err();
    assert!(matches!(err, UpdaterError::PayloadDigestMismatch { .. }));
    assert_eq!(std::fs::read(bin_dir.join("wl")).unwrap(), b"original-wl");
    assert_eq!(
        std::fs::read(bin_dir.join("wayloded")).unwrap(),
        b"original-wayloded"
    );
}

#[cfg(all(unix, debug_assertions))]
#[test]
fn wl_update_apply_defers_on_active_build_lease_and_workbench_run_and_allows_force() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    use std::os::unix::fs::PermissionsExt;

    let wl_bin = env!("CARGO_BIN_EXE_wl");
    let tmp = tempfile::tempdir().unwrap();
    let waylode_home = tmp.path().join("waylode-home");
    let state_dir = waylode_home.join("state");
    let config_dir = waylode_home.join("config");
    let runtime_dir = waylode_home.join("runtime");
    std::fs::create_dir_all(&state_dir).unwrap();
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::create_dir_all(&runtime_dir).unwrap();

    let bin_dir = tmp.path().join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let old_wl = b"#!/bin/sh\necho wl 0.2.0\n";
    let old_wayloded = b"#!/bin/sh\necho wayloded 0.2.0\n";
    for (name, content) in [
        ("wl", old_wl.as_slice()),
        ("wayloded", old_wayloded.as_slice()),
    ] {
        let p = bin_dir.join(name);
        std::fs::write(&p, content).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let (sk, key_id, pubkey) = test_minisign_keypair();
    let new_wl = b"#!/bin/sh\necho wl 9.9.3\n";
    let new_wayloded = b"#!/bin/sh\necho wayloded 9.9.3\n";
    let archive_name = "waylode-headless-v9.9.3-x86_64-unknown-linux-gnu.tar.gz";
    let archive = build_tar_gz(&[
        ("waylode-headless-v9.9.3/wl", new_wl.as_slice()),
        ("waylode-headless-v9.9.3/wayloded", new_wayloded.as_slice()),
    ]);
    let (manifest, _) = build_headless_manifest(
        std::env::consts::ARCH,
        &sk,
        &key_id,
        "9.9.3",
        archive_name,
        &archive,
    );
    let manifest_path = tmp.path().join("manifest.json");
    let archive_path = tmp.path().join(archive_name);
    std::fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();
    std::fs::write(&archive_path, &archive).unwrap();

    let missing_sock = tmp.path().join("no-wayloded.sock");
    let run_wl = |extra_args: &[&str], manifest_override: &std::path::Path| {
        let mut cmd = Command::new(wl_bin);
        cmd.env(
            waylode_lib::logging::LOG_DIR_ENV,
            hermetic_env::hermetic::root().join("logs"),
        )
        .env("WAYLODE_HOME", &waylode_home)
        .env("WAYLODE_CONFIG_DIR", &config_dir)
        .env("WAYLODE_STATE_DIR", &state_dir)
        .env("WAYLODE_RUNTIME_DIR", &runtime_dir)
        .env(waylode_lib::daemon::DAEMON_SOCKET_ENV, &missing_sock)
        .args([
            "update",
            "apply",
            "--yes",
            "--json",
            "--manifest",
            manifest_override.to_str().unwrap(),
            "--payload",
            archive_path.to_str().unwrap(),
            "--pubkey",
            &pubkey,
            "--bin-dir",
            bin_dir.to_str().unwrap(),
        ])
        .args(extra_args);
        cmd.output_locked().unwrap()
    };

    // 1. Active build lease defers the update and leaves binaries untouched.
    let lease_root = waylode_lib::sysload::lease::lease_dir(&state_dir);
    let lease_dir = waylode_lib::sysload::lease::Dir::open(&lease_root).unwrap();
    let lease_record = waylode_lib::sysload::lease::LeaseRecord {
        pid: std::process::id() as i32,
        start_us: 1,
        session_key: "test:updater".to_string(),
        priority: waylode_lib::sysload::lease::Priority::Terminal,
        terminal_session: None,
        run_id: None,
        cwd: tmp.path().to_string_lossy().into_owned(),
        label: "cargo build".to_string(),
        enqueued_mono_ns: 1,
        granted_mono_ns: Some(2),
        tier_at_grant: None,
        verdict_unavailable_reason: None,
        overflow: false,
    };
    let grant = lease_dir
        .take(1, &lease_record)
        .unwrap()
        .expect("slot 1 must be free");
    let lease_out = run_wl(&[], &manifest_path);
    assert!(!lease_out.status.success(), "active build lease must defer");
    let lease_json: serde_json::Value =
        serde_json::from_slice(&lease_out.stdout).expect("valid deferred JSON");
    assert_eq!(lease_json["ok"], false);
    assert_eq!(lease_json["applied"], false);
    assert_eq!(lease_json["deferred_busy"], true);
    assert_eq!(lease_json["daemon_restarted"], false);
    assert!(
        lease_json["defer_reasons"]
            .as_array()
            .is_some_and(|reasons| reasons
                .iter()
                .any(|r| r.as_str().is_some_and(|s| s.contains("build lease")))),
        "expected build lease defer reason: {lease_json}"
    );
    assert_eq!(std::fs::read(bin_dir.join("wl")).unwrap(), old_wl);
    drop(grant);

    // 2. Active `workbench.sqlite` run defers the update and leaves binaries untouched.
    let wb_path = state_dir.join("workbench.sqlite");
    {
        let conn = rusqlite::Connection::open(&wb_path).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE work_runs (id TEXT PRIMARY KEY, state TEXT NOT NULL, expires_at INTEGER NOT NULL);
             INSERT INTO work_runs (id, state, expires_at) VALUES ('run-1', 'running', 0);",
        )
        .unwrap();
    }
    let wb_out = run_wl(&[], &manifest_path);
    assert!(!wb_out.status.success(), "active workbench run must defer");
    let wb_json: serde_json::Value =
        serde_json::from_slice(&wb_out.stdout).expect("valid deferred JSON");
    assert_eq!(wb_json["ok"], false);
    assert_eq!(wb_json["applied"], false);
    assert_eq!(wb_json["deferred_busy"], true);
    assert!(
        wb_json["defer_reasons"]
            .as_array()
            .is_some_and(|reasons| reasons
                .iter()
                .any(|r| r.as_str().is_some_and(|s| s.contains("agent run")))),
        "expected agent run defer reason: {wb_json}"
    );
    assert_eq!(std::fs::read(bin_dir.join("wl")).unwrap(), old_wl);

    // 3. `--force` MUST still fail closed on invalid signature.
    let mut bad_sig_manifest = manifest.clone();
    bad_sig_manifest.waylode.meta_sig = "invalid-signature".to_string();
    let bad_sig_path = tmp.path().join("bad-sig-manifest.json");
    std::fs::write(
        &bad_sig_path,
        serde_json::to_string_pretty(&bad_sig_manifest).unwrap(),
    )
    .unwrap();
    let bad_sig_out = run_wl(&["--force"], &bad_sig_path);
    assert!(
        !bad_sig_out.status.success(),
        "--force must never bypass signature verification"
    );
    let bad_sig_json: serde_json::Value =
        serde_json::from_slice(&bad_sig_out.stdout).expect("valid JSON");
    assert_eq!(bad_sig_json["ok"], false);
    assert_eq!(bad_sig_json["applied"], false);
    assert_eq!(bad_sig_json["deferred_busy"], false);
    assert_eq!(std::fs::read(bin_dir.join("wl")).unwrap(), old_wl);

    // 4. Enterprise policy `updates_disabled: true` still fails closed even with
    //    empty/forced workload snapshot.
    let staging_dir = tmp.path().join("policy-staging");
    let keyring = UpdaterKeyring::new(pubkey.clone(), None).unwrap();
    let platform_key = format!("linux-{}-headless-suite", std::env::consts::ARCH);
    let target = VerifiedUpdaterTarget {
        version: "9.9.3".to_string(),
        channel: ReleaseChannel::OssStable,
        platform: platform_key.clone(),
        url: manifest.platforms[&platform_key].url.clone(),
        signature: manifest.platforms[&platform_key].signature.clone(),
        sha256: sha256_hex(&archive),
        file_name: archive_name.to_string(),
        notes_url: manifest.waylode.notes_url.clone(),
        critical: false,
    };
    let entitlement = LabsEntitlementState::NotEntitled {
        reason: "oss".to_string(),
    };
    let staged = stage_verified_payload(
        &staging_dir,
        &target,
        &archive,
        &pubkey,
        &entitlement,
        false,
    )
    .unwrap();
    let disabled_policy = PolicyLoadOutcome::Loaded {
        policy: serde_json::from_value(serde_json::json!({ "updates_disabled": true })).unwrap(),
        path: tmp.path().join("policy.json"),
    };
    let policy_err = apply_staged_update_with_health_check(
        &staging_dir,
        &staged,
        InstallKind::LinuxHeadlessSuite,
        &bin_dir,
        "0.2.0",
        &keyring,
        &BusyWorkloadSnapshot::default(),
        &disabled_policy,
        |_| Ok(()),
    )
    .unwrap_err();
    assert!(
        matches!(policy_err, UpdaterError::UpdatesDisabledByPolicy(_)),
        "expected UpdatesDisabledByPolicy, got {policy_err:?}"
    );
    assert_eq!(std::fs::read(bin_dir.join("wl")).unwrap(), old_wl);

    // 5. `--yes --force` with valid signature proceeds past active workbench run.
    let forced_out = run_wl(&["--force"], &manifest_path);
    assert!(
        forced_out.status.success(),
        "--force with valid signature should succeed: stdout={} stderr={}",
        String::from_utf8_lossy(&forced_out.stdout),
        String::from_utf8_lossy(&forced_out.stderr)
    );
    let forced_json: serde_json::Value =
        serde_json::from_slice(&forced_out.stdout).expect("valid forced apply JSON");
    assert_eq!(forced_json["ok"], true);
    assert_eq!(forced_json["applied"], true);
    assert_eq!(forced_json["deferred_busy"], false);
    assert_eq!(forced_json["daemon_restarted"], false);
    assert_eq!(std::fs::read(bin_dir.join("wl")).unwrap(), new_wl);
}

#[cfg(all(unix, debug_assertions))]
#[test]
fn wl_update_apply_probes_live_daemon_git_mutations_and_fails_closed_on_probe_error() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    use std::io::{BufRead, BufReader};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;

    let wl_bin = env!("CARGO_BIN_EXE_wl");
    let tmp = tempfile::tempdir().unwrap();
    let waylode_home = tmp.path().join("home");
    std::fs::create_dir_all(waylode_home.join("state")).unwrap();
    std::fs::create_dir_all(waylode_home.join("config")).unwrap();
    std::fs::create_dir_all(waylode_home.join("runtime")).unwrap();

    let bin_dir = tmp.path().join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let old_wl = b"#!/bin/sh\necho wl 0.2.0\n";
    let old_wayloded = b"#!/bin/sh\necho wayloded 0.2.0\n";
    for (name, content) in [
        ("wl", old_wl.as_slice()),
        ("wayloded", old_wayloded.as_slice()),
    ] {
        let p = bin_dir.join(name);
        std::fs::write(&p, content).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let (sk, key_id, pubkey) = test_minisign_keypair();
    let archive_name = "waylode-headless-v9.9.4-x86_64-unknown-linux-gnu.tar.gz";
    let archive = build_tar_gz(&[
        ("waylode-headless-v9.9.4/wl", b"#!/bin/sh\necho wl 9.9.4\n"),
        (
            "waylode-headless-v9.9.4/wayloded",
            b"#!/bin/sh\necho wayloded 9.9.4\n",
        ),
    ]);
    let (manifest, _) = build_headless_manifest(
        std::env::consts::ARCH,
        &sk,
        &key_id,
        "9.9.4",
        archive_name,
        &archive,
    );
    let manifest_path = tmp.path().join("manifest.json");
    let archive_path = tmp.path().join(archive_name);
    std::fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();
    std::fs::write(&archive_path, &archive).unwrap();

    // Helper: spawn a one-shot mock daemon socket returning `reply_line`.
    let run_with_mock_daemon = |sock_name: &str, reply_line: String| {
        let sock_path = tmp.path().join(sock_name);
        let listener = UnixListener::bind(&sock_path).unwrap();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
            let _ = stream.write_all(reply_line.as_bytes());
            let _ = stream.write_all(b"\n");
            let _ = stream.flush();
        });

        let out = Command::new(wl_bin)
            .env(
                waylode_lib::logging::LOG_DIR_ENV,
                hermetic_env::hermetic::root().join("logs"),
            )
            .env("WAYLODE_HOME", &waylode_home)
            .env("WAYLODE_CONFIG_DIR", waylode_home.join("config"))
            .env("WAYLODE_STATE_DIR", waylode_home.join("state"))
            .env("WAYLODE_RUNTIME_DIR", waylode_home.join("runtime"))
            .env(waylode_lib::daemon::DAEMON_SOCKET_ENV, &sock_path)
            .args([
                "update",
                "apply",
                "--yes",
                "--json",
                "--manifest",
                manifest_path.to_str().unwrap(),
                "--payload",
                archive_path.to_str().unwrap(),
                "--pubkey",
                &pubkey,
                "--bin-dir",
                bin_dir.to_str().unwrap(),
            ])
            .output_locked()
            .unwrap();
        handle.join().unwrap();
        out
    };

    // 1. Live `wayloded` refuses over 2 active Git mutations -> deferred.
    let busy_reply = serde_json::json!({
        "protocol": waylode_lib::daemon::PROTOCOL_VERSION,
        "id": 1,
        "error": {
            "code": -32004,
            "kind": "deferred_busy",
            "message": "update deferred: 2 git mutation(s) in progress",
            "data": { "defer_reasons": ["2 git mutation(s) in progress"] }
        }
    })
    .to_string();
    let busy_out = run_with_mock_daemon("busy.sock", busy_reply);
    assert!(!busy_out.status.success());
    let busy_json: serde_json::Value =
        serde_json::from_slice(&busy_out.stdout).expect("valid busy JSON");
    assert_eq!(busy_json["ok"], false);
    assert_eq!(busy_json["deferred_busy"], true);
    assert!(
        busy_json["defer_reasons"]
            .as_array()
            .is_some_and(|reasons| reasons
                .iter()
                .any(|r| r.as_str().is_some_and(|s| s.contains("2 git mutation")))),
        "expected git mutation defer reason: {busy_json}"
    );
    assert_eq!(std::fs::read(bin_dir.join("wl")).unwrap(), old_wl);

    // 2. Socket accepts connections but the daemon is too old to answer -> fail closed.
    let err_reply = serde_json::json!({
        "protocol": waylode_lib::daemon::PROTOCOL_VERSION,
        "id": 1,
        "error": {
            "code": -32601,
            "kind": "method_not_found",
            "message": "unknown RPC method 'updater.apply_staged'"
        }
    })
    .to_string();
    let err_out = run_with_mock_daemon("unsupported.sock", err_reply);
    assert!(!err_out.status.success());
    let err_json: serde_json::Value =
        serde_json::from_slice(&err_out.stdout).expect("valid fail-closed JSON");
    assert_eq!(err_json["ok"], false);
    assert_eq!(err_json["applied"], false);
    assert_eq!(err_json["deferred_busy"], true);
    assert_eq!(std::fs::read(bin_dir.join("wl")).unwrap(), old_wl);
}

#[cfg(all(unix, debug_assertions))]
#[test]
fn wl_update_apply_drains_restarts_wayloded_preserves_ptyd_and_rolls_back_on_broken_daemon() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    use std::os::unix::fs::PermissionsExt;

    let wl_bin = env!("CARGO_BIN_EXE_wl");
    let wayloded_bin = env!("CARGO_BIN_EXE_wayloded");
    let tmp = tempfile::tempdir().unwrap();
    let waylode_home = tmp.path().join("home");
    std::fs::create_dir_all(waylode_home.join("state")).unwrap();
    std::fs::create_dir_all(waylode_home.join("config")).unwrap();
    std::fs::create_dir_all(waylode_home.join("runtime")).unwrap();

    let bin_dir = tmp.path().join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let old_wl = b"#!/bin/sh\necho wl 0.2.0\n";
    let old_wayloded = b"#!/bin/sh\necho wayloded 0.2.0\n";
    for (name, content) in [
        ("wl", old_wl.as_slice()),
        ("wayloded", old_wayloded.as_slice()),
    ] {
        let p = bin_dir.join(name);
        std::fs::write(&p, content).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let sock_path = tmp.path().join("wayloded.sock");
    let start_real_wayloded = |sock: &std::path::Path| {
        let child = Command::new(wayloded_bin)
            .env(
                waylode_lib::logging::LOG_DIR_ENV,
                hermetic_env::hermetic::root().join("logs"),
            )
            .env("WAYLODE_HOME", &waylode_home)
            .env("WAYLODE_CONFIG_DIR", waylode_home.join("config"))
            .env("WAYLODE_STATE_DIR", waylode_home.join("state"))
            .env("WAYLODE_RUNTIME_DIR", waylode_home.join("runtime"))
            .args(["--listen", "--socket", sock.to_str().unwrap()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn_locked()
            .expect("spawn real wayloded --listen");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while waylode_lib::daemon::call_daemon_rpc_with_timeout(
            "daemon.ping",
            serde_json::json!({}),
            Some(sock),
            std::time::Duration::from_millis(500),
        )
        .is_err()
        {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for real wayloded --listen"
            );
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        child
    };

    // Start a separate background process representing a live `waylode-ptyd`
    // host that must remain untouched and alive across the update.
    let mut ptyd_standin = Command::new("/bin/sh")
        .args(["-c", "sleep 30"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn_locked()
        .expect("spawn ptyd standin");

    let (sk, key_id, pubkey) = test_minisign_keypair();

    // 1. Broken upgraded `wayloded` (runs, but never listens) -> rolled back.
    let mut old_daemon_1 = start_real_wayloded(&sock_path);
    let broken_archive_name = "waylode-headless-v9.9.5-x86_64-unknown-linux-gnu.tar.gz";
    let broken_archive = build_tar_gz(&[
        ("waylode-headless-v9.9.5/wl", b"#!/bin/sh\necho wl 9.9.5\n"),
        (
            "waylode-headless-v9.9.5/wayloded",
            b"#!/bin/sh\n[ \"$1\" = --version ] && exit 0\nexit 1\n",
        ),
    ]);
    let (broken_manifest, _) = build_headless_manifest(
        std::env::consts::ARCH,
        &sk,
        &key_id,
        "9.9.5",
        broken_archive_name,
        &broken_archive,
    );
    let broken_manifest_path = tmp.path().join("broken-daemon-manifest.json");
    let broken_archive_path = tmp.path().join(broken_archive_name);
    std::fs::write(
        &broken_manifest_path,
        serde_json::to_string_pretty(&broken_manifest).unwrap(),
    )
    .unwrap();
    std::fs::write(&broken_archive_path, &broken_archive).unwrap();

    let rollback_out = Command::new(wl_bin)
        .env(
            waylode_lib::logging::LOG_DIR_ENV,
            hermetic_env::hermetic::root().join("logs"),
        )
        .env("WAYLODE_HOME", &waylode_home)
        .env("WAYLODE_CONFIG_DIR", waylode_home.join("config"))
        .env("WAYLODE_STATE_DIR", waylode_home.join("state"))
        .env("WAYLODE_RUNTIME_DIR", waylode_home.join("runtime"))
        .env(waylode_lib::daemon::DAEMON_SOCKET_ENV, &sock_path)
        .args([
            "update",
            "apply",
            "--yes",
            "--json",
            "--manifest",
            broken_manifest_path.to_str().unwrap(),
            "--payload",
            broken_archive_path.to_str().unwrap(),
            "--pubkey",
            &pubkey,
            "--bin-dir",
            bin_dir.to_str().unwrap(),
        ])
        .output_locked()
        .unwrap();
    let _ = old_daemon_1.wait();
    assert!(
        !rollback_out.status.success(),
        "broken upgraded wayloded must fail and roll back"
    );
    let rollback_json: serde_json::Value =
        serde_json::from_slice(&rollback_out.stdout).expect("valid rollback JSON");
    assert_eq!(rollback_json["ok"], false);
    assert_eq!(rollback_json["rolled_back"], true);
    assert_eq!(rollback_json["daemon_restarted"], false);
    assert_eq!(std::fs::read(bin_dir.join("wl")).unwrap(), old_wl);
    assert_eq!(
        std::fs::read(bin_dir.join("wayloded")).unwrap(),
        old_wayloded
    );

    // 2. Healthy upgraded `wayloded`: drains old real `wayloded`, launches upgraded
    //    `wayloded`, verifies `daemon.ping` reports target version "9.9.6", and
    //    leaves `ptyd_standin` running.
    let mut old_daemon_2 = start_real_wayloded(&sock_path);
    let upgraded_wayloded_script = r#"#!/usr/bin/env python3
import json, os, socket, sys

sock_path = None
args = sys.argv[1:]
if "--version" in args:
    print("wayloded 9.9.6")
    sys.exit(0)
for i, a in enumerate(args):
    if a == "--socket" and i + 1 < len(args):
        sock_path = args[i + 1]
if not sock_path:
    sys.exit(2)
if os.path.exists(sock_path):
    os.unlink(sock_path)
srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
srv.bind(sock_path)
os.chmod(sock_path, 0o600)
srv.listen(8)
running = True
while running:
    conn, _ = srv.accept()
    with conn:
        data = b""
        while b"\n" not in data:
            chunk = conn.recv(4096)
            if not chunk:
                break
            data += chunk
        if not data:
            continue
        req = json.loads(data.decode("utf-8").strip())
        method = req.get("method", "")
        rid = req.get("id", 1)
        if method == "daemon.ping":
            resp = {"protocol": "waylode-daemon/v1", "id": rid, "result": {"ok": True, "protocol": "waylode-daemon/v1", "version": "9.9.6", "uptime_ms": 1, "timestamp_ms": 1}}
        elif method in ("daemon.shutdown", "daemon.drain_and_shutdown"):
            resp = {"protocol": "waylode-daemon/v1", "id": rid, "result": {"ok": True, "shutting_down": True}}
            running = False
        else:
            resp = {"protocol": "waylode-daemon/v1", "id": rid, "error": {"code": -32601, "kind": "method_not_found", "message": method}}
        conn.sendall((json.dumps(resp) + "\n").encode("utf-8"))
srv.close()
if os.path.exists(sock_path):
    os.unlink(sock_path)
"#;
    let good_archive_name = "waylode-headless-v9.9.6-x86_64-unknown-linux-gnu.tar.gz";
    let good_archive = build_tar_gz(&[
        ("waylode-headless-v9.9.6/wl", b"#!/bin/sh\necho wl 9.9.6\n"),
        (
            "waylode-headless-v9.9.6/wayloded",
            upgraded_wayloded_script.as_bytes(),
        ),
    ]);
    let (good_manifest, _) = build_headless_manifest(
        std::env::consts::ARCH,
        &sk,
        &key_id,
        "9.9.6",
        good_archive_name,
        &good_archive,
    );
    let good_manifest_path = tmp.path().join("good-daemon-manifest.json");
    let good_archive_path = tmp.path().join(good_archive_name);
    std::fs::write(
        &good_manifest_path,
        serde_json::to_string_pretty(&good_manifest).unwrap(),
    )
    .unwrap();
    std::fs::write(&good_archive_path, &good_archive).unwrap();

    let ok_out = Command::new(wl_bin)
        .env(
            waylode_lib::logging::LOG_DIR_ENV,
            hermetic_env::hermetic::root().join("logs"),
        )
        .env("WAYLODE_HOME", &waylode_home)
        .env("WAYLODE_CONFIG_DIR", waylode_home.join("config"))
        .env("WAYLODE_STATE_DIR", waylode_home.join("state"))
        .env("WAYLODE_RUNTIME_DIR", waylode_home.join("runtime"))
        .env(waylode_lib::daemon::DAEMON_SOCKET_ENV, &sock_path)
        .args([
            "update",
            "apply",
            "--yes",
            "--json",
            "--manifest",
            good_manifest_path.to_str().unwrap(),
            "--payload",
            good_archive_path.to_str().unwrap(),
            "--pubkey",
            &pubkey,
            "--bin-dir",
            bin_dir.to_str().unwrap(),
        ])
        .output_locked()
        .unwrap();
    // It restarted in place: the same process now runs the new binary.
    assert!(
        old_daemon_2.try_wait().unwrap().is_none(),
        "wayloded must restart in place"
    );
    assert!(
        ok_out.status.success(),
        "healthy daemon restart apply must succeed: stdout={} stderr={}",
        String::from_utf8_lossy(&ok_out.stdout),
        String::from_utf8_lossy(&ok_out.stderr)
    );
    let ok_json: serde_json::Value =
        serde_json::from_slice(&ok_out.stdout).expect("valid apply JSON");
    assert_eq!(ok_json["ok"], true);
    assert_eq!(ok_json["applied"], true);
    assert_eq!(ok_json["rolled_back"], false);
    assert_eq!(ok_json["daemon_restarted"], true);

    // Confirm upgraded daemon answers `daemon.ping` with target version "9.9.6".
    let ping_val = waylode_lib::daemon::call_daemon_rpc_with_timeout(
        "daemon.ping",
        serde_json::json!({}),
        Some(&sock_path),
        std::time::Duration::from_secs(3),
    )
    .expect("upgraded daemon must answer daemon.ping");
    assert_eq!(ping_val["version"], "9.9.6");

    // Confirm `waylode-ptyd` stand-in stayed alive throughout the entire update.
    assert!(
        ptyd_standin.try_wait().unwrap().is_none(),
        "waylode-ptyd must remain alive across wayloded update"
    );

    assert_eq!(ok_json["daemon_version"], "9.9.6");
    assert_eq!(ok_json["delegated_to_daemon"], true);

    // Clean up test processes.
    let _ = waylode_lib::daemon::call_daemon_rpc_with_timeout(
        "daemon.shutdown",
        serde_json::json!({}),
        Some(&sock_path),
        std::time::Duration::from_secs(2),
    );
    assert!(
        old_daemon_2.wait().unwrap().success(),
        "the upgraded wayloded must exit cleanly when asked"
    );
    let _ = ptyd_standin.kill();
    let _ = ptyd_standin.wait();
}
