// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

#[test]
fn proposal_commands_load_and_build_resolved_tree() {
    use crate::engine::land_proposals::{create_proposal, CreateProposalRequest};

    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
    crate::test_support::git_in(repo, &["config", "user.name", "Tester"]);
    crate::test_support::git_in(repo, &["config", "user.email", "test@example.com"]);
    std::fs::write(repo.join("shared.txt"), "line1\nbase\nline3\n").unwrap();
    crate::test_support::git_in(repo, &["add", "shared.txt"]);
    crate::test_support::git_in(repo, &["commit", "-m", "base"]);

    crate::test_support::git_in(repo, &["checkout", "-b", "feat/proposal"]);
    std::fs::write(repo.join("shared.txt"), "line1\ntheirs\nline3\n").unwrap();
    crate::test_support::git_in(repo, &["add", "shared.txt"]);
    crate::test_support::git_in(repo, &["commit", "-m", "feat"]);
    let feat_oid = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string();

    crate::test_support::git_in(repo, &["checkout", "main"]);
    std::fs::write(repo.join("shared.txt"), "line1\nours\nline3\n").unwrap();
    crate::test_support::git_in(repo, &["add", "shared.txt"]);
    crate::test_support::git_in(repo, &["commit", "-m", "main"]);
    let main_oid = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string();
    crate::test_support::trust_repo(repo);

    let summary = create_proposal(
        repo,
        &CreateProposalRequest {
            branch: "main".to_string(),
            tip_oid: main_oid,
            source_commit_oid: feat_oid,
            resolver: "test-model".to_string(),
            requested_by: "tester".to_string(),
            files: vec![crate::engine::land_proposals::ProposedFileInput {
                path: "shared.txt".to_string(),
                mode: "100644".to_string(),
                bytes: b"line1\nmerged-by-proposal\nline3\n".to_vec(),
            }],
            expected_old_oid: None,
        },
    )
    .expect("create_proposal");

    let repo_str = repo.to_str().unwrap().to_string();
    let snapshot = tauri::async_runtime::block_on(cmd_load_conflict_proposal(
        repo_str.clone(),
        summary.ref_name.clone(),
    ))
    .expect("cmd_load_conflict_proposal");
    assert_eq!(snapshot.proposal_ref, summary.ref_name);
    assert_eq!(snapshot.files.len(), 1);
    assert_eq!(snapshot.files[0].file_path, "shared.txt");
    assert!(snapshot.files[0].proposed_marker_free);

    let built = tauri::async_runtime::block_on(cmd_build_resolved_proposal_tree(
        repo_str,
        BuildProposalTreeInput {
            proposal_ref: summary.ref_name,
            expected_proposal_commit_oid: Some(summary.proposal_commit_oid),
            target_tip_oid: None,
            resolutions: vec![ProposalFileResolutionInput {
                file_path: "shared.txt".to_string(),
                revision: Some(snapshot.files[0].snapshot.revision.clone()),
                choice: ProposalResolutionChoiceInput::AcceptProposal,
            }],
        },
    ))
    .expect("cmd_build_resolved_proposal_tree");
    assert_eq!(built.resolved_files, vec!["shared.txt".to_string()]);
    assert!(!built.tree_oid.is_empty());
}

#[test]
fn cmd_land_resolved_proposal_verifies_and_lands_end_to_end() {
    use crate::engine::land_proposals::{create_proposal, CreateProposalRequest};

    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
    crate::test_support::git_in(repo, &["config", "user.name", "Tester"]);
    crate::test_support::git_in(repo, &["config", "user.email", "test@example.com"]);
    std::fs::create_dir_all(repo.join(".waylode")).unwrap();
    std::fs::write(
        repo.join(".waylode/ci.toml"),
        "[[step]]\nname = \"check\"\nprogram = \"cargo\"\nargs = [\"--version\"]\n",
    )
    .unwrap();
    std::fs::write(repo.join("shared.txt"), "line1\nbase\nline3\n").unwrap();
    crate::test_support::git_in(repo, &["add", ".waylode/ci.toml", "shared.txt"]);
    crate::test_support::git_in(repo, &["commit", "-m", "base"]);

    crate::test_support::git_in(repo, &["checkout", "-b", "feat/proposal-land"]);
    std::fs::write(repo.join("shared.txt"), "line1\ntheirs\nline3\n").unwrap();
    crate::test_support::git_in(repo, &["add", "shared.txt"]);
    crate::test_support::git_in(repo, &["commit", "-m", "feat"]);
    let feat_oid = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string();

    crate::test_support::git_in(repo, &["checkout", "main"]);
    std::fs::write(repo.join("shared.txt"), "line1\nours\nline3\n").unwrap();
    crate::test_support::git_in(repo, &["add", "shared.txt"]);
    crate::test_support::git_in(repo, &["commit", "-m", "main"]);
    let main_oid = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string();
    crate::test_support::trust_repo(repo);

    let summary = create_proposal(
        repo,
        &CreateProposalRequest {
            branch: "main".to_string(),
            tip_oid: main_oid.clone(),
            source_commit_oid: feat_oid,
            resolver: "test-model".to_string(),
            requested_by: "tester".to_string(),
            files: vec![crate::engine::land_proposals::ProposedFileInput {
                path: "shared.txt".to_string(),
                mode: "100644".to_string(),
                bytes: b"line1\nmerged-by-proposal\nline3\n".to_vec(),
            }],
            expected_old_oid: None,
        },
    )
    .expect("create_proposal");

    let repo_str = repo.to_str().unwrap().to_string();
    let snapshot = tauri::async_runtime::block_on(cmd_load_conflict_proposal(
        repo_str.clone(),
        summary.ref_name.clone(),
    ))
    .expect("cmd_load_conflict_proposal");
    assert_eq!(snapshot.target_branch.as_deref(), Some("main"));

    let outcome = tauri::async_runtime::block_on(cmd_land_resolved_proposal(
        repo_str,
        LandResolvedProposalInput {
            proposal_ref: summary.ref_name.clone(),
            target_branch: "main".to_string(),
            expected_proposal_commit_oid: Some(summary.proposal_commit_oid),
            expected_target_tip_oid: Some(main_oid),
            tree_oid: None,
            resolutions: vec![ProposalFileResolutionInput {
                file_path: "shared.txt".to_string(),
                revision: Some(snapshot.files[0].snapshot.revision.clone()),
                choice: ProposalResolutionChoiceInput::AcceptProposal,
            }],
            resolver: None,
            requested_by: None,
            commit_message: None,
        },
    ))
    .expect("cmd_land_resolved_proposal");

    assert_eq!(outcome.target_branch, "main");
    assert!(outcome.green_ref_advanced);
    assert!(outcome.proposal_dropped);
    assert_eq!(
        crate::engine::git_cli::git_text(repo, &["rev-parse", "refs/heads/main"])
            .unwrap()
            .trim(),
        outcome.landed_oid
    );
    assert_eq!(
        crate::engine::git_cli::git_text(repo, &["rev-parse", "refs/gitpulse/green/main"])
            .unwrap()
            .trim(),
        outcome.landed_oid
    );
    assert!(
        crate::engine::git_cli::git_text(repo, &["rev-parse", "--verify", &summary.ref_name])
            .is_err(),
        "proposal ref must be dropped after landing"
    );
}

fn init_conflicted_repo(file_count: usize) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
    crate::test_support::git_in(repo, &["config", "user.name", "Tester"]);
    crate::test_support::git_in(repo, &["config", "user.email", "test@example.com"]);
    for i in 0..file_count {
        std::fs::write(repo.join(format!("file_{i}.txt")), format!("base {i}\n")).unwrap();
    }
    crate::test_support::git_in(repo, &["add", "."]);
    crate::test_support::git_in(repo, &["commit", "-m", "base"]);

    crate::test_support::git_in(repo, &["checkout", "-b", "incoming"]);
    for i in 0..file_count {
        std::fs::write(repo.join(format!("file_{i}.txt")), format!("theirs {i}\n")).unwrap();
    }
    crate::test_support::git_in(repo, &["add", "."]);
    crate::test_support::git_in(repo, &["commit", "-m", "incoming"]);

    crate::test_support::git_in(repo, &["checkout", "main"]);
    for i in 0..file_count {
        std::fs::write(repo.join(format!("file_{i}.txt")), format!("ours {i}\n")).unwrap();
    }
    crate::test_support::git_in(repo, &["add", "."]);
    crate::test_support::git_in(repo, &["commit", "-m", "ours"]);

    // Merge produces conflicts; non-zero exit is expected.
    let _ = crate::engine::git_cli::git_captured(repo, &["merge", "incoming"]);
    crate::test_support::trust_repo(repo);
    dir
}

#[test]
fn cmd_get_mergetool_config_and_unconfigured_launch_error() {
    let dir = init_conflicted_repo(1);
    let repo_str = dir.path().to_str().unwrap().to_string();

    // Ensure merge.tool is unset locally
    let _ = crate::engine::git_cli::git_captured(dir.path(), &["config", "--unset", "merge.tool"]);
    let cfg = tauri::async_runtime::block_on(cmd_get_mergetool_config(repo_str.clone()))
        .expect("cmd_get_mergetool_config");
    assert!(!cfg.configured);
    assert!(cfg.tool.is_none());

    let err =
        tauri::async_runtime::block_on(cmd_launch_mergetool(repo_str, "file_0.txt".to_string()))
            .expect_err("launch without merge.tool must fail");
    assert!(
        err.message.contains("git config merge.tool"),
        "expected setup hint, got: {}",
        err.message
    );
}

#[test]
fn cmd_launch_mergetool_rejects_path_traversal_and_spawns_non_blocking() {
    let dir = init_conflicted_repo(1);
    let repo = dir.path();
    let repo_str = repo.to_str().unwrap().to_string();

    // Configure a no-op mergetool so launch returns immediately without GUI.
    crate::test_support::git_in(repo, &["config", "merge.tool", "noop"]);
    crate::test_support::git_in(repo, &["config", "mergetool.noop.cmd", "true"]);
    crate::test_support::git_in(repo, &["config", "mergetool.noop.trustExitCode", "true"]);

    let cfg = tauri::async_runtime::block_on(cmd_get_mergetool_config(repo_str.clone()))
        .expect("cmd_get_mergetool_config");
    assert!(cfg.configured);
    assert_eq!(cfg.tool.as_deref(), Some("noop"));

    let traversal_err = tauri::async_runtime::block_on(cmd_launch_mergetool(
        repo_str.clone(),
        "../outside.txt".to_string(),
    ))
    .expect_err("path traversal must be rejected");
    assert!(!traversal_err.message.is_empty());

    let started = std::time::Instant::now();
    let res =
        tauri::async_runtime::block_on(cmd_launch_mergetool(repo_str, "file_0.txt".to_string()))
            .expect("configured mergetool launch should succeed");
    assert_eq!(res.output, "noop");
    assert!(
        started.elapsed()
            < crate::test_support::coverage_relaxed(std::time::Duration::from_secs(5)),
        "launch should return non-blocking"
    );
}

#[test]
fn cmd_bulk_resolve_conflicts_handles_multi_file_ours_theirs_and_partial_failure() {
    let dir = init_conflicted_repo(3);
    let repo = dir.path();
    let repo_str = repo.to_str().unwrap().to_string();

    // Resolve file_0 and file_1 as Ours, plus one non-conflicted path that should fail per-file.
    let res = tauri::async_runtime::block_on(cmd_bulk_resolve_conflicts(
        repo_str.clone(),
        vec![
            "file_0.txt".to_string(),
            "file_1.txt".to_string(),
            "not_conflicted.txt".to_string(),
        ],
        crate::engine::git_writer::BulkResolveSide::Ours,
    ))
    .expect("bulk resolve ours");

    assert!(
        res.output.op_snapshot_ref.starts_with("refs/gitpulse/ops/"),
        "expected op snapshot ref, got {}",
        res.output.op_snapshot_ref
    );
    assert_eq!(
        res.output.resolved,
        vec!["file_0.txt".to_string(), "file_1.txt".to_string()]
    );
    assert_eq!(res.output.failed.len(), 1);
    assert_eq!(res.output.failed[0].path, "not_conflicted.txt");
    assert_eq!(
        std::fs::read_to_string(repo.join("file_0.txt")).unwrap(),
        "ours 0\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("file_1.txt")).unwrap(),
        "ours 1\n"
    );

    // Resolve remaining file_2 as Theirs.
    let res2 = tauri::async_runtime::block_on(cmd_bulk_resolve_conflicts(
        repo_str,
        vec!["file_2.txt".to_string()],
        crate::engine::git_writer::BulkResolveSide::Theirs,
    ))
    .expect("bulk resolve theirs");
    assert_eq!(res2.output.resolved, vec!["file_2.txt".to_string()]);
    assert!(res2.output.failed.is_empty());
    assert_eq!(
        std::fs::read_to_string(repo.join("file_2.txt")).unwrap(),
        "theirs 2\n"
    );

    // No unmerged files remain.
    let unmerged = crate::engine::git_cli::git_text(repo, &["ls-files", "-u"]).unwrap();
    assert!(
        unmerged.trim().is_empty(),
        "expected no unmerged files, got: {unmerged}"
    );
}

#[test]
fn cmd_bulk_resolve_conflicts_handles_delete_modify_conflict() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
    crate::test_support::git_in(repo, &["config", "user.name", "Tester"]);
    crate::test_support::git_in(repo, &["config", "user.email", "test@example.com"]);
    std::fs::write(repo.join("gone.txt"), "base\n").unwrap();
    crate::test_support::git_in(repo, &["add", "gone.txt"]);
    crate::test_support::git_in(repo, &["commit", "-m", "base"]);

    crate::test_support::git_in(repo, &["checkout", "-b", "deleter"]);
    crate::test_support::git_in(repo, &["rm", "gone.txt"]);
    crate::test_support::git_in(repo, &["commit", "-m", "delete gone.txt"]);

    crate::test_support::git_in(repo, &["checkout", "main"]);
    std::fs::write(repo.join("gone.txt"), "modified on main\n").unwrap();
    crate::test_support::git_in(repo, &["add", "gone.txt"]);
    crate::test_support::git_in(repo, &["commit", "-m", "modify gone.txt"]);

    let _ = crate::engine::git_cli::git_captured(repo, &["merge", "deleter"]);
    crate::test_support::trust_repo(repo);

    let repo_str = repo.to_str().unwrap().to_string();
    let res = tauri::async_runtime::block_on(cmd_bulk_resolve_conflicts(
        repo_str,
        vec!["gone.txt".to_string()],
        crate::engine::git_writer::BulkResolveSide::Theirs,
    ))
    .expect("bulk resolve delete/modify as theirs");

    assert_eq!(res.output.resolved, vec!["gone.txt".to_string()]);
    assert!(res.output.failed.is_empty());
    assert!(
        !repo.join("gone.txt").exists(),
        "deleted side must remove file"
    );
    let unmerged = crate::engine::git_cli::git_text(repo, &["ls-files", "-u"]).unwrap();
    assert!(unmerged.trim().is_empty());
}

#[test]
fn benchmark_bulk_resolve_20_files_and_mergetool_launch_5x() {
    let mut bulk_ms = Vec::with_capacity(5);
    for _ in 0..5 {
        let dir = init_conflicted_repo(20);
        let repo_str = dir.path().to_str().unwrap().to_string();
        let paths: Vec<String> = (0..20).map(|i| format!("file_{i}.txt")).collect();
        let t0 = std::time::Instant::now();
        let res = tauri::async_runtime::block_on(cmd_bulk_resolve_conflicts(
            repo_str,
            paths,
            crate::engine::git_writer::BulkResolveSide::Ours,
        ))
        .expect("bulk resolve 20 files");
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(res.output.resolved.len(), 20);
        assert!(res.output.failed.is_empty());
        bulk_ms.push(elapsed_ms);
    }
    bulk_ms.sort_by(|a, b| a.total_cmp(b));
    eprintln!(
        "BENCH bulk_resolve_20_files (5 runs): min={:.1}ms median={:.1}ms max={:.1}ms",
        bulk_ms[0], bulk_ms[2], bulk_ms[4]
    );

    let dir = init_conflicted_repo(1);
    let repo = dir.path();
    crate::test_support::git_in(repo, &["config", "merge.tool", "noop"]);
    crate::test_support::git_in(repo, &["config", "mergetool.noop.cmd", "true"]);
    crate::test_support::git_in(repo, &["config", "mergetool.noop.trustExitCode", "true"]);
    let repo_str = repo.to_str().unwrap().to_string();

    let mut launch_ms = Vec::with_capacity(5);
    for _ in 0..5 {
        let t0 = std::time::Instant::now();
        let res = tauri::async_runtime::block_on(cmd_launch_mergetool(
            repo_str.clone(),
            "file_0.txt".to_string(),
        ))
        .expect("launch noop mergetool");
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(res.output, "noop");
        launch_ms.push(elapsed_ms);
    }
    launch_ms.sort_by(|a, b| a.total_cmp(b));
    eprintln!(
        "BENCH launch_mergetool_noop (5 runs): min={:.1}ms median={:.1}ms max={:.1}ms",
        launch_ms[0], launch_ms[2], launch_ms[4]
    );
}

#[test]
fn cmd_list_conflict_proposals_lists_all_proposals_beyond_10_ref_inventory_cap() {
    use crate::engine::land_proposals::{
        create_proposal, CreateProposalRequest, ProposedFileInput,
    };

    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
    crate::test_support::git_in(repo, &["config", "user.name", "Tester"]);
    crate::test_support::git_in(repo, &["config", "user.email", "test@example.com"]);
    std::fs::write(repo.join("shared.txt"), "base\n").unwrap();
    crate::test_support::git_in(repo, &["add", "shared.txt"]);
    crate::test_support::git_in(repo, &["commit", "-m", "base"]);
    let base_oid = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string();

    // Create two conflicting branches to park two proposals.
    crate::test_support::git_in(repo, &["checkout", "-q", "-b", "feat/one", &base_oid]);
    std::fs::write(repo.join("shared.txt"), "one\n").unwrap();
    crate::test_support::git_in(repo, &["add", "shared.txt"]);
    crate::test_support::git_in(repo, &["commit", "-q", "-m", "one"]);
    let one_oid = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string();

    crate::test_support::git_in(repo, &["checkout", "-q", "-b", "feat/two", &base_oid]);
    std::fs::write(repo.join("shared.txt"), "two\n").unwrap();
    crate::test_support::git_in(repo, &["add", "shared.txt"]);
    crate::test_support::git_in(repo, &["commit", "-q", "-m", "two"]);
    let two_oid = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string();

    crate::test_support::git_in(repo, &["checkout", "-q", "main"]);
    std::fs::write(repo.join("shared.txt"), "main\n").unwrap();
    crate::test_support::git_in(repo, &["add", "shared.txt"]);
    crate::test_support::git_in(repo, &["commit", "-q", "-m", "main"]);
    let main_oid = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string();
    crate::test_support::trust_repo(repo);

    let p1 = create_proposal(
        repo,
        &CreateProposalRequest {
            branch: "main".to_string(),
            tip_oid: main_oid.clone(),
            source_commit_oid: one_oid,
            resolver: "land-queue".to_string(),
            requested_by: "feat/one".to_string(),
            files: vec![ProposedFileInput {
                path: "shared.txt".to_string(),
                mode: "100644".to_string(),
                bytes: b"resolved-one\n".to_vec(),
            }],
            expected_old_oid: None,
        },
    )
    .expect("proposal 1");

    let p2 = create_proposal(
        repo,
        &CreateProposalRequest {
            branch: "release".to_string(),
            tip_oid: main_oid.clone(),
            source_commit_oid: two_oid,
            resolver: "mechanical".to_string(),
            requested_by: "feat/two".to_string(),
            files: vec![ProposedFileInput {
                path: "shared.txt".to_string(),
                mode: "100644".to_string(),
                bytes: b"resolved-two\n".to_vec(),
            }],
            expected_old_oid: None,
        },
    )
    .expect("proposal 2");

    // Create 15 refs/gitpulse/turns/* refs so total refs/gitpulse/* exceeds the 10-ref inventory cap.
    for i in 0..15 {
        let ref_name = format!("refs/gitpulse/turns/turn-{i:02}");
        crate::test_support::git_in(repo, &["update-ref", &ref_name, &main_oid]);
    }

    let repo_str = repo.to_str().unwrap().to_string();
    let all = tauri::async_runtime::block_on(cmd_list_conflict_proposals(repo_str.clone(), None))
        .expect("cmd_list_conflict_proposals all");
    assert_eq!(all.skipped, 0);
    let listed_refs: Vec<&str> = all.proposals.iter().map(|p| p.ref_name.as_str()).collect();
    assert_eq!(listed_refs.len(), 2);
    assert!(listed_refs.contains(&p1.ref_name.as_str()));
    assert!(listed_refs.contains(&p2.ref_name.as_str()));

    let main_only = tauri::async_runtime::block_on(cmd_list_conflict_proposals(
        repo_str,
        Some("main".to_string()),
    ))
    .expect("cmd_list_conflict_proposals filtered");
    assert_eq!(main_only.proposals.len(), 1);
    assert_eq!(main_only.proposals[0].ref_name, p1.ref_name);
}
