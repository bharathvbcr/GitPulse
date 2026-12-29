// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Cross-platform Unix `Request::AgentDeliver` integration tests (Study 008).
//!
//! Verifies on Linux and macOS that:
//! 1. `desktop::instance::claim` binds a `0700`/`0600` private Unix socket via
//!    `local_socket::bind_private` with peer UID verification.
//! 2. `waylode-mcp` (`reach_desktop_agent_deliver`) connects to the running
//!    desktop owner over the Unix socket and delivers `Request::AgentDeliver`
//!    wakeups instead of returning `None`.
//! 3. When no desktop owner is running, `waylode-mcp` falls back cleanly to
//!    the durable mailbox without failing the send.
//! 4. `desktop::serve_agent_deliver` enforces repository trust verification.

#![cfg(unix)]

mod common;

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use waylode_lib::desktop::instance::{claim, Claim, Request, SOCKET_FILE};
use waylode_lib::procguard::LockedSpawn;

const MCP_BIN: &str = env!("CARGO_BIN_EXE_waylode-mcp");

fn init_repo(trust: bool) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let run = |args: &[&str]| {
        let status = Command::new("git")
            .current_dir(dir.path())
            .args(args)
            .status_locked()
            .expect("git spawn");
        assert!(status.success(), "git {args:?} failed");
    };
    run(&["init", "-q", "-b", "main"]);
    run(&["config", "user.name", "Waylode Test"]);
    run(&["config", "user.email", "test@waylode.dev"]);
    std::fs::write(dir.path().join("README.md"), "hello\n").unwrap();
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "init"]);
    if trust {
        common::trust_repo(dir.path());
    }
    dir
}

fn call_mcp_tool(name: &str, arguments: Value) -> Value {
    let mut child = Command::new(MCP_BIN)
        .env(
            waylode_lib::logging::LOG_DIR_ENV,
            common::env::hermetic::root().join("logs"),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn_locked()
        .expect("spawn waylode-mcp");

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);

    let init_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "unix-agent-deliver-test", "version": "1.0" }
        }
    });
    writeln!(stdin, "{init_req}").unwrap();
    let mut init_line = String::new();
    reader.read_line(&mut init_line).unwrap();

    let call_req = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": name,
            "arguments": arguments
        }
    });
    writeln!(stdin, "{call_req}").unwrap();
    let mut resp_line = String::new();
    reader.read_line(&mut resp_line).unwrap();
    drop(stdin);
    let _ = child.wait();

    let envelope: Value = serde_json::from_str(&resp_line)
        .unwrap_or_else(|e| panic!("invalid jsonrpc response {e}: {resp_line}"));
    let text = envelope["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("missing tool text in {envelope}"));
    serde_json::from_str(text).unwrap_or_else(|e| panic!("invalid tool json {e}: {text}"))
}

#[test]
fn unix_mcp_process_delivers_live_agent_deliver_over_private_socket_and_falls_back_to_mailbox() {
    common::unmetered_spawns();
    let repo_dir = init_repo(true);
    let repo = repo_dir.path().to_str().unwrap();

    let profile_dir = waylode_lib::path_layout::runtime_dir().expect("hermetic runtime dir");

    let my_pid = std::process::id();
    let registered = call_mcp_tool(
        "waylode_agent_register",
        json!({
            "repo_path": repo,
            "provider": "claude",
            "surface": "terminal",
            "provider_session_id": "99999999-9999-4999-8999-999999999977",
            "role": "unix-target",
            "pid": my_pid,
        }),
    );
    let peer_id = registered["peer"]["peer_id"]
        .as_str()
        .unwrap_or_else(|| panic!("expected peer_id in {registered}"))
        .to_string();

    // 1. No desktop owner running -> falls back to durable mailbox cleanly.
    let fallback = call_mcp_tool(
        "waylode_agent_send",
        json!({
            "repo_path": repo,
            "from_peer": "agy:lead",
            "to_peer": peer_id,
            "body": "mailbox fallback on linux without desktop socket",
            "msg_id": "unix-e2e-fallback-1",
        }),
    );
    assert_eq!(fallback["mailbox"]["deposited"], true, "{fallback}");
    assert_eq!(
        fallback["delivery_outcome"], "queued_for_hook_boundary",
        "{fallback}"
    );

    // 2. Claim desktop owner Unix socket -> verify 0700 dir / 0600 socket permissions,
    //    then send via out-of-process `waylode-mcp` and confirm live `Request::AgentDeliver`.
    let owner = match claim(&profile_dir, Duration::from_secs(2)) {
        Claim::Primary(owner) => owner,
        _ => panic!(
            "must claim primary unix socket at {}",
            profile_dir.display()
        ),
    };
    let dir_mode = std::fs::metadata(&profile_dir)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    let sock_mode = std::fs::metadata(profile_dir.join(SOCKET_FILE))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(dir_mode, 0o700, "profile dir must be 0700");
    assert_eq!(sock_mode, 0o600, "instance.sock must be 0600");

    let seen = Arc::new(Mutex::new(Vec::<Request>::new()));
    let seen_sink = Arc::clone(&seen);
    owner.attach_agent_deliver(Arc::new(move |req| {
        seen_sink.lock().unwrap().push(req.clone());
        Ok(json!({
            "ok": true,
            "delivery_outcome": "woken_immediately",
            "channel": "managed",
        }))
    }));

    let live = call_mcp_tool(
        "waylode_agent_send",
        json!({
            "repo_path": repo,
            "from_peer": "agy:lead",
            "to_peer": peer_id,
            "body": "live unix socket wake",
            "msg_id": "unix-e2e-live-1",
        }),
    );
    assert_eq!(live["delivery_outcome"], "woken_immediately", "{live}");

    let captured = seen.lock().unwrap();
    assert_eq!(
        captured.len(),
        1,
        "desktop owner must receive 1 AgentDeliver"
    );
    match &captured[0] {
        Request::AgentDeliver { msg_id, .. } => {
            assert_eq!(msg_id, "unix-e2e-live-1");
        }
        other => panic!("unexpected request: {other:?}"),
    }

    drop(owner);
}

#[test]
fn serve_agent_deliver_rejects_untrusted_repository_on_unix() {
    common::unmetered_spawns();
    let untrusted = init_repo(false);
    let repo = untrusted.path().to_str().unwrap().to_string();

    let app = tauri::test::mock_builder()
        .manage(waylode_lib::desktop::DesktopState::default())
        .build(waylode_lib::context())
        .unwrap();

    let req = Request::AgentDeliver {
        id: "req-untrusted".into(),
        repo,
        peer_id: "claude:worker".into(),
        msg_id: "msg-untrusted".into(),
        spawn: None,
        provider: None,
        branch: None,
        prompt: None,
        task_id: None,
        caller_token: None,
        caller_session_id: None,
        caller_thread: None,
    };
    let err = waylode_lib::desktop::serve_agent_deliver(app.handle(), &req)
        .expect_err("serve_agent_deliver must refuse untrusted repository");
    let mentions_trust = err.to_lowercase().contains("trust");
    assert!(
        mentions_trust,
        "serve_agent_deliver error must explain repository trust refusal"
    );
}
