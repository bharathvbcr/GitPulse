//! Dispatch-level audit sweep for MCP actor verification.
//!
//! Every MCP write tool (`readOnlyHint != true`) that accepts an acting peer identifier
//! (`from_peer`, `from_agent`, `agent_id`, `peer_id`, `actor_peer`) must route through
//! [`super::a2a::require_trusted_caller`] (or [`super::a2a::require_trusted_deregister_caller`])
//! before mutating bus, lane, or peer state. Sweeping `crate::mcp::tools()` ensures a newly
//! added write tool cannot omit the caller identity check by accident.

use crate::engine::agent_bus;
use crate::procguard::LockedSpawn;
use serde_json::{json, Value};
use std::path::Path;
use std::process::{Child, Command};

const VICTIM_PEER: &str = "claude:victim";
const VICTIM_SESSION: &str = "11111111-1111-4111-8111-111111111111";

/// Schema property names that identify an acting peer on MCP write tools.
const ACTOR_PARAM_NAMES: &[&str] = &[
    "from_peer",
    "from_agent",
    "agent_id",
    "peer_id",
    "actor_peer",
];

/// Write tools that declare one of [`ACTOR_PARAM_NAMES`] for a non-actor purpose or use a
/// dedicated ownership check instead of `sender_spoof_refused`. Each entry must carry a
/// justification so no new write tool can slip past the sweep silently.
const NON_ACTOR_EXCEPTIONS: &[(&str, &str)] = &[
    (
        "waylode_agent_register",
        "peer_id names the peer record being registered/updated, guarded by PeerWriter ownership rules",
    ),
    (
        "waylode_agent_wait",
        "from_peer is an optional sender filter; the acting reader is for_peer checked via caller_may_acknowledge_reader",
    ),
];

struct LiveSleeper(Child);

impl LiveSleeper {
    fn spawn() -> Self {
        let child = Command::new("sleep")
            .arg("60")
            .spawn_locked()
            .expect("spawn sleep child for live foreign PID");
        Self(child)
    }

    fn pid(&self) -> u32 {
        self.0.id()
    }
}

impl Drop for LiveSleeper {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Registers a live session-bound victim peer owned by `victim_pid` (distinct from the current
/// test process) and seeds its lane claims directly via `agent_bus`.
fn seed_live_victim(repo: &Path, victim_pid: u32) {
    let repo_str = repo.to_str().unwrap();
    let registered = crate::mcp::handle_tool_call(
        "waylode_agent_register",
        &json!({
            "repo_path": repo_str,
            "peer_id": VICTIM_PEER,
            "provider": "claude",
            "surface": "terminal",
            "provider_session_id": VICTIM_SESSION,
            "pid": victim_pid,
            "branch": "main",
        }),
    )
    .expect("register victim peer");
    assert_eq!(registered["ok"], true, "{registered}");

    agent_bus::register_or_update_lane_with_conflicts(
        repo_str,
        VICTIM_PEER,
        "main",
        Some(repo_str),
        &[],
        &["src/owned.rs".to_string(), "src/keep.rs".to_string()],
        &[],
    )
    .expect("seed victim lane claims");
}

/// Builds valid arguments for a write tool, populating every actor parameter with `actor`.
fn spoof_arguments_for(tool: &Value, repo: &Path, actor: &str) -> Value {
    let name = tool["name"].as_str().unwrap();
    let mut args = json!({ "repo_path": repo.to_str().unwrap() });
    let props = tool["inputSchema"]["properties"].as_object();

    for required in tool["inputSchema"]["required"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let key = required.as_str().unwrap();
        if args.get(key).is_some() {
            continue;
        }
        let schema = &tool["inputSchema"]["properties"][key];
        args[key] = match (key, schema["type"].as_str()) {
            (k, _) if ACTOR_PARAM_NAMES.contains(&k) => json!(actor),
            ("to_peer" | "to_agent", _) => json!("claude:other"),
            ("thread_key", _) => json!("inert-thread"),
            ("branch", _) => json!("main"),
            ("files" | "claimed_files", _) => json!(["src/owned.rs"]),
            (_, Some("array")) => json!(["x"]),
            (_, Some("integer")) => json!(1),
            _ => json!("inert test"),
        };
    }

    // Tool-specific required semantics beyond JSON Schema `required`.
    match name {
        "waylode_agent_send" => {
            args["to_peer"] = json!("all");
            args["body"] = json!("baseline");
        }
        "waylode_agent_handoff" => {
            args["action"] = json!("offer");
            args["from_peer"] = json!(actor);
            args["to_peer"] = json!("claude:other");
            args["title"] = json!("inert handoff");
            args["acceptance"] = json!(["inert criterion"]);
        }
        "waylode_agent_result" => {
            args["from_peer"] = json!(actor);
            args["handoff_id"] = json!("ho-inert");
            args["status"] = json!("blocked");
            args["summary"] = json!("inert result");
        }
        "waylode_inbox_post" => {
            args["kind"] = json!("ask");
            args["thread_key"] = json!("inert-thread");
            args["body"] = json!("inert test");
        }
        "waylode_inbox_answer" => {
            args["thread_key"] = json!("inert-thread");
            args["body"] = json!("inert answer");
        }
        "waylode_inbox_withdraw" => {
            args["thread_key"] = json!("inert-thread");
            args["reason"] = json!("inert withdraw");
        }
        "waylode_claim_transfer" => {
            args["from_peer"] = json!(actor);
            args["to_peer"] = json!("claude:other");
            args["files"] = json!(["src/owned.rs"]);
        }
        "waylode_worktree_claim" => {
            args["agent_id"] = json!(actor);
            args["branch"] = json!("main");
            args["claimed_files"] = json!(["src/spoofed.rs"]);
        }
        "waylode_session_teardown" => {
            args["mode"] = json!("single");
            args["peer_id"] = json!(actor);
            args["dry_run"] = json!(false);
        }
        _ => {
            // For any newly added write tool declaring an optional actor parameter, supply it so
            // the handler is forced to verify it.
            if let Some(props) = props {
                for key in ACTOR_PARAM_NAMES {
                    if props.contains_key(*key) && args.get(*key).is_none() {
                        args[*key] = json!(actor);
                    }
                }
            }
        }
    }

    args
}

#[test]
fn every_write_tool_with_actor_parameter_rejects_spoofed_live_peer() {
    let repo = crate::test_support::git_repo();
    let sleeper = LiveSleeper::spawn();
    assert_ne!(sleeper.pid(), std::process::id());
    seed_live_victim(repo.path(), sleeper.pid());

    let mut actor_write_tools: Vec<Value> = crate::mcp::tools()
        .into_iter()
        .filter(|tool| tool["annotations"]["readOnlyHint"] != true)
        .filter(|tool| {
            tool["inputSchema"]["properties"]
                .as_object()
                .is_some_and(|props| ACTOR_PARAM_NAMES.iter().any(|k| props.contains_key(*k)))
        })
        .collect();
    actor_write_tools.sort_by_key(|t| t["name"].as_str().unwrap().to_owned());

    // Ensure every exception names a real advertised write tool with an actor parameter.
    for (exc, _) in NON_ACTOR_EXCEPTIONS {
        assert!(
            actor_write_tools
                .iter()
                .any(|t| t["name"].as_str() == Some(*exc)),
            "stale NON_ACTOR_EXCEPTIONS entry: {exc}"
        );
    }

    let mut checked = Vec::new();
    for tool in &actor_write_tools {
        let name = tool["name"].as_str().unwrap();
        if NON_ACTOR_EXCEPTIONS.iter().any(|(exc, _)| *exc == name) {
            continue;
        }
        let args = spoof_arguments_for(tool, repo.path(), VICTIM_PEER);
        let err = crate::mcp::handle_tool_call(name, &args).expect_err(&format!(
            "{name} must reject a spoofed caller acting as live bound peer {VICTIM_PEER}"
        ));
        assert!(
            !err.starts_with("invalid arguments for"),
            "{name} failed argument validation before reaching actor verification: {err}"
        );
        assert!(
            err.contains("sender_spoof_refused"),
            "{name} returned an error without sender_spoof_refused: {err}"
        );
        checked.push(name.to_string());
    }

    // Confirm all nine previously vulnerable handlers + baseline verified handlers were swept.
    for required_tool in [
        "waylode_agent_deregister",
        "waylode_agent_handoff",
        "waylode_agent_result",
        "waylode_agent_send",
        "waylode_claim_transfer",
        "waylode_inbox_answer",
        "waylode_inbox_post",
        "waylode_inbox_withdraw",
        "waylode_kickoff_agent",
        "waylode_session_teardown",
        "waylode_worktree_claim",
        "waylode_worktree_release",
        "waylode_worktree_send_message",
    ] {
        assert!(
            checked.iter().any(|n| n == required_tool),
            "expected {required_tool} to be covered by actor verification sweep"
        );
    }

    // Verify no bus, peer, or lane state was mutated by any spoofed call.
    let repo_str = repo.path().to_str().unwrap();
    let peers = agent_bus::list_reconciled_peers(repo_str).unwrap();
    assert!(
        peers.iter().any(|p| p.record.peer_id == VICTIM_PEER),
        "victim peer record must remain intact after spoofed calls"
    );
    let lanes = agent_bus::list_lanes(repo_str).unwrap();
    let victim_lane = lanes
        .iter()
        .find(|l| l.agent_id == VICTIM_PEER)
        .expect("victim lane claim must remain intact");
    assert_eq!(
        victim_lane.claimed_files,
        vec!["src/keep.rs".to_string(), "src/owned.rs".to_string()]
    );
    let page = agent_bus::read_thread_messages(repo_str, None, None, 0).unwrap();
    assert!(
        page.messages.is_empty(),
        "no bus messages should be written by spoofed callers: {:?}",
        page.messages
    );
}

#[test]
fn deregister_and_teardown_reject_spoofed_session_id_alias() {
    let repo = crate::test_support::git_repo();
    let sleeper = LiveSleeper::spawn();
    seed_live_victim(repo.path(), sleeper.pid());
    let repo_str = repo.path().to_str().unwrap();

    for (tool, args) in [
        (
            "waylode_agent_deregister",
            json!({
                "repo_path": repo_str,
                "peer_id": VICTIM_SESSION,
            }),
        ),
        (
            "waylode_session_teardown",
            json!({
                "repo_path": repo_str,
                "mode": "single",
                "peer_id": VICTIM_SESSION,
                "dry_run": false,
            }),
        ),
    ] {
        let err = crate::mcp::handle_tool_call(tool, &args)
            .expect_err(&format!("{tool} must reject session-id alias spoofing"));
        assert!(
            err.contains("sender_spoof_refused"),
            "{tool} returned unexpected error: {err}"
        );
    }

    let peers = agent_bus::list_reconciled_peers(repo_str).unwrap();
    assert!(peers.iter().any(|p| p.record.peer_id == VICTIM_PEER));
}

#[test]
fn exited_unbound_and_same_process_peers_remain_accessible() {
    let repo = crate::test_support::git_repo();
    let repo_str = repo.path().to_str().unwrap();

    // 1. Same-process live bound peer (desktop app acting for its own peers).
    crate::mcp::handle_tool_call(
        "waylode_agent_register",
        &json!({
            "repo_path": repo_str,
            "peer_id": "claude:same-proc",
            "provider": "claude",
            "surface": "terminal",
            "provider_session_id": "22222222-2222-4222-8222-222222222222",
            "pid": std::process::id(),
            "branch": "main",
        }),
    )
    .expect("register same-process peer");

    crate::mcp::handle_tool_call(
        "waylode_worktree_claim",
        &json!({
            "repo_path": repo_str,
            "agent_id": "claude:same-proc",
            "branch": "main",
            "claimed_files": ["src/a.rs"],
        }),
    )
    .expect("same-process claim");

    crate::mcp::handle_tool_call(
        "waylode_inbox_post",
        &json!({
            "repo_path": repo_str,
            "from_agent": "claude:same-proc",
            "thread_key": "same-proc-thread",
            "kind": "ask",
            "body": "ok",
        }),
    )
    .expect("same-process inbox_post");

    crate::mcp::handle_tool_call(
        "waylode_agent_deregister",
        &json!({
            "repo_path": repo_str,
            "peer_id": "claude:same-proc",
        }),
    )
    .expect("same-process deregister");

    // 2. Unbound peer (no provider_session_id).
    crate::mcp::handle_tool_call(
        "waylode_worktree_claim",
        &json!({
            "repo_path": repo_str,
            "agent_id": "claude:unbound",
            "branch": "main",
            "claimed_files": ["src/b.rs"],
        }),
    )
    .expect("unbound claim");

    crate::mcp::handle_tool_call(
        "waylode_worktree_release",
        &json!({
            "repo_path": repo_str,
            "agent_id": "claude:unbound",
        }),
    )
    .expect("unbound release");
}
