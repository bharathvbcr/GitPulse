//! Integration tests for PR orchestration control-plane wiring across MCP,
//! the headless `wl pr` CLI, and `triage_pr_batch` duplicate cluster enrichment.

mod common;

use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tempfile::TempDir;
use waylode_lib::github::orchestrate::PR_REF_PREFIX;
use waylode_lib::lappi::pr_triage::{triage_pr_batch, PrTriageBatchItemInput};
use waylode_lib::procguard::LockedSpawn;

fn snapshot_object_store(repo: &Path) -> Vec<(String, u64)> {
    fn walk(dir: &Path, root: &Path, out: &mut Vec<(String, u64)>) {
        for entry in fs::read_dir(dir).expect("read_dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                walk(&path, root, out);
            } else {
                let meta = fs::metadata(&path).expect("metadata");
                let rel = path.strip_prefix(root).unwrap().display().to_string();
                out.push((rel, meta.len()));
            }
        }
    }
    let objects = repo.join(".git").join("objects");
    let mut out = Vec::new();
    walk(&objects, &objects, &mut out);
    out.sort();
    out
}

fn init_repo_with_prs() -> (TempDir, PathBuf) {
    common::unmetered_spawns();
    let dir = TempDir::new().expect("tempdir");
    let repo = dir.path().to_path_buf();
    common::run_git(&repo, &["init", "-b", "main"]);
    common::run_git(&repo, &["config", "--local", "commit.gpgsign", "false"]);
    fs::write(repo.join("README.md"), "hello\n").unwrap();
    common::run_git(&repo, &["add", "README.md"]);
    common::run_git(&repo, &["commit", "-m", "initial"]);

    // PR #1: adds feature_a.txt
    create_pr_ref(&repo, "main", 1, "feature_a.txt", "alpha\n", "PR 1: alpha");
    // PR #2: exact patch-id duplicate of PR #1
    create_pr_ref(
        &repo,
        "main",
        2,
        "feature_a.txt",
        "alpha\n",
        "PR 2: duplicate alpha",
    );
    // PR #3: disjoint change in feature_b.txt
    create_pr_ref(&repo, "main", 3, "feature_b.txt", "beta\n", "PR 3: beta");

    (dir, repo)
}

fn create_pr_ref(
    repo: &Path,
    base: &str,
    pr_num: u64,
    file: &str,
    content: &str,
    msg: &str,
) -> String {
    common::run_git(repo, &["checkout", "--detach", base]);
    fs::write(repo.join(file), content).unwrap();
    common::run_git(repo, &["add", file]);
    common::run_git(repo, &["commit", "-m", msg]);
    let sha = waylode_lib::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
        .expect("rev-parse HEAD")
        .trim()
        .to_string();
    let refname = format!("{PR_REF_PREFIX}{pr_num}/head");
    common::run_git(repo, &["update-ref", &refname, &sha]);
    common::run_git(repo, &["checkout", "main"]);
    sha
}

fn call_mcp_stdio(requests: &[Value]) -> Vec<Value> {
    let bin = env!("CARGO_BIN_EXE_waylode-mcp");
    let mut child = Command::new(bin)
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

struct TrustGuard {
    repo: String,
}

impl TrustGuard {
    fn grant(repo: &str) -> Self {
        let preview = waylode_lib::repository_trust::inspect(repo).expect("inspect repo");
        waylode_lib::repository_trust::grant(repo, &preview.identity, true).expect("grant trust");
        Self {
            repo: repo.to_string(),
        }
    }
}

impl Drop for TrustGuard {
    fn drop(&mut self) {
        let _ = waylode_lib::repository_trust::revoke(&self.repo);
    }
}

fn extract_tool_json(resp: &Value) -> Value {
    let result = &resp["result"];
    assert_ne!(
        result.get("isError"),
        Some(&json!(true)),
        "expected tool success, got error: {resp}"
    );
    if let Some(structured) = result.get("structuredContent") {
        return structured.clone();
    }
    let text = result["content"][0]["text"]
        .as_str()
        .expect("text content in MCP response");
    serde_json::from_str(text).expect("valid JSON in MCP text content")
}

#[test]
fn mcp_advertises_and_executes_pr_orchestration_tools_with_fail_closed_guards() {
    let (_dir, repo) = init_repo_with_prs();
    let repo_str = repo.to_string_lossy().to_string();
    let _trust = TrustGuard::grant(&repo_str);

    let before_objects = snapshot_object_store(&repo);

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
                "name": "waylode_pr_sync",
                "arguments": { "repo_path": repo_str, "offline": true }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "waylode_pr_local_list",
                "arguments": { "repo_path": repo_str, "base_ref": "main" }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "waylode_pr_cluster",
                "arguments": { "repo_path": repo_str, "base_ref": "main" }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {
                "name": "waylode_pr_plan",
                "arguments": { "repo_path": repo_str, "base_ref": "main", "merge_method": "squash" }
            }
        }),
        // Fail-closed 1: missing approval_receipt
        json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "waylode_pr_execute",
                "arguments": { "repo_path": repo_str, "base_ref": "main", "plan_hash": "deadbeef" }
            }
        }),
        // Fail-closed 2: stale plan_hash
        json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "tools/call",
            "params": {
                "name": "waylode_pr_execute",
                "arguments": {
                    "repo_path": repo_str,
                    "base_ref": "main",
                    "plan_hash": "stale-plan-hash",
                    "approval_receipt": "rcpt-test-0001"
                }
            }
        }),
        // Fail-closed 3: admin: true
        json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": {
                "name": "waylode_pr_execute",
                "arguments": {
                    "repo_path": repo_str,
                    "base_ref": "main",
                    "plan_hash": "stale-plan-hash",
                    "approval_receipt": "rcpt-test-0001",
                    "admin": true
                }
            }
        }),
    ]);

    let after_objects = snapshot_object_store(&repo);
    assert_eq!(
        before_objects, after_objects,
        "local orchestration MCP calls must write zero objects to .git/objects"
    );

    // 1. Verify tool registration & annotations
    let tools = responses
        .iter()
        .find(|r| r.get("id") == Some(&json!(2)))
        .expect("tools/list")["result"]["tools"]
        .as_array()
        .expect("tools array");

    for read_name in [
        "waylode_pr_local_list",
        "waylode_pr_cluster",
        "waylode_pr_plan",
    ] {
        let tool = tools
            .iter()
            .find(|t| t["name"] == read_name)
            .unwrap_or_else(|| panic!("missing tool {read_name}"));
        assert_eq!(tool["annotations"]["readOnlyHint"], json!(true));
    }
    let sync_tool = tools
        .iter()
        .find(|t| t["name"] == "waylode_pr_sync")
        .expect("missing waylode_pr_sync");
    assert_eq!(sync_tool["annotations"]["readOnlyHint"], json!(false));
    assert_eq!(sync_tool["annotations"]["destructiveHint"], json!(false));

    let exec_tool = tools
        .iter()
        .find(|t| t["name"] == "waylode_pr_execute")
        .expect("missing waylode_pr_execute");
    assert_eq!(exec_tool["annotations"]["readOnlyHint"], json!(false));
    assert_eq!(exec_tool["annotations"]["destructiveHint"], json!(true));

    // 2. Verify JSON responses
    let sync_res = extract_tool_json(responses.iter().find(|r| r["id"] == json!(3)).unwrap());
    assert_eq!(sync_res["ok"], json!(true));
    assert_eq!(sync_res["offline"], json!(true));
    assert_eq!(sync_res["total_local_refs"], json!(3));

    let list_res = extract_tool_json(responses.iter().find(|r| r["id"] == json!(4)).unwrap());
    assert_eq!(list_res["ok"], json!(true));
    assert_eq!(list_res["total"], json!(3));

    let cluster_res = extract_tool_json(responses.iter().find(|r| r["id"] == json!(5)).unwrap());
    assert_eq!(cluster_res["ok"], json!(true));
    assert_eq!(cluster_res["total_prs"], json!(3));
    assert_eq!(cluster_res["duplicate_count"], json!(1));
    assert!(cluster_res["clusters"].is_array());
    assert!(cluster_res["advisory_clusters"].is_array());

    let plan_res = extract_tool_json(responses.iter().find(|r| r["id"] == json!(6)).unwrap());
    assert_eq!(plan_res["ok"], json!(true));
    assert_eq!(plan_res["ready_to_merge"], json!(2));
    assert_eq!(plan_res["duplicate_closures"], json!(1));
    assert!(
        !plan_res["plan_hash"]
            .as_str()
            .unwrap_or_default()
            .is_empty(),
        "plan_hash must be non-empty"
    );

    // 3. Verify fail-closed PrExecutionRefusal codes
    let exec_missing_rcpt =
        extract_tool_json(responses.iter().find(|r| r["id"] == json!(7)).unwrap());
    assert_eq!(exec_missing_rcpt["ok"], json!(false));
    assert_eq!(
        exec_missing_rcpt["refusal"]["code"],
        json!("missing_approval_receipt")
    );

    let exec_stale_hash =
        extract_tool_json(responses.iter().find(|r| r["id"] == json!(8)).unwrap());
    assert_eq!(exec_stale_hash["ok"], json!(false));
    assert_eq!(
        exec_stale_hash["refusal"]["code"],
        json!("plan_hash_mismatch")
    );

    let exec_admin = extract_tool_json(responses.iter().find(|r| r["id"] == json!(9)).unwrap());
    assert_eq!(exec_admin["ok"], json!(false));
    assert_eq!(
        exec_admin["refusal"]["code"],
        json!("admin_bypass_forbidden")
    );
}

#[test]
fn wl_cli_pr_subcommands_return_json_preserve_odb_and_enforce_exit_codes() {
    let (_dir, repo) = init_repo_with_prs();
    let repo_str = repo.to_string_lossy().to_string();
    let wl = env!("CARGO_BIN_EXE_wl");

    let run_wl = |args: &[&str]| {
        Command::new(wl)
            .args(args)
            .output_locked()
            .expect("failed to spawn wl")
    };

    // sync --offline --json -> exit 0
    let sync_out = run_wl(&["pr", "sync", "--repo", &repo_str, "--offline", "--json"]);
    assert_eq!(sync_out.status.code(), Some(0));
    let sync_json: Value = serde_json::from_slice(&sync_out.stdout).expect("sync json");
    assert_eq!(sync_json["ok"], json!(true));
    assert_eq!(sync_json["total_local_refs"], json!(3));

    let before_objects = snapshot_object_store(&repo);

    // list --json -> exit 0
    let list_out = run_wl(&[
        "pr", "list", "--repo", &repo_str, "--base", "main", "--json",
    ]);
    assert_eq!(list_out.status.code(), Some(0));
    let list_json: Value = serde_json::from_slice(&list_out.stdout).expect("list json");
    assert_eq!(list_json["ok"], json!(true));
    assert_eq!(list_json["total"], json!(3));

    // cluster --json -> exit 0
    let cluster_out = run_wl(&[
        "pr", "cluster", "--repo", &repo_str, "--base", "main", "--json",
    ]);
    assert_eq!(cluster_out.status.code(), Some(0));
    let cluster_json: Value = serde_json::from_slice(&cluster_out.stdout).expect("cluster json");
    assert_eq!(cluster_json["ok"], json!(true));
    assert_eq!(cluster_json["duplicate_count"], json!(1));
    assert!(cluster_json["advisory_clusters"].is_array());

    // plan --json -> exit 0
    let plan_out = run_wl(&[
        "pr",
        "plan",
        "--repo",
        &repo_str,
        "--base",
        "main",
        "--merge-method",
        "squash",
        "--json",
    ]);
    assert_eq!(plan_out.status.code(), Some(0));
    let plan_json: Value = serde_json::from_slice(&plan_out.stdout).expect("plan json");
    assert_eq!(plan_json["ok"], json!(true));
    assert_eq!(plan_json["ready_to_merge"], json!(2));
    assert_eq!(plan_json["duplicate_closures"], json!(1));

    let after_objects = snapshot_object_store(&repo);
    assert_eq!(
        before_objects, after_objects,
        "wl pr list/cluster/plan must not write to .git/objects"
    );

    // execute fail-closed -> exit 1 with typed refusal code
    let missing_rcpt = run_wl(&[
        "pr",
        "execute",
        "--repo",
        &repo_str,
        "--base",
        "main",
        "--plan-hash",
        "deadbeef",
        "--json",
    ]);
    assert_eq!(missing_rcpt.status.code(), Some(1));
    let missing_rcpt_json: Value =
        serde_json::from_slice(&missing_rcpt.stdout).expect("missing receipt json");
    assert_eq!(missing_rcpt_json["ok"], json!(false));
    assert_eq!(
        missing_rcpt_json["refusal"]["code"],
        json!("missing_approval_receipt")
    );

    let stale_hash = run_wl(&[
        "pr",
        "execute",
        "--repo",
        &repo_str,
        "--base",
        "main",
        "--plan-hash",
        "stale-hash",
        "--approval-receipt",
        "rcpt-1234",
        "--json",
    ]);
    assert_eq!(stale_hash.status.code(), Some(1));
    let stale_hash_json: Value =
        serde_json::from_slice(&stale_hash.stdout).expect("stale hash json");
    assert_eq!(
        stale_hash_json["refusal"]["code"],
        json!("plan_hash_mismatch")
    );

    let admin_refused = run_wl(&[
        "pr",
        "execute",
        "--repo",
        &repo_str,
        "--base",
        "main",
        "--plan-hash",
        "stale-hash",
        "--approval-receipt",
        "rcpt-1234",
        "--admin",
        "--json",
    ]);
    assert_eq!(admin_refused.status.code(), Some(1));
    let admin_json: Value = serde_json::from_slice(&admin_refused.stdout).expect("admin json");
    assert_eq!(
        admin_json["refusal"]["code"],
        json!("admin_bypass_forbidden")
    );

    // Invalid CLI args -> exit 2
    assert_eq!(run_wl(&["pr", "bogus"]).status.code(), Some(2));
    assert_eq!(run_wl(&["pr", "sync", "--pr", "0"]).status.code(), Some(2));
    assert_eq!(
        run_wl(&["pr", "plan", "--merge-method", "invalid"])
            .status
            .code(),
        Some(2)
    );
}

#[test]
fn triage_pr_batch_annotates_duplicate_cluster_membership() {
    let (_dir, repo) = init_repo_with_prs();
    let repo_str = repo.to_string_lossy().to_string();

    let report = triage_pr_batch(
        &repo_str,
        &[
            PrTriageBatchItemInput {
                number: 1,
                base_ref: Some("main".to_string()),
                head_ref: None,
                head_oid: None,
            },
            PrTriageBatchItemInput {
                number: 2,
                base_ref: Some("main".to_string()),
                head_ref: None,
                head_oid: None,
            },
            PrTriageBatchItemInput {
                number: 3,
                base_ref: Some("main".to_string()),
                head_ref: None,
                head_oid: None,
            },
        ],
    )
    .expect("triage_pr_batch succeeds");

    let pr1 = report.items.iter().find(|i| i.number == 1).unwrap();
    let pr2 = report.items.iter().find(|i| i.number == 2).unwrap();
    let pr3 = report.items.iter().find(|i| i.number == 3).unwrap();

    assert_eq!(pr1.duplicate_of, None);
    assert_eq!(pr1.duplicate_cluster_kind.as_deref(), Some("patch_id"));
    assert_eq!(pr1.duplicate_peers, vec![2]);

    assert_eq!(pr2.duplicate_of, Some(1));
    assert_eq!(pr2.duplicate_cluster_kind.as_deref(), Some("patch_id"));
    assert_eq!(pr2.duplicate_peers, vec![1]);
    assert!(pr2
        .reasons
        .iter()
        .any(|r| r.contains("Exact duplicate of PR #1")));

    assert_eq!(pr3.duplicate_of, None);
    assert_eq!(pr3.duplicate_cluster_kind, None);
    assert!(pr3.duplicate_peers.is_empty());
}
