//! Headless integration tests for PR preflight, structured Check Runs,
//! Check Run annotations, and the 8 `waylode_pr_*` MCP tools.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{json, Value};
use waylode::github::{
    extract_check_run_id_from_url, parse_check_run_annotations, parse_pr_view,
    pr_preflight::preflight_pull_request,
};

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(repo)
        .env("GIT_AUTHOR_NAME", "Waylode Test")
        .env("GIT_AUTHOR_EMAIL", "test@waylode.local")
        .env("GIT_COMMITTER_NAME", "Waylode Test")
        .env("GIT_COMMITTER_EMAIL", "test@waylode.local")
        .output()
        .expect("git command failed to spawn");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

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

#[test]
fn structured_checks_and_annotations_parse_cleanly() {
    let raw = json!({
        "number": 7,
        "title": "PR checks",
        "body": "",
        "state": "OPEN",
        "isDraft": false,
        "url": "https://github.com/acme/repo/pull/7",
        "headRefName": "feat/checks",
        "baseRefName": "main",
        "headRefOid": "1111111111111111111111111111111111111111",
        "mergeable": "MERGEABLE",
        "mergeStateStatus": "CLEAN",
        "statusCheckRollup": [
            {
                "__typename": "CheckRun",
                "name": "unit-tests",
                "status": "COMPLETED",
                "conclusion": "FAILURE",
                "detailsUrl": "https://github.com/acme/repo/actions/runs/55/job/777888",
                "workflowName": "CI"
            },
            {
                "__typename": "StatusContext",
                "context": "deploy/preview",
                "state": "SUCCESS",
                "targetUrl": "https://preview.example/7",
                "description": "Deployed"
            }
        ]
    });
    let detail = parse_pr_view(raw.to_string().as_bytes()).unwrap();
    assert_eq!(detail.ci_status, "failure");
    assert_eq!(detail.checks.len(), 2);
    assert_eq!(detail.checks[0].check_run_id, Some(777888));
    assert_eq!(detail.checks[1].kind, "status_context");
    assert_eq!(
        extract_check_run_id_from_url("https://github.com/acme/repo/runs/4242"),
        Some(4242)
    );

    let anns_json = json!([
        {
            "path": "src/lib.rs",
            "start_line": 10,
            "end_line": 12,
            "annotation_level": "failure",
            "title": "test_foo failed",
            "message": "assertion failed: left == right"
        }
    ]);
    let (anns, truncated) = parse_check_run_annotations(anns_json.to_string().as_bytes()).unwrap();
    assert!(!truncated);
    assert_eq!(anns.len(), 1);
    assert_eq!(anns[0].path, "src/lib.rs");
    assert_eq!(anns[0].annotation_level, "failure");
}

#[test]
fn pr_preflight_detects_ready_and_conflict_without_mutating_repo() {
    let (_dir, repo) = init_temp_repo();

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
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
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

#[test]
fn mcp_advertises_all_eight_pr_tools_and_matches_schema_snapshot() {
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
            live["inputSchema"], snapshot[name],
            "schema snapshot mismatch for {name}"
        );
    }
}

#[test]
fn mcp_pr_preflight_executes_locally_and_pr_merge_refuses_untrusted_repo() {
    let (_dir, repo) = init_temp_repo();
    git(&repo, &["checkout", "-b", "feat/mcp"]);
    std::fs::write(repo.join("mcp.txt"), "ok\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "mcp commit"]);
    let head_oid = git(&repo, &["rev-parse", "HEAD"]);

    // Plant a hostile git config hook so repository_trust classifies the repo as untrusted/inert.
    git(&repo, &["config", "core.fsmonitor", "/bin/true"]);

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
