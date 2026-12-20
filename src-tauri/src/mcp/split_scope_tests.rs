// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `split: "mine"` on `waylode_agent_peers` and `to_peer: "split:mine"` on `waylode_agent_send`,
//! end to end: peers registered through the real tool, a split published through the real store,
//! the caller named by its environment.

use super::handle_tool_call;
use crate::engine::agent_bus::split_groups::{self, SplitGroup};
use serde_json::{json, Value};

const CALLER_SID: &str = "11111111-2222-4333-8444-000000000001";
const CODEX_SID: &str = "11111111-2222-4333-8444-000000000002";
const AGY_SID: &str = "11111111-2222-4333-8444-000000000003";

fn trusted_git_repo() -> (tempfile::TempDir, String) {
    use crate::procguard::LockedSpawn;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().to_string_lossy().into_owned();
    let run = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .output_locked()
            .expect("git");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["init", "-q", "-b", "main", &path]);
    run(&["-C", &path, "config", "user.name", "Split Test"]);
    run(&["-C", &path, "config", "user.email", "split@example.com"]);
    run(&[
        "-C",
        &path,
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "initial",
    ]);
    crate::test_support::trust_repo(dir.path());
    (dir, path)
}

fn register(repo: &str, provider: &str, sid: &str, terminal: &str) -> String {
    let answer = handle_tool_call(
        "waylode_agent_register",
        &json!({
            "repo_path": repo,
            "provider": provider,
            "surface": "terminal",
            "provider_session_id": sid,
            "terminal_session_id": terminal,
            "pid": std::process::id(),
        }),
    )
    .expect("register");
    answer["peer"]["peer_id"]
        .as_str()
        .expect("peer id")
        .to_string()
}

/// Runs `call` as the agent in `terminal` (session `sid`), or with no terminal at all.
fn as_caller(terminal: Option<&str>, sid: &str, call: impl FnOnce() -> Value) -> Value {
    let serial = crate::test_support::env::env_serial();
    let env = crate::test_support::env::bind_env(&serial)
        .set("WAYLODE_SESSION_ID", sid)
        .set("GITPULSE_SESSION_ID", sid);
    let _env = match terminal {
        Some(t) => env
            .set("WAYLODE_TERMINAL_SESSION", t)
            .set("GITPULSE_TERMINAL_SESSION", t),
        None => env
            .remove("WAYLODE_TERMINAL_SESSION")
            .remove("GITPULSE_TERMINAL_SESSION"),
    };
    call()
}

fn as_caller_err(
    terminal: Option<&str>,
    sid: &str,
    call: impl FnOnce() -> Result<Value, String>,
) -> String {
    let serial = crate::test_support::env::env_serial();
    let env = crate::test_support::env::bind_env(&serial)
        .set("WAYLODE_SESSION_ID", sid)
        .set("GITPULSE_SESSION_ID", sid);
    let _env = match terminal {
        Some(t) => env
            .set("WAYLODE_TERMINAL_SESSION", t)
            .set("GITPULSE_TERMINAL_SESSION", t),
        None => env
            .remove("WAYLODE_TERMINAL_SESSION")
            .remove("GITPULSE_TERMINAL_SESSION"),
    };
    call().expect_err("expected a refusal")
}

fn ids(values: &[&str]) -> Vec<String> {
    values.iter().map(|v| v.to_string()).collect()
}

#[test]
fn split_scope_lists_and_reaches_only_the_callers_split_peers() {
    let (_dir, repo) = trusted_git_repo();
    let caller = register(&repo, "claude", CALLER_SID, "term-a");
    let codex = register(&repo, "codex", CODEX_SID, "term-b");
    let agy = register(&repo, "agy", AGY_SID, "term-c");
    split_groups::publish(
        &repo,
        "panel-test",
        ids(&["term-a", "term-b", "term-c", "term-d"]),
        vec![SplitGroup {
            group_id: "g1".into(),
            members: ids(&["term-a", "term-b", "term-d"]),
        }],
    )
    .expect("publish");

    let listed = as_caller(Some("term-a"), CALLER_SID, || {
        handle_tool_call(
            "waylode_agent_peers",
            &json!({ "repo_path": repo, "split": "mine" }),
        )
        .expect("peers")
    });
    assert_eq!(listed["ok"], true, "{listed}");
    let names: Vec<&str> = listed["peers"]
        .as_array()
        .expect("peers")
        .iter()
        .map(|p| p["peer_id"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(
        names,
        vec![codex.as_str()],
        "only the other pane's peer: {listed}"
    );
    assert_eq!(listed["split"]["state"], "in_split");
    assert_eq!(listed["split"]["group_id"], "g1");
    assert_eq!(listed["split"]["members"].as_array().map(Vec::len), Some(3));
    assert_eq!(listed["split"]["members"][0]["self"], true);
    assert_eq!(
        listed["split"]["unreachable_panes"], 1,
        "term-d runs no registered agent"
    );

    let sent = as_caller(Some("term-a"), CALLER_SID, || {
        handle_tool_call(
            "waylode_agent_send",
            &json!({ "repo_path": repo, "from_peer": caller, "to_peer": "split:mine", "body": "hello split" }),
        )
        .expect("send")
    });
    assert_eq!(sent["delivered_count"], 1, "{sent}");
    assert_eq!(sent["split_unreachable_panes"], json!(["term-d"]), "{sent}");
    let reached: Vec<&str> = sent["deliveries"]
        .as_array()
        .expect("deliveries")
        .iter()
        .filter_map(|d| d["to_peer"].as_str())
        .collect();
    assert!(reached.iter().all(|p| *p != agy && *p != caller), "{sent}");

    // The agy pane is listed by the panel but grouped with no one.
    let alone = as_caller(Some("term-c"), AGY_SID, || {
        handle_tool_call(
            "waylode_agent_peers",
            &json!({ "repo_path": repo, "split": "mine" }),
        )
        .expect("peers")
    });
    assert_eq!(alone["ok"], true);
    assert_eq!(alone["split"]["state"], "not_in_split");
    assert_eq!(alone["total"], 0);
    let refused = as_caller_err(Some("term-c"), AGY_SID, || {
        handle_tool_call(
            "waylode_agent_send",
            &json!({ "repo_path": repo, "from_peer": agy, "to_peer": "split:mine", "body": "anyone?" }),
        )
    });
    assert!(refused.contains("not_in_split"), "{refused}");
}

#[test]
fn an_unknown_split_fails_the_answer_instead_of_reading_as_no_peers() {
    let (_dir, repo) = trusted_git_repo();
    let caller = register(&repo, "claude", CALLER_SID, "term-a");
    register(&repo, "codex", CODEX_SID, "term-b");
    // Nothing published yet.
    let listed = as_caller(Some("term-a"), CALLER_SID, || {
        handle_tool_call(
            "waylode_agent_peers",
            &json!({ "repo_path": repo, "split": "mine" }),
        )
        .expect("peers")
    });
    assert_eq!(listed["ok"], false, "{listed}");
    assert_eq!(listed["split"]["state"], "unknown");
    assert!(
        listed["error"]
            .as_str()
            .unwrap_or_default()
            .starts_with("split_unknown"),
        "{listed}"
    );
    assert_eq!(listed["total"], 0);
    let refused = as_caller_err(Some("term-a"), CALLER_SID, || {
        handle_tool_call(
            "waylode_agent_send",
            &json!({ "repo_path": repo, "from_peer": caller, "to_peer": "split:mine", "body": "x" }),
        )
    });
    assert!(refused.contains("split_unknown"), "{refused}");
    // Without the scope the listing is unchanged.
    let plain = as_caller(Some("term-a"), CALLER_SID, || {
        handle_tool_call("waylode_agent_peers", &json!({ "repo_path": repo })).expect("peers")
    });
    assert!(plain.get("split").is_none());
    assert_eq!(plain["ok"], true);
}

#[test]
fn a_handoff_refuses_the_split_selector() {
    let (_dir, repo) = trusted_git_repo();
    let caller = register(&repo, "claude", CALLER_SID, "term-a");
    let refused = as_caller_err(Some("term-a"), CALLER_SID, || {
        handle_tool_call(
            "waylode_agent_handoff",
            &json!({
                "repo_path": repo,
                "from_peer": caller,
                "to_peer": "split:mine",
                "title": "Finish it",
                "acceptance": ["tests pass"],
            }),
        )
    });
    assert!(refused.contains("a handoff goes to one peer"), "{refused}");
}
