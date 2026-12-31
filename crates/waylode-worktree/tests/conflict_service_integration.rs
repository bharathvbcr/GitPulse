// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! End-to-end integration tests covering all 5 deterministic conflict service
//! surfaces via `waylode_lib` (headless, no GTK/GUI required):
//! 1. Shared `conflict_service` working-tree preview/apply + stale revision fail-closed
//! 2. MCP `waylode_resolve_conflicts`, extended `waylode_land_proposals` (`content`, `chunks`, `session`, `resolver_session`), and `tool_input_schemas.snapshot.json` parity
//! 3. Unified CLI `waylode conflict` & `waylode proposals` argument parsing
//! 4. Single-branch merge (`merge_worktree_pipeline`) auto-resolve vs fail-closed
//! 5. Stack restack (`try_deterministic_replay_branch`) & PR dry-run quarantine check (`inspect_auto_resolve_in_quarantine`)

use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use waylode_lib::cli::{parse_args, CliCommand};
use waylode_lib::engine::conflict_resolver::{DevMapFallbackBudget, ResolutionTier};
use waylode_lib::engine::conflict_service::{
    auto_resolve_all_conflicts_with_gate, inspect_auto_resolve_fresh_quarantine,
    land_proposal_headless, try_deterministic_replay_branch, AutoResolveAllRequest,
    AutoResolveBatchFileInput, HeadlessProposalLandRequest, ProposalChunkChoiceSpec,
    ProposalFileResolutionSpec,
};
use waylode_lib::engine::git_writer::{BranchReplay, CommitSessionContext};
use waylode_lib::engine::land_proposals::{self, CreateProposalRequest, ProposedFileInput};
use waylode_lib::engine::worktree::merge_worktree_pipeline;
use waylode_lib::harness::{PolicyStatus, PolicyVerdict};
use waylode_lib::mcp::{self, Era, JsonRpcRequest};

fn allow_verdict() -> PolicyVerdict {
    PolicyVerdict {
        status: PolicyStatus::Allowed,
        checked: true,
        target: "integration-test".into(),
        rule: String::new(),
        severity: String::new(),
        reason: String::new(),
        demoted: String::new(),
        grant_id: String::new(),
        granted_by: String::new(),
        widened: String::new(),
        degraded: Vec::new(),
        task_id: String::new(),
        detail: String::new(),
        detail_code: String::new(),
    }
}

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(repo)
        .args(args)
        .output()
        .expect("git spawn");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn make_temp_repo(prefix: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "waylode-int-conflict-{prefix}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "main"]);
    git(&dir, &["config", "user.name", "Test"]);
    git(&dir, &["config", "user.email", "test@example.com"]);
    git(&dir, &["config", "core.hooksPath", ".git/hooks"]);
    dir
}

fn trust_repo(repo: &Path) {
    let repo_str = repo.to_string_lossy().to_string();
    let view = waylode_lib::repository_trust::inspect(&repo_str).expect("inspect trust");
    waylode_lib::repository_trust::grant(&repo_str, &view.identity, false)
        .expect("grant session trust");
}

fn setup_conflict_branches(prefix: &str, include_overlap: bool) -> (PathBuf, String, String) {
    let dir = make_temp_repo(prefix);
    trust_repo(&dir);
    std::fs::create_dir_all(dir.join(".waylode")).unwrap();
    std::fs::write(
        dir.join(".waylode/ci.toml"),
        "replace_auto = true\n\n[[step]]\nname = \"ok\"\nprogram = \"cargo\"\nargs = [\"--version\"]\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("src/lib.rs"),
        "use std::fmt;\n\npub fn run() -> usize {\n    1\n}\n",
    )
    .unwrap();
    if include_overlap {
        std::fs::write(dir.join("src/overlap.rs"), "pub const X: i32 = 1;\n").unwrap();
    }
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-q", "-m", "base"]);

    git(&dir, &["checkout", "-q", "-b", "feat"]);
    std::fs::write(
        dir.join("src/lib.rs"),
        "use std::fmt;\nuse std::collections::HashMap;\n\npub fn run() -> usize {\n    1\n}\n",
    )
    .unwrap();
    if include_overlap {
        std::fs::write(dir.join("src/overlap.rs"), "pub const X: i32 = 2;\n").unwrap();
    }
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-q", "-m", "feat change"]);
    let feat_oid = git(&dir, &["rev-parse", "HEAD"]);

    git(&dir, &["checkout", "-q", "main"]);
    std::fs::write(
        dir.join("src/lib.rs"),
        "use std::fmt;\nuse std::io;\n\npub fn run() -> usize {\n    1\n}\n",
    )
    .unwrap();
    if include_overlap {
        std::fs::write(dir.join("src/overlap.rs"), "pub const X: i32 = 3;\n").unwrap();
    }
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-q", "-m", "main change"]);
    let main_oid = git(&dir, &["rev-parse", "HEAD"]);

    (dir, main_oid, feat_oid)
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
fn mcp_schema_snapshot_matches_live_catalog_for_conflict_tools() {
    let snapshot: Value = serde_json::from_str(include_str!(
        "../../../src-tauri/src/mcp/tool_input_schemas.snapshot.json"
    ))
    .expect("parse snapshot");
    let snap_obj = snapshot.as_object().expect("snapshot object");
    let live = mcp::tools();

    let live_names: BTreeSet<&str> = live
        .iter()
        .map(|t| t["name"].as_str().expect("tool name"))
        .collect();
    // Both conflict tools must exist in the live catalog and match the snapshot exactly.
    for target in ["waylode_resolve_conflicts", "waylode_land_proposals"] {
        assert!(
            live_names.contains(target),
            "{target} must be in live MCP catalog"
        );
        let tool = live
            .iter()
            .find(|t| t["name"].as_str() == Some(target))
            .unwrap();
        let snap_schema = snap_obj.get(target).unwrap_or_else(|| {
            panic!("tool {target} missing from tool_input_schemas.snapshot.json")
        });
        assert_eq!(
            without_descriptions(&tool["inputSchema"]),
            without_descriptions(snap_schema),
            "inputSchema mismatch for {target}"
        );
    }
}

#[test]
fn working_tree_preview_apply_and_mcp_resolve_conflicts() {
    let (dir, _, _) = setup_conflict_branches("wt-mcp", true);
    let repo_str = dir.to_string_lossy().to_string();
    let view = waylode_lib::repository_trust::inspect(&repo_str).expect("inspect trust");
    waylode_lib::repository_trust::grant(&repo_str, &view.identity, false)
        .expect("grant session trust");

    let merge = Command::new("git")
        .current_dir(&dir)
        .args(["merge", "--no-commit", "feat"])
        .output()
        .unwrap();
    assert!(!merge.status.success(), "expected merge conflict");

    // 1. MCP `waylode_resolve_conflicts` preview mode (read-only).
    let mut era = Era::Modern;
    let preview_resp = mcp::process_request(
        JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "tools/call".into(),
            params: json!({
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientCapabilities": {}
                },
                "name": "waylode_resolve_conflicts",
                "arguments": {
                    "repo_path": repo_str,
                    "apply": false
                }
            }),
        },
        &mut era,
    )
    .expect("preview response");
    let preview_text = preview_resp
        .result
        .unwrap_or_else(|| panic!("expected MCP result, got error: {:?}", preview_resp.error))
        ["content"][0]["text"]
        .as_str()
        .expect("text")
        .to_string();
    let preview_json: Value = serde_json::from_str(&preview_text).expect("json");
    assert_eq!(preview_json["ok"], json!(true));
    assert_eq!(preview_json["apply"], json!(false));
    assert_eq!(preview_json["total_conflicted"], json!(2));
    assert_eq!(preview_json["resolved_count"], json!(1));
    assert_eq!(preview_json["applied_count"], json!(0));
    assert_eq!(preview_json["unresolved_count"], json!(1));
    let lib_rev = preview_json["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["file_path"] == "src/lib.rs")
        .expect("src/lib.rs entry")["revision"]
        .as_str()
        .expect("revision")
        .to_string();

    // 2. Stale revision fails closed without writing or staging.
    let stale = auto_resolve_all_conflicts_with_gate(
        &repo_str,
        &AutoResolveAllRequest {
            apply: true,
            expected_revisions: vec![AutoResolveBatchFileInput {
                file_path: "src/lib.rs".into(),
                revision: "0000000000000000".into(),
            }],
        },
        |_, _| Ok(allow_verdict()),
        |_| Ok(allow_verdict()),
    )
    .expect("stale revision returns structured fail-closed outcome");
    assert!(
        stale.stopped_on_error.is_some(),
        "stale revision must report stopped_on_error"
    );
    assert_eq!(
        stale.applied_count, 0,
        "stale revision must not apply any files"
    );
    assert!(
        std::fs::read_to_string(dir.join("src/lib.rs"))
            .unwrap()
            .contains("<<<<<<<"),
        "stale revision must leave conflicted file untouched"
    );

    // 3. Apply with matching revision stages src/lib.rs marker-free.
    let applied = auto_resolve_all_conflicts_with_gate(
        &repo_str,
        &AutoResolveAllRequest {
            apply: true,
            expected_revisions: vec![AutoResolveBatchFileInput {
                file_path: "src/lib.rs".into(),
                revision: lib_rev,
            }],
        },
        |_, _| Ok(allow_verdict()),
        |_| Ok(allow_verdict()),
    )
    .expect("apply succeeds");
    assert_eq!(applied.applied_count, 1);
    assert_eq!(applied.unresolved_count, 1);
    assert!(applied.stopped_on_error.is_none());
    let merged = std::fs::read_to_string(dir.join("src/lib.rs")).unwrap();
    assert!(merged.contains("use std::collections::HashMap;"));
    assert!(merged.contains("use std::io;"));
    assert!(!merged.contains("<<<<<<<"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn single_branch_merge_auto_resolves_imports_and_fails_closed_on_overlap() {
    // Disjoint import conflict resolves deterministically during merge_worktree_pipeline.
    let (dir_ok, _, _) = setup_conflict_branches("merge-ok", false);
    let repo_ok = dir_ok.to_string_lossy().to_string();
    let res = merge_worktree_pipeline(
        &repo_ok,
        "feat",
        Some("main"),
        true,
        Some("merge disjoint imports"),
        false,
    )
    .expect("single-branch merge auto-resolves disjoint imports");
    assert!(res.ok, "expected ok=true: {res:?}");
    let content = git(&dir_ok, &["show", "main:src/lib.rs"]);
    assert!(content.contains("use std::collections::HashMap;"));
    assert!(content.contains("use std::io;"));
    assert!(!content.contains("<<<<<<<"));
    let _ = std::fs::remove_dir_all(&dir_ok);

    // Overlapping edit fails closed.
    let (dir_fail, _, _) = setup_conflict_branches("merge-fail", true);
    let repo_fail = dir_fail.to_string_lossy().to_string();
    let res_fail = merge_worktree_pipeline(
        &repo_fail,
        "feat",
        Some("main"),
        true,
        Some("merge overlap"),
        false,
    );
    match res_fail {
        Ok(r) => assert!(!r.ok, "overlapping edit must not merge cleanly"),
        Err(_) => {}
    }
    let _ = std::fs::remove_dir_all(&dir_fail);
}

#[test]
fn stack_restack_and_pr_dry_run_quarantine_auto_resolve_or_fail_closed() {
    // 1. Disjoint import conflict: replay succeeds & PR dry-run quarantine reports Tier1Imports.
    let (dir_ok, main_oid, feat_oid) = setup_conflict_branches("restack-dryrun-ok", false);
    let base_oid = git(&dir_ok, &["merge-base", &main_oid, &feat_oid]);

    let mut dry_budget = DevMapFallbackBudget::per_landing();
    let tiers =
        inspect_auto_resolve_fresh_quarantine(&dir_ok, &main_oid, &feat_oid, None, &mut dry_budget)
            .expect("quarantine inspect ok");
    assert_eq!(tiers, Some(vec![ResolutionTier::Tier1Imports]));

    let mut replay_budget = DevMapFallbackBudget::per_landing();
    let replay = try_deterministic_replay_branch(
        &dir_ok,
        &main_oid,
        &base_oid,
        &feat_oid,
        &mut replay_budget,
        &mut |_| Ok(()),
    )
    .expect("deterministic replay ok");
    let new_tip = match replay {
        BranchReplay::NewTip(oid) => oid,
        other => panic!("expected BranchReplay::NewTip, got {other:?}"),
    };
    let content = git(&dir_ok, &["show", &format!("{new_tip}:src/lib.rs")]);
    assert!(content.contains("use std::collections::HashMap;"));
    assert!(content.contains("use std::io;"));
    assert!(!content.contains("<<<<<<<"));
    let _ = std::fs::remove_dir_all(&dir_ok);

    // 2. Overlapping edit: PR dry-run returns None & replay returns Conflict.
    let (dir_fail, main_oid, feat_oid) = setup_conflict_branches("restack-dryrun-fail", true);
    let base_oid = git(&dir_fail, &["merge-base", &main_oid, &feat_oid]);

    let mut dry_budget = DevMapFallbackBudget::per_landing();
    let tiers = inspect_auto_resolve_fresh_quarantine(
        &dir_fail,
        &main_oid,
        &feat_oid,
        None,
        &mut dry_budget,
    )
    .expect("quarantine inspect fail-closed");
    assert_eq!(tiers, None);

    let mut replay_budget = DevMapFallbackBudget::per_landing();
    let replay = try_deterministic_replay_branch(
        &dir_fail,
        &main_oid,
        &base_oid,
        &feat_oid,
        &mut replay_budget,
        &mut |_| Ok(()),
    )
    .expect("deterministic replay fail-closed");
    assert!(matches!(replay, BranchReplay::Conflict));
    let _ = std::fs::remove_dir_all(&dir_fail);
}

#[test]
fn land_proposal_headless_supports_content_chunks_and_session_trailers() {
    let (dir, main_oid, feat_oid) = setup_conflict_branches("proposal-land", true);
    git(&dir, &["config", "waylode.provenanceTrailers", "true"]);
    let repo_str = dir.to_string_lossy().to_string();
    let prop = land_proposals::create_proposal(
        &dir,
        &CreateProposalRequest {
            branch: "main".into(),
            tip_oid: main_oid.clone(),
            source_commit_oid: feat_oid.clone(),
            resolver: "test-resolver".into(),
            requested_by: "test-requester".into(),
            files: vec![
                ProposedFileInput {
                    path: "src/lib.rs".into(),
                    mode: "100644".into(),
                    bytes: b"use std::collections::HashMap;\nuse std::fmt;\nuse std::io;\n\npub fn run() -> usize {\n    1\n}\n".to_vec(),
                },
                ProposedFileInput {
                    path: "src/overlap.rs".into(),
                    mode: "100644".into(),
                    bytes: b"pub const X: i32 = 42;\n".to_vec(),
                },
            ],
            expected_old_oid: None,
        },
    )
    .expect("create_proposal");

    let outcome = land_proposal_headless(HeadlessProposalLandRequest {
        repo_path: repo_str,
        proposal_ref: prop.ref_name.clone(),
        target_branch: "main".into(),
        expected_proposal_commit_oid: Some(prop.proposal_commit_oid.clone()),
        expected_target_tip_oid: Some(main_oid),
        tree_oid: None,
        resolutions: vec![
            ProposalFileResolutionSpec {
                file_path: "src/lib.rs".into(),
                choice: "content".into(),
                revision: None,
                content: Some(
                    "use std::collections::HashMap;\nuse std::fmt;\nuse std::io;\n\npub fn run() -> usize {\n    99\n}\n"
                        .into(),
                ),
                chunks: None,
                hold_reason: None,
            },
            ProposalFileResolutionSpec {
                file_path: "src/overlap.rs".into(),
                choice: "chunks".into(),
                revision: None,
                content: None,
                chunks: Some(vec![ProposalChunkChoiceSpec {
                    kind: "accept_theirs".into(),
                    custom: None,
                }]),
                hold_reason: None,
            },
        ],
        held: false,
        resolver: Some("agent-r".into()),
        default_resolver: "cli",
        requested_by: Some("agent-a".into()),
        default_requested_by: "cli",
        commit_message: Some("Land resolved conflict with sessions".into()),
        session: Some(CommitSessionContext {
            session_id: "sess-author-1".into(),
            actor_kind: "claude".into(),
            transcript_path: None,
            summary: None,
        }),
        resolver_session: Some(CommitSessionContext {
            session_id: "sess-resolver-2".into(),
            actor_kind: "codex".into(),
            transcript_path: None,
            summary: None,
        }),
    })
    .expect("land_proposal_headless succeeds");

    let lib_text = git(
        &dir,
        &["show", &format!("{}:src/lib.rs", outcome.landed_oid)],
    );
    assert!(
        lib_text.contains("99"),
        "expected content choice: {lib_text}"
    );
    let overlap_text = git(
        &dir,
        &["show", &format!("{}:src/overlap.rs", outcome.landed_oid)],
    );
    assert!(
        overlap_text.contains("pub const X: i32 = 2;"),
        "expected chunks accept_theirs choice: {overlap_text}"
    );
    let msg = git(&dir, &["log", "-1", "--format=%B", &outcome.landed_oid]);
    assert!(
        msg.contains("Waylode-Session: sess-author-1"),
        "expected author session trailer in commit message:\n{msg}"
    );
    let note = git(
        &dir,
        &[
            "notes",
            "--ref=refs/notes/gitpulse/sessions",
            "show",
            &outcome.landed_oid,
        ],
    );
    assert!(
        note.contains("sess-author-1") && note.contains("sess-resolver-2"),
        "expected both author and resolver session contexts in session note:\n{note}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn unified_cli_parses_conflict_and_proposals_subcommands() {
    let os = |xs: &[&str]| xs.iter().map(OsString::from).collect::<Vec<_>>();
    assert!(matches!(
        parse_args(&os(&["conflict", "preview", "--repo", "/tmp/r", "--json"])),
        Some(Ok(CliCommand::Conflict(_)))
    ));
    assert!(matches!(
        parse_args(&os(&["conflict", "resolve", "--apply", "--json"])),
        Some(Ok(CliCommand::Conflict(_)))
    ));
    assert!(matches!(
        parse_args(&os(&[
            "proposals",
            "read",
            "--ref",
            "refs/gitpulse/proposals/abc/def",
            "--include-blobs"
        ])),
        Some(Ok(CliCommand::Proposals(_)))
    ));
    assert!(matches!(
        parse_args(&os(&[
            "proposals",
            "land",
            "--ref",
            "refs/gitpulse/proposals/abc/def",
            "--resolutions-json",
            "[]"
        ])),
        Some(Ok(CliCommand::Proposals(_)))
    ));
    assert!(matches!(
        parse_args(&os(&[
            "proposals",
            "drop",
            "--ref",
            "refs/gitpulse/proposals/abc/def"
        ])),
        Some(Ok(CliCommand::Proposals(_)))
    ));
}
