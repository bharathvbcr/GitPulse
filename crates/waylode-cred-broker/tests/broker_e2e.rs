#![cfg(unix)]
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use base64::Engine as _;
use std::io::Cursor;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

struct TestTempDir(PathBuf);

impl TestTempDir {
    fn new() -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "waylode-cred-broker-test-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
use waylode_cred_broker::peer::{PeerIdentity, PeerPolicy};
use waylode_cred_broker::protocol::{read_frame, write_frame, Request, Response, Scope};
use waylode_cred_broker::server::{handle_request, serve_stream, BrokerServer};
use waylode_cred_broker::store::{SecretBundle, SecretStore};

fn sample_bundle_json() -> String {
    let id_pub = base64::engine::general_purpose::STANDARD.encode([0x11u8; 32]);
    let host_seed = base64::engine::general_purpose::STANDARD.encode([0x22u8; 32]);
    let host_noise = base64::engine::general_purpose::STANDARD.encode([0x33u8; 32]);
    serde_json::json!({
        "trust_anchors": {
            "account-identity-ed25519-pub": id_pub,
            "host-device-ed25519-seed": host_seed,
            "host-noise-static-x25519": host_noise
        },
        "claude_keys": {
            "api_key": "sk-ant-api03-BrokerTestKey0123456789abcdef",
            "setup_token": "setup-token-broker-0123456789abcdef"
        },
        "forge_tokens": {
            "dev.vbcr.waylode.github/octocat": "token-forge-broker-secret-012345"
        },
        "manvi_providers": {
            "anthropic": {
                "ANTHROPIC_API_KEY": "sk-ant-api03-ManviBrokerKey0123456789abcdef"
            }
        },
        "role_tokens": {
            "trust_anchor": "tok-trust-anchor-only",
            "claude_key": "tok-claude-key-only",
            "forge_token": "tok-forge-token-only",
            "manvi_provider": "tok-manvi-provider-only",
            "admin": "tok-admin-rotate-only"
        }
    })
    .to_string()
}

fn rpc(stream: &mut UnixStream, req_json: serde_json::Value) -> Response {
    let bytes = serde_json::to_vec(&req_json).unwrap();
    write_frame(stream, &bytes).unwrap();
    let reply = read_frame(stream)
        .unwrap()
        .expect("expected response frame");
    serde_json::from_slice(&reply).unwrap()
}

#[test]
fn peer_policy_rejects_same_uid_agent_lanes_and_unauthorized_scopes() {
    let bundle = SecretBundle::read_once(&mut Cursor::new(sample_bundle_json())).unwrap();
    let store = SecretStore::new(bundle);
    let policy = PeerPolicy {
        expected_uid: 1000,
        extra_allowed_binaries: Vec::new(),
    };

    // 1. waylode-hook and waylode-ptyd under the SAME UID are ALWAYS rejected,
    // even if they somehow present a valid role token.
    for denied in ["waylode-hook", "waylode-ptyd"] {
        let peer = PeerIdentity {
            uid: 1000,
            gid: 1000,
            pid: Some(4242),
            exe_path: Some(format!("/usr/local/bin/{denied}").into()),
            exe_name: Some(denied.into()),
        };
        for (scope, key, tok) in [
            (
                Scope::TrustAnchor,
                "account-identity-ed25519-pub",
                "tok-trust-anchor-only",
            ),
            (
                Scope::TrustAnchor,
                "host-device-ed25519-seed",
                "tok-trust-anchor-only",
            ),
            (
                Scope::TrustAnchor,
                "host-noise-static-x25519",
                "tok-trust-anchor-only",
            ),
            (Scope::ClaudeKey, "api_key", "tok-claude-key-only"),
            (
                Scope::ForgeToken,
                "dev.vbcr.waylode.github/octocat",
                "tok-forge-token-only",
            ),
            (Scope::ManviProvider, "anthropic", "tok-manvi-provider-only"),
        ] {
            let resp = handle_request(
                Request::Get {
                    scope,
                    key: key.into(),
                    role_token: Some(tok.into()),
                },
                &peer,
                &policy,
                &store,
            );
            assert!(!resp.ok, "{denied} must be denied for {scope:?}");
            assert_eq!(resp.code.as_deref(), Some("forbidden_scope"));
            assert!(resp.value.is_none());
            assert!(resp.values.is_none());
        }
    }

    // 2. waylode-mcp can read claude_key and forge_token, but NEVER trust_anchor.
    let mcp_peer = PeerIdentity {
        uid: 1000,
        gid: 1000,
        pid: Some(5000),
        exe_path: Some("/usr/local/bin/waylode-mcp".into()),
        exe_name: Some("waylode-mcp".into()),
    };
    let trust_resp = handle_request(
        Request::Get {
            scope: Scope::TrustAnchor,
            key: "host-device-ed25519-seed".into(),
            role_token: None,
        },
        &mcp_peer,
        &policy,
        &store,
    );
    assert!(!trust_resp.ok);
    assert_eq!(trust_resp.code.as_deref(), Some("forbidden_scope"));
    assert!(trust_resp.value.is_none());

    let claude_resp = handle_request(
        Request::Get {
            scope: Scope::ClaudeKey,
            key: "api_key".into(),
            role_token: None,
        },
        &mcp_peer,
        &policy,
        &store,
    );
    assert!(claude_resp.ok);
    assert_eq!(
        claude_resp.value.as_deref(),
        Some("sk-ant-api03-BrokerTestKey0123456789abcdef")
    );

    // 3. Different UID is rejected even if binary name is wayloded.
    let other_uid_peer = PeerIdentity {
        uid: 1001,
        gid: 1001,
        pid: Some(6000),
        exe_path: Some("/usr/local/bin/wayloded".into()),
        exe_name: Some("wayloded".into()),
    };
    let ping_resp = handle_request(Request::Ping, &other_uid_peer, &policy, &store);
    assert!(!ping_resp.ok);
    assert_eq!(ping_resp.code.as_deref(), Some("unauthorized"));
}

#[test]
fn unix_socket_permissions_scoped_fetches_rotation_and_shutdown() {
    let dir = TestTempDir::new();
    let runtime_dir = dir.path().join("broker-run");
    let sock_path = runtime_dir.join("broker.sock");

    let bundle = SecretBundle::read_once(&mut Cursor::new(sample_bundle_json())).unwrap();
    let store = Arc::new(SecretStore::new(bundle));
    let policy = Arc::new(PeerPolicy::for_current_user());

    let server = BrokerServer::bind(sock_path.clone(), Arc::clone(&store), policy).unwrap();
    let shutdown = server.shutdown_handle();

    // Verify 0700 runtime dir and 0600 socket permissions.
    let dir_mode = std::fs::metadata(&runtime_dir)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    let sock_mode = std::fs::metadata(&sock_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700);
    assert_eq!(sock_mode, 0o600);

    let handle = std::thread::spawn(move || server.run());

    let mut client = UnixStream::connect(&sock_path).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();

    // Ping succeeds without secrets.
    let pong = rpc(&mut client, serde_json::json!({"op": "ping"}));
    assert!(pong.ok);
    assert_eq!(pong.version, Some(1));

    // Unscoped request from test binary without role token is rejected.
    let denied = rpc(
        &mut client,
        serde_json::json!({
            "op": "get",
            "scope": "trust_anchor",
            "key": "account-identity-ed25519-pub"
        }),
    );
    assert!(!denied.ok);
    assert_eq!(denied.code.as_deref(), Some("forbidden_scope"));
    assert!(denied.value.is_none());

    // Wrong scope token is rejected.
    let wrong_tok = rpc(
        &mut client,
        serde_json::json!({
            "op": "get",
            "scope": "trust_anchor",
            "key": "account-identity-ed25519-pub",
            "role_token": "tok-claude-key-only"
        }),
    );
    assert!(!wrong_tok.ok);
    assert!(wrong_tok.value.is_none());

    // Correct role token retrieves trust anchor.
    let ok_anchor = rpc(
        &mut client,
        serde_json::json!({
            "op": "get",
            "scope": "trust_anchor",
            "key": "account-identity-ed25519-pub",
            "role_token": "tok-trust-anchor-only"
        }),
    );
    assert!(ok_anchor.ok);
    let expected_b64 = base64::engine::general_purpose::STANDARD.encode([0x11u8; 32]);
    assert_eq!(ok_anchor.value.as_deref(), Some(expected_b64.as_str()));

    // In-memory rotation without restarting broker or touching disk.
    let rotated = rpc(
        &mut client,
        serde_json::json!({
            "op": "rotate",
            "role_token": "tok-admin-rotate-only",
            "bundle": {
                "claude_keys": {
                    "api_key": "sk-ant-api03-RotatedKey9876543210fedcba"
                },
                "role_tokens": {
                    "claude_key": "tok-claude-v2"
                }
            }
        }),
    );
    assert!(rotated.ok);
    assert_eq!(rotated.rotated, Some(true));

    let fetched_rotated = rpc(
        &mut client,
        serde_json::json!({
            "op": "get",
            "scope": "claude_key",
            "key": "api_key",
            "role_token": "tok-claude-v2"
        }),
    );
    assert!(fetched_rotated.ok);
    assert_eq!(
        fetched_rotated.value.as_deref(),
        Some("sk-ant-api03-RotatedKey9876543210fedcba")
    );

    // Shutdown wipes in-memory secrets and removes the socket.
    drop(client);
    shutdown.store(true, Ordering::SeqCst);
    handle.join().unwrap();
    assert!(!sock_path.exists());
    assert!(store
        .with_read(|b| b.populated_scopes())
        .unwrap()
        .is_empty());
}

#[test]
fn socketpair_inherited_fd_serves_manvi_provider_scope() {
    let bundle = SecretBundle::read_once(&mut Cursor::new(sample_bundle_json())).unwrap();
    let store = Arc::new(SecretStore::new(bundle));
    let policy = Arc::new(PeerPolicy::for_current_user());

    let (server_end, mut client_end) = UnixStream::pair().unwrap();
    let srv = std::thread::spawn(move || serve_stream(server_end, &policy, &store));

    let resp = rpc(
        &mut client_end,
        serde_json::json!({
            "op": "get",
            "scope": "manvi_provider",
            "key": "anthropic",
            "role_token": "tok-manvi-provider-only"
        }),
    );
    assert!(resp.ok);
    let values = resp.values.expect("provider map");
    assert_eq!(
        values.get("ANTHROPIC_API_KEY").map(String::as_str),
        Some("sk-ant-api03-ManviBrokerKey0123456789abcdef")
    );

    drop(client_end);
    srv.join().unwrap();
}

#[test]
fn bundle_validation_errors_never_leak_account_or_key_identifiers() {
    let cases = [
        (
            r#"{"trust_anchors":{"sentinel-acct-bad-b64":"not-base64!!!"}}"#,
            "sentinel-acct-bad-b64",
        ),
        (
            r#"{"trust_anchors":{"sentinel-acct-short":"AAAA"}}"#,
            "sentinel-acct-short",
        ),
        (
            r#"{"claude_keys":{"sentinel-claude-key":"   "}}"#,
            "sentinel-claude-key",
        ),
        (
            r#"{"forge_tokens":{"dev.vbcr.waylode.github/sentinel-forge-acct":""}}"#,
            "sentinel-forge-acct",
        ),
        (
            r#"{"manvi_providers":{"sentinel-provider":{"SENTINEL_VAR":""}}}"#,
            "sentinel-provider",
        ),
    ];

    for (json, sentinel) in cases {
        let err = match SecretBundle::read_once(&mut Cursor::new(json)) {
            Ok(_) => panic!("malformed bundle must fail for {sentinel}"),
            Err(err) => err,
        };
        assert!(
            !err.contains(sentinel),
            "error message leaked sensitive identifier '{sentinel}': {err}"
        );
    }

    // Verify the compiled broker binary's stderr also never logs the account name.
    let dir = TestTempDir::new();
    let sock_path = dir.path().join("broker.sock");
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_waylode-cred-broker"))
        .args(["--socket", sock_path.to_str().unwrap(), "--stdin"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn waylode-cred-broker");
    {
        use std::io::Write;
        let mut stdin = child.stdin.take().unwrap();
        stdin
            .write_all(br#"{"trust_anchors":{"sensitive-cli-account":"not-base64!!!"}}"#)
            .unwrap();
    }
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("sensitive-cli-account"),
        "broker stderr leaked account name: {stderr}"
    );
    assert!(
        !stderr.contains("not-base64"),
        "broker stderr leaked raw value: {stderr}"
    );
}
