// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Two sweeps over every advertised MCP tool, pinned in both directions.
//!
//! Trust is decided per handler (`handle_tool_call` has no central gate), so the
//! only thing that keeps a handler honest is a sweep. The read sweep in
//! `repository_trust/admission_tests.rs` checks that an inert repository is
//! refused by exactly the listed read tools, but never what the *control* (a
//! repository that names a program) does not refuse. A read tool that skips the
//! check, or dies on a placeholder argument first, is "not refused" on both and
//! passes. These close that, and add the sweep the write tools never had.

use super::REPOSITORY_INDEPENDENT_WRITES;
use crate::procguard::LockedSpawn;
use crate::repository_trust::{inspect, refused, TrustScope};
use serde_json::{json, Value};
use std::path::Path;

fn init(dir: &Path) {
    let status = std::process::Command::new("git")
        .args(["init", "-q"])
        .arg(dir)
        .status_locked()
        .unwrap();
    assert!(status.success());
}

/// A plain `git init`: inert. (`test_support::git_in` would grant it trust.)
fn inert() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    init(dir.path());
    let scope = inspect(dir.path().to_str().unwrap()).unwrap().scope;
    assert_eq!(scope, TrustScope::Inert, "the fixture must be inert");
    dir
}

/// A repository whose own Git config names a program: refused for everything.
fn hostile() -> tempfile::TempDir {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    init(dir.path());
    std::fs::OpenOptions::new()
        .append(true)
        .open(dir.path().join(".git/config"))
        .unwrap()
        .write_all(b"[core]\n\thooksPath = hooks-elsewhere\n")
        .unwrap();
    let scope = inspect(dir.path().to_str().unwrap()).unwrap().scope;
    assert_eq!(scope, TrustScope::None, "the control must be refused");
    dir
}

/// Every required argument filled in, so the call reaches the handler: one that
/// stops at argument validation was never asked about trust.
fn arguments_for(tool: &Value, repo: &Path) -> Value {
    let name = tool["name"].as_str().unwrap();
    let mut arguments = json!({ "repo_path": repo.to_str().unwrap() });
    if name.ends_with("_wait") {
        arguments["timeout_ms"] = json!(1);
    }
    for required in tool["inputSchema"]["required"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let key = required.as_str().unwrap();
        if arguments.get(key).is_some() {
            continue;
        }
        let schema = &tool["inputSchema"]["properties"][key];
        arguments[key] = match (key, schema["type"].as_str()) {
            ("commit_sha", _) => json!("0".repeat(40)),
            ("commit", _) => json!("HEAD"),
            ("since", _) => json!("HEAD"),
            ("file" | "file_path" | "path", _) => json!("a.rs"),
            (_, Some("array")) => json!(["x"]),
            (_, Some("integer")) => json!(1),
            _ => json!("x"),
        };
    }
    arguments
}

/// Arguments a placeholder cannot supply: a tool that stops at its own
/// argument check was never asked about trust, and one that fails on a value the
/// generator invented would look "refused for the wrong reason". Merged over the
/// generated required arguments.
fn hand_arguments(name: &str) -> Option<Value> {
    Some(match name {
        // Optional in the schema, but with neither the handler answers before
        // it looks at the repository.
        "waylode_codeintel_blast" => json!({ "since": "HEAD" }),
        "devmap_blast" => json!({ "since": "HEAD" }),
        "waylode_agent_handoff" => json!({
            "from_peer": "claude:a", "to_peer": "agy:b", "title": "probe", "acceptance": ["probe"]
        }),
        "waylode_agent_result" => json!({
            "from_peer": "agy:b", "handoff_id": "ho-probe", "status": "blocked", "summary": "probe"
        }),
        // The list holds objects, which the placeholder is not.
        "waylode_campaign_create" => json!({
            "nodes": [
                { "id": "a1", "title": "A1", "launcher": "claude", "role": "author" },
                { "id": "v1", "title": "V1", "depends_on": ["a1"], "launcher": "codex", "role": "verifier" }
            ]
        }),
        "waylode_land_proposals" => json!({ "action": "list" }),
        "waylode_merge_tasks" => json!({
            "into_task_id": "gp-into", "reason": "probe", "sources": [{ "task_id": "gp-from" }]
        }),
        "waylode_terminal_adopt_pool" => json!({
            "pool_id": "pool-probe", "pool_token": "gpst_probe_0123456789abcdef"
        }),
        "waylode_thread_delegate" => json!({ "task": "probe", "agent": "claude" }),
        "waylode_worktree_merge_batch" => json!({ "lanes": [{ "branch": "feat/untrusted" }] }),
        // The list holds objects, which the placeholder is not.
        "waylode_plan_wave_batch" => json!({
            "candidates": [{ "id": "t1", "title": "probe", "rank": 0, "files": ["a.rs"] }]
        }),
        "waylode_pr_review" => json!({ "number": 1, "verdict": "approve", "body": "lgtm" }),
        "waylode_pr_merge" => {
            json!({ "number": 1, "method": "squash", "head_oid": "a".repeat(40) })
        }
        _ => return None,
    })
}

/// What a call answered, as one string.
fn answer(tool: &Value, repo: &Path) -> String {
    let name = tool["name"].as_str().unwrap();
    let mut arguments = arguments_for(tool, repo);
    if let Some(Value::Object(extra)) = hand_arguments(name) {
        for (key, value) in extra {
            arguments[key] = value;
        }
    }
    let outcome = crate::mcp::handle_tool_call(name, &arguments);
    let shown = match outcome {
        Ok(value) => value.to_string(),
        Err(message) => message,
    };
    assert!(
        !shown.starts_with("invalid arguments for"),
        "{name} was not asked about trust, its arguments were refused: {shown}"
    );
    shown
}

/// Advertised tools, by name: `read_only` picks the side.
fn advertised(read_only: bool) -> Vec<Value> {
    let mut tools: Vec<Value> = crate::mcp::tools()
        .into_iter()
        .filter(|tool| (tool["annotations"]["readOnlyHint"] == true) == read_only)
        .collect();
    tools.sort_by_key(|tool| tool["name"].as_str().unwrap().to_owned());
    tools
}

/// Delegation by agents starts off, and a tool its family refuses is never asked
/// about trust: on for as long as the two returned values are kept.
fn delegation_on() -> (
    crate::test_support::env::EnvBinding<'static>,
    tempfile::TempDir,
) {
    let dir = tempfile::tempdir().expect("settings dir");
    let file = dir.path().join("tools.json");
    std::fs::write(&file, r#"{"version":1,"mcp":{"delegation":true}}"#).expect("write tools.json");
    let env = crate::test_support::env::bind_env_owned(crate::test_support::env::env_serial())
        .set(crate::tool_config::TOOL_CONFIG_ENV, &file)
        .invalidating(crate::tool_config::invalidate_cache);
    (env, dir)
}

/// The task board lives in a profile database the tests must not share. The
/// board is created: on a machine with no board the task reads answer before
/// they are asked about the repository (`open_task_profile_readonly` is `None`),
/// which would make them look repository-independent when they are not.
fn board_profile() -> tempfile::TempDir {
    let profile = tempfile::tempdir().expect("profile dir");
    super::PROFILE_OVERRIDE
        .with(|cell| *cell.borrow_mut() = Some(profile.path().join("workbench.sqlite")));
    super::open_task_profile(true)
        .expect("create the fixture board")
        .expect("the fixture board exists");
    profile
}

/// Read tools that answer without opening the repository, so a repository that
/// names a program does not refuse them either. Each is a decision: a tool that
/// lands here is one nobody can mistake for a read that forgot its trust check.
const REPOSITORY_INDEPENDENT_READS: &[(&str, &str)] = &[
    (
        "waylode_awake_status",
        "reports the host's Keep Awake session; its repo_path is documented as ignored",
    ),
    (
        "waylode_host_load",
        "reports this host's load; nothing about any repository",
    ),
];

#[test]
fn every_read_tool_the_control_does_not_refuse_is_declared_repository_independent() {
    let _delegation = delegation_on();
    let _profile = board_profile();
    let hostile = hostile();
    let inert = inert();
    let mut not_refused = Vec::new();
    let mut inert_refused_but_not_hostile = Vec::new();
    for tool in advertised(true) {
        let name = tool["name"].as_str().unwrap().to_owned();
        let on_hostile = refused(&answer(&tool, hostile.path()));
        let on_inert = refused(&answer(&tool, inert.path()));
        if !on_hostile {
            not_refused.push(name.clone());
        }
        if on_inert && !on_hostile {
            inert_refused_but_not_hostile.push(name);
        }
    }
    assert_eq!(
        inert_refused_but_not_hostile,
        Vec::<String>::new(),
        "a tool the inert repository is refused by must be refused for the repository that names a program too"
    );
    let declared: Vec<&str> = REPOSITORY_INDEPENDENT_READS
        .iter()
        .map(|(name, _)| *name)
        .collect();
    assert_eq!(
        not_refused.iter().map(String::as_str).collect::<Vec<_>>(),
        declared,
        "read tools the control repository does not refuse: either a tool skipped its trust check, or died on \
         its arguments first (fix the arguments in hand_arguments), or it is repository-independent and belongs \
         in REPOSITORY_INDEPENDENT_READS with a reason"
    );
}

/// Every tool that is not read-only, called with an inert repository. Trust is
/// per handler, so the only protection against one admitting an inert
/// repository (the T-52 widening already did once) is that every write tool
/// refuses with the trust code here. The list of tools is the advertised one,
/// not a hand-kept one: a new write tool is swept the day it is registered.
#[test]
fn every_write_tool_is_refused_for_an_inert_repository() {
    let _delegation = delegation_on();
    let _profile = board_profile();
    let inert = inert();
    let mut admitted = Vec::new();
    for tool in advertised(false) {
        let name = tool["name"].as_str().unwrap().to_owned();
        if REPOSITORY_INDEPENDENT_WRITES
            .iter()
            .any(|(n, _)| *n == name)
        {
            continue;
        }
        if !refused(&answer(&tool, inert.path())) {
            admitted.push(name);
        }
    }
    assert_eq!(
        admitted,
        Vec::<String>::new(),
        "write tools that did not refuse an inert repository with the trust code"
    );
}

/// The hand table names only tools that exist, so a rename cannot leave a row
/// quietly sweeping nothing.
#[test]
fn the_hand_arguments_and_declared_reads_name_real_tools() {
    // The tool list depends on these two, and another test may set them.
    let _env = crate::test_support::env::bind_env_owned(crate::test_support::env::env_serial())
        .remove(super::NO_DEVMAP_ENV)
        .remove(super::LEGACY_NO_DEVMAP_ENV);
    let names: Vec<String> = crate::mcp::tools()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect();
    for stale in [
        "waylode_codeintel_blast",
        "devmap_blast",
        "waylode_agent_handoff",
        "waylode_agent_result",
        "waylode_campaign_create",
        "waylode_land_proposals",
        "waylode_merge_tasks",
        "waylode_terminal_adopt_pool",
        "waylode_thread_delegate",
        "waylode_worktree_merge_batch",
        "waylode_plan_wave_batch",
        "waylode_pr_review",
        "waylode_pr_merge",
    ] {
        assert!(
            names.iter().any(|name| name == stale),
            "{stale} is no longer advertised"
        );
        assert!(
            hand_arguments(stale).is_some(),
            "{stale} lost its hand arguments"
        );
    }
    for (name, _) in REPOSITORY_INDEPENDENT_READS {
        assert!(
            names.iter().any(|n| n == name),
            "{name} is no longer advertised"
        );
    }
    let write_names: Vec<String> = advertised(false)
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect();
    for (name, _) in REPOSITORY_INDEPENDENT_WRITES {
        assert!(
            write_names.iter().any(|n| n == name),
            "{name} is no longer an advertised write tool"
        );
        assert!(
            matches!(
                crate::tool_config::mcp_tool_gate(name),
                Some(crate::tool_config::McpGate::Families(_))
            ),
            "{name} skips the trust check, so it must sit behind a tool family the person enables"
        );
    }
}
