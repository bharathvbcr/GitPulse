// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! End-to-end integration tests for the shared deterministic conflict service
//! across MCP (`waylode_resolve_conflicts`, `waylode_land_proposals`,
//! `waylode_worktree_merge`), unified CLI (`waylode conflict`, `waylode proposals`),
//! and PR merge-train dry-run (`plan_dry_run`).

#[path = "../src/test_support/env.rs"]
mod hermetic_env;

use std::path::Path;
use std::process::Command;

use serde_json::{json, Value};

use waylode_lib::cli::conflict::{self, ConflictCommand};
use waylode_lib::cli::proposals::{self, ProposalsCommand, ProposalsOptions};
use waylode_lib::engine::conflict_resolver::ResolutionTier;
use waylode_lib::engine::land_proposals::{
    create_proposal, CreateProposalRequest, ProposedFileInput,
};
use waylode_lib::github::orchestrate::{plan_dry_run, PrPlanActionKind, PrPlanRequest};
use waylode_lib::mcp::{process_request, Era, JsonRpcRequest};
use waylode_lib::procguard::LockedSpawn as _;

fn run_git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(repo)
        .args(args)
        .output_locked()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    run_git(dir.path(), &["init", "-q", "-b", "main"]);
    run_git(dir.path(), &["config", "user.name", "Waylode Test"]);
    run_git(dir.path(), &["config", "user.email", "test@waylode.local"]);
    dir
}

struct TrustGuard(String);
impl Drop for TrustGuard {
    fn drop(&mut self) {
        let _ = waylode_lib::repository_trust::revoke(&self.0);
    }
}

fn trust_repo(repo: &Path) -> TrustGuard {
    let repo_str = repo.to_string_lossy().to_string();
    let view = waylode_lib::repository_trust::inspect(&repo_str).expect("inspect trust");
    waylode_lib::repository_trust::grant(&repo_str, &view.identity, false)
        .expect("grant session trust");
    TrustGuard(repo_str)
}

fn call_mcp_tool(tool_name: &str, arguments: Value) -> (bool, Value) {
    let mut era = Era::Modern;
    let req = JsonRpcRequest {
        jsonrpc: "2.0".to_string(),
        id: Some(json!(1)),
        method: "tools/call".to_string(),
        params: json!({
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientInfo": { "name": "conflict-surface-test", "version": "0" },
                "io.modelcontextprotocol/clientCapabilities": {}
            },
            "name": tool_name,
            "arguments": arguments,
        }),
    };
    let resp = process_request(req, &mut era).expect("json-rpc response");
    assert!(
        resp.error.is_none(),
        "unexpected json-rpc error for {tool_name}: {:?}",
        resp.error
    );
    let result = resp.result.expect("result");
    let is_error = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let text = result["content"][0]["text"]
        .as_str()
        .expect("tool text payload");
    let parsed: Value = serde_json::from_str(text).unwrap_or_else(|_| json!({ "raw": text }));
    (is_error, parsed)
}

#[test]
fn mcp_resolve_conflicts_preview_stale_revision_and_apply() {
    let dir = init_repo();
    let repo = dir.path();
    let _trust = trust_repo(repo);

    std::fs::write(
        repo.join("src.rs"),
        "use std::fmt;\n\nfn main() {\n    println!(\"hello\");\n}\n",
    )
    .unwrap();
    run_git(repo, &["add", "src.rs"]);
    run_git(repo, &["commit", "-q", "-m", "base"]);

    run_git(repo, &["checkout", "-q", "-b", "feat/io"]);
    std::fs::write(
        repo.join("src.rs"),
        "use std::fmt;\nuse std::io;\n\nfn main() {\n    println!(\"hello\");\n}\n",
    )
    .unwrap();
    run_git(repo, &["add", "src.rs"]);
    run_git(repo, &["commit", "-q", "-m", "feat: add io"]);

    run_git(repo, &["checkout", "-q", "main"]);
    std::fs::write(
        repo.join("src.rs"),
        "use std::fmt;\nuse std::fs;\n\nfn main() {\n    println!(\"hello\");\n}\n",
    )
    .unwrap();
    run_git(repo, &["add", "src.rs"]);
    run_git(repo, &["commit", "-q", "-m", "main: add fs"]);

    let merge = Command::new("git")
        .current_dir(repo)
        .args(["merge", "feat/io"])
        .output_locked()
        .expect("git merge");
    assert!(!merge.status.success(), "expected merge conflict");

    let repo_str = repo.to_string_lossy().to_string();

    // 1. Preview mode returns Tier 1 verdict + revision token without modifying working tree
    let (is_err, preview) = call_mcp_tool(
        "waylode_resolve_conflicts",
        json!({ "repo_path": repo_str, "apply": false }),
    );
    assert!(!is_err, "{preview}");
    assert_eq!(preview["ok"], true, "{preview}");
    assert_eq!(preview["resolved_count"], 1, "{preview}");
    assert_eq!(preview["applied_count"], 0, "{preview}");
    let rev = preview["files"][0]["revision"]
        .as_str()
        .expect("revision")
        .to_string();
    assert!(!rev.is_empty());
    let still_marked = std::fs::read_to_string(repo.join("src.rs")).unwrap();
    assert!(still_marked.contains("<<<<<<<"), "{still_marked}");

    // 2. Apply mode with stale revision fails closed
    let (stale_err, stale) = call_mcp_tool(
        "waylode_resolve_conflicts",
        json!({
            "repo_path": repo_str,
            "apply": true,
            "expected_revisions": [{ "file_path": "src.rs", "revision": "00000000" }],
        }),
    );
    assert!(
        stale_err || stale["applied_count"] == 0,
        "stale revision must fail closed: err={stale_err} body={stale}"
    );
    assert!(std::fs::read_to_string(repo.join("src.rs"))
        .unwrap()
        .contains("<<<<<<<"));

    // 3. Apply mode with matching revision writes and stages the resolved file
    let (apply_err, applied) = call_mcp_tool(
        "waylode_resolve_conflicts",
        json!({
            "repo_path": repo_str,
            "apply": true,
            "expected_revisions": [{ "file_path": "src.rs", "revision": rev }],
        }),
    );
    assert!(!apply_err, "{applied}");
    assert_eq!(applied["ok"], true, "{applied}");
    assert_eq!(applied["applied_count"], 1, "{applied}");
    assert_eq!(applied["files"][0]["staged"], true, "{applied}");
    let on_disk = std::fs::read_to_string(repo.join("src.rs")).unwrap();
    assert!(on_disk.contains("use std::fs;"), "{on_disk}");
    assert!(on_disk.contains("use std::io;"), "{on_disk}");
    assert!(!on_disk.contains("<<<<<<<"), "{on_disk}");
}

#[test]
fn mcp_land_proposals_supports_content_chunks_and_session_trailers() {
    let dir = init_repo();
    let repo = dir.path();
    let _trust = trust_repo(repo);

    std::fs::create_dir_all(repo.join(".waylode")).unwrap();
    std::fs::write(
        repo.join(".waylode/ci.toml"),
        "[[step]]\nname = \"ok\"\nprogram = \"cargo\"\nargs = [\"--version\"]\n",
    )
    .unwrap();
    std::fs::write(repo.join("a.txt"), "base-a\n").unwrap();
    std::fs::write(repo.join("b.txt"), "base-b\n").unwrap();
    run_git(repo, &["add", ".waylode/ci.toml", "a.txt", "b.txt"]);
    run_git(repo, &["commit", "-q", "-m", "base"]);

    run_git(repo, &["checkout", "-q", "-b", "feat/prop"]);
    std::fs::write(repo.join("a.txt"), "theirs-a\n").unwrap();
    std::fs::write(repo.join("b.txt"), "theirs-b\n").unwrap();
    run_git(repo, &["add", "a.txt", "b.txt"]);
    run_git(repo, &["commit", "-q", "-m", "feat"]);
    let feat_oid = run_git(repo, &["rev-parse", "HEAD"]);

    run_git(repo, &["checkout", "-q", "main"]);
    std::fs::write(repo.join("a.txt"), "ours-a\n").unwrap();
    std::fs::write(repo.join("b.txt"), "ours-b\n").unwrap();
    run_git(repo, &["add", "a.txt", "b.txt"]);
    run_git(repo, &["commit", "-q", "-m", "main"]);
    let main_oid = run_git(repo, &["rev-parse", "HEAD"]);

    let summary = create_proposal(
        repo,
        &CreateProposalRequest {
            branch: "main".to_string(),
            tip_oid: main_oid,
            source_commit_oid: feat_oid,
            resolver: "mcp-test".to_string(),
            requested_by: "tester".to_string(),
            files: vec![
                ProposedFileInput {
                    path: "a.txt".to_string(),
                    mode: "100644".to_string(),
                    bytes: b"proposed-a\n".to_vec(),
                },
                ProposedFileInput {
                    path: "b.txt".to_string(),
                    mode: "100644".to_string(),
                    bytes: b"proposed-b\n".to_vec(),
                },
            ],
            expected_old_oid: None,
        },
    )
    .expect("create_proposal");

    run_git(repo, &["config", "waylode.provenanceTrailers", "true"]);
    let repo_str = repo.to_string_lossy().to_string();
    let (is_err, landed) = call_mcp_tool(
        "waylode_land_proposals",
        json!({
            "repo_path": repo_str,
            "action": "land",
            "ref_name": summary.ref_name,
            "target_branch": "main",
            "resolutions": [
                {
                    "file_path": "a.txt",
                    "choice": "content",
                    "content": "merged-a-via-mcp\n"
                },
                {
                    "file_path": "b.txt",
                    "choice": "chunks",
                    "chunks": [{ "choice": "accept_both_ours_first" }]
                }
            ],
            "session": {
                "session_id": "mcp-origin-sess",
                "actor_kind": "claude-code",
                "summary": "mcp originating task"
            },
            "resolver_session": {
                "session_id": "mcp-resolver-sess",
                "actor_kind": "codex"
            }
        }),
    );
    assert!(!is_err, "{landed}");
    let commit_oid = landed["landed_oid"]
        .as_str()
        .or_else(|| landed["landed"]["landed_oid"].as_str())
        .expect("landed_oid");
    assert_eq!(
        run_git(repo, &["show", &format!("{commit_oid}:a.txt")]),
        "merged-a-via-mcp"
    );
    let b_text = run_git(repo, &["show", &format!("{commit_oid}:b.txt")]);
    assert!(b_text.contains("ours-b") && b_text.contains("theirs-b"));
    let msg = run_git(repo, &["log", "-1", "--format=%B", commit_oid]);
    assert!(msg.contains("Waylode-Session: mcp-origin-sess"), "{msg}");
    assert!(msg.contains("Waylode-Actor: claude-code"), "{msg}");
    let note = waylode_lib::engine::provenance::read_session_note(&repo_str, commit_oid)
        .expect("read_session_note")
        .expect("session note recorded on landed commit");
    assert_eq!(note.session_id, "mcp-origin-sess");
    assert!(
        note.summary
            .as_deref()
            .unwrap_or("")
            .contains("mcp-resolver-sess"),
        "expected resolver session in note summary: {:?}",
        note.summary
    );
}

#[test]
fn unified_cli_conflict_and_proposals_execute_end_to_end() {
    let dir = init_repo();
    let repo = dir.path();
    let _trust = trust_repo(repo);
    let repo_str = repo.to_string_lossy().to_string();

    std::fs::write(
        repo.join("src.rs"),
        "use std::fmt;\n\nfn main() {\n    println!(\"hello\");\n}\n",
    )
    .unwrap();
    run_git(repo, &["add", "src.rs"]);
    run_git(repo, &["commit", "-q", "-m", "base"]);

    run_git(repo, &["checkout", "-q", "-b", "feat/io"]);
    std::fs::write(
        repo.join("src.rs"),
        "use std::fmt;\nuse std::io;\n\nfn main() {\n    println!(\"hello\");\n}\n",
    )
    .unwrap();
    run_git(repo, &["add", "src.rs"]);
    run_git(repo, &["commit", "-q", "-m", "feat"]);
    let feat_oid = run_git(repo, &["rev-parse", "HEAD"]);

    run_git(repo, &["checkout", "-q", "main"]);
    std::fs::write(
        repo.join("src.rs"),
        "use std::fmt;\nuse std::fs;\n\nfn main() {\n    println!(\"hello\");\n}\n",
    )
    .unwrap();
    run_git(repo, &["add", "src.rs"]);
    run_git(repo, &["commit", "-q", "-m", "main"]);
    let main_oid = run_git(repo, &["rev-parse", "HEAD"]);

    // 1. Unified CLI proposals list -> read -> drop
    let summary = create_proposal(
        repo,
        &CreateProposalRequest {
            branch: "main".to_string(),
            tip_oid: main_oid,
            source_commit_oid: feat_oid,
            resolver: "cli-test".to_string(),
            requested_by: "tester".to_string(),
            files: vec![ProposedFileInput {
                path: "src.rs".to_string(),
                mode: "100644".to_string(),
                bytes: b"proposed\n".to_vec(),
            }],
            expected_old_oid: None,
        },
    )
    .expect("create_proposal");

    let read = proposals::execute_json(&ProposalsCommand::Read(Box::new(ProposalsOptions {
        repo: Some(repo_str.clone()),
        ref_name: Some(summary.ref_name.clone()),
        include_blobs: true,
        json: true,
        ..Default::default()
    })))
    .expect("cli proposals read");
    assert_eq!(read["ok"], true);
    assert_eq!(read["proposal"]["files"][0]["content"], "proposed\n");

    let dropped = proposals::execute_json(&ProposalsCommand::Drop(Box::new(ProposalsOptions {
        repo: Some(repo_str.clone()),
        ref_name: Some(summary.ref_name.clone()),
        json: true,
        ..Default::default()
    })))
    .expect("cli proposals drop");
    assert_eq!(dropped["ok"], true);
    assert_eq!(dropped["dropped"], true);

    // 2. Unified CLI conflict preview + apply
    let merge = Command::new("git")
        .current_dir(repo)
        .args(["merge", "feat/io"])
        .output_locked()
        .expect("git merge");
    assert!(!merge.status.success());

    let preview = conflict::execute_json(&ConflictCommand::Preview {
        repo: Some(repo_str.clone()),
        file: Some("src.rs".to_string()),
        json: true,
    })
    .expect("cli conflict preview");
    assert_eq!(preview["ok"], true);
    assert_eq!(preview["resolved_count"], 1);
    let rev = preview["files"][0]["revision"]
        .as_str()
        .expect("revision")
        .to_string();

    let applied = conflict::execute_json(&ConflictCommand::Apply {
        repo: Some(repo_str),
        file: Some("src.rs".to_string()),
        expected_revisions: vec![("src.rs".to_string(), rev)],
        revisions_json: None,
        json: true,
    })
    .expect("cli conflict apply");
    assert_eq!(applied["ok"], true);
    assert_eq!(applied["applied_count"], 1);
    assert_eq!(applied["files"][0]["staged"], true);
}

#[test]
fn pr_dry_run_reports_auto_resolve_and_skip_conflict() {
    let dir = init_repo();
    let repo = dir.path();

    let base_rs = "use std::fmt;\n\nfn main() {\n    println!(\"hello\");\n}\n";
    std::fs::write(repo.join("src.rs"), base_rs).unwrap();
    run_git(repo, &["add", "src.rs"]);
    run_git(repo, &["commit", "-q", "-m", "base"]);

    let create_pr_ref = |pr_num: u64, content: &str, msg: &str| {
        run_git(repo, &["checkout", "-q", "--detach", "main"]);
        std::fs::write(repo.join("src.rs"), content).unwrap();
        run_git(repo, &["add", "src.rs"]);
        run_git(repo, &["commit", "-q", "-m", msg]);
        let sha = run_git(repo, &["rev-parse", "HEAD"]);
        run_git(
            repo,
            &[
                "update-ref",
                &format!(
                    "{}{pr_num}/head",
                    waylode_lib::github::orchestrate::PR_REF_PREFIX
                ),
                &sha,
            ],
        );
        run_git(repo, &["checkout", "-q", "main"]);
    };

    create_pr_ref(
        70,
        "use std::fmt;\nuse std::fs;\n\nfn main() {\n    println!(\"hello\");\n}\n",
        "PR 70",
    );
    create_pr_ref(
        71,
        "use std::fmt;\nuse std::io;\n\nfn main() {\n    println!(\"hello\");\n}\n",
        "PR 71",
    );
    create_pr_ref(
        72,
        "use std::fmt;\n\nfn main() {\n    println!(\"from 72\");\n}\n",
        "PR 72",
    );
    create_pr_ref(
        73,
        "use std::fmt;\n\nfn main() {\n    println!(\"from 73\");\n}\n",
        "PR 73",
    );

    let plan = plan_dry_run(&PrPlanRequest {
        repo_path: repo.to_string_lossy().to_string(),
        base_ref: Some("main".to_string()),
        ..Default::default()
    })
    .expect("plan_dry_run");

    let a70 = plan.actions.iter().find(|a| a.pr_number == 70).unwrap();
    let a71 = plan.actions.iter().find(|a| a.pr_number == 71).unwrap();
    let a72 = plan.actions.iter().find(|a| a.pr_number == 72).unwrap();
    let a73 = plan.actions.iter().find(|a| a.pr_number == 73).unwrap();

    assert_eq!(a70.action, PrPlanActionKind::Merge);
    assert_eq!(a71.action, PrPlanActionKind::AutoResolve);
    assert_eq!(a71.auto_resolve_tiers, vec![ResolutionTier::Tier1Imports]);
    assert_eq!(a72.action, PrPlanActionKind::Merge);
    assert_eq!(a73.action, PrPlanActionKind::SkipConflict);
    assert!(a73.auto_resolve_tiers.is_empty());
}

#[test]
fn mcp_tools_list_advertises_resolve_conflicts_and_extended_land_proposals() {
    let mut era = Era::Modern;
    let req = JsonRpcRequest {
        jsonrpc: "2.0".to_string(),
        id: Some(json!(2)),
        method: "tools/list".to_string(),
        params: json!({
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientInfo": { "name": "conflict-surface-test", "version": "0" },
                "io.modelcontextprotocol/clientCapabilities": {}
            }
        }),
    };
    let resp = process_request(req, &mut era).expect("tools/list response");
    assert!(resp.error.is_none(), "{:?}", resp.error);
    let tools = resp.result.expect("result")["tools"]
        .as_array()
        .expect("tools array")
        .clone();

    assert!(
        tools
            .iter()
            .any(|t| t["name"] == "waylode_resolve_conflicts"),
        "waylode_resolve_conflicts missing from tools/list"
    );
    let land = tools
        .iter()
        .find(|t| t["name"] == "waylode_land_proposals")
        .expect("waylode_land_proposals present");
    let props = &land["inputSchema"]["properties"];
    assert!(props.get("session").is_some(), "missing session prop");
    assert!(
        props.get("resolver_session").is_some(),
        "missing resolver_session prop"
    );
    let choice_enum = props["resolutions"]["items"]["properties"]["choice"]["enum"]
        .as_array()
        .expect("choice enum");
    assert!(choice_enum.iter().any(|v| v == "content"));
    assert!(choice_enum.iter().any(|v| v == "chunks"));
}

#[test]
fn single_branch_merge_auto_resolves_disjoint_imports_and_fails_closed_on_overlap() {
    let dir = init_repo();
    let repo = dir.path();
    let _trust = trust_repo(repo);

    std::fs::create_dir_all(repo.join(".waylode")).unwrap();
    std::fs::write(
        repo.join(".waylode/ci.toml"),
        "[[step]]\nname = \"ok\"\nprogram = \"cargo\"\nargs = [\"--version\"]\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("src.rs"),
        "use std::fmt;\n\nfn main() {\n    println!(\"hello\");\n}\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("body.rs"),
        "fn greet() {\n    println!(\"hello\");\n}\n",
    )
    .unwrap();
    run_git(repo, &["add", ".waylode/ci.toml", "src.rs", "body.rs"]);
    run_git(repo, &["commit", "-q", "-m", "base"]);

    // Branch 1: pure disjoint import addition
    run_git(repo, &["checkout", "-q", "-b", "feat/imports"]);
    std::fs::write(
        repo.join("src.rs"),
        "use std::fmt;\nuse std::io;\n\nfn main() {\n    println!(\"hello\");\n}\n",
    )
    .unwrap();
    run_git(repo, &["add", "src.rs"]);
    run_git(repo, &["commit", "-q", "-m", "feat: add io"]);

    // Branch 2: overlapping edit on body.rs
    run_git(repo, &["checkout", "-q", "main"]);
    run_git(repo, &["checkout", "-q", "-b", "feat/overlap"]);
    std::fs::write(
        repo.join("body.rs"),
        "fn greet() {\n    println!(\"from feat\");\n}\n",
    )
    .unwrap();
    run_git(repo, &["add", "body.rs"]);
    run_git(repo, &["commit", "-q", "-m", "feat: overlap"]);

    // Advance main with a disjoint import in src.rs and overlapping body edit in body.rs
    run_git(repo, &["checkout", "-q", "main"]);
    std::fs::write(
        repo.join("src.rs"),
        "use std::fmt;\nuse std::fs;\n\nfn main() {\n    println!(\"hello\");\n}\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("body.rs"),
        "fn greet() {\n    println!(\"from main\");\n}\n",
    )
    .unwrap();
    run_git(repo, &["add", "src.rs", "body.rs"]);
    run_git(repo, &["commit", "-q", "-m", "main: add fs and edit body"]);

    let repo_str = repo.to_string_lossy().to_string();

    // 1. Disjoint import conflict merges cleanly via MCP waylode_worktree_merge
    let (is_err, merged) = call_mcp_tool(
        "waylode_worktree_merge",
        json!({
            "repo_path": repo_str,
            "source_branch": "feat/imports",
            "target_branch": "main",
            "remove_worktree": false
        }),
    );
    assert!(!is_err, "{merged}");
    assert_eq!(merged["ok"], true, "{merged}");
    let merged_src = run_git(repo, &["show", "main:src.rs"]);
    assert!(merged_src.contains("use std::fs;"), "{merged_src}");
    assert!(merged_src.contains("use std::io;"), "{merged_src}");
    assert!(!merged_src.contains("<<<<<<<"), "{merged_src}");

    // 2. Overlapping edit fails closed with conflict
    let (overlap_err, overlap_resp) = call_mcp_tool(
        "waylode_worktree_merge",
        json!({
            "repo_path": repo_str,
            "source_branch": "feat/overlap",
            "target_branch": "main",
            "remove_worktree": false
        }),
    );
    assert!(
        overlap_err || overlap_resp["ok"] == false,
        "overlapping single-branch merge must fail closed: err={overlap_err} body={overlap_resp}"
    );
}
