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

#[test]
fn cmd_list_conflict_proposals_returns_all_proposals_beyond_ten_ref_cap() {
    use crate::engine::land_proposals::{create_proposal, CreateProposalRequest};

    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
    crate::test_support::git_in(repo, &["config", "user.name", "Tester"]);
    crate::test_support::git_in(repo, &["config", "user.email", "test@example.com"]);
    std::fs::write(repo.join("shared.txt"), "base\n").unwrap();
    crate::test_support::git_in(repo, &["add", "shared.txt"]);
    crate::test_support::git_in(repo, &["commit", "-m", "base"]);
    let main_oid = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string();
    crate::test_support::trust_repo(repo);

    // Create 12 distinct proposals plus 12 unrelated refs/gitpulse/checkpoints/* refs
    // to prove cmd_list_conflict_proposals does not hit the 10-sample inventory cap.
    let mut expected_refs = Vec::new();
    for idx in 0..12 {
        crate::test_support::git_in(repo, &["checkout", "-b", &format!("feat/p-{idx}"), "main"]);
        std::fs::write(repo.join("shared.txt"), format!("variant-{idx}\n")).unwrap();
        crate::test_support::git_in(repo, &["add", "shared.txt"]);
        crate::test_support::git_in(repo, &["commit", "-m", &format!("feat {idx}")]);
        let feat_oid = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        let summary = create_proposal(
            repo,
            &CreateProposalRequest {
                branch: "main".to_string(),
                tip_oid: main_oid.clone(),
                source_commit_oid: feat_oid.clone(),
                resolver: "land-queue".to_string(),
                requested_by: format!("feat/p-{idx}"),
                files: vec![crate::engine::land_proposals::ProposedFileInput {
                    path: "shared.txt".to_string(),
                    mode: "100644".to_string(),
                    bytes: format!("resolved-{idx}\n").into_bytes(),
                }],
                expected_old_oid: None,
            },
        )
        .expect("create_proposal");
        expected_refs.push(summary.ref_name);
        crate::test_support::git_in(
            repo,
            &[
                "update-ref",
                &format!("refs/gitpulse/checkpoints/c-{idx}"),
                &feat_oid,
            ],
        );
    }

    let repo_str = repo.to_str().unwrap().to_string();
    let report = tauri::async_runtime::block_on(cmd_list_conflict_proposals(repo_str, None))
        .expect("cmd_list_conflict_proposals");
    assert_eq!(report.proposals.len(), 12);
    assert_eq!(report.skipped, 0);
    for expected in &expected_refs {
        assert!(
            report.proposals.iter().any(|p| &p.ref_name == expected),
            "missing proposal ref {expected}"
        );
    }
}
