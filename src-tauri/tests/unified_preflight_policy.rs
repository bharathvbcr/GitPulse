//! End-to-end integration tests for the unified preflight policy coordinator
//! and deterministic local scope inference across PR merge, LaunchCoordinator,
//! workbench preparation, and MCP callers.

mod common;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{json, Value};
use waylode_lib::engine::agent_bus::{
    register_or_update_lane, LaunchPreflightRequest, LaunchPreflightVerdict, RadarScanError,
};
use waylode_lib::engine::scope_inference::{infer_launch_scope, ScopeInferenceInput};
use waylode_lib::github::pr_coordinator::{evaluate_preflight_gate, PrGateAction, PrGatePolicy};
use waylode_lib::github::pr_preflight::{
    PrPreflightCiNote, PrPreflightCollisionRadar, PrPreflightDevmapBlast, PrPreflightMergeability,
    PrPreflightReport,
};
use waylode_lib::github::{
    pr_action_argv, GitHubRepoRef, PrAction, PrBranchProtectionSummary, PrMergeMethod,
};
use waylode_lib::ipc_error::CommandError;
use waylode_lib::preflight_policy::{
    evaluate_launch_gate_policy, InferredLaunchScope, LaunchCoordinator, LaunchGatePolicy,
    LaunchGateRequest, PreflightGateDecision, PreflightScopeSource,
};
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

fn init_temp_repo() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().to_path_buf();
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.email", "test@waylode.local"]);
    git(&repo, &["config", "user.name", "Waylode Test"]);
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(repo.join("src/auth.rs"), "pub fn verify_token() {}\n").unwrap();
    fs::write(repo.join("src/billing.rs"), "pub fn charge() {}\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "initial"]);
    let repo_str = repo.to_str().unwrap();
    let preview = waylode_lib::repository_trust::inspect(repo_str).expect("inspect repo");
    waylode_lib::repository_trust::grant(repo_str, &preview.identity, true).expect("grant trust");
    (dir, repo)
}

fn sample_clean_pr_report() -> PrPreflightReport {
    PrPreflightReport {
        verdict: "ready".into(),
        number: Some(42),
        head_ref: "feat/demo".into(),
        base_ref: "main".into(),
        head_oid: "1111111111111111111111111111111111111111".into(),
        base_oid: "2222222222222222222222222222222222222222".into(),
        working_tree_clean: true,
        dirty_files_count: 0,
        ci_note: PrPreflightCiNote {
            status: "passed".into(),
            verdict: Some("pass".into()),
            checked_by: Some("ci_local".into()),
            verified_at: Some(1_700_000_000),
            reason: None,
        },
        mergeability: PrPreflightMergeability {
            state: "clean".into(),
            conflict_paths: Vec::new(),
            conflict_paths_total: 0,
            reason: None,
        },
        collision_radar: PrPreflightCollisionRadar {
            state: "clean".into(),
            odb_conflicts: 0,
            claim_conflicts: 0,
            semantic_conflicts: 0,
            conflict_paths: Vec::new(),
            truncated: false,
            reason: None,
        },
        devmap_blast: PrPreflightDevmapBlast {
            available: false,
            changed_files_count: 1,
            total_impacted: 0,
            affected_tests_count: 0,
            truncated: false,
            reason: None,
        },
        ci_status: "pass".into(),
        failing_checks: Vec::new(),
        pending_checks: Vec::new(),
        merge_state: "CLEAN".into(),
        review_decision: "APPROVED".into(),
        branch_protection: None,
        auto_merge_allowed: false,
        merge_gate_passes: false,
        warnings: Vec::new(),
        blockers: Vec::new(),
    }
}

#[test]
fn pr_coordinator_fails_closed_on_empty_head_oid_unknown_mergeability_and_unknown_verdict() {
    common::unmetered_spawns();
    let policy = PrGatePolicy::default();
    let merge_action = PrGateAction::Merge {
        number: 42,
        expected_head_oid: "1111111111111111111111111111111111111111".into(),
    };

    // 1. Empty report.head_oid (e.g. gh unavailable) fails closed.
    let mut empty_head = sample_clean_pr_report();
    empty_head.head_oid.clear();
    let err = evaluate_preflight_gate(&empty_head, &policy, &merge_action, false, None)
        .unwrap_err()
        .into_message();
    assert!(
        err.contains("head commit") && err.contains("override_preflight=true"),
        "empty report head_oid must fail closed: {err}"
    );

    // 2. Empty expected_head_oid fails closed.
    let empty_expected_action = PrGateAction::Merge {
        number: 42,
        expected_head_oid: String::new(),
    };
    let err = evaluate_preflight_gate(
        &sample_clean_pr_report(),
        &policy,
        &empty_expected_action,
        false,
        None,
    )
    .unwrap_err()
    .into_message();
    assert!(
        err.contains("head commit") && err.contains("override_preflight=true"),
        "empty expected head_oid must fail closed: {err}"
    );

    // 3. Unknown mergeability.state fails closed unless override_preflight is true.
    let mut unknown_merge = sample_clean_pr_report();
    unknown_merge.verdict = "unknown".into();
    unknown_merge.mergeability.state = "unknown".into();
    unknown_merge.mergeability.reason = Some("merge-tree timed out".into());
    let err = evaluate_preflight_gate(&unknown_merge, &policy, &merge_action, false, None)
        .unwrap_err()
        .into_message();
    assert!(
        err.contains("unknown") && err.contains("merge-tree timed out"),
        "unknown mergeability must fail closed: {err}"
    );

    let overridden = evaluate_preflight_gate(
        &unknown_merge,
        &policy,
        &merge_action,
        true,
        Some("verified locally"),
    )
    .unwrap();
    assert_eq!(overridden.decision, PreflightGateDecision::Allow);
    assert!(overridden.allowed);
    assert!(overridden.overridden);
    assert_eq!(
        overridden.policy_outcome.decision,
        PreflightGateDecision::Allow
    );

    // 4. Catch-all "blocked" verdict with no individual categorized blockers still fails closed.
    let mut blocked_only = sample_clean_pr_report();
    blocked_only.verdict = "blocked".into();
    let err = evaluate_preflight_gate(&blocked_only, &policy, &merge_action, false, None)
        .unwrap_err()
        .into_message();
    assert!(
        err.contains("blocked"),
        "blocked verdict catch-all must fail closed: {err}"
    );
}

#[test]
fn pr_coordinator_blocks_branch_protection_review_decision_codeowners_and_unresolved_threads() {
    common::unmetered_spawns();
    let policy = PrGatePolicy::default();
    let merge_action = PrGateAction::Merge {
        number: 42,
        expected_head_oid: "1111111111111111111111111111111111111111".into(),
    };

    // Clean merge-tree and passing CI, but BLOCKED + REVIEW_REQUIRED + missing CODEOWNERS + 1 unresolved thread.
    let mut blocked = sample_clean_pr_report();
    blocked.merge_state = "BLOCKED".into();
    blocked.review_decision = "REVIEW_REQUIRED".into();
    blocked.branch_protection = Some(PrBranchProtectionSummary {
        available: true,
        required_checks: vec!["ci/test".into()],
        required_approving_review_count: Some(2),
        approving_review_count: 1,
        requires_code_owner_reviews: Some(true),
        code_owner_approval_satisfied: Some(false),
        requires_conversation_resolution: Some(true),
        unresolved_thread_count: 1,
        unresolved_threads_truncated: false,
        fallback_notice: None,
    });

    let err = evaluate_preflight_gate(&blocked, &policy, &merge_action, false, None)
        .unwrap_err()
        .into_message();
    assert!(err.contains("BLOCKED"), "expected BLOCKED blocker: {err}");
    assert!(
        err.contains("REVIEW_REQUIRED"),
        "expected REVIEW_REQUIRED blocker: {err}"
    );
    assert!(
        err.contains("CODEOWNERS"),
        "expected CODEOWNERS blocker: {err}"
    );
    assert!(
        err.contains("1 unresolved review thread"),
        "expected unresolved thread blocker: {err}"
    );

    // Explicitly overriding preflight allows the merge and records the reason.
    let overridden = evaluate_preflight_gate(
        &blocked,
        &policy,
        &merge_action,
        true,
        Some("Maintainer override"),
    )
    .unwrap();
    assert!(overridden.allowed);
    assert!(overridden.overridden);
    assert_eq!(
        overridden.override_reason.as_deref(),
        Some("Maintainer override")
    );

    // Graceful fallback: when GraphQL ruleset data is unavailable, BEHIND and CHANGES_REQUESTED still block.
    let mut degraded = sample_clean_pr_report();
    degraded.merge_state = "BEHIND".into();
    degraded.review_decision = "CHANGES_REQUESTED".into();
    degraded.branch_protection = Some(PrBranchProtectionSummary {
        available: false,
        fallback_notice: Some("GraphQL unavailable".into()),
        ..PrBranchProtectionSummary::default()
    });
    let err = evaluate_preflight_gate(&degraded, &policy, &merge_action, false, None)
        .unwrap_err()
        .into_message();
    assert!(err.contains("BEHIND"), "expected BEHIND blocker: {err}");
    assert!(
        err.contains("CHANGES_REQUESTED"),
        "expected CHANGES_REQUESTED blocker: {err}"
    );
}

#[test]
fn pr_action_argv_supports_all_seven_pr_lifecycle_actions() {
    common::unmetered_spawns();
    let remote = GitHubRepoRef {
        host: "github.com".into(),
        owner: "acme".into(),
        name: "app".into(),
    };
    let sha = "a".repeat(40);
    let cases = vec![
        (
            PrAction::Ready {
                number: 12,
                undo: false,
            },
            vec!["gh", "pr", "ready", "12", "--repo", "acme/app"],
        ),
        (
            PrAction::Ready {
                number: 12,
                undo: true,
            },
            vec!["gh", "pr", "ready", "12", "--undo", "--repo", "acme/app"],
        ),
        (
            PrAction::UpdateBranch {
                number: 12,
                rebase: false,
            },
            vec!["gh", "pr", "update-branch", "12", "--repo", "acme/app"],
        ),
        (
            PrAction::UpdateBranch {
                number: 12,
                rebase: true,
            },
            vec![
                "gh",
                "pr",
                "update-branch",
                "12",
                "--rebase",
                "--repo",
                "acme/app",
            ],
        ),
        (
            PrAction::EnableAutoMerge {
                number: 12,
                method: PrMergeMethod::Squash,
                head_oid: sha.clone(),
                override_preflight: false,
                override_reason: None,
            },
            vec![
                "gh",
                "pr",
                "merge",
                "12",
                "--auto",
                "--squash",
                "--match-head-commit",
                sha.as_str(),
                "--repo",
                "acme/app",
            ],
        ),
        (
            PrAction::DisableAutoMerge { number: 12 },
            vec![
                "gh",
                "pr",
                "merge",
                "12",
                "--disable-auto",
                "--repo",
                "acme/app",
            ],
        ),
        (
            PrAction::Close { number: 12 },
            vec!["gh", "pr", "close", "12", "--repo", "acme/app"],
        ),
        (
            PrAction::Reopen { number: 12 },
            vec!["gh", "pr", "reopen", "12", "--repo", "acme/app"],
        ),
        (
            PrAction::Edit {
                number: 12,
                title: Some("New title".into()),
                body: None,
                expected_body: None,
                base: Some("release".into()),
            },
            vec![
                "gh",
                "pr",
                "edit",
                "12",
                "--title",
                "New title",
                "--base",
                "release",
                "--repo",
                "acme/app",
            ],
        ),
    ];

    for (action, expected) in cases {
        let got = pr_action_argv(&remote, &action, None).expect("expected valid gh pr argv");
        assert_eq!(got, expected);
    }
}

#[test]
fn launch_coordinator_infers_scope_from_text_and_branch_diff_and_fails_closed_when_unscoped() {
    common::unmetered_spawns();
    let (_dir, repo) = init_temp_repo();
    let repo_str = repo.to_str().unwrap();

    // Create a local branch with a committed edit to src/billing.rs.
    git(&repo, &["checkout", "-b", "feat/billing-fix"]);
    fs::write(
        repo.join("src/billing.rs"),
        "pub fn charge() { /* v2 */ }\n",
    )
    .unwrap();
    git(&repo, &["add", "src/billing.rs"]);
    git(&repo, &["commit", "-m", "update billing"]);
    git(&repo, &["checkout", "main"]);

    // Register an active sibling lane claiming src/auth.rs and src/billing.rs.
    register_or_update_lane(
        repo_str,
        "agent-sibling",
        "feat/sibling",
        None,
        &[],
        &["src/auth.rs".into(), "src/billing.rs".into()],
        &[],
    )
    .unwrap();

    let cache_dir = tempfile::tempdir().unwrap();
    let coord = LaunchCoordinator::with_cache_dir(repo.clone(), cache_dir.path().to_path_buf());
    let trusted = waylode_lib::repository_trust::TrustedRepoRoot::require(&repo).unwrap();

    // 1. Task text mentions src/auth.rs -> inferred scope triggers Layer 1 conflict block.
    let text_refusal = coord
        .enforce_launch_gate(
            &trusted,
            LaunchGateRequest {
                preflight: LaunchPreflightRequest {
                    candidate_file_symbols: Default::default(),
                    repo_path: repo_str.into(),
                    checkout_path: Some(repo_str.into()),
                    target_branch: Some("feat/new-auth".into()),
                    candidate_files: Vec::new(),
                    candidate_symbols: Vec::new(),
                    scope_source: PreflightScopeSource::default(),
                    exclude_agent_id: None,
                    exclude_session_id: None,
                    exclude_run_id: None,
                    isolate_worktree: true,
                },
                task_id: None,
                task_title: Some("Harden src/auth.rs token verification".into()),
                task_description: Some("Inspect `verify_token`".into()),
                extra_text: Vec::new(),
                override_conflicts: false,
                override_reason: None,
                caller: "test".into(),
                target_label: "auth".into(),
                person_waiting: false,
            },
        )
        .unwrap_err();
    assert_eq!(text_refusal.code, "preflight_conflict");
    assert_eq!(
        text_refusal.inferred_scope.source,
        PreflightScopeSource::Inferred
    );
    assert!(text_refusal
        .inferred_scope
        .files
        .contains(&"src/auth.rs".to_string()));
    assert!(text_refusal
        .verdict
        .as_ref()
        .unwrap()
        .offending_paths
        .contains(&"src/auth.rs".to_string()));

    // 2. Local target branch diff against base infers src/billing.rs and triggers Layer 1 block.
    let branch_refusal = coord
        .enforce_launch_gate(
            &trusted,
            LaunchGateRequest {
                preflight: LaunchPreflightRequest {
                    candidate_file_symbols: Default::default(),
                    repo_path: repo_str.into(),
                    checkout_path: Some(repo_str.into()),
                    target_branch: Some("feat/billing-fix".into()),
                    candidate_files: Vec::new(),
                    candidate_symbols: Vec::new(),
                    scope_source: PreflightScopeSource::default(),
                    exclude_agent_id: None,
                    exclude_session_id: None,
                    exclude_run_id: None,
                    isolate_worktree: true,
                },
                task_id: None,
                task_title: Some("Continue branch".into()),
                task_description: None,
                extra_text: Vec::new(),
                override_conflicts: false,
                override_reason: None,
                caller: "test".into(),
                target_label: "billing".into(),
                person_waiting: false,
            },
        )
        .unwrap_err();
    assert_eq!(branch_refusal.code, "preflight_conflict");
    assert_eq!(
        branch_refusal.inferred_scope.source,
        PreflightScopeSource::Inferred
    );
    assert!(branch_refusal
        .inferred_scope
        .sources
        .contains(&"branch_diff".to_string()));
    assert!(branch_refusal
        .inferred_scope
        .files
        .contains(&"src/billing.rs".to_string()));

    // 3. Unscoped isolated launch while sibling lanes hold claims fails closed as conflict.
    let unscoped_refusal = coord
        .enforce_launch_gate(
            &trusted,
            LaunchGateRequest {
                preflight: LaunchPreflightRequest {
                    candidate_file_symbols: Default::default(),
                    repo_path: repo_str.into(),
                    checkout_path: Some(repo_str.into()),
                    target_branch: Some("feat/unscoped".into()),
                    candidate_files: Vec::new(),
                    candidate_symbols: Vec::new(),
                    scope_source: PreflightScopeSource::default(),
                    exclude_agent_id: None,
                    exclude_session_id: None,
                    exclude_run_id: None,
                    isolate_worktree: true,
                },
                task_id: None,
                task_title: Some("General cleanup".into()),
                task_description: Some("No specific files yet".into()),
                extra_text: Vec::new(),
                override_conflicts: false,
                override_reason: None,
                caller: "test".into(),
                target_label: "unscoped".into(),
                person_waiting: false,
            },
        )
        .unwrap_err();
    assert_eq!(unscoped_refusal.code, "preflight_conflict");
    assert_eq!(
        unscoped_refusal.inferred_scope.source,
        PreflightScopeSource::Empty
    );
    let verdict = unscoped_refusal.verdict.as_ref().unwrap();
    assert!(verdict.blocked);
    assert!(!verdict.ok);
    assert_eq!(
        verdict.policy_decision,
        PreflightGateDecision::RequireOverride
    );

    // 4. Explicit override succeeds and records an audit entry.
    let overridden = coord
        .enforce_launch_gate(
            &trusted,
            LaunchGateRequest {
                preflight: LaunchPreflightRequest {
                    candidate_file_symbols: Default::default(),
                    repo_path: repo_str.into(),
                    checkout_path: Some(repo_str.into()),
                    target_branch: Some("feat/unscoped".into()),
                    candidate_files: Vec::new(),
                    candidate_symbols: Vec::new(),
                    scope_source: PreflightScopeSource::default(),
                    exclude_agent_id: None,
                    exclude_session_id: None,
                    exclude_run_id: None,
                    isolate_worktree: true,
                },
                task_id: None,
                task_title: Some("General cleanup".into()),
                task_description: None,
                extra_text: Vec::new(),
                override_conflicts: true,
                override_reason: Some("Operator confirmed isolated exploration".into()),
                caller: "test".into(),
                target_label: "unscoped".into(),
                person_waiting: false,
            },
        )
        .unwrap();
    assert!(overridden.policy.allowed);
    assert!(overridden.policy.overridden);
    assert_eq!(coord.override_audit_records().len(), 1);
    assert_eq!(
        coord.override_audit_records()[0].reason.as_deref(),
        Some("Operator confirmed isolated exploration")
    );
}

#[test]
fn launch_gate_policy_refuses_degraded_radar_and_errors_consistently() {
    common::unmetered_spawns();
    let policy = LaunchGatePolicy::default();
    let scope = InferredLaunchScope {
        source: PreflightScopeSource::Explicit,
        files: vec!["src/auth.rs".into()],
        symbols: Vec::new(),
        sources: vec!["explicit".into()],
    };
    let degraded_verdict = LaunchPreflightVerdict {
        ok: false,
        blocked: false,
        degraded: true,
        summary: "No blocking conflicts found, but preflight coverage was partial.".into(),
        offending_paths: Vec::new(),
        holding_lanes: Vec::new(),
        claim_hits: Vec::new(),
        dirty_hits: Vec::new(),
        semantic_hits: Vec::new(),
        odb_hits: Vec::new(),
        branch_divergence: None,
        csr_graph_available: false,
        worktrees_scanned: 1,
        worktrees_unscanned: 1,
        truncated: false,
        scan_errors: vec![RadarScanError {
            worktree: "/tmp/wt".into(),
            error: "permission denied".into(),
        }],
        scope_source: PreflightScopeSource::Explicit,
        semantic_unchecked: None,
        inferred_files: vec!["src/auth.rs".into()],
        inferred_symbols: Vec::new(),
        policy_decision: PreflightGateDecision::RequireOverride,
        policy_reason: Some("partial coverage".into()),
    };

    let degraded_err = evaluate_launch_gate_policy(
        Ok(degraded_verdict),
        scope.clone(),
        true,
        &policy,
        false,
        None,
    )
    .unwrap_err();
    assert_eq!(degraded_err.code, "preflight_degraded");
    assert_eq!(
        degraded_err.policy.decision,
        PreflightGateDecision::RequireOverride
    );

    let err_refusal = evaluate_launch_gate_policy(
        Err(CommandError::plain("git worktree list failed")),
        scope,
        true,
        &policy,
        false,
        None,
    )
    .unwrap_err();
    assert_eq!(err_refusal.code, "preflight_error");
    assert!(err_refusal.reason.contains("git worktree list failed"));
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

#[test]
fn mcp_kickoff_and_terminal_spawn_return_consistent_policy_and_inferred_scope_refusals() {
    common::unmetered_spawns();
    let (_dir, repo) = init_temp_repo();
    let repo_str = repo.to_str().unwrap();

    // Register an active lane claiming src/auth.rs.
    register_or_update_lane(
        repo_str,
        "agent-holder",
        "feat/holder",
        None,
        &[],
        &["src/auth.rs".into()],
        &[],
    )
    .unwrap();

    // Verify deterministic scope inference directly matches what MCP receives.
    let inferred = infer_launch_scope(&ScopeInferenceInput {
        repo_path: repo_str,
        explicit_files: &[],
        explicit_symbols: &[],
        task_id: None,
        task_title: None,
        task_description: Some("Refactor src/auth.rs token check"),
        extra_text: &[],
        target_branch: None,
    });
    assert_eq!(inferred.source, PreflightScopeSource::Inferred);
    assert_eq!(inferred.files, vec!["src/auth.rs".to_string()]);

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
        // 1. waylode_kickoff_agent with NO claimed_files, mentioning src/auth.rs in instructions
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "waylode_kickoff_agent",
                "arguments": {
                    "repo_path": repo_str,
                    "from_agent": "claude:lead",
                    "to_agent": "codex:worker",
                    "task_id": "task-inferred",
                    "branch": "feat/inferred-auth",
                    "instructions": "Update src/auth.rs to reject expired tokens"
                }
            }
        }),
        // 2. waylode_kickoff_agent with NO claimed_files and NO recognizable files -> unscoped degraded block
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "waylode_kickoff_agent",
                "arguments": {
                    "repo_path": repo_str,
                    "from_agent": "claude:lead",
                    "to_agent": "codex:worker-2",
                    "task_id": "task-unscoped",
                    "branch": "feat/unscoped-task",
                    "instructions": "Explore general architecture"
                }
            }
        }),
        // 3. waylode_terminal_spawn with NO claimed_files, mentioning src/auth.rs in prompt
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "waylode_terminal_spawn",
                "arguments": {
                    "repo_path": repo_str,
                    "prompt": "Fix token check in src/auth.rs",
                    "isolate_worktree": true
                }
            }
        }),
        // 4. waylode_terminal_spawn isolated with NO scope -> unscoped degraded refusal
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "waylode_terminal_spawn",
                "arguments": {
                    "repo_path": repo_str,
                    "prompt": "General exploration without files",
                    "isolate_worktree": true
                }
            }
        }),
    ]);

    let r2 = responses
        .iter()
        .find(|r| r.get("id") == Some(&json!(2)))
        .expect("kickoff inferred response");
    let text2 = r2["result"]["content"][0]["text"].as_str().unwrap();
    let payload2: Value = serde_json::from_str(text2).unwrap_or_else(|_| panic!("{text2}"));
    assert_eq!(payload2["refused"], json!(true), "{payload2}");
    assert_eq!(payload2["code"], json!("preflight_conflict"), "{payload2}");
    assert_eq!(
        payload2["inferred_scope"]["source"],
        json!("inferred"),
        "{payload2}"
    );
    assert_eq!(
        payload2["policy"]["decision"],
        json!("require_override"),
        "{payload2}"
    );

    let r3 = responses
        .iter()
        .find(|r| r.get("id") == Some(&json!(3)))
        .expect("kickoff unscoped response");
    let text3 = r3["result"]["content"][0]["text"].as_str().unwrap();
    let payload3: Value = serde_json::from_str(text3).unwrap_or_else(|_| panic!("{text3}"));
    assert_eq!(payload3["refused"], json!(true), "{payload3}");
    assert_eq!(payload3["code"], json!("preflight_conflict"), "{payload3}");
    assert_eq!(
        payload3["inferred_scope"]["source"],
        json!("empty"),
        "{payload3}"
    );
    assert_eq!(
        payload3["policy"]["decision"],
        json!("require_override"),
        "{payload3}"
    );

    // A build without terminals has no launch to hold, and says that first.
    for (id, source) in [(4, "inferred"), (5, "empty")] {
        let response = responses
            .iter()
            .find(|r| r.get("id") == Some(&json!(id)))
            .expect("terminal_spawn response");
        let text = response["result"]["content"][0]["text"].as_str().unwrap();
        if cfg!(all(not(target_os = "macos"), not(feature = "gui"))) {
            assert_eq!(response["result"]["isError"], json!(true), "{response}");
            assert!(text.contains("No terminals here"), "{text}");
            continue;
        }
        let payload: Value = serde_json::from_str(text).unwrap_or_else(|_| panic!("{text}"));
        assert_eq!(payload["refused"], json!(true), "{payload}");
        assert_eq!(payload["code"], json!("preflight_conflict"), "{payload}");
        assert_eq!(
            payload["inferred_scope"]["source"],
            json!(source),
            "{payload}"
        );
        assert_eq!(
            payload["policy"]["decision"],
            json!("require_override"),
            "{payload}"
        );
    }
}
