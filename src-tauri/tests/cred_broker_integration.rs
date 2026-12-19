#![cfg(unix)]
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

mod common;

use base64::Engine as _;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use waylode_lib::cred_broker::{BrokerClient, BrokerHealth};
use waylode_lib::remote::config::{
    EffectiveRelayConfig, KeychainStatus, RemoteApprovalPolicy, Tier,
    DEFAULT_KEYCHAIN_ACCESS_GROUP, EXIT_CODE_FREE_OR_DISABLED,
};
use waylode_lib::remote::revocations::{
    BrokerTrustAnchor, TrustAnchorProvider, HOST_ED25519_SEED_ACCOUNT, HOST_NOISE_X25519_ACCOUNT,
    IDENTITY_PUB_ACCOUNT,
};
use waylode_lib::remote::run_relay_with_trust_anchor;

struct MiniBroker {
    sock_path: PathBuf,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl MiniBroker {
    fn start(dir: &std::path::Path, required_token: &'static str) -> Self {
        let run_dir = dir.join("broker-run");
        std::fs::create_dir_all(&run_dir).unwrap();
        std::fs::set_permissions(&run_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let sock_path = run_dir.join("broker.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();
        std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600)).unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            let id_pub = base64::engine::general_purpose::STANDARD.encode([0xAAu8; 32]);
            let host_seed = base64::engine::general_purpose::STANDARD.encode([0xBBu8; 32]);
            let host_noise = base64::engine::general_purpose::STANDARD.encode([0xCCu8; 32]);

            while !stop_bg.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        if stop_bg.load(Ordering::SeqCst) {
                            break;
                        }
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                        let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
                        handle_conn(
                            &mut stream,
                            required_token,
                            &id_pub,
                            &host_seed,
                            &host_noise,
                        );
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            sock_path,
            stop,
            handle: Some(handle),
        }
    }

    fn stop_now(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = UnixStream::connect(&self.sock_path);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        let _ = std::fs::remove_file(&self.sock_path);
    }
}

impl Drop for MiniBroker {
    fn drop(&mut self) {
        self.stop_now();
    }
}

fn handle_conn(
    stream: &mut UnixStream,
    required_token: &str,
    id_pub: &str,
    host_seed: &str,
    host_noise: &str,
) {
    let mut hdr = [0u8; 4];
    if stream.read_exact(&mut hdr).is_err() {
        return;
    }
    let len = u32::from_be_bytes(hdr) as usize;
    let mut buf = vec![0u8; len];
    if stream.read_exact(&mut buf).is_err() {
        return;
    }
    let req: serde_json::Value = serde_json::from_slice(&buf).unwrap();
    let op = req["op"].as_str().unwrap_or("");
    let resp = match op {
        "ping" => {
            serde_json::json!({"ok": true, "version": 1, "scopes": ["trust_anchor", "claude_key", "forge_token"]})
        }
        "get" => {
            let scope = req["scope"].as_str().unwrap_or("");
            let key = req["key"].as_str().unwrap_or("");
            let tok = req["role_token"].as_str().unwrap_or("");
            if tok != required_token {
                serde_json::json!({"ok": false, "code": "forbidden_scope", "error": "unauthorized role token"})
            } else {
                match (scope, key) {
                    ("trust_anchor", IDENTITY_PUB_ACCOUNT) => {
                        serde_json::json!({"ok": true, "value": id_pub})
                    }
                    ("trust_anchor", HOST_ED25519_SEED_ACCOUNT) => {
                        serde_json::json!({"ok": true, "value": host_seed})
                    }
                    ("trust_anchor", HOST_NOISE_X25519_ACCOUNT) => {
                        serde_json::json!({"ok": true, "value": host_noise})
                    }
                    ("claude_key", "api_key") => {
                        serde_json::json!({"ok": true, "value": "sk-ant-api03-BrokerIntegration0123456789"})
                    }
                    ("forge_token", "dev.vbcr.waylode.github/octocat") => {
                        serde_json::json!({"ok": true, "value": "forge-broker-token-0123456789"})
                    }
                    _ => {
                        serde_json::json!({"ok": false, "code": "not_found", "error": "not found"})
                    }
                }
            }
        }
        "exists" => {
            let key = req["key"].as_str().unwrap_or("");
            let tok = req["role_token"].as_str().unwrap_or("");
            if tok != required_token {
                serde_json::json!({"ok": false, "code": "forbidden_scope", "error": "unauthorized"})
            } else {
                serde_json::json!({"ok": true, "present": key == "api_key"})
            }
        }
        _ => serde_json::json!({"ok": false, "code": "invalid_request", "error": "unknown op"}),
    };
    let out = serde_json::to_vec(&resp).unwrap();
    let _ = stream.write_all(&(out.len() as u32).to_be_bytes());
    let _ = stream.write_all(&out);
    let _ = stream.flush();
}

fn test_relay_config() -> EffectiveRelayConfig {
    EffectiveRelayConfig {
        tier: Tier::Pro,
        relay_url: "wss://relay.example.test/ws".into(),
        org_id: None,
        remote_approval_policy: RemoteApprovalPolicy::default(),
        pty_input_entitled: false,
        keychain_access_group: DEFAULT_KEYCHAIN_ACCESS_GROUP.into(),
        workspace_roots: Vec::new(),
    }
}

#[test]
fn broker_trust_anchor_starts_relay_and_fails_closed_with_exit_4_when_stopped() {
    let dir = tempfile::TempDir::new().unwrap();
    let config_dir = dir.path().join("cfg");
    std::fs::create_dir_all(&config_dir).unwrap();

    let mut broker = MiniBroker::start(dir.path(), "tok-test-broker");
    let trust = BrokerTrustAnchor::for_socket(
        DEFAULT_KEYCHAIN_ACCESS_GROUP,
        broker.sock_path.clone(),
        Some("tok-test-broker".into()),
    );

    // Health probe succeeds and returns Unlocked.
    assert!(matches!(
        trust.keychain_status(),
        KeychainStatus::Unlocked { .. }
    ));
    assert_eq!(trust.pinned_identity_key_ed25519().unwrap(), [0xAAu8; 32]);
    assert_eq!(*trust.host_device_ed25519_seed().unwrap(), [0xBBu8; 32]);
    assert_eq!(*trust.host_noise_static_x25519().unwrap(), [0xCCu8; 32]);

    // Relay --once succeeds (exit code 0) with zero credential files on disk.
    let exit_ok = run_relay_with_trust_anchor(&config_dir, true, &test_relay_config(), &trust);
    assert_eq!(exit_ok, 0);

    // Unauthorized caller (wrong role token) fails closed with exit code 4.
    let bad_trust = BrokerTrustAnchor::for_socket(
        DEFAULT_KEYCHAIN_ACCESS_GROUP,
        broker.sock_path.clone(),
        Some("wrong-token".into()),
    );
    let exit_denied =
        run_relay_with_trust_anchor(&config_dir, true, &test_relay_config(), &bad_trust);
    assert_eq!(exit_denied, EXIT_CODE_FREE_OR_DISABLED);

    // Client lookups for claude_key and forge_token work while broker is up.
    let client = BrokerClient::for_socket(broker.sock_path.clone(), Some("tok-test-broker".into()));
    assert_eq!(client.probe(), BrokerHealth::Ready);
    assert_eq!(
        client
            .fetch_claude_key("api_key")
            .unwrap()
            .as_deref()
            .map(String::as_str),
        Some("sk-ant-api03-BrokerIntegration0123456789")
    );
    assert_eq!(client.exists_claude_key("api_key").unwrap(), true);
    assert_eq!(
        client
            .fetch_forge_token("dev.vbcr.waylode.github", "octocat")
            .unwrap()
            .as_deref()
            .map(String::as_str),
        Some("forge-broker-token-0123456789")
    );

    // Stopping the broker causes wayloded --relay to fail closed with exit code 4
    // and claude_key / forge_token lookups to refuse cleanly.
    broker.stop_now();
    let exit_stopped = run_relay_with_trust_anchor(&config_dir, true, &test_relay_config(), &trust);
    assert_eq!(exit_stopped, EXIT_CODE_FREE_OR_DISABLED);
    assert!(client.fetch_claude_key("api_key").is_err());
    assert!(client
        .fetch_forge_token("dev.vbcr.waylode.github", "octocat")
        .is_err());
}
