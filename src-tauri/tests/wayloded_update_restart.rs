// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! End-to-end integration tests for delegating headless suite updates and
//! self-restart to `wayloded`, plus offline `wl update apply` workload probing.

#![cfg(all(unix, debug_assertions))]

#[path = "../src/test_support/env.rs"]
mod hermetic_env;

use base64::Engine;
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};
use waylode_lib::daemon::{
    call_daemon_rpc_structured, serve_unix_socket_with_lifecycle, DaemonConfig, DaemonLifecycle,
    DaemonLifecyclePhase, DaemonRpcError, DaemonServeOutcome, DaemonWorkloadStatusResult,
    PingResult, UpdaterApplyStagedParams, DAEMON_SOCKET_ENV,
};
use waylode_lib::procguard::LockedSpawn;
use waylode_lib::updates::{
    stage_and_extract_verified_suite_archive, stage_verified_payload, ChannelManifest,
    LabsEntitlementState, PlatformTarget, ReleaseChannel, RolloutConfig, SignedPlatformHash,
    SignedUpdateMeta, StagedUpdate, SuiteLockAsset, VerifiedUpdaterTarget, WaylodeManifestBlock,
};

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn test_minisign_keypair() -> (SigningKey, [u8; 8], String) {
    let signing = SigningKey::from_bytes(&[0x5Au8; 32]);
    let key_id: [u8; 8] = *b"DAEMNTST";
    let mut raw_pub = Vec::with_capacity(42);
    raw_pub.extend_from_slice(b"Ed");
    raw_pub.extend_from_slice(&key_id);
    raw_pub.extend_from_slice(signing.verifying_key().as_bytes());
    let pub_body = base64::engine::general_purpose::STANDARD.encode(&raw_pub);
    let pub_text = format!("untrusted comment: minisign public key: daemon-test\n{pub_body}\n");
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
        "untrusted comment: signature from daemon test\n{sig_body_b64}\ntrusted comment: {trusted}\n{global_b64}\n"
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

fn build_headless_manifest(
    arch: &str,
    signing: &SigningKey,
    key_id: &[u8; 8],
    version: &str,
    archive_name: &str,
    archive_bytes: &[u8],
) -> (ChannelManifest, String) {
    let platform_key = format!("linux-{arch}-headless-suite");
    let base_url = "https://github.com/bharathvbcr/WayLode";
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

fn wait_for_socket(sock: &Path, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(val) =
            call_daemon_rpc_structured("daemon.ping", serde_json::json!({}), Some(sock))
        {
            if serde_json::from_value::<PingResult>(val)
                .map(|p| p.ok)
                .unwrap_or(false)
            {
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    panic!("daemon socket '{}' did not become ready", sock.display());
}

fn stage_test_archive(
    staging_dir: &Path,
    version: &str,
    archive_name: &str,
    archive_bytes: &[u8],
    signing: &SigningKey,
    key_id: &[u8; 8],
    pubkey: &str,
) -> StagedUpdate {
    let (_, sig) = build_headless_manifest(
        std::env::consts::ARCH,
        signing,
        key_id,
        version,
        archive_name,
        archive_bytes,
    );
    let target = VerifiedUpdaterTarget {
        version: version.to_string(),
        channel: ReleaseChannel::OssStable,
        platform: format!("linux-{}-headless-suite", std::env::consts::ARCH),
        url: format!(
            "https://github.com/bharathvbcr/WayLode/releases/download/v{version}/{archive_name}"
        ),
        signature: sig,
        sha256: sha256_hex(archive_bytes),
        file_name: archive_name.to_string(),
        notes_url: format!("https://github.com/bharathvbcr/WayLode/releases/tag/v{version}"),
        critical: false,
    };
    let entitlement = LabsEntitlementState::NotEntitled {
        reason: "oss".to_string(),
    };
    stage_verified_payload(
        staging_dir,
        &target,
        archive_bytes,
        pubkey,
        &entitlement,
        false,
    )
    .expect("stage verified archive")
}

struct ChildGuard(Option<Child>);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut c) = self.0.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

#[test]
fn wayloded_serializes_apply_against_concurrent_rpcs_and_active_git_mutations() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let config_dir = home.join("config");
    let staging_dir = config_dir.join("updater-staging");
    let bin_dir = tmp.path().join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::write(bin_dir.join("wl"), b"#!/bin/sh\necho wl 0.2.0\n").unwrap();
    std::fs::set_permissions(bin_dir.join("wl"), std::fs::Permissions::from_mode(0o755)).unwrap();

    // Hold env lock while pointing WAYLODE_HOME at our isolated temp dir.
    let _env = hermetic_env::bind_env_owned(hermetic_env::env_serial())
        .set("WAYLODE_HOME", home.to_str().unwrap());

    let (sk, key_id, pubkey) = test_minisign_keypair();
    let archive_name = "waylode-headless-v9.9.3-x86_64-unknown-linux-gnu.tar.gz";
    let archive_bytes = build_tar_gz(&[
        ("bin/wl", b"#!/bin/sh\necho wl 9.9.3\n"),
        ("bin/wayloded", b"#!/bin/sh\necho wayloded 9.9.3\n"),
    ]);
    let staged = stage_test_archive(
        &staging_dir,
        "9.9.3",
        archive_name,
        &archive_bytes,
        &sk,
        &key_id,
        &pubkey,
    );

    let sock = tmp.path().join("wayloded.sock");
    let lifecycle = Arc::new(DaemonLifecycle::new());
    let sock_srv = sock.clone();
    let lc_srv = Arc::clone(&lifecycle);
    let server_handle = std::thread::spawn(move || {
        serve_unix_socket_with_lifecycle(&sock_srv, DaemonConfig::default(), lc_srv)
    });
    wait_for_socket(&sock, Duration::from_secs(5));

    // 1. Hold an active RPC guard so `updater.apply_staged` enters Draining,
    //    blocks new non-status RPCs, then defers after drain_timeout_ms and
    //    returns to Running.
    let active_rpc = lifecycle
        .try_enter_rpc("workspace.worktrees")
        .unwrap()
        .expect("active RPC guard");
    let sock_client = sock.clone();
    let apply_params = UpdaterApplyStagedParams {
        staged: staged.clone(),
        install_target: bin_dir.to_string_lossy().into_owned(),
        force: false,
        pubkey_override: Some(pubkey.clone()),
        drain_timeout_ms: Some(250),
    };
    let apply_thread = std::thread::spawn(move || {
        call_daemon_rpc_structured(
            "updater.apply_staged",
            serde_json::to_value(&apply_params).unwrap(),
            Some(&sock_client),
        )
    });

    // Wait until lifecycle enters Draining.
    let drain_deadline = Instant::now() + Duration::from_secs(2);
    while lifecycle.phase() != DaemonLifecyclePhase::Draining && Instant::now() < drain_deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(lifecycle.phase(), DaemonLifecyclePhase::Draining);

    // A concurrent mutating/work RPC must be refused while draining.
    let concurrent_err =
        call_daemon_rpc_structured("workspace.worktrees", serde_json::json!({}), Some(&sock))
            .expect_err("non-status RPC must be refused while draining");
    match concurrent_err {
        DaemonRpcError::Rpc(err) => assert_eq!(err.kind, "daemon_draining"),
        other => panic!("expected daemon_draining RPC error, got {other:?}"),
    }

    // Wait for `updater.apply_staged` to defer because active_rpc did not finish.
    let apply_res = apply_thread.join().unwrap();
    match apply_res {
        Err(DaemonRpcError::Rpc(err)) => {
            assert_eq!(err.kind, "deferred_busy");
            let reasons = err.data.unwrap()["defer_reasons"].clone();
            assert!(
                reasons.to_string().contains("active daemon RPC"),
                "expected active daemon RPC defer reason, got {reasons}"
            );
        }
        other => panic!("expected deferred_busy while RPC active, got {other:?}"),
    }
    drop(active_rpc);
    assert_eq!(lifecycle.phase(), DaemonLifecyclePhase::Running);

    // 2. Hold an in-process ACTIVE_GIT_MUTATIONS guard; daemon.workload_status
    //    must report it and updater.apply_staged must defer with deferred_busy.
    let repo_dir = tmp.path().join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    let git_lock = waylode_lib::engine::git_writer::repo_mutation_lock(&repo_dir);
    let git_guard = git_lock
        .lock()
        .expect("acquire in-process git mutation lock");

    let status_val =
        call_daemon_rpc_structured("daemon.workload_status", serde_json::json!({}), Some(&sock))
            .expect("daemon.workload_status");
    let status: DaemonWorkloadStatusResult = serde_json::from_value(status_val).unwrap();
    assert_eq!(status.phase, DaemonLifecyclePhase::Running);
    assert!(status.workload.active_git_mutations >= 1);
    assert!(!status.ready_for_update);

    let busy_params = UpdaterApplyStagedParams {
        staged: staged.clone(),
        install_target: bin_dir.to_string_lossy().into_owned(),
        force: false,
        pubkey_override: Some(pubkey.clone()),
        drain_timeout_ms: Some(500),
    };
    let busy_err = call_daemon_rpc_structured(
        "updater.apply_staged",
        serde_json::to_value(&busy_params).unwrap(),
        Some(&sock),
    )
    .expect_err("active git mutation must defer update");
    match busy_err {
        DaemonRpcError::Rpc(err) => {
            assert_eq!(err.kind, "deferred_busy");
            assert!(
                err.message.contains("git mutation"),
                "expected git mutation defer message, got {}",
                err.message
            );
        }
        other => panic!("expected deferred_busy for git mutation, got {other:?}"),
    }
    drop(git_guard);

    // 3. Now idle -> updater.apply_staged succeeds and returns DaemonServeOutcome::Restart.
    let ok_params = UpdaterApplyStagedParams {
        staged,
        install_target: bin_dir.to_string_lossy().into_owned(),
        force: false,
        pubkey_override: Some(pubkey),
        drain_timeout_ms: Some(500),
    };
    let ok_val = call_daemon_rpc_structured(
        "updater.apply_staged",
        serde_json::to_value(&ok_params).unwrap(),
        Some(&sock),
    )
    .expect("idle apply_staged must succeed");
    assert_eq!(ok_val["restarting"], true);
    assert_eq!(ok_val["outcome"]["version"], "9.9.3");

    let serve_outcome = server_handle.join().unwrap().expect("server exits cleanly");
    match serve_outcome {
        DaemonServeOutcome::Restart(pending) => {
            assert_eq!(pending.target_version, "9.9.3");
            assert_eq!(pending.binary_path, bin_dir.join("wayloded"));
        }
        other => panic!("expected DaemonServeOutcome::Restart, got {other:?}"),
    }
}

#[test]
fn wayloded_listen_swaps_binaries_self_execs_and_preserves_ptyd() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let wl_bin = env!("CARGO_BIN_EXE_wl");
    let wayloded_bin = env!("CARGO_BIN_EXE_wayloded");

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let bin_dir = tmp.path().join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::write(bin_dir.join("wl"), b"#!/bin/sh\necho wl 0.2.0\n").unwrap();
    std::fs::set_permissions(bin_dir.join("wl"), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        bin_dir.join("wayloded"),
        b"#!/bin/sh\necho wayloded 0.2.0\n",
    )
    .unwrap();
    std::fs::set_permissions(
        bin_dir.join("wayloded"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();

    // Start a live companion process standing in for `waylode-ptyd` to prove
    // `wayloded` self-restart never terminates it.
    let ptyd_child = Command::new("/bin/sleep")
        .arg("60")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn_locked()
        .expect("spawn dummy ptyd process");
    let ptyd_pid = ptyd_child.id();
    let _ptyd_guard = ChildGuard(Some(ptyd_child));

    let sock = tmp.path().join("wayloded.sock");
    let daemon_child = Command::new(wayloded_bin)
        .env("WAYLODE_HOME", &home)
        .env(
            waylode_lib::logging::LOG_DIR_ENV,
            hermetic_env::hermetic::root().join("logs"),
        )
        .env("WAYLODE_CRED_BROKER_TOKEN_FORGE_TOKEN", "forge-role-token")
        .args(["--listen", "--socket", sock.to_str().unwrap()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn_locked()
        .expect("spawn wayloded --listen");
    let _daemon_guard = ChildGuard(Some(daemon_child));

    wait_for_socket(&sock, Duration::from_secs(10));

    // Build a signed v9.9.5 suite archive whose swapped `wayloded` executable
    // handles `--version` and `--listen --socket <PATH>` (answering daemon.ping
    // with version "9.9.5").
    let new_wayloded_script = r#"#!/usr/bin/env python3
import json, os, socket, sys, time

args = sys.argv[1:]
if "--version" in args:
    print("wayloded 9.9.5")
    sys.exit(0)

sock_path = None
for i, a in enumerate(args):
    if a == "--socket" and i + 1 < len(args):
        sock_path = args[i + 1]
if not sock_path:
    sys.exit(2)

with open(sock_path + ".role-token", "w") as f:
    f.write(os.environ.get("WAYLODE_CRED_BROKER_TOKEN_FORGE_TOKEN", "missing"))
if os.path.exists(sock_path):
    os.unlink(sock_path)
srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
srv.bind(sock_path)
os.chmod(sock_path, 0o600)
srv.listen(8)

while True:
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
        method = req.get("method")
        req_id = req.get("id", 1)
        if method == "daemon.ping":
            resp = {
                "protocol": "waylode-daemon/v1",
                "id": req_id,
                "result": {
                    "ok": True,
                    "protocol": "waylode-daemon/v1",
                    "version": "9.9.5",
                    "uptime_ms": 1,
                    "timestamp_ms": int(time.time() * 1000),
                },
            }
            conn.sendall((json.dumps(resp) + "\n").encode("utf-8"))
        elif method == "daemon.shutdown":
            resp = {
                "protocol": "waylode-daemon/v1",
                "id": req_id,
                "result": {"ok": True, "shutting_down": True},
            }
            conn.sendall((json.dumps(resp) + "\n").encode("utf-8"))
            break
srv.close()
if os.path.exists(sock_path):
    os.unlink(sock_path)
"#;

    let (sk, key_id, pubkey) = test_minisign_keypair();
    let archive_name = "waylode-headless-v9.9.5-x86_64-unknown-linux-gnu.tar.gz";
    let archive_bytes = build_tar_gz(&[
        ("waylode-headless-v9.9.5/wl", b"#!/bin/sh\necho wl 9.9.5\n"),
        (
            "waylode-headless-v9.9.5/wayloded",
            new_wayloded_script.as_bytes(),
        ),
    ]);
    let (manifest, _) = build_headless_manifest(
        std::env::consts::ARCH,
        &sk,
        &key_id,
        "9.9.5",
        archive_name,
        &archive_bytes,
    );
    let manifest_path = tmp.path().join("manifest.json");
    let archive_path = tmp.path().join(archive_name);
    std::fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();
    std::fs::write(&archive_path, &archive_bytes).unwrap();

    let out = Command::new(wl_bin)
        .env("WAYLODE_HOME", &home)
        .env(DAEMON_SOCKET_ENV, &sock)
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
        out.status.success(),
        "delegated wl update apply must succeed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("valid apply JSON");
    assert_eq!(report["ok"], true);
    assert_eq!(report["applied"], true);
    assert_eq!(report["delegated_to_daemon"], true);
    assert_eq!(report["daemon_version"], "9.9.5");

    // Verify daemon.ping answers with the new version.
    let ping_val = call_daemon_rpc_structured("daemon.ping", serde_json::json!({}), Some(&sock))
        .expect("restarted daemon must answer daemon.ping");
    let ping: PingResult = serde_json::from_value(ping_val).unwrap();
    assert!(ping.ok);
    assert_eq!(ping.version, "9.9.5");

    // The old daemon scrubbed its broker role token; the new one got it back.
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("wayloded.sock.role-token")).unwrap(),
        "forge-role-token"
    );

    // Verify companion `waylode-ptyd` process stayed alive across self-restart.
    let alive = unsafe { libc::kill(ptyd_pid as libc::pid_t, 0) } == 0;
    assert!(
        alive,
        "waylode-ptyd process must stay alive across wayloded self-restart"
    );

    let _ = call_daemon_rpc_structured("daemon.shutdown", serde_json::json!({}), Some(&sock));
}

#[test]
fn wayloded_apply_staged_fails_closed_on_tampered_paths_symlinks_and_rolls_back() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let config_dir = home.join("config");
    let staging_dir = config_dir.join("updater-staging");
    let bin_dir = tmp.path().join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let old_wl = b"#!/bin/sh\necho wl 0.2.0\n";
    std::fs::write(bin_dir.join("wl"), old_wl).unwrap();
    std::fs::set_permissions(bin_dir.join("wl"), std::fs::Permissions::from_mode(0o755)).unwrap();

    let _env = hermetic_env::bind_env_owned(hermetic_env::env_serial())
        .set("WAYLODE_HOME", home.to_str().unwrap());

    let (sk, key_id, pubkey) = test_minisign_keypair();
    let archive_name = "waylode-headless-v9.9.6-x86_64-unknown-linux-gnu.tar.gz";
    let archive_bytes = build_tar_gz(&[("bin/wl", b"#!/bin/sh\necho wl 9.9.6\n")]);
    let staged = stage_test_archive(
        &staging_dir,
        "9.9.6",
        archive_name,
        &archive_bytes,
        &sk,
        &key_id,
        &pubkey,
    );

    let sock = tmp.path().join("wayloded.sock");
    let lifecycle = Arc::new(DaemonLifecycle::new());
    let sock_srv = sock.clone();
    let lc_srv = Arc::clone(&lifecycle);
    let server_handle = std::thread::spawn(move || {
        serve_unix_socket_with_lifecycle(&sock_srv, DaemonConfig::default(), lc_srv)
    });
    wait_for_socket(&sock, Duration::from_secs(5));

    // 1. Staged path outside default_staging_dir() -> refused fail-closed.
    let outside_file = tmp.path().join("outside.tar.gz");
    std::fs::write(&outside_file, &archive_bytes).unwrap();
    let mut outside_staged = staged.clone();
    outside_staged.staged_path = outside_file.clone();
    let err = call_daemon_rpc_structured(
        "updater.apply_staged",
        serde_json::to_value(UpdaterApplyStagedParams {
            staged: outside_staged,
            install_target: bin_dir.to_string_lossy().into_owned(),
            force: false,
            pubkey_override: Some(pubkey.clone()),
            drain_timeout_ms: Some(500),
        })
        .unwrap(),
        Some(&sock),
    )
    .expect_err("path outside staging_dir must be refused");
    assert!(matches!(err, DaemonRpcError::Rpc(ref e) if e.kind == "path_traversal_refused"));

    // 2. Traversal segment (`..`) -> refused fail-closed.
    let mut traversal_staged = staged.clone();
    traversal_staged.staged_path = PathBuf::from(format!(
        "{}/../outside.tar.gz",
        staging_dir.to_string_lossy()
    ));
    let err = call_daemon_rpc_structured(
        "updater.apply_staged",
        serde_json::to_value(UpdaterApplyStagedParams {
            staged: traversal_staged,
            install_target: bin_dir.to_string_lossy().into_owned(),
            force: false,
            pubkey_override: Some(pubkey.clone()),
            drain_timeout_ms: Some(500),
        })
        .unwrap(),
        Some(&sock),
    )
    .expect_err("traversal staged path must be refused");
    assert!(matches!(err, DaemonRpcError::Rpc(ref e) if e.kind == "path_traversal_refused"));

    // 3. Symlink inside staging_dir -> refused fail-closed.
    let symlink_staged_path = staging_dir.join("evil-link.tar.gz");
    std::os::unix::fs::symlink(&outside_file, &symlink_staged_path).unwrap();
    let mut symlink_staged = staged.clone();
    symlink_staged.staged_path = symlink_staged_path;
    let err = call_daemon_rpc_structured(
        "updater.apply_staged",
        serde_json::to_value(UpdaterApplyStagedParams {
            staged: symlink_staged,
            install_target: bin_dir.to_string_lossy().into_owned(),
            force: false,
            pubkey_override: Some(pubkey.clone()),
            drain_timeout_ms: Some(500),
        })
        .unwrap(),
        Some(&sock),
    )
    .expect_err("symlink staged path must be refused");
    assert!(matches!(err, DaemonRpcError::Rpc(ref e) if e.kind == "path_traversal_refused"));

    // 4. Symlink install_target -> refused fail-closed.
    let symlink_bin = tmp.path().join("bin-link");
    std::os::unix::fs::symlink(&bin_dir, &symlink_bin).unwrap();
    let err = call_daemon_rpc_structured(
        "updater.apply_staged",
        serde_json::to_value(UpdaterApplyStagedParams {
            staged: staged.clone(),
            install_target: symlink_bin.to_string_lossy().into_owned(),
            force: false,
            pubkey_override: Some(pubkey.clone()),
            drain_timeout_ms: Some(500),
        })
        .unwrap(),
        Some(&sock),
    )
    .expect_err("symlink install_target must be refused");
    assert!(matches!(err, DaemonRpcError::Rpc(ref e) if e.kind == "path_traversal_refused"));

    // 5. Failing post-swap health check -> rolls back cleanly and returns daemon to Running.
    let broken_name = "waylode-headless-v9.9.7-x86_64-unknown-linux-gnu.tar.gz";
    let broken_bytes = build_tar_gz(&[("bin/wl", b"#!/bin/sh\nexit 1\n")]);
    let broken_staged = stage_test_archive(
        &staging_dir,
        "9.9.7",
        broken_name,
        &broken_bytes,
        &sk,
        &key_id,
        &pubkey,
    );
    let err = call_daemon_rpc_structured(
        "updater.apply_staged",
        serde_json::to_value(UpdaterApplyStagedParams {
            staged: broken_staged,
            install_target: bin_dir.to_string_lossy().into_owned(),
            force: false,
            pubkey_override: Some(pubkey),
            drain_timeout_ms: Some(500),
        })
        .unwrap(),
        Some(&sock),
    )
    .expect_err("failing health check must roll back");
    match err {
        DaemonRpcError::Rpc(e) => {
            assert_eq!(e.kind, "swap_rolled_back");
            assert_eq!(e.data.unwrap()["rollback_succeeded"], true);
        }
        other => panic!("expected swap_rolled_back, got {other:?}"),
    }
    assert_eq!(std::fs::read(bin_dir.join("wl")).unwrap(), old_wl);
    assert_eq!(lifecycle.phase(), DaemonLifecyclePhase::Running);

    let _ = call_daemon_rpc_structured("daemon.shutdown", serde_json::json!({}), Some(&sock));
    assert_eq!(
        server_handle.join().unwrap().unwrap(),
        DaemonServeOutcome::Shutdown
    );
}

/// The daemon believes nothing a caller says about its staged update: not that
/// files which only agree with each other are authentic, nor that a downgrade is
/// wanted.
#[test]
fn wayloded_apply_staged_refuses_unsigned_bytes_and_downgrades_the_caller_vouches_for() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let staging_dir = home.join("config").join("updater-staging");
    let bin_dir = tmp.path().join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let old_wl = b"#!/bin/sh\necho wl old\n";
    std::fs::write(bin_dir.join("wl"), old_wl).unwrap();

    let _env = hermetic_env::bind_env_owned(hermetic_env::env_serial())
        .set("WAYLODE_HOME", home.to_str().unwrap());

    let (sk, key_id, pubkey) = test_minisign_keypair();
    let sock = tmp.path().join("wayloded.sock");
    let sock_srv = sock.clone();
    let server_handle = std::thread::spawn(move || {
        serve_unix_socket_with_lifecycle(
            &sock_srv,
            DaemonConfig::default(),
            Arc::new(DaemonLifecycle::new()),
        )
    });
    wait_for_socket(&sock, Duration::from_secs(5));
    let refusal = |staged: StagedUpdate| {
        let err = call_daemon_rpc_structured(
            "updater.apply_staged",
            serde_json::to_value(UpdaterApplyStagedParams {
                staged,
                install_target: bin_dir.to_string_lossy().into_owned(),
                force: true,
                pubkey_override: Some(pubkey.clone()),
                drain_timeout_ms: Some(500),
            })
            .unwrap(),
            Some(&sock),
        )
        .expect_err("the daemon must refuse it");
        assert_eq!(std::fs::read(bin_dir.join("wl")).unwrap(), old_wl);
        match err {
            DaemonRpcError::Rpc(e) => e.message,
            other => panic!("expected an RPC error, got {other:?}"),
        }
    };

    // An archive, its digest manifest and the extracted folder, all consistent,
    // and no signature of any kind.
    let archive_name = "waylode-suite-9.9.9-x86_64-unknown-linux-musl.tar.gz";
    let archive_bytes = build_tar_gz(&[("bin/wl", b"#!/bin/sh\necho wl 9.9.9\n")]);
    let asset = SuiteLockAsset {
        name: archive_name.to_string(),
        url: String::new(),
        sha256: sha256_hex(&archive_bytes),
        format: "tar.gz".to_string(),
        binaries: vec!["wl".to_string()],
    };
    let extracted =
        stage_and_extract_verified_suite_archive(&staging_dir, &asset, &archive_bytes).unwrap();
    let message = refusal(StagedUpdate {
        version: "9.9.9".to_string(),
        channel: ReleaseChannel::OssStable,
        platform: "linux-x86_64-musl".to_string(),
        file_name: asset.name,
        sha256: asset.sha256,
        signature: String::new(),
        staged_path: extracted,
        size_bytes: 0,
        staged_at_unix: 0,
        is_downgrade: true,
    });
    assert!(message.contains("unsigned"), "{message}");

    // An old release, properly signed.
    let old_name = "waylode-headless-v0.0.1-x86_64-unknown-linux-gnu.tar.gz";
    let old_bytes = build_tar_gz(&[("bin/wl", b"#!/bin/sh\necho wl 0.0.1\n")]);
    let mut old = stage_test_archive(
        &staging_dir,
        "0.0.1",
        old_name,
        &old_bytes,
        &sk,
        &key_id,
        &pubkey,
    );
    old.is_downgrade = true;
    let message = refusal(old);
    assert!(message.contains("downgrade"), "{message}");

    let _ = call_daemon_rpc_structured("daemon.shutdown", serde_json::json!({}), Some(&sock));
    assert_eq!(
        server_handle.join().unwrap().unwrap(),
        DaemonServeOutcome::Shutdown
    );
}

#[test]
fn offline_wl_update_apply_probes_disk_leases_and_workbench_sqlite() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let wl_bin = env!("CARGO_BIN_EXE_wl");
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let config_dir = home.join("config");
    let state_dir = home.join("state");
    let bin_dir = tmp.path().join("bin");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::create_dir_all(&state_dir).unwrap();
    std::fs::create_dir_all(&bin_dir).unwrap();
    let old_wl = b"#!/bin/sh\necho wl 0.2.0\n";
    let new_wl = b"#!/bin/sh\necho wl 9.9.8\n";
    std::fs::write(bin_dir.join("wl"), old_wl).unwrap();
    std::fs::set_permissions(bin_dir.join("wl"), std::fs::Permissions::from_mode(0o755)).unwrap();

    let (sk, key_id, pubkey) = test_minisign_keypair();
    let archive_name = "waylode-headless-v9.9.8-x86_64-unknown-linux-gnu.tar.gz";
    let archive_bytes = build_tar_gz(&[("bin/wl", new_wl.as_slice())]);
    let (manifest, _) = build_headless_manifest(
        std::env::consts::ARCH,
        &sk,
        &key_id,
        "9.9.8",
        archive_name,
        &archive_bytes,
    );
    let manifest_path = tmp.path().join("manifest.json");
    let archive_path = tmp.path().join(archive_name);
    std::fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();
    std::fs::write(&archive_path, &archive_bytes).unwrap();

    // Nonexistent daemon socket -> triggers offline fallback path.
    let missing_sock = tmp.path().join("no-such-wayloded.sock");

    // 1. Seed an active build lease on disk -> offline `wl update apply` must defer.
    let lease_dir = waylode_lib::sysload::lease::Dir::open(
        &waylode_lib::sysload::lease::lease_dir(&config_dir),
    )
    .expect("open lease dir");
    let lease_record = waylode_lib::sysload::lease::LeaseRecord {
        pid: std::process::id() as i32,
        start_us: 1,
        session_key: "terminal:test-build".to_string(),
        priority: waylode_lib::sysload::lease::Priority::Terminal,
        terminal_session: Some("test-build".to_string()),
        run_id: None,
        cwd: tmp.path().to_string_lossy().into_owned(),
        label: "cargo build".to_string(),
        enqueued_mono_ns: 1,
        granted_mono_ns: Some(1),
        tier_at_grant: None,
        verdict_unavailable_reason: None,
        overflow: false,
    };
    let lease = lease_dir
        .take(1, &lease_record)
        .expect("acquire build lease")
        .expect("lease slot available");

    let run_wl = |extra_args: &[&str]| {
        let mut args = vec![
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
        ];
        args.extend_from_slice(extra_args);
        Command::new(wl_bin)
            .env("WAYLODE_HOME", &home)
            .env(DAEMON_SOCKET_ENV, &missing_sock)
            .env(
                waylode_lib::logging::LOG_DIR_ENV,
                hermetic_env::hermetic::root().join("logs"),
            )
            .args(&args)
            .output_locked()
            .unwrap()
    };

    let deferred_lease = run_wl(&[]);
    assert!(
        !deferred_lease.status.success(),
        "must defer while build lease is held"
    );
    let j: serde_json::Value = serde_json::from_slice(&deferred_lease.stdout).unwrap();
    assert_eq!(j["ok"], false);
    assert_eq!(j["delegated_to_daemon"], false);
    assert!(
        j["defer_reasons"]
            .to_string()
            .contains("active build lease"),
        "expected build lease defer reason, got {j}"
    );
    assert_eq!(std::fs::read(bin_dir.join("wl")).unwrap(), old_wl);
    drop(lease);

    // 2. Seed an active agent run in workbench.sqlite -> offline `wl update apply` must defer.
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

    let deferred_agent = run_wl(&[]);
    assert!(
        !deferred_agent.status.success(),
        "must defer while workbench.sqlite has active run"
    );
    let j: serde_json::Value = serde_json::from_slice(&deferred_agent.stdout).unwrap();
    assert_eq!(j["ok"], false);
    assert_eq!(j["delegated_to_daemon"], false);
    assert!(
        j["defer_reasons"].to_string().contains("active agent run"),
        "expected active agent run defer reason, got {j}"
    );
    assert_eq!(std::fs::read(bin_dir.join("wl")).unwrap(), old_wl);

    // 3. `--force` overrides busy deferral even while workbench.sqlite has an active run.
    let forced_ok = run_wl(&["--force"]);
    assert!(
        forced_ok.status.success(),
        "offline --force apply must succeed: stdout={} stderr={}",
        String::from_utf8_lossy(&forced_ok.stdout),
        String::from_utf8_lossy(&forced_ok.stderr)
    );
    let j: serde_json::Value = serde_json::from_slice(&forced_ok.stdout).unwrap();
    assert_eq!(j["ok"], true);
    assert_eq!(j["applied"], true);
    assert_eq!(j["delegated_to_daemon"], false);
    assert_eq!(std::fs::read(bin_dir.join("wl")).unwrap(), new_wl);
}
