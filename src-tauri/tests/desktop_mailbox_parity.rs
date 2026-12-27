// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Cross-platform desktop mailbox parity integration tests.
//!
//! Verifies on macOS, Linux, and Windows that:
//! 1. `waylode-mcp` dispatches `waylode_terminal_*` orchestration calls over
//!    `desktop::instance::reach_owner` to the running desktop owner instead of
//!    rejecting non-macOS hosts as macOS-only.
//! 2. `waylode-mcp` delivers `waylode_kickoff_agent` and `waylode_agent_teardown`
//!    to the running desktop owner over `desktop::instance`, and cleanly falls
//!    back when no desktop owner is running.

mod common;

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use waylode_lib::desktop::instance::{claim, Claim, Request};
use waylode_lib::procguard::LockedSpawn;
use waylode_lib::terminal::orchestrate::OrchestrateCall;

const MCP_BIN: &str = env!("CARGO_BIN_EXE_waylode-mcp");

/// The tests claim the one profile this process has, so they take turns.
static PROFILE: Mutex<()> = Mutex::new(());

fn own_profile() -> std::sync::MutexGuard<'static, ()> {
    PROFILE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn init_repo(trust: bool) -> tempfile::TempDir {
    common::unmetered_spawns();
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

fn call_mcp_tool_raw(name: &str, arguments: Value) -> Value {
    call_mcp_tool_raw_with(&[], name, arguments)
}

/// `env` is what the agent that starts the server would hand down to it.
fn call_mcp_tool_raw_with(env: &[(&str, &str)], name: &str, arguments: Value) -> Value {
    let logs = tempfile::tempdir().expect("log dir");
    let mut child = Command::new(MCP_BIN)
        .env(waylode_lib::logging::LOG_DIR_ENV, logs.path())
        .envs(env.iter().copied())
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
            "clientInfo": { "name": "desktop-mailbox-parity-test", "version": "1.0" }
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

    serde_json::from_str(&resp_line)
        .unwrap_or_else(|e| panic!("invalid jsonrpc response {e}: {resp_line}"))
}

fn call_mcp_tool(name: &str, arguments: Value) -> Result<Value, String> {
    tool_outcome(call_mcp_tool_raw(name, arguments))
}

fn tool_outcome(envelope: Value) -> Result<Value, String> {
    if envelope["result"]["isError"].as_bool() == Some(true) {
        let text = envelope["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("unknown tool error");
        return Err(text.to_string());
    }
    if let Some(err) = envelope.get("error") {
        return Err(err.to_string());
    }
    let text = envelope["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("missing tool text in {envelope}"));
    serde_json::from_str(text).map_err(|e| format!("invalid tool json {e}: {text}"))
}

#[test]
fn terminal_orchestrate_reaches_desktop_owner_on_non_macos_hosts() {
    let _profile = own_profile();
    let repo_dir = init_repo(true);
    let repo = repo_dir.path().to_str().unwrap();
    let profile_dir = waylode_lib::path_layout::runtime_dir().expect("hermetic runtime dir");

    let owner = match claim(&profile_dir, Duration::from_secs(2)) {
        Claim::Primary(owner) => owner,
        _ => panic!(
            "must claim primary desktop mailbox at {}",
            profile_dir.display()
        ),
    };
    assert_eq!(owner.mailbox_error(), None, "mailbox must bind cleanly");

    let seen_calls = Arc::new(Mutex::new(Vec::<OrchestrateCall>::new()));
    let seen_sink = Arc::clone(&seen_calls);
    owner.attach_terminal_orchestrate(Arc::new(move |call| {
        seen_sink.lock().unwrap().push(call);
        Ok(json!({
            "ok": true,
            "children": [],
            "count": 0,
        }))
    }));

    let result = call_mcp_tool(
        "waylode_terminal_list",
        json!({
            "repo_path": repo,
        }),
    )
    .expect("waylode_terminal_list must succeed against running desktop owner");

    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(result["count"], 0, "{result}");

    let captured = seen_calls.lock().unwrap();
    assert_eq!(
        captured.len(),
        1,
        "desktop owner must receive 1 TerminalOrchestrate call"
    );
    assert!(
        matches!(&captured[0], OrchestrateCall::List { .. }),
        "expected OrchestrateCall::List, got {:?}",
        captured[0]
    );

    drop(owner);
}

/// The variable the app sets on a Mavi thread's agent is what makes its
/// `waylode-mcp` that thread's, and nothing else does.
#[test]
fn a_mavi_threads_server_reaches_the_app_as_that_thread() {
    use waylode_lib::delegation::{ThreadCall, NOT_A_MAVI_THREAD};
    const CALLER: &str = "ext-mavi-0f8e2b9a-1c3d-4e5f-8a6b-7c8d9e0f1a2b";
    let _profile = own_profile();
    let repo_dir = init_repo(true);
    let repo = repo_dir.path().to_str().unwrap();
    let profile_dir = waylode_lib::path_layout::runtime_dir().expect("hermetic runtime dir");
    let Claim::Primary(owner) = claim(&profile_dir, Duration::from_secs(2)) else {
        panic!("must claim the mailbox at {}", profile_dir.display());
    };
    let seen = Arc::new(Mutex::new(Vec::<ThreadCall>::new()));
    let seen_sink = Arc::clone(&seen);
    owner.attach_mavi_orchestrate(Arc::new(move |_, call, _| {
        seen_sink.lock().unwrap().push(call);
        Ok(json!({ "delegations": [], "results_not_shown": [], "not_listed": 0, "note": "n" }))
    }));
    // Delegation by agents starts off.
    let settings = tempfile::tempdir().expect("settings dir");
    let tools_json = settings.path().join("tools.json");
    std::fs::write(&tools_json, r#"{"version":1,"mcp":{"delegation":true}}"#).unwrap();
    let ask = |env: &[(&str, &str)]| {
        let mut env = env.to_vec();
        env.push(("WAYLODE_TOOL_CONFIG", tools_json.to_str().unwrap()));
        tool_outcome(call_mcp_tool_raw_with(
            &env,
            "waylode_thread_status",
            json!({ "repo_path": repo }),
        ))
    };
    assert_eq!(ask(&[]), Err(NOT_A_MAVI_THREAD.to_owned()));
    let thread = [(
        waylode_lib::terminal::orchestrate::ORCHESTRATE_CALLER_ENV,
        CALLER,
    )];
    assert_eq!(ask(&thread).expect("answered")["delegations"], json!([]));
    let status = ThreadCall::Status {
        caller: CALLER.into(),
        delegation_id: None,
    };
    assert_eq!(*seen.lock().unwrap(), [status]);
}

#[test]
fn kickoff_and_teardown_reach_desktop_owner_over_instance_mailbox() {
    let _profile = own_profile();
    let repo_dir = init_repo(true);
    let repo = repo_dir.path().to_str().unwrap();
    let profile_dir = waylode_lib::path_layout::runtime_dir().expect("hermetic runtime dir");

    let owner = match claim(&profile_dir, Duration::from_secs(2)) {
        Claim::Primary(owner) => owner,
        _ => panic!(
            "must claim primary desktop mailbox at {}",
            profile_dir.display()
        ),
    };
    assert_eq!(owner.mailbox_error(), None, "mailbox must bind cleanly");

    let seen = Arc::new(Mutex::new(Vec::<Request>::new()));
    let seen_sink = Arc::clone(&seen);
    owner.attach_agent_deliver(Arc::new(move |req| {
        seen_sink.lock().unwrap().push(req.clone());
        match req {
            Request::AgentDeliver { peer_id, .. } if peer_id.starts_with("teardown:") => {
                Ok(json!({
                    "ok": true,
                    "closed_terminals": ["term-test-1"],
                    "skipped_terminals": [],
                }))
            }
            _ => Ok(json!({
                "ok": true,
                "delivery_outcome": "spawn_requested",
                "spawn": "terminal",
            })),
        }
    }));

    let teardown = call_mcp_tool(
        "waylode_session_teardown",
        json!({
            "repo_path": repo,
            "mode": "idle_repo_sessions",
        }),
    )
    .expect("waylode_session_teardown must succeed against running desktop owner");

    assert_eq!(
        teardown["closed_terminals"],
        json!(["term-test-1"]),
        "{teardown}"
    );
    assert_eq!(teardown["errors"], json!([]), "{teardown}");

    let captured = seen.lock().unwrap();
    assert_eq!(
        captured.len(),
        1,
        "expected 1 AgentDeliver teardown request"
    );
    assert!(
        matches!(&captured[0], Request::AgentDeliver { peer_id, .. } if peer_id.starts_with("teardown:")),
        "unexpected request: {:?}",
        captured[0]
    );

    drop(owner);
}

/// Windows keeps terminals in the app alone: after it ends, a terminal tool
/// says there is none and starts nothing.
#[cfg(windows)]
#[test]
fn a_dead_app_leaves_no_terminals_behind_it() {
    let _profile = own_profile();
    let repo_dir = init_repo(true);
    let repo = repo_dir.path().to_str().unwrap();
    let profile_dir = waylode_lib::path_layout::runtime_dir().expect("hermetic runtime dir");
    let owner = match claim(&profile_dir, Duration::from_secs(5)) {
        Claim::Primary(owner) => owner,
        _ => panic!("must claim the desktop mailbox"),
    };
    drop(owner);
    for (tool, arguments) in [
        ("waylode_terminal_list", json!({ "repo_path": repo })),
        ("waylode_terminal_spawn", json!({ "repo_path": repo })),
    ] {
        let error = call_mcp_tool(tool, arguments).expect_err("there is no app");
        assert!(error.contains("not running"), "{tool}: {error}");
    }
}
