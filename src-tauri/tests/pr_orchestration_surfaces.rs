// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! End-to-end integration tests for consolidated PR orchestration surfaces:
//! - Batch triage (`triage_pr_batch_with_budget` + `waylode_pr_triage` MCP)
//! - Opt-in dry-run planning (`pr_order::attach_dry_run_plan` + `waylode_pr_order` MCP schema)
//! - Guarded execution (`waylode_pr_apply_plan` MCP + `wl pr apply` CLI)

mod common;

use serde_json::{json, Value};
use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::time::Duration;
use tempfile::TempDir;
use waylode_lib::cli::{self, pr as cli_pr};
use waylode_lib::github::orchestrate::{
    plan_dry_run, PrAdvisoryMatchKind, PrClusterMatchKind, PrExecuteResult, PrExecutionRefusal,
    PrMergeMethod, PrPlanRequest, PrRefusalCode, RemotePrExecutor, PR_REF_PREFIX,
};
use waylode_lib::github::pr_order::{attach_dry_run_plan, PrOrderEntry, PrOrderReport};
use waylode_lib::lappi::pr_triage::{triage_pr_batch_with_budget, PrTriageBatchItemInput};
use waylode_lib::mcp::{process_request, tools, Era, JsonRpcRequest, PROTOCOL_VERSION};

fn run_git_raw(cwd: &Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Test User")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test User")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output()
        .expect("spawn git");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
}

fn init_repo(trusted: bool) -> TempDir {
    common::unmetered_spawns();
    let dir = TempDir::new().expect("tempdir");
    run_git_raw(dir.path(), &["init", "-b", "main"]);
    run_git_raw(dir.path(), &["config", "--local", "user.name", "Test User"]);
    run_git_raw(
        dir.path(),
        &["config", "--local", "user.email", "test@example.com"],
    );
    run_git_raw(
        dir.path(),
        &["config", "--local", "commit.gpgsign", "false"],
    );
    fs::write(dir.path().join("calc.rs"), "pub fn base() -> i32 { 0 }\n").unwrap();
    run_git_raw(dir.path(), &["add", "calc.rs"]);
    run_git_raw(dir.path(), &["commit", "-m", "initial"]);
    if trusted {
        common::trust_repo(dir.path());
    }
    dir
}

fn create_pr_ref(repo: &Path, pr_num: u64, file: &str, content: &str, msg: &str) -> String {
    run_git_raw(repo, &["checkout", "--detach", "main"]);
    fs::write(repo.join(file), content).unwrap();
    run_git_raw(repo, &["add", file]);
    run_git_raw(repo, &["commit", "-m", msg]);
    let out = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(repo)
        .output()
        .expect("rev-parse HEAD");
    assert!(out.status.success());
    let sha = String::from_utf8(out.stdout).unwrap().trim().to_string();
    let refname = format!("{PR_REF_PREFIX}{pr_num}/head");
    run_git_raw(repo, &["update-ref", &refname, &sha]);
    run_git_raw(repo, &["checkout", "main"]);
    sha
}

fn call_mcp_tool(name: &str, arguments: Value) -> Result<Value, String> {
    let mut era = Era::Unknown;
    let resp = process_request(
        JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "tools/call".into(),
            params: json!({
                "name": name,
                "arguments": arguments,
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION,
                    "io.modelcontextprotocol/clientCapabilities": {}
                }
            }),
        },
        &mut era,
    )
    .expect("tools/call response");

    if let Some(err) = resp.error {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown MCP JSON-RPC error")
            .to_string();
        return Err(msg);
    }
    let result = resp.result.expect("result present");
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        let msg = result["content"][0]["text"]
            .as_str()
            .unwrap_or("unknown MCP error")
            .to_string();
        return Err(msg);
    }
    if let Some(structured) = result.get("structuredContent") {
        return Ok(structured.clone());
    }
    let text = result["content"][0]["text"].as_str().unwrap_or("{}");
    serde_json::from_str(text).map_err(|e| format!("invalid JSON response: {e}"))
}

struct MockExecutor {
    merges: Vec<(u64, String)>,
}

impl RemotePrExecutor for MockExecutor {
    fn merge_pr(
        &mut self,
        _repo: &Path,
        pr_number: u64,
        _method: PrMergeMethod,
        pinned_head_sha: &str,
        _delete_branch: bool,
    ) -> Result<String, PrExecutionRefusal> {
        self.merges.push((pr_number, pinned_head_sha.to_string()));
        Ok("merged".to_string())
    }

    fn close_duplicate_pr(
        &mut self,
        _repo: &Path,
        _pr_number: u64,
        _canonical_pr: u64,
        _patch_id: &str,
    ) -> Result<String, PrExecutionRefusal> {
        Ok("closed".to_string())
    }
}

#[test]
fn batch_triage_populates_exact_duplicates_and_advisory_clusters_within_budget() {
    let dir = init_repo(true);
    let repo = dir.path();

    let body_exact = r#"pub fn base() -> i32 { 0 }
pub fn compute_score(items: &[i64], factor: i64) -> i64 {
    let mut total: i64 = 1;
    for value in items {
        if *value > 0 {
            total += (*value) * factor + 2;
        } else {
            total -= *value;
        }
    }
    if total > 2000 {
        return 2000;
    }
    total
}
"#;
    let body_renamed = r#"pub fn base() -> i32 { 0 }
pub fn compute_score(entries: &[i64], weight: i64) -> i64 {
    let mut acc: i64 = 1;
    for elem in entries {
        if *elem > 0 {
            acc += (*elem) * weight + 2;
        } else {
            acc -= *elem;
        }
    }
    if acc > 2000 {
        return 2000;
    }
    acc
}
"#;

    let oid_10 = create_pr_ref(repo, 10, "calc.rs", body_exact, "pr 10");
    let oid_11 = create_pr_ref(repo, 11, "calc.rs", body_exact, "pr 11 duplicate");
    let oid_12 = create_pr_ref(repo, 12, "calc.rs", body_renamed, "pr 12 renamed");

    let inputs = vec![
        PrTriageBatchItemInput {
            number: 10,
            base_ref: Some("main".into()),
            head_ref: None,
            head_oid: Some(oid_10),
        },
        PrTriageBatchItemInput {
            number: 11,
            base_ref: Some("main".into()),
            head_ref: None,
            head_oid: Some(oid_11),
        },
        PrTriageBatchItemInput {
            number: 12,
            base_ref: Some("main".into()),
            head_ref: None,
            head_oid: Some(oid_12),
        },
    ];

    let report =
        triage_pr_batch_with_budget(repo.to_str().unwrap(), &inputs, Duration::from_secs(10), 4)
            .expect("batch triage succeeds");

    assert!(!report.budget_exhausted);
    let item_10 = report.items.iter().find(|i| i.number == 10).unwrap();
    let item_11 = report.items.iter().find(|i| i.number == 11).unwrap();
    let item_12 = report.items.iter().find(|i| i.number == 12).unwrap();

    assert_eq!(item_10.duplicate_of, None);
    assert_eq!(item_11.duplicate_of, Some(10));
    assert_eq!(
        item_11.cluster_match_kind,
        Some(PrClusterMatchKind::PatchId)
    );
    assert_eq!(
        item_12.duplicate_of, None,
        "Type-2 structural match must never be marked as an exact duplicate"
    );
    assert!(
        report.advisory_clusters.iter().any(|c| {
            c.canonical_pr == 10
                && c.related_prs.contains(&12)
                && c.match_kind == PrAdvisoryMatchKind::AstType2Structural
        }),
        "expected Type-2 advisory cluster linking #10 and #12: {:?}",
        report.advisory_clusters
    );

    // MCP waylode_pr_triage batch mode surfaces the same cluster metadata.
    let mcp_report = call_mcp_tool(
        "waylode_pr_triage",
        json!({
            "repo_path": repo.to_str().unwrap(),
            "batch": true,
            "base_ref": "main",
        }),
    )
    .expect("waylode_pr_triage batch mode succeeds");
    assert_eq!(mcp_report["mode"], "batch");
    let mcp_items = mcp_report["items"].as_array().expect("items array");
    let mcp_11 = mcp_items
        .iter()
        .find(|i| i["number"] == 11)
        .expect("PR 11 present");
    assert_eq!(mcp_11["duplicate_of"], 10);
    assert_eq!(mcp_11["cluster_match_kind"], "patch_id");
    assert!(
        mcp_report["advisory_clusters"]
            .as_array()
            .is_some_and(|arr| !arr.is_empty()),
        "MCP batch triage must include advisory_clusters: {mcp_report}"
    );

    // Zero wall budget degrades cleanly without failing.
    let expired = triage_pr_batch_with_budget(repo.to_str().unwrap(), &inputs, Duration::ZERO, 0)
        .expect("expired budget degrades cleanly");
    assert!(expired.budget_exhausted);
    assert!(expired.advisory_clusters.is_empty());
    assert!(expired.items.iter().all(|i| i.duplicate_of.is_none()));
}

#[test]
fn pr_order_opt_in_attaches_deterministic_dry_run_plan_and_degrades_on_budget_expiry() {
    let dir = init_repo(true);
    let repo = dir.path();

    let oid_10 = create_pr_ref(repo, 10, "a.txt", "pr 10\n", "pr 10");
    let oid_11 = create_pr_ref(repo, 11, "b.txt", "pr 11\n", "pr 11");

    let make_base_report = || PrOrderReport {
        ok: true,
        available: true,
        error: None,
        prs_total: 2,
        prs_analyzed: 2,
        pairs_total: 1,
        pairs_checked: 1,
        truncated: false,
        devmap_available: false,
        order: vec![
            PrOrderEntry {
                number: 10,
                title: "PR 10".into(),
                head_ref: "pr-10".into(),
                base_ref: "main".into(),
                head_oid: oid_10.clone(),
                url: String::new(),
                is_draft: false,
                rank: 1,
                depends_on: Vec::new(),
                conflicts_with: Vec::new(),
                changed_files_count: 1,
                unindexed_files_count: 0,
                in_cycle: false,
                fetch_error: None,
            },
            PrOrderEntry {
                number: 11,
                title: "PR 11".into(),
                head_ref: "pr-11".into(),
                base_ref: "main".into(),
                head_oid: oid_11.clone(),
                url: String::new(),
                is_draft: false,
                rank: 2,
                depends_on: Vec::new(),
                conflicts_with: Vec::new(),
                changed_files_count: 1,
                unindexed_files_count: 0,
                in_cycle: false,
                fetch_error: None,
            },
        ],
        conflicts: Vec::new(),
        dependencies: Vec::new(),
        cycles: Vec::new(),
        unindexed_files: Vec::new(),
        warnings: Vec::new(),
        from_cache: false,
        dry_run_plan: None,
        plan_hash: None,
    };

    // Default report omits dry_run_plan and plan_hash when serialized.
    let default_report = make_base_report();
    let default_json = serde_json::to_value(&default_report).unwrap();
    assert!(default_json.get("dry_run_plan").is_none());
    assert!(default_json.get("plan_hash").is_none());

    // Opt-in attaches a deterministic PrDryRunPlan with matching plan_hash.
    let mut r1 = make_base_report();
    attach_dry_run_plan(
        repo,
        &mut r1,
        None,
        &[10, 11],
        true,
        Duration::from_secs(10),
    );
    let plan1 = r1.dry_run_plan.clone().expect("dry_run_plan attached");
    assert_eq!(r1.plan_hash.as_deref(), Some(plan1.plan_hash.as_str()));
    assert_eq!(plan1.plan_hash.len(), 64);
    assert_eq!(plan1.ready_to_merge, 2);

    let mut r2 = make_base_report();
    attach_dry_run_plan(
        repo,
        &mut r2,
        None,
        &[10, 11],
        true,
        Duration::from_secs(10),
    );
    assert_eq!(r2.plan_hash, r1.plan_hash);

    // Zero budget degrades cleanly with a warning.
    let mut r_expired = make_base_report();
    attach_dry_run_plan(repo, &mut r_expired, None, &[10, 11], true, Duration::ZERO);
    assert!(r_expired.dry_run_plan.is_none());
    assert!(r_expired.plan_hash.is_none());
    assert!(r_expired
        .warnings
        .iter()
        .any(|w| w.contains("ORDER_TOTAL_BUDGET")));

    // MCP waylode_pr_order schema advertises include_dry_run_plan as an optional flag.
    let order_tool = tools()
        .into_iter()
        .find(|t| t["name"] == "waylode_pr_order")
        .expect("waylode_pr_order listed");
    assert!(
        order_tool["inputSchema"]["properties"]
            .get("include_dry_run_plan")
            .is_some(),
        "waylode_pr_order must advertise include_dry_run_plan"
    );
}

#[test]
fn apply_plan_surfaces_enforce_trust_and_fail_closed_across_mcp_and_cli() {
    let dir = init_repo(false);
    let repo = dir.path();
    let head_sha = create_pr_ref(repo, 1, "feature.txt", "hello\n", "pr 1");
    let repo_str = repo.to_str().unwrap();

    // Verify MCP catalog has waylode_pr_apply_plan as destructive and only +1 tool (98 total).
    let listed = tools();
    let apply_tool = listed
        .iter()
        .find(|t| t["name"] == "waylode_pr_apply_plan")
        .expect("waylode_pr_apply_plan listed");
    assert_eq!(apply_tool["annotations"]["destructiveHint"], json!(true));
    assert_eq!(apply_tool["annotations"]["readOnlyHint"], json!(false));

    // Verify CLI rejects out-of-scope verbs.
    for verb in ["sync", "list", "cluster", "plan"] {
        let parsed = cli::parse_args(&[OsString::from("pr"), OsString::from(verb)])
            .expect("pr subcommand matched");
        assert!(parsed.is_err(), "wl pr {verb} must be rejected");
    }

    // 1. Untrusted repository must be refused on BOTH MCP and CLI.
    let mcp_untrusted = call_mcp_tool(
        "waylode_pr_apply_plan",
        json!({
            "repo_path": repo_str,
            "plan_hash": "deadbeef",
            "approval_receipt": "approved-1234",
        }),
    )
    .expect_err("MCP must refuse untrusted repo");
    assert!(
        mcp_untrusted.contains("REPOSITORY_TRUST_REQUIRED"),
        "{mcp_untrusted}"
    );

    let mut exec = MockExecutor { merges: Vec::new() };
    let mut out = Vec::new();
    let mut err = Vec::new();
    let cmd = cli_pr::parse(&[
        OsString::from("apply"),
        OsString::from("--repo"),
        OsString::from(repo_str),
        OsString::from("--plan-hash"),
        OsString::from("deadbeef"),
        OsString::from("--approval-receipt"),
        OsString::from("approved-1234"),
        OsString::from("--json"),
    ])
    .expect("parse apply");
    assert_eq!(cli_pr::run_with(cmd, &mut exec, &mut out, &mut err), 1);
    assert!(exec.merges.is_empty());
    let cli_untrusted = String::from_utf8(out).unwrap();
    assert!(
        cli_untrusted.contains("REPOSITORY_TRUST_REQUIRED"),
        "{cli_untrusted}"
    );

    // Trust repo for fail-closed refusal and valid execution checks.
    common::trust_repo(repo);

    // 2. Missing approval_receipt fails closed on MCP and CLI.
    let mcp_missing = call_mcp_tool(
        "waylode_pr_apply_plan",
        json!({
            "repo_path": repo_str,
            "plan_hash": "deadbeef",
            "approval_receipt": "",
        }),
    )
    .expect("MCP returns structured refusal");
    assert_eq!(mcp_missing["ok"], json!(false));
    assert_eq!(
        mcp_missing["refusal"]["code"],
        json!("missing_approval_receipt")
    );

    let mut out = Vec::new();
    let mut err = Vec::new();
    let cmd = cli_pr::parse(&[
        OsString::from("apply"),
        OsString::from("--repo"),
        OsString::from(repo_str),
        OsString::from("--plan-hash"),
        OsString::from("deadbeef"),
        OsString::from("--json"),
    ])
    .expect("parse apply without receipt");
    assert_eq!(cli_pr::run_with(cmd, &mut exec, &mut out, &mut err), 1);
    let cli_missing: PrExecuteResult = serde_json::from_slice(&out).unwrap();
    assert!(!cli_missing.ok);
    assert_eq!(
        cli_missing.refusal.as_ref().map(|r| r.code),
        Some(PrRefusalCode::MissingApprovalReceipt)
    );

    // 3. Stale plan_hash fails closed on MCP and CLI.
    let mcp_stale = call_mcp_tool(
        "waylode_pr_apply_plan",
        json!({
            "repo_path": repo_str,
            "plan_hash": "0000000000000000",
            "approval_receipt": "approved-1234",
        }),
    )
    .expect("MCP returns structured refusal");
    assert_eq!(mcp_stale["ok"], json!(false));
    assert_eq!(mcp_stale["refusal"]["code"], json!("plan_hash_mismatch"));

    let mut out = Vec::new();
    let mut err = Vec::new();
    let cmd = cli_pr::parse(&[
        OsString::from("apply"),
        OsString::from("--repo"),
        OsString::from(repo_str),
        OsString::from("--plan-hash"),
        OsString::from("0000000000000000"),
        OsString::from("--approval-receipt"),
        OsString::from("approved-1234"),
        OsString::from("--json"),
    ])
    .expect("parse apply stale hash");
    assert_eq!(cli_pr::run_with(cmd, &mut exec, &mut out, &mut err), 1);
    let cli_stale: PrExecuteResult = serde_json::from_slice(&out).unwrap();
    assert!(!cli_stale.ok);
    assert_eq!(
        cli_stale.refusal.as_ref().map(|r| r.code),
        Some(PrRefusalCode::PlanHashMismatch)
    );

    // 4. --admin bypass is always refused.
    let mcp_admin = call_mcp_tool(
        "waylode_pr_apply_plan",
        json!({
            "repo_path": repo_str,
            "plan_hash": "deadbeef",
            "approval_receipt": "approved-1234",
            "admin": true,
        }),
    )
    .expect("MCP returns structured refusal");
    assert_eq!(mcp_admin["ok"], json!(false));
    assert_eq!(
        mcp_admin["refusal"]["code"],
        json!("admin_bypass_forbidden")
    );

    // 5. Valid plan_hash + approval_receipt executes via CLI mock executor.
    let plan = plan_dry_run(&PrPlanRequest {
        repo_path: repo_str.to_string(),
        base_ref: Some("main".to_string()),
        merge_method: PrMergeMethod::Squash,
        delete_branch: false,
        locked_branches: Vec::new(),
    })
    .expect("plan_dry_run");
    let mut out = Vec::new();
    let mut err = Vec::new();
    let cmd = cli_pr::parse(&[
        OsString::from("apply"),
        OsString::from("--repo"),
        OsString::from(repo_str),
        OsString::from("--plan-hash"),
        OsString::from(&plan.plan_hash),
        OsString::from("--approval-receipt"),
        OsString::from("approved-1234"),
        OsString::from("--rate-limit-delay-ms"),
        OsString::from("0"),
        OsString::from("--json"),
    ])
    .expect("parse valid apply");
    assert_eq!(cli_pr::run_with(cmd, &mut exec, &mut out, &mut err), 0);
    let cli_ok: PrExecuteResult = serde_json::from_slice(&out).unwrap();
    assert!(cli_ok.ok);
    assert_eq!(cli_ok.executed_count, 1);
    assert_eq!(exec.merges, vec![(1, head_sha)]);
}
