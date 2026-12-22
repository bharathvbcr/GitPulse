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
    detect_linux_install_method_with, extract_suite_tar_gz_safe, load_swap_journal,
    parse_and_validate_suite_lockfile, rollback_last_swap, stage_verified_payload,
    updater_target_for, BusyWorkloadSnapshot, ChannelManifest, InstallKind, LabsEntitlementState,
    PlatformTarget, ReleaseChannel, RolloutConfig, SignedPlatformHash, SignedUpdateMeta,
    UpdaterError, UpdaterKeyring, VerifiedUpdaterTarget, WaylodeManifestBlock,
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
    let meta = SignedUpdateMeta {
        schema: 1,
        version: version.to_string(),
        channels: vec!["oss-stable".to_string()],
        min_supported: None,
        critical: false,
        notes_sha256: sha256_hex(notes.as_bytes()),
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

    let base_url = "https://github.com/bharathvbcr/GitPulse";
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
            "https://github.com/bharathvbcr/GitPulse/releases/download/v1.0.0/{archive_name}"
        ),
        signature: sig,
        sha256: sha256_hex(&archive_bytes),
        file_name: archive_name.to_string(),
        notes_url: "https://github.com/bharathvbcr/GitPulse/releases/tag/v1.0.0".to_string(),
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
                "https://github.com/bharathvbcr/GitPulse/releases/download/v1.0.0/{archive_name}"
            ),
            signature: sig,
            sha256: sha256_hex(&archive_bytes),
            file_name: archive_name.to_string(),
            notes_url: "https://github.com/bharathvbcr/GitPulse/releases/tag/v1.0.0".to_string(),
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
