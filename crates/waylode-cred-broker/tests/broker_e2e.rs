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
        // Short: macOS allows a socket path 103 bytes and its temp dir takes 49.
        let path = std::env::temp_dir().join(format!("wl-broker-{}-{id}", std::process::id()));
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

fn sample_bundle_without_role_tokens_json() -> String {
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
    let policy = PeerPolicy::for_uid(1000);

    // 1. waylode-hook, waylode-ptyd, and gitpulse-hook under the SAME UID are ALWAYS rejected,
    // even if they somehow present a valid role token.
    for denied in ["waylode-hook", "waylode-ptyd", "gitpulse-hook"] {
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

    // 2. When the bundle configures role_tokens, omitting role_token fails closed
    // even for an allowlisted binary like waylode-mcp; presenting the right token succeeds.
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

    let omitted_claude_get = handle_request(
        Request::Get {
            scope: Scope::ClaudeKey,
            key: "api_key".into(),
            role_token: None,
        },
        &mcp_peer,
        &policy,
        &store,
    );
    assert!(!omitted_claude_get.ok);
    assert_eq!(omitted_claude_get.code.as_deref(), Some("forbidden_scope"));
    assert!(omitted_claude_get.value.is_none());

    let omitted_claude_exists = handle_request(
        Request::Exists {
            scope: Scope::ClaudeKey,
            key: "api_key".into(),
            role_token: None,
        },
        &mcp_peer,
        &policy,
        &store,
    );
    assert!(!omitted_claude_exists.ok);
    assert_eq!(
        omitted_claude_exists.code.as_deref(),
        Some("forbidden_scope")
    );
    assert!(omitted_claude_exists.present.is_none());

    let claude_resp = handle_request(
        Request::Get {
            scope: Scope::ClaudeKey,
            key: "api_key".into(),
            role_token: Some("tok-claude-key-only".into()),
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
fn a_non_blocking_stream_is_served_until_the_client_leaves() {
    let bundle = SecretBundle::read_once(&mut Cursor::new(sample_bundle_json())).unwrap();
    let store = Arc::new(SecretStore::new(bundle));
    let policy = Arc::new(PeerPolicy::for_current_user());

    // What `accept` returns on macOS, where the listener's mode is inherited.
    let (server_end, mut client_end) = UnixStream::pair().unwrap();
    server_end.set_nonblocking(true).unwrap();
    let srv = std::thread::spawn(move || serve_stream(server_end, &policy, &store));

    for _ in 0..8 {
        let pong = rpc(&mut client_end, serde_json::json!({"op": "ping"}));
        assert!(pong.ok, "ping refused: {:?}", pong.error);
    }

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

#[test]
fn omitted_and_invalid_role_tokens_fail_closed_for_get_and_exists() {
    let dir = TestTempDir::new();
    let fake_wayloded = dir.path().join("wayloded");
    std::fs::write(&fake_wayloded, b"#!/bin/sh\n").unwrap();

    let bundle = SecretBundle::read_once(&mut Cursor::new(sample_bundle_json())).unwrap();
    let store = SecretStore::new(bundle);
    let mut policy = PeerPolicy::for_current_user();
    // Even if the peer's exact canonical path is pinned AND its basename is allowlisted
    // for all scopes, a configured role token MUST still be enforced (fail-closed).
    policy.pinned_binary_paths.push(fake_wayloded.clone());

    let peer = PeerIdentity {
        uid: policy.expected_uid,
        gid: 0,
        pid: Some(7001),
        exe_path: Some(fake_wayloded),
        exe_name: Some("wayloded".into()),
    };

    let scopes_and_keys = [
        (
            Scope::TrustAnchor,
            "account-identity-ed25519-pub",
            "tok-trust-anchor-only",
        ),
        (Scope::ClaudeKey, "api_key", "tok-claude-key-only"),
        (
            Scope::ForgeToken,
            "dev.vbcr.waylode.github/octocat",
            "tok-forge-token-only",
        ),
        (Scope::ManviProvider, "anthropic", "tok-manvi-provider-only"),
    ];

    for (scope, key, valid_tok) in scopes_and_keys {
        // Omitted role_token must fail closed for both Get and Exists.
        let get_missing = handle_request(
            Request::Get {
                scope,
                key: key.into(),
                role_token: None,
            },
            &peer,
            &policy,
            &store,
        );
        assert!(!get_missing.ok, "Get without token must fail for {scope:?}");
        assert_eq!(get_missing.code.as_deref(), Some("forbidden_scope"));
        assert!(get_missing.value.is_none());
        assert!(get_missing.values.is_none());
        assert!(
            !get_missing
                .error
                .as_deref()
                .unwrap_or("")
                .contains(valid_tok),
            "error message leaked configured role token"
        );

        let exists_missing = handle_request(
            Request::Exists {
                scope,
                key: key.into(),
                role_token: None,
            },
            &peer,
            &policy,
            &store,
        );
        assert!(
            !exists_missing.ok,
            "Exists without token must fail for {scope:?}"
        );
        assert_eq!(exists_missing.code.as_deref(), Some("forbidden_scope"));
        assert!(exists_missing.present.is_none());

        // Wrong role_token must fail closed for both Get and Exists without leaking tokens.
        let bad_tok = "wrong-secret-token-sentinel";
        let get_wrong = handle_request(
            Request::Get {
                scope,
                key: key.into(),
                role_token: Some(bad_tok.into()),
            },
            &peer,
            &policy,
            &store,
        );
        assert!(!get_wrong.ok);
        assert_eq!(get_wrong.code.as_deref(), Some("forbidden_scope"));
        let err_msg = get_wrong.error.as_deref().unwrap_or("");
        assert!(!err_msg.contains(bad_tok));
        assert!(!err_msg.contains(valid_tok));

        let exists_wrong = handle_request(
            Request::Exists {
                scope,
                key: key.into(),
                role_token: Some(bad_tok.into()),
            },
            &peer,
            &policy,
            &store,
        );
        assert!(!exists_wrong.ok);
        assert_eq!(exists_wrong.code.as_deref(), Some("forbidden_scope"));

        // Valid role_token succeeds for both Get and Exists.
        let get_ok = handle_request(
            Request::Get {
                scope,
                key: key.into(),
                role_token: Some(valid_tok.into()),
            },
            &peer,
            &policy,
            &store,
        );
        assert!(get_ok.ok, "Get with valid token must succeed for {scope:?}");

        let exists_ok = handle_request(
            Request::Exists {
                scope,
                key: key.into(),
                role_token: Some(valid_tok.into()),
            },
            &peer,
            &policy,
            &store,
        );
        assert!(exists_ok.ok);
        assert_eq!(exists_ok.present, Some(true));
    }
}

#[test]
fn unlinked_denied_binaries_are_rejected_even_with_valid_role_tokens() {
    let bundle = SecretBundle::read_once(&mut Cursor::new(sample_bundle_json())).unwrap();
    let store = SecretStore::new(bundle);
    let policy = PeerPolicy::for_uid(1000);

    for denied in ["waylode-hook", "waylode-ptyd", "gitpulse-hook"] {
        let deleted_name = format!("{denied} (deleted)");
        let peer = PeerIdentity {
            uid: 1000,
            gid: 1000,
            pid: Some(8001),
            exe_path: Some(format!("/usr/local/bin/{deleted_name}").into()),
            exe_name: Some(deleted_name),
        };

        let get_resp = handle_request(
            Request::Get {
                scope: Scope::TrustAnchor,
                key: "account-identity-ed25519-pub".into(),
                role_token: Some("tok-trust-anchor-only".into()),
            },
            &peer,
            &policy,
            &store,
        );
        assert!(!get_resp.ok, "unlinked {denied} must be denied on Get");
        assert_eq!(get_resp.code.as_deref(), Some("forbidden_scope"));
        assert!(get_resp.value.is_none());

        let exists_resp = handle_request(
            Request::Exists {
                scope: Scope::ClaudeKey,
                key: "api_key".into(),
                role_token: Some("tok-claude-key-only".into()),
            },
            &peer,
            &policy,
            &store,
        );
        assert!(
            !exists_resp.ok,
            "unlinked {denied} must be denied on Exists"
        );
        assert_eq!(exists_resp.code.as_deref(), Some("forbidden_scope"));

        let rotate_resp = handle_request(
            Request::Rotate {
                bundle: Default::default(),
                role_token: Some("tok-admin-rotate-only".into()),
            },
            &peer,
            &policy,
            &store,
        );
        assert!(
            !rotate_resp.ok,
            "unlinked {denied} must be denied on Rotate"
        );
        assert_eq!(rotate_resp.code.as_deref(), Some("unauthorized"));
    }
}

#[test]
fn tokenless_fallback_rejects_untrusted_dir_symlinks_and_deleted_binaries() {
    let dir = TestTempDir::new();
    let spoofed_bin = dir.path().join("wayloded");
    std::fs::write(&spoofed_bin, b"#!/bin/sh\n").unwrap();

    let symlink_bin = dir.path().join("waylode");
    std::os::unix::fs::symlink("/usr/bin/true", &symlink_bin).unwrap();

    let deleted_path = PathBuf::from("/usr/bin/wayloded (deleted)");

    let bundle =
        SecretBundle::read_once(&mut Cursor::new(sample_bundle_without_role_tokens_json()))
            .unwrap();
    let store = SecretStore::new(bundle);
    let mut policy = PeerPolicy::for_current_user();
    // Even if a user-writable directory is configured as a trusted dir,
    // ownership/permission checks must refuse to trust it.
    policy.trusted_binary_dirs.push(dir.path().to_path_buf());
    policy.trusted_binary_dirs.push(std::env::temp_dir());

    // Root's own files are trusted by design, so as root the directory has to be
    // writable by others to be one an unprivileged user could plant a binary in.
    if policy.expected_uid == 0 {
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o777)).unwrap();
    }

    // 1. Spoofed binary in a user-writable directory is rejected.
    let spoof_peer = PeerIdentity {
        uid: policy.expected_uid,
        gid: 0,
        pid: Some(9001),
        exe_path: Some(spoofed_bin),
        exe_name: Some("wayloded".into()),
    };
    let resp = handle_request(
        Request::Get {
            scope: Scope::TrustAnchor,
            key: "account-identity-ed25519-pub".into(),
            role_token: None,
        },
        &spoof_peer,
        &policy,
        &store,
    );
    assert!(!resp.ok, "user-writable spoofed binary must be rejected");
    assert_eq!(resp.code.as_deref(), Some("forbidden_scope"));
    assert!(resp.value.is_none());

    // 2. Symlinked peer executable is rejected even if pinned.
    policy.pinned_binary_paths.push(symlink_bin.clone());
    let symlink_peer = PeerIdentity {
        uid: policy.expected_uid,
        gid: 0,
        pid: Some(9002),
        exe_path: Some(symlink_bin),
        exe_name: Some("waylode".into()),
    };
    let resp = handle_request(
        Request::Get {
            scope: Scope::TrustAnchor,
            key: "account-identity-ed25519-pub".into(),
            role_token: None,
        },
        &symlink_peer,
        &policy,
        &store,
    );
    assert!(!resp.ok, "symlinked peer executable must be rejected");
    assert_eq!(resp.code.as_deref(), Some("forbidden_scope"));

    // 3. Deleted binary (" (deleted)") is rejected in tokenless fallback.
    let deleted_peer = PeerIdentity {
        uid: policy.expected_uid,
        gid: 0,
        pid: Some(9003),
        exe_path: Some(deleted_path),
        exe_name: Some("wayloded (deleted)".into()),
    };
    let resp = handle_request(
        Request::Get {
            scope: Scope::TrustAnchor,
            key: "account-identity-ed25519-pub".into(),
            role_token: None,
        },
        &deleted_peer,
        &policy,
        &store,
    );
    assert!(!resp.ok, "deleted peer executable must be rejected");
    assert_eq!(resp.code.as_deref(), Some("forbidden_scope"));

    // 4. Non-existent (non-canonicalizable) path is rejected even if under /usr/local/bin.
    let missing_peer = PeerIdentity {
        uid: policy.expected_uid,
        gid: 0,
        pid: Some(9004),
        exe_path: Some(PathBuf::from("/usr/local/bin/nonexistent-wayloded-test")),
        exe_name: Some("wayloded".into()),
    };
    let resp = handle_request(
        Request::Get {
            scope: Scope::TrustAnchor,
            key: "account-identity-ed25519-pub".into(),
            role_token: None,
        },
        &missing_peer,
        &policy,
        &store,
    );
    assert!(!resp.ok, "non-canonicalizable path must be rejected");
    assert_eq!(resp.code.as_deref(), Some("forbidden_scope"));
}

#[test]
fn tokenless_fallback_allows_trusted_system_dir_and_pinned_paths() {
    let bundle =
        SecretBundle::read_once(&mut Cursor::new(sample_bundle_without_role_tokens_json()))
            .unwrap();
    let store = SecretStore::new(bundle);

    // 1. Real root-owned non-writable system binary in /usr/bin succeeds when allowlisted.
    let system_bin = PathBuf::from("/usr/bin/env");
    if system_bin.exists()
        && std::fs::symlink_metadata(&system_bin)
            .is_ok_and(|m| m.is_file() && !m.file_type().is_symlink())
    {
        let mut policy = PeerPolicy::for_current_user();
        policy.extra_allowed_binaries.push("env".into());

        let system_peer = PeerIdentity {
            uid: policy.expected_uid,
            gid: 0,
            pid: Some(9101),
            exe_path: Some(system_bin),
            exe_name: Some("env".into()),
        };

        let get_resp = handle_request(
            Request::Get {
                scope: Scope::ClaudeKey,
                key: "api_key".into(),
                role_token: None,
            },
            &system_peer,
            &policy,
            &store,
        );
        assert!(
            get_resp.ok,
            "trusted system binary should succeed in tokenless fallback: {:?}",
            get_resp.error
        );
        assert_eq!(
            get_resp.value.as_deref(),
            Some("sk-ant-api03-BrokerTestKey0123456789abcdef")
        );

        let exists_resp = handle_request(
            Request::Exists {
                scope: Scope::ClaudeKey,
                key: "api_key".into(),
                role_token: None,
            },
            &system_peer,
            &policy,
            &store,
        );
        assert!(exists_resp.ok);
        assert_eq!(exists_resp.present, Some(true));
    }

    // 2. Explicitly pinned canonical path succeeds for allowed scopes and is still
    // restricted by per-scope binary allowlists.
    let dir = TestTempDir::new();
    let pinned_mcp = dir.path().join("waylode-mcp");
    std::fs::write(&pinned_mcp, b"#!/bin/sh\n").unwrap();

    let mut policy = PeerPolicy::for_current_user();
    policy.pinned_binary_paths.push(pinned_mcp.clone());

    let pinned_peer = PeerIdentity {
        uid: policy.expected_uid,
        gid: 0,
        pid: Some(9102),
        exe_path: Some(pinned_mcp),
        exe_name: Some("waylode-mcp".into()),
    };

    let claude_ok = handle_request(
        Request::Get {
            scope: Scope::ClaudeKey,
            key: "api_key".into(),
            role_token: None,
        },
        &pinned_peer,
        &policy,
        &store,
    );
    assert!(
        claude_ok.ok,
        "pinned waylode-mcp should succeed for claude_key: {:?}",
        claude_ok.error
    );
    assert_eq!(
        claude_ok.value.as_deref(),
        Some("sk-ant-api03-BrokerTestKey0123456789abcdef")
    );

    // Scope isolation still holds for pinned binaries: waylode-mcp cannot read trust_anchor.
    let trust_denied = handle_request(
        Request::Get {
            scope: Scope::TrustAnchor,
            key: "host-device-ed25519-seed".into(),
            role_token: None,
        },
        &pinned_peer,
        &policy,
        &store,
    );
    assert!(!trust_denied.ok);
    assert_eq!(trust_denied.code.as_deref(), Some("forbidden_scope"));
    assert!(trust_denied.value.is_none());
}

#[test]
fn cli_rejects_missing_trusted_dir_and_pin_binary_values() {
    let dir = TestTempDir::new();
    let sock_path = dir.path().join("broker.sock");

    for flag in ["--trusted-dir", "--pin-binary", "--pin-manifest"] {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_waylode-cred-broker"))
            .args(["--socket", sock_path.to_str().unwrap(), "--stdin", flag])
            .output()
            .expect("spawn waylode-cred-broker");
        assert_eq!(
            output.status.code(),
            Some(2),
            "{flag} without a value must exit with status 2"
        );
    }

    let version_out = std::process::Command::new(env!("CARGO_BIN_EXE_waylode-cred-broker"))
        .arg("--version")
        .output()
        .expect("spawn waylode-cred-broker --version");
    assert!(version_out.status.success());
    let stdout = String::from_utf8_lossy(&version_out.stdout);
    assert!(
        stdout.starts_with("waylode-cred-broker "),
        "unexpected --version output: {stdout}"
    );
}

#[test]
fn pin_manifest_accepts_pinned_user_owned_binaries_rejects_tampering_and_denied_binaries() {
    use waylode_cred_broker::peer::load_pin_manifest;
    use waylode_cred_broker::sha256::sha256_reader;

    fn sha256_hex(path: &Path) -> String {
        let mut f = std::fs::File::open(path).unwrap();
        let digest = sha256_reader(&mut f).unwrap();
        let mut hex = String::with_capacity(64);
        for b in digest {
            use std::fmt::Write as _;
            let _ = write!(&mut hex, "{b:02x}");
        }
        hex
    }

    let dir = TestTempDir::new();
    let user_bin_dir = dir.path().join("local-bin");
    let cellar_dir = dir.path().join("cellar");
    let shim_dir = dir.path().join("shims");
    std::fs::create_dir_all(&user_bin_dir).unwrap();
    std::fs::create_dir_all(&cellar_dir).unwrap();
    std::fs::create_dir_all(&shim_dir).unwrap();

    // User-owned regular binaries and a Homebrew-style symlinked install.
    let wayloded_bin = user_bin_dir.join("wayloded");
    std::fs::write(&wayloded_bin, b"#!/bin/sh\necho wayloded-v1\n").unwrap();

    let cellar_mcp = cellar_dir.join("waylode-mcp");
    std::fs::write(&cellar_mcp, b"#!/bin/sh\necho waylode-mcp-v1\n").unwrap();
    let symlinked_mcp = shim_dir.join("waylode-mcp");
    std::os::unix::fs::symlink(&cellar_mcp, &symlinked_mcp).unwrap();

    let denied_hook = user_bin_dir.join("waylode-hook");
    std::fs::write(&denied_hook, b"#!/bin/sh\necho hook\n").unwrap();

    // Write pin manifest including wayloded, symlinked waylode-mcp, and denied waylode-hook.
    let manifest_path = dir.path().join("cred-broker-pins.sha256");
    let manifest_content = format!(
        "# Waylode credential broker pin manifest\n{}  {}\n{}  {}\n{}  {}\n",
        sha256_hex(&wayloded_bin),
        wayloded_bin.display(),
        sha256_hex(&cellar_mcp),
        symlinked_mcp.display(),
        sha256_hex(&denied_hook),
        denied_hook.display(),
    );
    std::fs::write(&manifest_path, manifest_content).unwrap();

    let bundle =
        SecretBundle::read_once(&mut Cursor::new(sample_bundle_without_role_tokens_json()))
            .unwrap();
    let store = SecretStore::new(bundle);

    let mut policy = PeerPolicy::for_current_user();
    policy.pinned_binary_digests = load_pin_manifest(&manifest_path).unwrap();

    // 1. Pinned regular binary in user-owned directory succeeds for allowed scopes.
    let wayloded_peer = PeerIdentity {
        uid: policy.expected_uid,
        gid: 0,
        pid: Some(9201),
        exe_path: Some(wayloded_bin.clone()),
        exe_name: Some("wayloded".into()),
    };
    let anchor_ok = handle_request(
        Request::Get {
            scope: Scope::TrustAnchor,
            key: "account-identity-ed25519-pub".into(),
            role_token: None,
        },
        &wayloded_peer,
        &policy,
        &store,
    );
    assert!(
        anchor_ok.ok,
        "manifest-pinned wayloded should succeed: {:?}",
        anchor_ok.error
    );

    // 2. Symlinked install (manifest listed shim path; kernel reports canonical target path) succeeds
    // for its allowed scope and remains blocked from disallowed scopes.
    let mcp_peer = PeerIdentity {
        uid: policy.expected_uid,
        gid: 0,
        pid: Some(9202),
        exe_path: Some(cellar_mcp.clone()),
        exe_name: Some("waylode-mcp".into()),
    };
    let mcp_claude_ok = handle_request(
        Request::Get {
            scope: Scope::ClaudeKey,
            key: "api_key".into(),
            role_token: None,
        },
        &mcp_peer,
        &policy,
        &store,
    );
    assert!(
        mcp_claude_ok.ok,
        "manifest-pinned symlink target waylode-mcp should succeed for claude_key: {:?}",
        mcp_claude_ok.error
    );
    let mcp_trust_denied = handle_request(
        Request::Get {
            scope: Scope::TrustAnchor,
            key: "account-identity-ed25519-pub".into(),
            role_token: None,
        },
        &mcp_peer,
        &policy,
        &store,
    );
    assert!(!mcp_trust_denied.ok);
    assert_eq!(mcp_trust_denied.code.as_deref(), Some("forbidden_scope"));

    // 3. Modifying the binary after manifest load invalidates its SHA-256 and fails closed.
    std::fs::write(&wayloded_bin, b"#!/bin/sh\necho wayloded-TAMPERED\n").unwrap();
    let tampered_resp = handle_request(
        Request::Get {
            scope: Scope::TrustAnchor,
            key: "account-identity-ed25519-pub".into(),
            role_token: None,
        },
        &wayloded_peer,
        &policy,
        &store,
    );
    assert!(
        !tampered_resp.ok,
        "modified binary with changed SHA-256 must be rejected"
    );
    assert_eq!(tampered_resp.code.as_deref(), Some("forbidden_scope"));
    assert!(tampered_resp.value.is_none());

    // A digest mismatch is decisive: a plain path pin on the same binary does not override it.
    policy.pinned_binary_paths = vec![wayloded_bin.clone()];
    let tampered_path_pinned = handle_request(
        Request::Get {
            scope: Scope::TrustAnchor,
            key: "account-identity-ed25519-pub".into(),
            role_token: None,
        },
        &wayloded_peer,
        &policy,
        &store,
    );
    assert!(
        !tampered_path_pinned.ok,
        "--pin-binary must not override a failed --pin-manifest digest"
    );
    assert_eq!(
        tampered_path_pinned.code.as_deref(),
        Some("forbidden_scope")
    );

    // 4. DENIED_BINARIES are rejected even when listed in the pin manifest with a valid digest.
    let hook_peer = PeerIdentity {
        uid: policy.expected_uid,
        gid: 0,
        pid: Some(9203),
        exe_path: Some(denied_hook),
        exe_name: Some("waylode-hook".into()),
    };
    let hook_resp = handle_request(
        Request::Get {
            scope: Scope::ClaudeKey,
            key: "api_key".into(),
            role_token: None,
        },
        &hook_peer,
        &policy,
        &store,
    );
    assert!(!hook_resp.ok, "waylode-hook must be denied even if pinned");
    assert_eq!(hook_resp.code.as_deref(), Some("forbidden_scope"));

    // 5. Role tokens still take fail-closed precedence over --pin-manifest.
    let tokenized_bundle = SecretBundle::read_once(&mut Cursor::new(sample_bundle_json())).unwrap();
    let tokenized_store = SecretStore::new(tokenized_bundle);
    let tokenless_rejected = handle_request(
        Request::Get {
            scope: Scope::ClaudeKey,
            key: "api_key".into(),
            role_token: None,
        },
        &mcp_peer,
        &policy,
        &tokenized_store,
    );
    assert!(
        !tokenless_rejected.ok,
        "configured role_tokens must fail closed even with a valid pin manifest"
    );
    assert_eq!(tokenless_rejected.code.as_deref(), Some("forbidden_scope"));
}

#[test]
fn client_fd_socketpair_serves_portable_user_owned_daemons_without_filesystem_socket() {
    use waylode_cred_broker::supervisor::{BrokerSupervisor, DaemonRole};

    // Simulate a portable user-owned install under ~/.local/bin (non-root-owned dir).
    let dir = TestTempDir::new();
    let local_bin = dir.path().join(".local").join("bin");
    std::fs::create_dir_all(&local_bin).unwrap();
    let portable_broker = local_bin.join("waylode-cred-broker");
    std::fs::copy(env!("CARGO_BIN_EXE_waylode-cred-broker"), &portable_broker).unwrap();
    std::fs::set_permissions(&portable_broker, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Launch with zero --socket path and per-daemon bound socketpair descriptors.
    // Even though sample_bundle_json() configures per-scope role_tokens, supervised
    // socketpair clients authenticate via their immutable bound descriptor without
    // passing env-var role tokens.
    let mut supervisor = BrokerSupervisor::launch(
        &portable_broker,
        sample_bundle_json().as_bytes(),
        &[
            DaemonRole::Wayloded,
            DaemonRole::WaylodeMcp,
            DaemonRole::Manvi,
            DaemonRole::Admin,
        ],
    )
    .expect("launch broker with --client-fd bindings");

    // Verify no filesystem socket was created anywhere under the portable directory.
    for entry in std::fs::read_dir(dir.path()).unwrap().flatten() {
        assert_ne!(
            entry.path().extension().and_then(|e| e.to_str()),
            Some("sock"),
            "no filesystem socket should be created in --client-fd mode"
        );
    }

    let mut wayloded = supervisor
        .take_client_stream(DaemonRole::Wayloded)
        .expect("wayloded stream");
    let mut mcp = supervisor
        .take_client_stream(DaemonRole::WaylodeMcp)
        .expect("waylode-mcp stream");
    let mut manvi = supervisor
        .take_client_stream(DaemonRole::Manvi)
        .expect("manvi stream");
    let mut admin = supervisor
        .take_client_stream(DaemonRole::Admin)
        .expect("admin stream");

    for s in [&wayloded, &mcp, &manvi, &admin] {
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    }

    // 1. wayloded receives all four secret scopes without role_token, cannot rotate.
    let anchor = rpc(
        &mut wayloded,
        serde_json::json!({
            "op": "get",
            "scope": "trust_anchor",
            "key": "account-identity-ed25519-pub"
        }),
    );
    assert!(
        anchor.ok,
        "wayloded trust_anchor failed: {:?}",
        anchor.error
    );
    let expected_b64 = base64::engine::general_purpose::STANDARD.encode([0x11u8; 32]);
    assert_eq!(anchor.value.as_deref(), Some(expected_b64.as_str()));

    let wayloded_rotate = rpc(
        &mut wayloded,
        serde_json::json!({"op": "rotate", "bundle": {}}),
    );
    assert!(!wayloded_rotate.ok);
    assert_eq!(wayloded_rotate.code.as_deref(), Some("unauthorized"));

    // 2. waylode-mcp is bound strictly to claude_key,forge_token:
    //    succeeds on both without role_token, fails closed on trust_anchor and manvi_provider.
    let mcp_ping = rpc(&mut mcp, serde_json::json!({"op": "ping"}));
    assert!(mcp_ping.ok);
    assert_eq!(
        mcp_ping.scopes.unwrap(),
        vec!["claude_key".to_string(), "forge_token".to_string()]
    );

    let mcp_claude = rpc(
        &mut mcp,
        serde_json::json!({"op": "get", "scope": "claude_key", "key": "api_key"}),
    );
    assert!(mcp_claude.ok);
    assert_eq!(
        mcp_claude.value.as_deref(),
        Some("sk-ant-api03-BrokerTestKey0123456789abcdef")
    );

    let mcp_forge = rpc(
        &mut mcp,
        serde_json::json!({
            "op": "get",
            "scope": "forge_token",
            "key": "dev.vbcr.waylode.github/octocat"
        }),
    );
    assert!(mcp_forge.ok);
    assert_eq!(
        mcp_forge.value.as_deref(),
        Some("token-forge-broker-secret-012345")
    );

    for (forbidden_scope, key) in [
        ("trust_anchor", "account-identity-ed25519-pub"),
        ("manvi_provider", "anthropic"),
    ] {
        let denied_get = rpc(
            &mut mcp,
            serde_json::json!({"op": "get", "scope": forbidden_scope, "key": key}),
        );
        assert!(
            !denied_get.ok,
            "waylode-mcp must fail closed on {forbidden_scope} get"
        );
        assert_eq!(denied_get.code.as_deref(), Some("forbidden_scope"));
        assert!(denied_get.value.is_none());
        assert!(denied_get.values.is_none());

        let denied_exists = rpc(
            &mut mcp,
            serde_json::json!({"op": "exists", "scope": forbidden_scope, "key": key}),
        );
        assert!(
            !denied_exists.ok,
            "waylode-mcp must fail closed on {forbidden_scope} exists"
        );
        assert_eq!(denied_exists.code.as_deref(), Some("forbidden_scope"));
        assert!(denied_exists.present.is_none());
    }

    // 3. manvi is bound strictly to manvi_provider.
    let manvi_ok = rpc(
        &mut manvi,
        serde_json::json!({"op": "get", "scope": "manvi_provider", "key": "anthropic"}),
    );
    assert!(manvi_ok.ok);
    assert_eq!(
        manvi_ok
            .values
            .as_ref()
            .and_then(|m| m.get("ANTHROPIC_API_KEY"))
            .map(String::as_str),
        Some("sk-ant-api03-ManviBrokerKey0123456789abcdef")
    );

    let manvi_denied = rpc(
        &mut manvi,
        serde_json::json!({"op": "get", "scope": "claude_key", "key": "api_key"}),
    );
    assert!(!manvi_denied.ok);
    assert_eq!(manvi_denied.code.as_deref(), Some("forbidden_scope"));

    // 4. Dedicated admin descriptor rotates credentials in memory without role_token,
    //    cannot read secret scopes itself, and waylode-mcp observes the rotated key.
    let admin_read = rpc(
        &mut admin,
        serde_json::json!({"op": "get", "scope": "claude_key", "key": "api_key"}),
    );
    assert!(!admin_read.ok);
    assert_eq!(admin_read.code.as_deref(), Some("forbidden_scope"));

    let rotated = rpc(
        &mut admin,
        serde_json::json!({
            "op": "rotate",
            "bundle": {
                "claude_keys": {
                    "api_key": "sk-ant-api03-SocketpairRotated0123456789"
                }
            }
        }),
    );
    assert!(
        rotated.ok,
        "admin socketpair rotate failed: {:?}",
        rotated.error
    );
    assert_eq!(rotated.rotated, Some(true));

    let mcp_after = rpc(
        &mut mcp,
        serde_json::json!({"op": "get", "scope": "claude_key", "key": "api_key"}),
    );
    assert!(mcp_after.ok);
    assert_eq!(
        mcp_after.value.as_deref(),
        Some("sk-ant-api03-SocketpairRotated0123456789")
    );

    drop(wayloded);
    drop(mcp);
    drop(manvi);
    drop(admin);

    // 5. SIGTERM terminates cleanly.
    let status = supervisor.shutdown().expect("shutdown broker");
    assert!(
        status.success(),
        "broker should exit cleanly on SIGTERM (got {status:?})"
    );
}

#[test]
fn bound_socketpair_enforces_uid_and_denied_binaries_and_supervisor_isolates_children() {
    use waylode_cred_broker::server::{handle_request_with_scopes, BoundScopes};
    use waylode_cred_broker::supervisor::{spawn_agent_lane, BrokerSupervisor, DaemonRole};

    let bundle = SecretBundle::read_once(&mut Cursor::new(sample_bundle_json())).unwrap();
    let store = SecretStore::new(bundle);
    let policy = PeerPolicy::for_uid(1000);
    let all_scopes =
        BoundScopes::parse_csv("trust_anchor,claude_key,forge_token,manvi_provider,admin").unwrap();

    // 1. DENIED_BINARIES (including unlinked variants) are ALWAYS rejected on bound socketpairs.
    for denied in [
        "waylode-hook",
        "waylode-ptyd",
        "gitpulse-hook",
        "waylode-hook (deleted)",
        "waylode-ptyd (deleted)",
    ] {
        let peer = PeerIdentity {
            uid: 1000,
            gid: 1000,
            pid: Some(4242),
            exe_path: Some(format!("/home/user/.local/bin/{denied}").into()),
            exe_name: Some(denied.into()),
        };
        let ping =
            handle_request_with_scopes(Request::Ping, &peer, &policy, &store, Some(&all_scopes));
        assert!(!ping.ok, "{denied} must be denied Ping on bound socketpair");
        assert_eq!(ping.code.as_deref(), Some("unauthorized"));

        let get = handle_request_with_scopes(
            Request::Get {
                scope: Scope::ClaudeKey,
                key: "api_key".into(),
                role_token: None,
            },
            &peer,
            &policy,
            &store,
            Some(&all_scopes),
        );
        assert!(!get.ok, "{denied} must be denied Get on bound socketpair");
        assert_eq!(get.code.as_deref(), Some("forbidden_scope"));
        assert!(get.value.is_none());

        let rot = handle_request_with_scopes(
            Request::Rotate {
                bundle: Default::default(),
                role_token: None,
            },
            &peer,
            &policy,
            &store,
            Some(&all_scopes),
        );
        assert!(
            !rot.ok,
            "{denied} must be denied Rotate on bound socketpair"
        );
        assert_eq!(rot.code.as_deref(), Some("unauthorized"));
    }

    // 2. Wrong UID is ALWAYS rejected on bound socketpairs.
    let wrong_uid_peer = PeerIdentity {
        uid: 1001,
        gid: 1001,
        pid: Some(5001),
        exe_path: Some("/home/user/.local/bin/wayloded".into()),
        exe_name: Some("wayloded".into()),
    };
    let get = handle_request_with_scopes(
        Request::Get {
            scope: Scope::ClaudeKey,
            key: "api_key".into(),
            role_token: None,
        },
        &wrong_uid_peer,
        &policy,
        &store,
        Some(&all_scopes),
    );
    assert!(!get.ok);
    assert_eq!(get.code.as_deref(), Some("forbidden_scope"));

    // 3. Supervisor refuses to grant descriptors to denied binaries, sets FD + FD_ONLY
    //    for authorized daemons, and strips all broker env vars from agent-lane children.
    let mut supervisor = BrokerSupervisor::launch(
        Path::new(env!("CARGO_BIN_EXE_waylode-cred-broker")),
        sample_bundle_json().as_bytes(),
        &[DaemonRole::WaylodeMcp, DaemonRole::Manvi],
    )
    .expect("launch broker");

    for denied_bin in [
        "/usr/local/bin/waylode-hook",
        "/home/u/.local/bin/waylode-ptyd",
    ] {
        let mut cmd = std::process::Command::new(denied_bin);
        let err = supervisor
            .spawn_daemon(DaemonRole::WaylodeMcp, &mut cmd)
            .expect_err("denied binary must be refused a broker descriptor");
        assert!(err.contains("denied binary"), "unexpected error: {err}");
    }

    // Spawn an authorized child for Manvi and verify MANVI_CRED_BROKER_FD + FD_ONLY=1
    // are set, WAYLODE_CRED_BROKER_* are stripped, and the FD is actually open.
    let mut manvi_cmd = std::process::Command::new("/bin/sh");
    manvi_cmd
        .args([
            "-c",
            "printf 'FD=%s;FD_ONLY=%s;SOCK=%s;TOK=%s;WFD=%s\\n' \
             \"${MANVI_CRED_BROKER_FD:-}\" \
             \"${MANVI_CRED_BROKER_FD_ONLY:-}\" \
             \"${MANVI_CRED_BROKER_SOCKET:-}\" \
             \"${MANVI_CRED_BROKER_TOKEN:-}\" \
             \"${WAYLODE_CRED_BROKER_FD:-}\"",
        ])
        .env("MANVI_CRED_BROKER_SOCKET", "/tmp/leaked.sock")
        .env("MANVI_CRED_BROKER_TOKEN", "leaked-token")
        .env("WAYLODE_CRED_BROKER_FD", "99")
        .stdout(std::process::Stdio::piped());
    let manvi_out = supervisor
        .spawn_daemon(DaemonRole::Manvi, &mut manvi_cmd)
        .expect("spawn manvi")
        .wait_with_output()
        .expect("wait manvi");
    assert!(manvi_out.status.success());
    let manvi_stdout = String::from_utf8_lossy(&manvi_out.stdout);
    assert!(
        manvi_stdout.contains("FD_ONLY=1;SOCK=;TOK=;WFD="),
        "unexpected manvi env: {manvi_stdout}"
    );
    assert!(
        !manvi_stdout.starts_with("FD=;"),
        "MANVI_CRED_BROKER_FD must be populated: {manvi_stdout}"
    );

    // Spawn an agent-lane child and verify all broker env vars are stripped.
    let mut agent_cmd = std::process::Command::new("/bin/sh");
    agent_cmd
        .args([
            "-c",
            "printf 'W=%s:%s:%s:%s;M=%s:%s:%s:%s\\n' \
             \"${WAYLODE_CRED_BROKER_SOCKET:-}\" \
             \"${WAYLODE_CRED_BROKER_FD:-}\" \
             \"${WAYLODE_CRED_BROKER_TOKEN:-}\" \
             \"${WAYLODE_CRED_BROKER_FD_ONLY:-}\" \
             \"${MANVI_CRED_BROKER_SOCKET:-}\" \
             \"${MANVI_CRED_BROKER_FD:-}\" \
             \"${MANVI_CRED_BROKER_TOKEN:-}\" \
             \"${MANVI_CRED_BROKER_FD_ONLY:-}\"",
        ])
        .env("WAYLODE_CRED_BROKER_SOCKET", "/tmp/a.sock")
        .env("WAYLODE_CRED_BROKER_FD", "7")
        .env("WAYLODE_CRED_BROKER_TOKEN", "secret")
        .env("WAYLODE_CRED_BROKER_FD_ONLY", "1")
        .env("MANVI_CRED_BROKER_SOCKET", "/tmp/b.sock")
        .env("MANVI_CRED_BROKER_FD", "8")
        .env("MANVI_CRED_BROKER_TOKEN", "secret2")
        .env("MANVI_CRED_BROKER_FD_ONLY", "1")
        .stdout(std::process::Stdio::piped());
    let agent_out = spawn_agent_lane(&mut agent_cmd)
        .expect("spawn agent lane")
        .wait_with_output()
        .expect("wait agent lane");
    assert!(agent_out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&agent_out.stdout).trim(),
        "W=:::;M=:::"
    );

    let _ = supervisor.shutdown();
}

#[test]
fn strip_broker_env_removes_every_role_token_variable() {
    use waylode_cred_broker::supervisor::strip_broker_env;

    let token_vars = [
        "WAYLODE_CRED_BROKER_TOKEN",
        "WAYLODE_CRED_BROKER_TOKEN_TRUST_ANCHOR",
        "WAYLODE_CRED_BROKER_TOKEN_CLAUDE_KEY",
        "WAYLODE_CRED_BROKER_TOKEN_FORGE_TOKEN",
        "MANVI_CRED_BROKER_TOKEN",
    ];
    let mut cmd = std::process::Command::new("/bin/sh");
    for var in token_vars {
        cmd.env(var, "secret");
    }
    strip_broker_env(&mut cmd);
    for var in token_vars {
        assert!(
            cmd.get_envs().any(|(k, v)| k == var && v.is_none()),
            "{var} must be removed from agent-lane children"
        );
    }
}

#[test]
fn cli_version_and_invalid_client_fd_flags() {
    let bin = env!("CARGO_BIN_EXE_waylode-cred-broker");

    for flag in ["--version", "-V"] {
        let out = std::process::Command::new(bin)
            .arg(flag)
            .output()
            .expect("spawn --version");
        assert!(out.status.success(), "{flag} must exit 0");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.starts_with("waylode-cred-broker "),
            "unexpected version output: {stdout}"
        );
    }

    let invalid_cases: &[&[&str]] = &[
        &["--stdin"],
        &["--stdin", "--client-fd"],
        &["--stdin", "--client-fd", "4"],
        &["--stdin", "--client-fd", "2:claude_key"],
        &["--stdin", "--client-fd", "4:"],
        &["--stdin", "--client-fd", "4:claude_key,"],
        &["--stdin", "--client-fd", "4:unknown_scope"],
        &[
            "--stdin",
            "--client-fd",
            "4:claude_key",
            "--client-fd",
            "4:forge_token",
        ],
        &["--bundle-fd", "4", "--client-fd", "4:claude_key"],
        &["--stdin", "--client-fd", "99:claude_key"],
    ];

    for args in invalid_cases {
        let out = std::process::Command::new(bin)
            .args(*args)
            .output()
            .expect("spawn invalid args");
        assert_eq!(
            out.status.code(),
            Some(2),
            "args {args:?} must exit 2 (stderr: {})",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
