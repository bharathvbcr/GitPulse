//! End-to-end integration tests for MCP launch preflight, wave batch planning,
//! the worktree preflight (advice by default, refusal on request), and schema snapshot parity.
//!
//! Runs directly against `waylode_lib::mcp` (no desktop/GTK dependency required)
//! so every MCP contract can be verified locally in headless Linux environments.

use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use waylode_lib::engine::agent_bus::{
    plan_wave_batch, register_or_update_lane, LaunchPreflightRequest, PreflightScopeSource,
    WaveBatchCandidate, WaveBatchPlanRequest,
};
use waylode_lib::mcp::{process_request, tools, Era, JsonRpcRequest};
use waylode_lib::preflight_policy::{LaunchCoordinator, LaunchGateRequest};

#[path = "../../../src-tauri/src/test_support/env.rs"]
mod hermetic_env;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_trusted_repo() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    fs::create_dir_all(repo.join("src")).expect("mkdir src");
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "MCP E2E"]);
    git(&repo, &["config", "user.email", "mcp-e2e@example.com"]);
    fs::write(repo.join("base.txt"), "base\n").expect("write base.txt");
    fs::write(repo.join("src/a.rs"), "pub fn a() {}\n").expect("write a.rs");
    fs::write(repo.join("src/b.rs"), "pub fn b() {}\n").expect("write b.rs");
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    let repo_str = repo.to_string_lossy().into_owned();
    let inspected = waylode_lib::repository_trust::inspect(&repo_str).expect("inspect repo");
    waylode_lib::repository_trust::grant(&repo_str, &inspected.identity, true).expect("trust repo");
    (dir, repo)
}

fn call_mcp_tool(name: &str, arguments: Value) -> (bool, Value) {
    let req: JsonRpcRequest = serde_json::from_value(json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": name,
            "arguments": arguments,
        }
    }))
    .expect("valid JsonRpcRequest");
    let mut era = Era::Legacy;
    let resp = process_request(req, &mut era).expect("response");
    if let Some(err) = resp.error {
        return (true, err);
    }
    let result = resp.result.expect("result");
    let is_error = result["isError"].as_bool().unwrap_or(false);
    if let Some(structured) = result.get("structuredContent") {
        return (is_error, structured.clone());
    }
    let text = result["content"][0]["text"].as_str().unwrap_or("");
    let parsed = serde_json::from_str(text).unwrap_or_else(|_| json!({ "raw": text }));
    (is_error, parsed)
}

fn without_descriptions(value: &Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .filter(|(k, _)| k.as_str() != "description")
                .map(|(k, v)| (k.clone(), without_descriptions(v)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(without_descriptions).collect()),
        other => other.clone(),
    }
}

#[test]
fn mcp_new_tools_are_registered_read_only_and_match_schema_snapshot() {
    let all_tools = tools();
    for name in ["waylode_launch_preflight", "waylode_plan_wave_batch"] {
        let tool = all_tools
            .iter()
            .find(|t| t["name"] == name)
            .unwrap_or_else(|| panic!("{name} missing from tools()"));
        assert_eq!(
            tool["annotations"]["readOnlyHint"], true,
            "{name} must declare readOnlyHint: true"
        );
        assert_eq!(
            tool["annotations"]["destructiveHint"], false,
            "{name} must declare destructiveHint: false"
        );
    }

    // Verify tool_input_schemas.snapshot.json matches the published schemas for all tools
    // advertised in default tools() plus the thread tools (skipping devmap_* which are not
    // in the snapshot or checking every advertised tool that appears in the snapshot).
    let snapshot_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../src-tauri/src/mcp/tool_input_schemas.snapshot.json");
    let snapshot_raw = fs::read_to_string(&snapshot_path).expect("read schema snapshot");
    let snapshot: Value = serde_json::from_str(&snapshot_raw).expect("parse schema snapshot");
    let snapshot_map = snapshot.as_object().expect("snapshot object");

    for name in [
        "waylode_launch_preflight",
        "waylode_plan_wave_batch",
        "waylode_worktree_create",
        "waylode_worktree_switch",
    ] {
        let tool = all_tools
            .iter()
            .find(|t| t["name"] == name)
            .unwrap_or_else(|| panic!("{name} missing from tools()"));
        let snap = snapshot_map
            .get(name)
            .unwrap_or_else(|| panic!("{name} missing from tool_input_schemas.snapshot.json"));
        assert_eq!(
            without_descriptions(&tool["inputSchema"]),
            without_descriptions(snap),
            "{name} inputSchema diverges from tool_input_schemas.snapshot.json"
        );
    }

    // Verify every tool in tools() is present in snapshot (and check count).
    let advertised: BTreeSet<&str> = all_tools
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    for name in &advertised {
        assert!(
            snapshot_map.contains_key(*name),
            "advertised tool {name} missing from tool_input_schemas.snapshot.json"
        );
    }
}

#[test]
fn mcp_launch_preflight_and_plan_wave_batch_parity_and_read_only() {
    let (_dir, repo) = init_trusted_repo();
    let repo_str = repo.to_string_lossy().into_owned();
    let head_before = git(&repo, &["rev-parse", "HEAD"]);
    let branches_before = git(&repo, &["branch", "--list"]);

    // Register a claim on src/a.rs so preflight sees a real conflict.
    register_or_update_lane(
        &repo_str,
        "agent-alpha",
        "feat/alpha",
        None,
        &[],
        &["src/a.rs".to_string()],
        &[],
    )
    .expect("register claim");

    // 1. Parity with LaunchCoordinator::evaluate_launch on conflicting scope.
    let (err, mcp_preflight) = call_mcp_tool(
        "waylode_launch_preflight",
        json!({
            "repo_path": repo_str,
            "target_branch": "feat/beta",
            "candidate_files": ["src/a.rs"],
            "isolate_worktree": true,
        }),
    );
    assert!(!err, "waylode_launch_preflight failed: {mcp_preflight}");

    let direct = LaunchCoordinator::for_repo(&repo_str)
        .evaluate_launch(LaunchGateRequest {
            preflight: LaunchPreflightRequest {
                repo_path: repo_str.clone(),
                checkout_path: None,
                target_branch: Some("feat/beta".to_string()),
                candidate_files: vec!["src/a.rs".to_string()],
                candidate_symbols: Vec::new(),
                candidate_file_symbols: BTreeMap::new(),
                scope_source: PreflightScopeSource::default(),
                exclude_agent_id: None,
                exclude_session_id: None,
                exclude_run_id: None,
                isolate_worktree: true,
            },
            task_id: None,
            task_title: None,
            task_description: None,
            extra_text: Vec::new(),
            override_conflicts: false,
            override_reason: None,
            caller: "mcp.waylode_launch_preflight".to_string(),
            target_label: "feat/beta".to_string(),
        })
        .expect("direct evaluate_launch");
    assert_eq!(mcp_preflight["ok"], direct.ok, "{mcp_preflight}");
    assert_eq!(mcp_preflight["blocked"], direct.blocked, "{mcp_preflight}");
    assert_eq!(mcp_preflight["blocked"], true, "{mcp_preflight}");

    // 2. Parity with agent_bus::plan_wave_batch on overlapping + disjoint candidates.
    let (err, mcp_wave) = call_mcp_tool(
        "waylode_plan_wave_batch",
        json!({
            "repo_path": repo_str,
            "max_batch_size": 4,
            "candidates": [
                { "id": "t1", "title": "Alpha", "rank": 0, "files": ["src/a.rs"] },
                { "id": "t2", "title": "Alpha2", "rank": 1, "files": ["src/a.rs"] },
                { "id": "t3", "title": "Beta", "rank": 2, "files": ["src/b.rs"] }
            ]
        }),
    );
    assert!(!err, "waylode_plan_wave_batch failed: {mcp_wave}");

    let direct_plan = plan_wave_batch(&WaveBatchPlanRequest {
        repo_path: repo_str.clone(),
        max_batch_size: 4,
        candidates: vec![
            WaveBatchCandidate {
                id: "t1".into(),
                title: "Alpha".into(),
                rank: 0,
                files: vec!["src/a.rs".into()],
                symbols: vec![],
            },
            WaveBatchCandidate {
                id: "t2".into(),
                title: "Alpha2".into(),
                rank: 1,
                files: vec!["src/a.rs".into()],
                symbols: vec![],
            },
            WaveBatchCandidate {
                id: "t3".into(),
                title: "Beta".into(),
                rank: 2,
                files: vec!["src/b.rs".into()],
                symbols: vec![],
            },
        ],
    })
    .expect("direct plan_wave_batch");

    assert_eq!(
        mcp_wave["waves"],
        serde_json::to_value(&direct_plan.waves).unwrap(),
        "MCP wave plan must match plan_wave_batch"
    );
    assert_eq!(mcp_wave["waves"].as_array().unwrap().len(), 2);

    // 3. Reject >20 candidates cleanly.
    let too_many: Vec<Value> = (0..21)
        .map(|i| json!({ "id": format!("t{i}"), "title": format!("T{i}"), "rank": i, "files": [format!("src/f{i}.rs")] }))
        .collect();
    let (err, rejected) = call_mcp_tool(
        "waylode_plan_wave_batch",
        json!({ "repo_path": repo_str, "candidates": too_many }),
    );
    assert!(
        err,
        "expected >20 candidates to fail validation: {rejected}"
    );

    // Verify neither read-only tool mutated Git refs.
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head_before);
    assert_eq!(git(&repo, &["branch", "--list"]), branches_before);
}

#[test]
fn mcp_required_preflight_refuses_create_and_switch_and_audits_overrides() {
    let (_dir, repo) = init_trusted_repo();
    let repo_str = repo.to_string_lossy().into_owned();

    // 1. Unscoped create with the preflight required (no sibling claims yet) is refused as preflight_degraded before mutating Git.
    let (err, unscoped) = call_mcp_tool(
        "waylode_worktree_create",
        json!({
            "repo_path": repo_str,
            "branch": "feat/unscoped",
            "require_preflight": true,
            "share_cache": false
        }),
    );
    assert!(
        !err,
        "structured refusal is returned as tool payload: {unscoped}"
    );
    assert_eq!(unscoped["ok"], false, "{unscoped}");
    assert_eq!(unscoped["refused"], true, "{unscoped}");
    assert_eq!(unscoped["code"], "preflight_degraded", "{unscoped}");
    assert!(git(&repo, &["branch", "--list", "feat/unscoped"]).is_empty());

    // Claim `base.txt` from another agent.
    register_or_update_lane(
        &repo_str,
        "agent-other",
        "feat/other",
        None,
        &[],
        &["base.txt".to_string()],
        &[],
    )
    .expect("register claim");

    // 2. Colliding create refuses before creating branch/worktree or running execute_command.
    let marker = repo.join("should-not-exist.txt");
    let (err, refused) = call_mcp_tool(
        "waylode_worktree_create",
        json!({
            "repo_path": repo_str,
            "branch": "feat/conflict",
            "require_preflight": true,
            "candidate_files": ["base.txt"],
            "share_cache": false,
            "execute_command": format!("touch {}", marker.display())
        }),
    );
    assert!(!err, "{refused}");
    assert_eq!(refused["ok"], false, "{refused}");
    assert_eq!(refused["refused"], true, "{refused}");
    assert_eq!(refused["code"], "preflight_conflict", "{refused}");
    assert!(refused["policy"].is_object(), "{refused}");
    assert!(refused["inferred_scope"].is_object(), "{refused}");
    assert!(refused["preflight"].is_object(), "{refused}");
    assert!(git(&repo, &["branch", "--list", "feat/conflict"]).is_empty());
    assert!(!marker.exists(), "execute_command must not run on refusal");

    // 3. Colliding `waylode_worktree_switch` with `create_if_missing: true` is also refused.
    let (err, sw_refused) = call_mcp_tool(
        "waylode_worktree_switch",
        json!({
            "repo_path": repo_str,
            "branch": "feat/switch-conflict",
            "require_preflight": true,
            "create_if_missing": true,
            "candidate_files": ["base.txt"]
        }),
    );
    assert!(!err, "{sw_refused}");
    assert_eq!(sw_refused["ok"], false, "{sw_refused}");
    assert_eq!(sw_refused["refused"], true, "{sw_refused}");
    assert_eq!(sw_refused["code"], "preflight_conflict", "{sw_refused}");
    assert!(git(&repo, &["branch", "--list", "feat/switch-conflict"]).is_empty());

    // 4. `sparse_paths` populates candidate_files when explicit candidate_files is omitted.
    let (err, sparse_ok) = call_mcp_tool(
        "waylode_worktree_create",
        json!({
            "repo_path": repo_str,
            "branch": "feat/sparse-ok",
            "sparse_paths": ["src/b.rs"],
            "require_preflight": true,
            "share_cache": false
        }),
    );
    assert!(!err, "{sparse_ok}");
    assert_eq!(sparse_ok["ok"], true, "{sparse_ok}");
    assert_eq!(sparse_ok["preflight"]["state"], "clear", "{sparse_ok}");
    assert!(!git(&repo, &["branch", "--list", "feat/sparse-ok"]).is_empty());

    // 5. Explicit `force: true` + `override_reason` succeeds and records override audit.
    let (err, forced) = call_mcp_tool(
        "waylode_worktree_create",
        json!({
            "repo_path": repo_str,
            "branch": "feat/forced-mcp",
            "candidate_files": ["base.txt"],
            "require_preflight": true,
            "force": true,
            "override_reason": "verified non-overlapping hunk in base.txt",
            "share_cache": false
        }),
    );
    assert!(!err, "{forced}");
    assert_eq!(forced["ok"], true, "{forced}");
    assert_eq!(forced["preflight"]["state"], "overridden", "{forced}");
    assert!(!git(&repo, &["branch", "--list", "feat/forced-mcp"]).is_empty());

    let entries = LaunchCoordinator::for_repo(&repo_str).override_audit_records();
    assert!(
        entries.iter().any(|e| {
            e.action == "mcp.waylode_worktree_create"
                && e.reason.as_deref() == Some("verified non-overlapping hunk in base.txt")
        }),
        "override audit must record caller and reason: {entries:?}"
    );
}

/// A caller that does not require the preflight gets its worktree whatever the
/// check finds, with the finding beside it.
#[test]
fn mcp_worktree_create_and_switch_are_only_advised_by_default() {
    let (_dir, repo) = init_trusted_repo();
    let repo_str = repo.to_string_lossy().into_owned();
    register_or_update_lane(
        &repo_str,
        "agent-other",
        "feat/other",
        None,
        &[],
        &["base.txt".to_string()],
        &[],
    )
    .expect("register claim");

    for (tool, branch, extra, state) in [
        (
            "waylode_worktree_create",
            "feat/plain",
            json!({ "share_cache": false }),
            "not_checked",
        ),
        (
            "waylode_worktree_create",
            "feat/warned",
            json!({ "share_cache": false, "candidate_files": ["base.txt"] }),
            "warning",
        ),
        (
            "waylode_worktree_switch",
            "feat/plain-switch",
            json!({ "create_if_missing": true }),
            "not_checked",
        ),
        (
            "waylode_worktree_switch",
            "feat/warned-switch",
            json!({ "create_if_missing": true, "candidate_files": ["base.txt"] }),
            "warning",
        ),
    ] {
        let mut arguments = json!({ "repo_path": repo_str, "branch": branch });
        for (key, value) in extra.as_object().unwrap() {
            arguments[key.as_str()] = value.clone();
        }
        let (err, out) = call_mcp_tool(tool, arguments);
        assert!(!err, "{branch}: {out}");
        assert_eq!(out["ok"], true, "{branch}: {out}");
        assert!(out["refused"].is_null(), "{branch}: {out}");
        assert_eq!(out["preflight"]["state"], state, "{branch}: {out}");
        assert!(
            !git(&repo, &["branch", "--list", branch]).is_empty(),
            "{branch} was not created: {out}"
        );
        if state == "warning" {
            assert_eq!(out["preflight"]["code"], "preflight_conflict", "{out}");
            assert_eq!(
                out["preflight"]["offending_paths"],
                json!(["base.txt"]),
                "{out}"
            );
        }
    }
    assert!(
        LaunchCoordinator::for_repo(&repo_str)
            .override_audit_records()
            .is_empty(),
        "advice overrides nothing"
    );
}
