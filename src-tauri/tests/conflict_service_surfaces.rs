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
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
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
    // Manvi, where there is one, judges the tool as the agent that called it.
    let writes = ["git", "hash-object", "-w", "--stdin"];
    let gated = waylode_lib::harness::guard_command(&repo_str, &writes).is_err();
    if hermetic_env::manvi_under_test().is_some() {
        assert!(gated, "the Manvi under test lets an agent write objects");
    }
    if gated {
        assert_eq!(applied["applied_count"], 0, "{applied}");
        let why = applied["error"].as_str().unwrap();
        assert!(why.contains("in the Waylode app"), "{why}");
        assert!(std::fs::read_to_string(repo.join("src.rs"))
            .unwrap()
            .contains("<<<<<<<"));
        return;
    }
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
    assert_eq!(
        landed["landed"]["proposes"], true,
        "text from the caller is a proposal, not the work of a rule: {landed}"
    );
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

    let land = |resolutions: String| {
        proposals::execute_json(&ProposalsCommand::Land(Box::new(ProposalsOptions {
            repo: Some(repo_str.clone()),
            ref_name: Some(summary.ref_name.clone()),
            target_branch: Some("main".into()),
            resolutions_json: Some(resolutions),
            json: true,
            ..Default::default()
        })))
        .expect_err("refused before anything is built")
    };
    let none = land("[]".into());
    assert!(none.contains("requires per-file resolutions"), "{none}");
    let one = json!({ "file_path": "src.rs", "choice": "ours" });
    let many = land(serde_json::to_string(&vec![one; 513]).unwrap());
    assert!(many.contains("at most 512 files"), "{many}");

    // Manvi, where there is one, judges a command line as the agent's that typed it.
    let plumbing = ["git", "update-ref", "-d", summary.ref_name.as_str()];
    let gated = waylode_lib::harness::guard_command(&repo_str, &plumbing).is_err();
    if hermetic_env::manvi_under_test().is_some() {
        assert!(gated, "the Manvi under test lets a command line move a ref");
    }
    let dropped = proposals::execute_json(&ProposalsCommand::Drop(Box::new(ProposalsOptions {
        repo: Some(repo_str.clone()),
        ref_name: Some(summary.ref_name.clone()),
        json: true,
        ..Default::default()
    })));
    let kept = run_git(repo, &["for-each-ref", &summary.ref_name]);
    if gated {
        let refused = dropped.expect_err("a ref moved past the gate");
        assert!(refused.contains("waylode_land_proposals"), "{refused}");
        assert!(!kept.is_empty());
    } else {
        assert_eq!(dropped.expect("cli proposals drop")["dropped"], true);
        assert!(kept.is_empty(), "{kept}");
    }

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
    let on_disk = std::fs::read_to_string(repo.join("src.rs")).unwrap();
    if gated {
        assert_eq!(applied["ok"], false, "{applied}");
        assert_eq!(applied["applied_count"], 0, "{applied}");
        let refused = applied["error"].as_str().unwrap();
        assert!(refused.contains("in the Waylode app"), "{refused}");
        assert!(on_disk.contains("<<<<<<<"), "{on_disk}");
    } else {
        assert_eq!(applied["ok"], true, "{applied}");
        assert_eq!(applied["applied_count"], 1, "{applied}");
        assert_eq!(applied["files"][0]["staged"], true, "{applied}");
        assert!(!on_disk.contains("<<<<<<<"), "{on_disk}");
    }
}

#[test]
fn the_dry_run_names_what_rules_would_settle_only_when_asked_and_changes_no_action() {
    let dir = init_repo();
    let repo = dir.path();
    // Before the first call that needs it: Windows admits no repository without a grant.
    let _trust = trust_repo(repo);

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

    let plan = |auto_resolve: bool| {
        plan_dry_run(&PrPlanRequest {
            repo_path: repo.to_string_lossy().to_string(),
            base_ref: Some("main".to_string()),
            auto_resolve,
            ..Default::default()
        })
        .expect("plan_dry_run")
    };
    let (off, on) = (plan(false), plan(true));
    assert_eq!(off.plan_hash, on.plan_hash);
    for plan in [&off, &on] {
        let kinds: Vec<_> = plan
            .actions
            .iter()
            .map(|a| (a.pr_number, a.action))
            .collect();
        assert_eq!(
            kinds,
            [
                (70, PrPlanActionKind::Merge),
                (71, PrPlanActionKind::SkipConflict),
                (72, PrPlanActionKind::Merge),
                (73, PrPlanActionKind::SkipConflict),
            ]
        );
    }
    assert!(off.actions.iter().all(|a| a.auto_resolvable.is_empty()));
    assert!(off.actions.iter().all(|a| !a.reason.contains("rule")));

    let of = |pr: u64| on.actions.iter().find(|a| a.pr_number == pr).unwrap();
    assert_eq!(
        serde_json::to_value(&of(71).auto_resolvable).unwrap(),
        json!([{ "path": "src.rs", "tier": "Tier1Imports" }])
    );
    assert!(of(71).reason.contains("rules would settle"));
    assert!(of(73).auto_resolvable.is_empty());
    assert!(
        of(73).reason.contains("no rule settles it"),
        "{}",
        of(73).reason
    );

    // The MCP tool takes the same flag, and leaves it off.
    for (asked, says) in [(json!({}), false), (json!({ "auto_resolve": true }), true)] {
        let mut arguments = asked;
        arguments["repo_path"] = repo.to_string_lossy().into();
        arguments["base_ref"] = "main".into();
        let (is_err, answer) = call_mcp_tool("waylode_pr_plan_dry_run", arguments);
        assert!(!is_err, "{answer}");
        assert_eq!(answer["plan_hash"], on.plan_hash.as_str());
        assert_eq!(
            answer.to_string().contains("auto_resolvable"),
            says,
            "{answer}"
        );
    }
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

/// The Land Queue settles by the same rules whatever the setting is, and says so.
#[test]
fn a_batch_landing_names_the_files_it_settled() {
    let dir = init_repo();
    let repo = dir.path();
    let _trust = trust_repo(repo);
    let commit = |import: &str| {
        let source = format!("use std::fmt;\n{import}\nfn main() {{}}\n");
        std::fs::write(repo.join("src.rs"), source).unwrap();
        run_git(repo, &["add", "."]);
        run_git(repo, &["commit", "-q", "-m", "source"]);
    };
    std::fs::create_dir_all(repo.join(".waylode")).unwrap();
    std::fs::write(
        repo.join(".waylode/ci.toml"),
        "[[step]]\nname = \"ok\"\nprogram = \"cargo\"\nargs = [\"--version\"]\n",
    )
    .unwrap();
    commit("");
    run_git(repo, &["checkout", "-q", "-b", "feat/imports"]);
    commit("use std::io;\n");
    run_git(repo, &["checkout", "-q", "main"]);
    commit("use std::fs;\n");

    let (is_err, landed) = call_mcp_tool(
        "waylode_worktree_merge_batch",
        json!({
            "repo_path": repo.to_string_lossy(),
            "target_branch": "main",
            "lanes": [{ "branch": "feat/imports", "squash": true }],
        }),
    );
    assert!(!is_err, "{landed}");
    let outcome = &landed["outcomes"][0];
    assert_eq!(outcome["status"], "landed", "{landed}");
    assert_eq!(
        outcome["auto_resolved"],
        json!([{ "path": "src.rs", "tier": "Tier1Imports" }])
    );
}

#[test]
fn a_merge_settles_imports_only_after_the_person_turned_it_on_and_never_an_overlap() {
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

    let merge = || {
        call_mcp_tool(
            "waylode_worktree_merge",
            json!({
                "repo_path": repo_str,
                "source_branch": "feat/imports",
                "target_branch": "main",
                "remove_worktree": false
            }),
        )
    };

    // 1. Off, as it is until somebody turns it on: the conflict stops the merge
    let before = run_git(repo, &["rev-parse", "main"]);
    let (off_err, off) = merge();
    assert!(off_err || off["ok"] == false, "{off}");
    assert_eq!(run_git(repo, &["rev-parse", "main"]), before);

    // 2. On, the merge settles it and names the file
    waylode_lib::tool_config::save_auto_resolve_conflicts(true, &|_, _| true).unwrap();
    let (is_err, merged) = merge();
    assert!(!is_err, "{merged}");
    assert_eq!(merged["ok"], true, "{merged}");
    assert_eq!(
        merged["auto_resolved"],
        json!([{ "path": "src.rs", "tier": "Tier1Imports" }])
    );
    let merged_src = run_git(repo, &["show", "main:src.rs"]);
    assert!(merged_src.contains("use std::fs;"), "{merged_src}");
    assert!(merged_src.contains("use std::io;"), "{merged_src}");
    assert!(!merged_src.contains("<<<<<<<"), "{merged_src}");
    // and so does the commit, for a person who never sees this answer
    let message = run_git(repo, &["log", "-1", "--format=%B", "main"]);
    assert!(
        message.contains("Waylode-Settled-By-Rule: src.rs (added imports)"),
        "{message}"
    );

    // 3. An overlap stays a conflict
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
    waylode_lib::tool_config::save_auto_resolve_conflicts(false, &|_, _| false).unwrap();
}
