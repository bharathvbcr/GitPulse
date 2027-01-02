#![cfg(unix)]
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

mod common;

use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use waylode_lib::cred_broker::{BrokerClient, BrokerHealth};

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
            while !stop_bg.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        if stop_bg.load(Ordering::SeqCst) {
                            break;
                        }
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                        let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
                        handle_conn(&mut stream, required_token);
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

fn handle_conn(stream: &mut UnixStream, required_token: &str) {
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
            serde_json::json!({"ok": true, "version": 1, "scopes": ["claude_key", "forge_token"]})
        }
        "get" => {
            let scope = req["scope"].as_str().unwrap_or("");
            let key = req["key"].as_str().unwrap_or("");
            let tok = req["role_token"].as_str().unwrap_or("");
            if tok != required_token {
                serde_json::json!({"ok": false, "code": "forbidden_scope", "error": "unauthorized role token"})
            } else {
                match (scope, key) {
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

#[test]
fn broker_client_serves_claude_and_forge_tokens_and_fails_closed_when_stopped() {
    common::unmetered_spawns();
    let dir = tempfile::TempDir::new().unwrap();
    let mut broker = MiniBroker::start(dir.path(), "tok-test-broker");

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
    assert!(client.exists_claude_key("api_key").unwrap());
    assert_eq!(
        client
            .fetch_forge_token("dev.vbcr.waylode.github", "octocat")
            .unwrap()
            .as_deref()
            .map(String::as_str),
        Some("forge-broker-token-0123456789")
    );

    // Unauthorized caller (wrong role token) is refused.
    let bad_client = BrokerClient::for_socket(broker.sock_path.clone(), Some("wrong-token".into()));
    assert!(bad_client.fetch_claude_key("api_key").is_err());

    // Stopping the broker causes claude_key / forge_token lookups to refuse cleanly.
    broker.stop_now();
    assert!(client.fetch_claude_key("api_key").is_err());
    assert!(client
        .fetch_forge_token("dev.vbcr.waylode.github", "octocat")
        .is_err());
}

struct ScopedMiniBroker {
    sock_path: PathBuf,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl ScopedMiniBroker {
    fn start(
        dir: &std::path::Path,
        trust_tok: &'static str,
        claude_tok: &'static str,
        forge_tok: &'static str,
    ) -> Self {
        let run_dir = dir.join("scoped-broker-run");
        std::fs::create_dir_all(&run_dir).unwrap();
        std::fs::set_permissions(&run_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let sock_path = run_dir.join("broker.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();
        std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600)).unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            while !stop_bg.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        if stop_bg.load(Ordering::SeqCst) {
                            break;
                        }
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                        let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
                        handle_scoped_conn(&mut stream, trust_tok, claude_tok, forge_tok);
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

impl Drop for ScopedMiniBroker {
    fn drop(&mut self) {
        self.stop_now();
    }
}

fn handle_scoped_conn(stream: &mut UnixStream, trust_tok: &str, claude_tok: &str, forge_tok: &str) {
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
        "ping" => serde_json::json!({
            "ok": true,
            "version": 1,
            "scopes": ["trust_anchor", "claude_key", "forge_token"]
        }),
        "get" | "exists" => {
            let scope = req["scope"].as_str().unwrap_or("");
            let key = req["key"].as_str().unwrap_or("");
            let tok = req["role_token"].as_str().unwrap_or("");
            let expected = match scope {
                "trust_anchor" => trust_tok,
                "claude_key" => claude_tok,
                "forge_token" => forge_tok,
                _ => "",
            };
            if expected.is_empty() || tok != expected {
                serde_json::json!({
                    "ok": false,
                    "code": "forbidden_scope",
                    "error": "invalid role token for scope"
                })
            } else if op == "exists" {
                serde_json::json!({"ok": true, "present": scope == "claude_key" && key == "api_key"})
            } else {
                match (scope, key) {
                    ("trust_anchor", "host-device-ed25519-seed") => {
                        serde_json::json!({"ok": true, "value": "11".repeat(32)})
                    }
                    ("claude_key", "api_key") => {
                        serde_json::json!({"ok": true, "value": "sk-ant-api03-ScopedKey0123456789"})
                    }
                    ("forge_token", "dev.vbcr.waylode.github/octocat") => {
                        serde_json::json!({"ok": true, "value": "forge-scoped-token-0123456789"})
                    }
                    _ => {
                        serde_json::json!({"ok": false, "code": "not_found", "error": "not found"})
                    }
                }
            }
        }
        _ => serde_json::json!({"ok": false, "code": "invalid_request", "error": "unknown op"}),
    };
    let out = serde_json::to_vec(&resp).unwrap();
    let _ = stream.write_all(&(out.len() as u32).to_be_bytes());
    let _ = stream.write_all(&out);
    let _ = stream.flush();
}

#[test]
fn broker_client_uses_distinct_per_scope_tokens_scrubs_env_and_fails_closed_cross_scope() {
    use waylode_lib::cred_broker::{
        clear_cached_env_tokens, ScopeRoleTokens, BROKER_SOCKET_ENV, BROKER_TOKEN_CLAUDE_KEY_ENV,
        BROKER_TOKEN_ENV, BROKER_TOKEN_FORGE_TOKEN_ENV, BROKER_TOKEN_TRUST_ANCHOR_ENV,
    };

    common::unmetered_spawns();
    let dir = tempfile::TempDir::new().unwrap();
    let broker = ScopedMiniBroker::start(
        dir.path(),
        "tok-trust-anchor-distinct",
        "tok-claude-key-distinct",
        "tok-forge-token-distinct",
    );

    clear_cached_env_tokens();
    std::env::set_var(BROKER_SOCKET_ENV, &broker.sock_path);
    std::env::set_var(BROKER_TOKEN_TRUST_ANCHOR_ENV, "tok-trust-anchor-distinct");
    std::env::set_var(BROKER_TOKEN_CLAUDE_KEY_ENV, "tok-claude-key-distinct");
    std::env::set_var(BROKER_TOKEN_FORGE_TOKEN_ENV, "tok-forge-token-distinct");
    std::env::set_var(BROKER_TOKEN_ENV, "tok-fallback-unused");

    // First from_env() loads all per-scope tokens into Zeroizing memory and scrubs env vars.
    let client = BrokerClient::from_env();
    for var in [
        BROKER_TOKEN_TRUST_ANCHOR_ENV,
        BROKER_TOKEN_CLAUDE_KEY_ENV,
        BROKER_TOKEN_FORGE_TOKEN_ENV,
        BROKER_TOKEN_ENV,
    ] {
        assert!(
            std::env::var_os(var).is_none(),
            "{var} must be scrubbed from process environment after load"
        );
    }

    assert_eq!(client.probe(), BrokerHealth::Ready);
    assert_eq!(
        *client
            .fetch_trust_anchor_32("host-device-ed25519-seed")
            .unwrap(),
        [0x11u8; 32]
    );
    assert_eq!(
        client
            .fetch_claude_key("api_key")
            .unwrap()
            .as_deref()
            .map(String::as_str),
        Some("sk-ant-api03-ScopedKey0123456789")
    );
    assert!(client.exists_claude_key("api_key").unwrap());
    assert_eq!(
        client
            .fetch_forge_token("dev.vbcr.waylode.github", "octocat")
            .unwrap()
            .as_deref()
            .map(String::as_str),
        Some("forge-scoped-token-0123456789")
    );

    // Subsequent from_env() calls still succeed from cached Zeroizing memory after env scrubbing.
    let client2 = BrokerClient::from_env();
    assert_eq!(
        client2
            .fetch_forge_token("dev.vbcr.waylode.github", "octocat")
            .unwrap()
            .as_deref()
            .map(String::as_str),
        Some("forge-scoped-token-0123456789")
    );

    // Fallback to WAYLODE_CRED_BROKER_TOKEN applies ONLY when a per-scope token is unset.
    clear_cached_env_tokens();
    std::env::set_var(BROKER_TOKEN_CLAUDE_KEY_ENV, "tok-claude-key-distinct");
    std::env::set_var(BROKER_TOKEN_ENV, "tok-forge-token-distinct");
    let partial_client = BrokerClient::from_env();
    assert!(std::env::var_os(BROKER_TOKEN_CLAUDE_KEY_ENV).is_none());
    assert!(std::env::var_os(BROKER_TOKEN_ENV).is_none());
    assert!(partial_client.fetch_claude_key("api_key").is_ok());
    assert!(partial_client
        .fetch_forge_token("dev.vbcr.waylode.github", "octocat")
        .is_ok());
    // trust_anchor receives fallback ("tok-forge-token-distinct") and fails closed cross-scope.
    assert!(partial_client
        .fetch_trust_anchor_32("host-device-ed25519-seed")
        .is_err());

    // Missing or cross-scope tokens fail closed (e.g. waylode-mcp without trust_anchor token).
    let mcp_only = BrokerClient::for_socket_with_tokens(
        broker.sock_path.clone(),
        ScopeRoleTokens {
            trust_anchor: None,
            claude_key: Some(zeroize::Zeroizing::new("tok-claude-key-distinct".into())),
            forge_token: Some(zeroize::Zeroizing::new("tok-forge-token-distinct".into())),
            fallback: None,
        },
    );
    assert!(mcp_only.fetch_claude_key("api_key").is_ok());
    assert!(mcp_only
        .fetch_forge_token("dev.vbcr.waylode.github", "octocat")
        .is_ok());
    assert!(mcp_only
        .fetch_trust_anchor_32("host-device-ed25519-seed")
        .is_err());

    // Debug formatting never leaks secret role tokens.
    let dbg = format!("{mcp_only:?}");
    assert!(!dbg.contains("tok-claude-key-distinct"));
    assert!(!dbg.contains("tok-forge-token-distinct"));

    std::env::remove_var(BROKER_SOCKET_ENV);
    clear_cached_env_tokens();
}
