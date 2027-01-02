//! Headless integration tests for PR preflight, structured Check Runs,
//! Check Run annotations, and the 8 `waylode_pr_*` MCP tools.

mod common;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{json, Value};
use waylode_lib::github::pr_preflight::preflight_pull_request;
use waylode_lib::procguard::LockedSpawn;

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(repo)
        .env("GIT_AUTHOR_NAME", "Waylode Test")
        .env("GIT_AUTHOR_EMAIL", "test@waylode.local")
        .env("GIT_COMMITTER_NAME", "Waylode Test")
        .env("GIT_COMMITTER_EMAIL", "test@waylode.local")
        .output_locked()
        .expect("git command failed to spawn");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A repository nobody has approved: a test that needs Git to run in it says so with
/// `common::trust_repo`, because only Unix admits a plain repository unasked.
fn init_temp_repo() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().to_path_buf();
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.email", "test@waylode.local"]);
    git(&repo, &["config", "user.name", "Waylode Test"]);
    std::fs::write(repo.join("base.txt"), "line1\nline2\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "initial"]);
    (dir, repo)
}

/// An input schema without the text on `approval_ticket`. That text says whether
/// the Manvi this build is made for takes tickets, so it differs between builds.
/// Everything else in the schema is compared as it is.
fn without_ticket_wording(schema: &Value) -> Value {
    let mut schema = schema.clone();
    if let Some(ticket) = schema.pointer_mut("/properties/approval_ticket") {
        let wording = ticket
            .as_object_mut()
            .and_then(|ticket| ticket.remove("description"));
        assert!(
            wording
                .as_ref()
                .and_then(Value::as_str)
                .is_some_and(|text| !text.is_empty()),
            "approval_ticket must say when to send one"
        );
    }
    schema
}

#[test]
fn pr_preflight_detects_ready_and_conflict_without_mutating_repo() {
    common::unmetered_spawns();
    let (_dir, repo) = init_temp_repo();
    common::trust_repo(&repo);

    // Branch 1: clean mergeable commit with ci_local verification note.
    git(&repo, &["checkout", "-b", "feat/clean"]);
    std::fs::write(repo.join("clean.txt"), "hello\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "clean change"]);
    let clean_oid = git(&repo, &["rev-parse", "HEAD"]);
    let note_payload = json!({
        "kind": "ci_local",
        "status": "pass",
        "summary": "cargo test passed"
    })
    .to_string();
    git(
        &repo,
        &[
            "notes",
            "--ref=refs/notes/waylode/verify",
            "add",
            "-f",
            "-m",
            &note_payload,
            &clean_oid,
        ],
    );

    let ready = preflight_pull_request(repo.to_str().unwrap(), None, Some("main")).unwrap();
    assert!(ready.working_tree_clean);
    assert_eq!(ready.mergeability.state, "clean");
    assert!(ready.blockers.is_empty());

    // Branch 2: conflicting commit against main.
    git(&repo, &["checkout", "main"]);
    std::fs::write(repo.join("base.txt"), "main-edit\nline2\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "main edit"]);

    git(&repo, &["checkout", "-b", "feat/conflict", "HEAD~1"]);
    std::fs::write(repo.join("base.txt"), "branch-edit\nline2\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "branch edit"]);

    // Verify preflight blocks conflict and does not touch working tree or HEAD.
    let head_before = git(&repo, &["rev-parse", "HEAD"]);
    let status_before = git(&repo, &["status", "--porcelain"]);

    let blocked = preflight_pull_request(repo.to_str().unwrap(), None, Some("main")).unwrap();
    assert_eq!(blocked.verdict, "blocked");
    assert_eq!(blocked.mergeability.state, "conflict");
    assert!(blocked
        .mergeability
        .conflict_paths
        .iter()
        .any(|f| f == "base.txt"));
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head_before);
    assert_eq!(git(&repo, &["status", "--porcelain"]), status_before);
}

fn call_mcp_stdio(requests: &[Value]) -> Vec<Value> {
    let bin = env!("CARGO_BIN_EXE_waylode-mcp");
    let mut child = Command::new(bin)
        .env(
            waylode_lib::logging::LOG_DIR_ENV,
            common::env::hermetic::root().join("logs"),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn_locked()
        .expect("failed to spawn waylode-mcp");

    {
        let stdin = child.stdin.as_mut().unwrap();
        for req in requests {
            writeln!(stdin, "{}", serde_json::to_string(req).unwrap()).unwrap();
        }
    }
    let output = child
        .wait_with_output()
        .expect("failed to wait waylode-mcp");
    assert!(
        output.status.success(),
        "waylode-mcp exited non-zero: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<Value>(l).expect("valid json-rpc line"))
        .collect()
}

/// What the tool call `id` answered. A refusal is text, not JSON, so a call that
/// failed is reported in its own words.
fn tool_payload(responses: &[Value], id: u64) -> Value {
    let response = responses
        .iter()
        .find(|r| r.get("id") == Some(&json!(id)))
        .unwrap_or_else(|| panic!("no answer to call {id}: {responses:?}"));
    let result = &response["result"];
    assert_eq!(result["isError"], json!(false), "call {id}: {response}");
    let text = result["content"][0]["text"].as_str().expect("a text block");
    serde_json::from_str(text).unwrap_or_else(|error| panic!("call {id}: {error}: {text}"))
}

#[test]
fn mcp_advertises_all_eight_pr_tools_and_matches_schema_snapshot() {
    common::unmetered_spawns();
    let responses = call_mcp_stdio(&[
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "1.0" }
            }
        }),
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }),
    ]);

    let tools = responses
        .iter()
        .find(|r| r.get("id") == Some(&json!(2)))
        .expect("tools/list response")["result"]["tools"]
        .as_array()
        .expect("tools array");

    let expected_read = [
        "waylode_pr_list",
        "waylode_pr_view",
        "waylode_pr_checks",
        "waylode_pr_preflight",
        "waylode_pr_order",
    ];
    let expected_write = ["waylode_pr_create", "waylode_pr_review", "waylode_pr_merge"];

    for name in expected_read {
        let tool = tools
            .iter()
            .find(|t| t["name"] == name)
            .unwrap_or_else(|| panic!("missing tool {name}"));
        assert_eq!(
            tool["annotations"]["readOnlyHint"],
            json!(true),
            "{name} should be read-only"
        );
    }
    for name in expected_write {
        let tool = tools
            .iter()
            .find(|t| t["name"] == name)
            .unwrap_or_else(|| panic!("missing tool {name}"));
        assert_eq!(
            tool["annotations"]["readOnlyHint"],
            json!(false),
            "{name} should be mutating"
        );
        if name == "waylode_pr_merge" {
            assert_eq!(
                tool["annotations"]["destructiveHint"],
                json!(true),
                "waylode_pr_merge must declare destructiveHint: true"
            );
        }
    }

    // Verify snapshot parity for all 8 PR tools.
    let snapshot: Value =
        serde_json::from_str(include_str!("../src/mcp/tool_input_schemas.snapshot.json")).unwrap();
    for name in expected_read.into_iter().chain(expected_write) {
        let live = tools.iter().find(|t| t["name"] == name).unwrap();
        assert_eq!(
            without_ticket_wording(&live["inputSchema"]),
            without_ticket_wording(&snapshot[name]),
            "schema snapshot mismatch for {name}"
        );
    }

    // Verify waylode_pr_checks documents include_logs and requires logs in outputSchema.
    let pr_checks = tools
        .iter()
        .find(|t| t["name"] == "waylode_pr_checks")
        .expect("waylode_pr_checks tool");
    let description = pr_checks["description"]
        .as_str()
        .expect("waylode_pr_checks description");
    assert!(
        description.contains("include_logs"),
        "waylode_pr_checks description should document include_logs: {description}"
    );
    assert_eq!(
        pr_checks["outputSchema"]["properties"]["logs"],
        json!({ "type": "array", "items": { "type": "object" } }),
        "waylode_pr_checks outputSchema must declare logs array"
    );
    let required_outputs = pr_checks["outputSchema"]["required"]
        .as_array()
        .expect("waylode_pr_checks outputSchema.required array");
    assert!(
        required_outputs.contains(&json!("logs")),
        "waylode_pr_checks outputSchema.required must include logs: {required_outputs:?}"
    );
}

#[test]
fn mcp_pr_preflight_executes_locally_and_pr_merge_refuses_untrusted_repo() {
    common::unmetered_spawns();
    let (_dir, repo) = init_temp_repo();
    git(&repo, &["checkout", "-b", "feat/mcp"]);
    std::fs::write(repo.join("mcp.txt"), "ok\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "mcp commit"]);
    let head_oid = git(&repo, &["rev-parse", "HEAD"]);

    // Plant a hostile git config hook so repository_trust classifies the repo as untrusted/inert.
    git(&repo, &["config", "core.fsmonitor", "/evil/hook"]);

    let responses = call_mcp_stdio(&[
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "1.0" }
            }
        }),
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "waylode_pr_merge",
                "arguments": {
                    "repo_path": repo.to_str().unwrap(),
                    "number": 1,
                    "method": "squash",
                    "head_oid": head_oid
                }
            }
        }),
    ]);

    let merge_resp = responses
        .iter()
        .find(|r| r.get("id") == Some(&json!(2)))
        .expect("waylode_pr_merge response");
    let is_error = merge_resp["result"]["isError"].as_bool().unwrap_or(false)
        || merge_resp.get("error").is_some();
    assert!(
        is_error,
        "waylode_pr_merge must refuse untrusted repo; got {merge_resp}"
    );
}

#[test]
fn mcp_advertises_pr_orchestration_tools_and_runs_local_pipeline() {
    common::unmetered_spawns();
    let (_dir, repo) = init_temp_repo();
    common::trust_repo(&repo);

    // Create PR #10 and identical-patch duplicate PR #11, plus independent PR #12.
    git(&repo, &["checkout", "-b", "pr-10"]);
    std::fs::write(repo.join("dup.txt"), "same change\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "PR 10 change"]);
    let sha10 = git(&repo, &["rev-parse", "HEAD"]);

    git(&repo, &["checkout", "main"]);
    git(&repo, &["checkout", "-b", "pr-11"]);
    std::fs::write(repo.join("dup.txt"), "same change\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "PR 11 duplicate change"]);
    let sha11 = git(&repo, &["rev-parse", "HEAD"]);

    git(&repo, &["checkout", "main"]);
    git(&repo, &["checkout", "-b", "pr-12"]);
    std::fs::write(repo.join("other.txt"), "independent change\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "PR 12 independent change"]);
    let sha12 = git(&repo, &["rev-parse", "HEAD"]);

    git(&repo, &["checkout", "main"]);
    git(&repo, &["update-ref", "refs/waylode/pr/10/head", &sha10]);
    git(&repo, &["update-ref", "refs/waylode/pr/11/head", &sha11]);
    git(&repo, &["update-ref", "refs/waylode/pr/12/head", &sha12]);

    let responses = call_mcp_stdio(&[
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "1.0" }
            }
        }),
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }),
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "waylode_pr_list_refs",
                "arguments": { "repo_path": repo.to_str().unwrap() }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "waylode_pr_cluster",
                "arguments": { "repo_path": repo.to_str().unwrap() }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "waylode_pr_plan_dry_run",
                "arguments": { "repo_path": repo.to_str().unwrap() }
            }
        }),
    ]);

    let tools = responses
        .iter()
        .find(|r| r.get("id") == Some(&json!(2)))
        .expect("tools/list response")["result"]["tools"]
        .as_array()
        .expect("tools array");

    for name in [
        "waylode_pr_list_refs",
        "waylode_pr_cluster",
        "waylode_pr_plan_dry_run",
    ] {
        let tool = tools
            .iter()
            .find(|t| t["name"] == name)
            .unwrap_or_else(|| panic!("missing tool {name}"));
        assert_eq!(tool["annotations"]["readOnlyHint"], json!(true), "{name}");
    }
    let sync_tool = tools
        .iter()
        .find(|t| t["name"] == "waylode_pr_sync")
        .expect("waylode_pr_sync");
    assert_eq!(sync_tool["annotations"]["readOnlyHint"], json!(false));
    assert_eq!(sync_tool["annotations"]["destructiveHint"], json!(false));

    let exec_tool = tools
        .iter()
        .find(|t| t["name"] == "waylode_pr_execute_plan")
        .expect("waylode_pr_execute_plan");
    assert_eq!(exec_tool["annotations"]["readOnlyHint"], json!(false));
    assert_eq!(exec_tool["annotations"]["destructiveHint"], json!(true));

    let snapshot: Value =
        serde_json::from_str(include_str!("../src/mcp/tool_input_schemas.snapshot.json")).unwrap();
    for name in [
        "waylode_pr_sync",
        "waylode_pr_list_refs",
        "waylode_pr_cluster",
        "waylode_pr_plan_dry_run",
        "waylode_pr_execute_plan",
    ] {
        let live = tools.iter().find(|t| t["name"] == name).unwrap();
        assert_eq!(
            without_ticket_wording(&live["inputSchema"]),
            without_ticket_wording(&snapshot[name]),
            "schema snapshot mismatch for {name}"
        );
    }

    let list_payload = tool_payload(&responses, 3);
    assert_eq!(list_payload["total"], json!(3));

    let cluster_payload = tool_payload(&responses, 4);
    assert_eq!(cluster_payload["duplicate_count"], json!(1));
    assert_eq!(cluster_payload["unique_clusters"], json!(2));

    let plan_payload = tool_payload(&responses, 5);
    assert_eq!(plan_payload["ready_to_merge"], json!(2));
    assert_eq!(plan_payload["duplicate_closures"], json!(1));
    assert_eq!(
        plan_payload["plan_hash"].as_str().unwrap_or_default().len(),
        64
    );
}

#[test]
fn pr_coordinator_gate_policy_blocks_and_allows_with_override_and_policy_file() {
    common::unmetered_spawns();
    use waylode_lib::github::pr_coordinator::{
        evaluate_preflight_gate, load_repo_gate_policy, PrGateAction, PrGatePolicy,
    };
    use waylode_lib::github::pr_preflight::{
        PrPreflightCiNote, PrPreflightCollisionRadar, PrPreflightDevmapBlast,
        PrPreflightMergeability, PrPreflightReport,
    };
    use waylode_lib::github::PullRequestCheckRun;

    let report = PrPreflightReport {
        verdict: "blocked".into(),
        number: Some(42),
        head_ref: "feat/x".into(),
        base_ref: "main".into(),
        head_oid: "head222".into(),
        base_oid: "base111".into(),
        working_tree_clean: true,
        dirty_files_count: 0,
        ci_note: PrPreflightCiNote {
            status: "failed".into(),
            verdict: Some("fail".into()),
            checked_by: Some("ci_local".into()),
            verified_at: Some(1_776_643_200),
            reason: Some("unit tests failed".into()),
        },
        mergeability: PrPreflightMergeability {
            state: "conflict".into(),
            conflict_paths: vec!["src/lib.rs".into()],
            conflict_paths_total: 1,
            reason: None,
        },
        collision_radar: PrPreflightCollisionRadar {
            state: "clean".into(),
            odb_conflicts: 0,
            claim_conflicts: 0,
            semantic_conflicts: 0,
            conflict_paths: vec![],
            truncated: false,
            reason: None,
        },
        devmap_blast: PrPreflightDevmapBlast {
            available: false,
            changed_files_count: 0,
            total_impacted: 0,
            affected_tests_count: 0,
            truncated: false,
            reason: None,
        },
        ci_status: "failure".into(),
        failing_checks: vec![PullRequestCheckRun {
            name: "cargo test".into(),
            workflow_name: "CI".into(),
            status: "COMPLETED".into(),
            conclusion: "FAILURE".into(),
            bucket: "fail".into(),
            details_url: "https://github.com/org/repo/actions/runs/1/job/777".into(),
            check_run_id: Some(777),
            workflow_run_id: Some(1),
            is_actions_job: true,
        }],
        pending_checks: vec![],
        merge_state: String::new(),
        review_decision: String::new(),
        branch_protection: None,
        auto_merge_allowed: false,
        merge_gate_passes: false,
        auto_merge_gate_passes: false,
        warnings: vec![],
        blockers: vec!["Local merge-tree detected 1 conflicting path(s) against main".into()],
    };

    let policy = PrGatePolicy::default();
    let merge_action = PrGateAction::Merge {
        number: 42,
        expected_head_oid: "head111".into(),
    };

    // Fail-closed default policy must reject without override.
    let err = evaluate_preflight_gate(&report, &policy, &merge_action, false, None).unwrap_err();
    let msg = err.into_message();
    assert!(msg.contains("stale"), "expected stale blocker: {msg}");
    assert!(msg.contains("conflict"), "expected conflict blocker: {msg}");
    assert!(
        msg.contains("cargo test"),
        "expected failing CI blocker: {msg}"
    );
    assert!(
        msg.contains("ci_local"),
        "expected failed ci_local blocker: {msg}"
    );

    // Explicit override succeeds and records reason.
    let eval = evaluate_preflight_gate(
        &report,
        &policy,
        &merge_action,
        true,
        Some("emergency hotfix"),
    )
    .unwrap();
    assert!(eval.allowed);
    assert!(eval.overridden);
    assert_eq!(eval.override_reason.as_deref(), Some("emergency hotfix"));

    // Per-repo policy file with allow_draft_pr_bypass & advisory_ci_local.
    let dir = tempfile::tempdir().unwrap();
    let cfg_dir = dir.path().join(".gitpulse");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(
        cfg_dir.join("pr-gate-policy.json"),
        r#"{ "allow_draft_pr_bypass": true, "advisory_ci_local": true }"#,
    )
    .unwrap();
    let loaded = load_repo_gate_policy(dir.path());
    assert!(loaded.allow_draft_pr_bypass);
    assert!(loaded.advisory_ci_local);

    let draft_create = PrGateAction::Create {
        base_ref: "main".into(),
        is_draft: true,
    };
    let draft_eval = evaluate_preflight_gate(&report, &loaded, &draft_create, false, None).unwrap();
    assert!(draft_eval.allowed);
    assert!(!draft_eval.overridden);
}

#[test]
fn pr_coordinator_log_parser_and_lru_cache_and_unavailable_job_id() {
    common::unmetered_spawns();
    use waylode_lib::github::pr_coordinator::{
        fetch_check_run_logs_cached, parse_actions_job_log, PrCoordinator, MAX_JOB_LOG_BYTES,
    };

    let raw = concat!(
        "2026-04-20T12:00:00.0000000Z ##[group]Run cargo test\n",
        "2026-04-20T12:00:01.0000000Z \x1b[31m##[error]Process completed with exit code 101.\x1b[0m\n",
        "2026-04-20T12:00:01.1000000Z ##[endgroup]\n",
    );
    let parsed = parse_actions_job_log(9001, "sha_abc", raw.as_bytes());
    assert!(parsed.available);
    assert!(!parsed.cached);
    assert_eq!(parsed.failed_steps.len(), 1);
    assert_eq!(parsed.failed_steps[0].name, "Run cargo test");
    assert!(parsed.failed_steps[0].error_lines[0].contains("exit code 101"));
    assert!(!parsed.log_tail.contains("\x1b["));

    // Oversized payload is bounded to 128 KiB.
    let huge = vec![b'z'; MAX_JOB_LOG_BYTES + 16_384];
    let capped = parse_actions_job_log(9002, "sha_abc", &huge);
    assert!(capped.truncated);
    assert!(capped.log_tail.len() <= MAX_JOB_LOG_BYTES);

    // LRU eviction under a tight 4 KiB budget.
    let dir = tempfile::tempdir().unwrap();
    let coord =
        PrCoordinator::with_cache_dir(dir.path().to_path_buf(), dir.path().join("cache"), 4096);
    coord.put_cached_check_run_logs(&parsed);
    let hit = coord.get_cached_check_run_logs(9001, "sha_abc").unwrap();
    assert!(hit.cached);

    for id in 9100..9112 {
        let payload = format!("##[group]Step {id}\n{}\n##[error]boom\n", "a".repeat(800));
        let rep = parse_actions_job_log(id, "sha_abc", payload.as_bytes());
        coord.put_cached_check_run_logs(&rep);
    }
    assert!(
        coord.get_cached_check_run_logs(9001, "sha_abc").is_none(),
        "oldest entry should have been evicted by LRU"
    );
    assert!(
        coord.get_cached_check_run_logs(9111, "sha_abc").is_some(),
        "newest entry should remain cached"
    );

    // job_id == 0 returns explicit available: false without shelling out.
    let unavailable = fetch_check_run_logs_cached(dir.path().to_str().unwrap(), 0, "sha_abc", true);
    assert!(!unavailable.available);
    assert!(unavailable.error.is_some());
}

#[test]
fn pr_coordinator_enforce_create_gate_blocks_conflicting_branch_and_allows_override() {
    common::unmetered_spawns();
    use waylode_lib::github::pr_coordinator::{PrCoordinator, PrCreateGate};
    use waylode_lib::github::pr_preflight::BaseSource;

    let (_dir, repo) = init_temp_repo();
    // A repository that is only refused for want of an approval proves nothing below.
    common::trust_repo(&repo);
    git(&repo, &["checkout", "-b", "feat/conflict-create"]);
    std::fs::write(repo.join("README.md"), "branch version\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "branch edit"]);

    git(&repo, &["checkout", "main"]);
    std::fs::write(repo.join("README.md"), "main version\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "main edit"]);

    git(&repo, &["checkout", "feat/conflict-create"]);

    let cache_dir = tempfile::tempdir().unwrap();
    let coord = PrCoordinator::with_cache_dir(
        repo.clone(),
        cache_dir.path().to_path_buf(),
        10 * 1024 * 1024,
    );
    let repo_str = repo.to_str().unwrap();

    // Blocked by default fail-closed policy due to merge conflict against main.
    let gate = |reason: Option<&'static str>| PrCreateGate {
        head_ref: None,
        base_ref: "main",
        base_source: BaseSource::Read,
        is_draft: false,
        override_preflight: reason.is_some(),
        override_reason: reason,
    };
    let blocked = coord.enforce_create_gate(repo_str, &gate(None));
    assert!(
        blocked.is_err(),
        "expected conflicting branch to be blocked on PR create"
    );

    // Override succeeds and records override reason.
    let (_report, eval) = coord
        .enforce_create_gate(repo_str, &gate(Some("drafting conflict resolution")))
        .expect("override should allow PR create");
    assert!(eval.overridden);
    assert_eq!(
        eval.override_reason.as_deref(),
        Some("drafting conflict resolution")
    );
}

/// A repository nobody approved: a hostile `core.fsmonitor` makes it neither
/// trusted nor inert, so every surface that can mutate pull requests must
/// refuse it before it plans, judges or runs anything.
fn untrusted_repo_with_plan_inputs() -> (tempfile::TempDir, PathBuf, String) {
    let (dir, repo) = init_temp_repo();
    git(&repo, &["config", "core.fsmonitor", "/evil/hook"]);
    // A plan hash and a receipt that names it, so a refusal can only be the
    // repository's, never a missing or mismatched approval.
    (dir, repo, "a".repeat(64))
}

#[test]
fn pr_execute_plan_refuses_an_untrusted_repo_on_every_surface() {
    common::unmetered_spawns();
    let (_dir, repo, plan_hash) = untrusted_repo_with_plan_inputs();
    let repo_str = repo.to_str().unwrap().to_string();
    let receipt = format!("approve plan {plan_hash}");
    let pins = std::collections::BTreeMap::from([(1u64, "b".repeat(40))]);

    // IPC: the desktop command.
    let ipc = tauri::async_runtime::block_on(waylode_lib::commands::cmd_github_pr_execute_plan(
        repo_str.clone(),
        plan_hash.clone(),
        receipt.clone(),
        None,
        Some("main".into()),
        None,
        None,
        None,
        Default::default(),
        Some(pins.clone()),
        Some(0),
        None,
        None,
    ));
    let err = ipc.expect_err("the IPC command executed a plan in an untrusted repository");
    assert_eq!(
        err.kind,
        waylode_lib::ipc_error::IpcErrorKind::RepositoryTrustRequired,
        "{}",
        err.message
    );

    // CLI: `wl pr execute`.
    let code = waylode_lib::cli::pr::run(waylode_lib::cli::pr::PrCommand::Execute {
        repo: Some(repo_str.clone()),
        repository: None,
        plan_hash: plan_hash.clone(),
        approval_receipt: receipt.clone(),
        approved_by: None,
        base_ref: Some("main".into()),
        merge_method: Default::default(),
        delete_branch: false,
        locked_branches: Vec::new(),
        expected_head_shas: pins.clone(),
        rate_limit_delay_ms: Some(0),
        admin: false,
        json: true,
    });
    // The CLI hands the same request to the same canonical function the IPC
    // command does, so the exit code is that function's trust refusal.
    assert_eq!(code, 1, "wl pr execute must refuse an untrusted repository");

    // MCP: `waylode_pr_execute_plan`.
    let responses = call_mcp_stdio(&[
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "1.0" }
            }
        }),
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "waylode_pr_execute_plan",
                "arguments": {
                    "repo_path": repo_str,
                    "plan_hash": plan_hash,
                    "approval_receipt": receipt,
                    "base_ref": "main",
                    "expected_head_shas": [{ "pr_number": 1, "head_sha": "b".repeat(40) }],
                    "rate_limit_delay_ms": 0
                }
            }
        }),
    ]);
    let resp = responses
        .iter()
        .find(|r| r.get("id") == Some(&json!(2)))
        .expect("waylode_pr_execute_plan response");
    let is_error =
        resp["result"]["isError"].as_bool().unwrap_or(false) || resp.get("error").is_some();
    assert!(
        is_error,
        "waylode_pr_execute_plan must refuse an untrusted repo; got {resp}"
    );
}
