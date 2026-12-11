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
        repo_str.clone(),
        BuildProposalTreeInput {
            proposal_ref: summary.ref_name.clone(),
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

    // Model-originated land without verified_tree_oid must be refused by decide_land.
    let refused = tauri::async_runtime::block_on(cmd_land_resolved_proposal_tree(
        repo_str.clone(),
        LandProposalTreeInput {
            proposal_ref: summary.ref_name.clone(),
            target_branch: "main".to_string(),
            tree_oid: built.tree_oid.clone(),
            expected_tip_oid: Some(built.target_tip_oid.clone()),
            verified_tree_oid: None,
            origin: Some("model".to_string()),
            commit_message: None,
        },
    ));
    assert!(
        refused.is_err(),
        "model-originated land without verified_tree_oid must fail"
    );

    // Landing with exact verified_tree_oid advances refs/heads/main via CAS and drops proposal ref.
    let landed = tauri::async_runtime::block_on(cmd_land_resolved_proposal_tree(
        repo_str,
        LandProposalTreeInput {
            proposal_ref: summary.ref_name.clone(),
            target_branch: "main".to_string(),
            tree_oid: built.tree_oid.clone(),
            expected_tip_oid: Some(built.target_tip_oid.clone()),
            verified_tree_oid: Some(built.tree_oid.clone()),
            origin: Some("human".to_string()),
            commit_message: None,
        },
    ))
    .expect("cmd_land_resolved_proposal_tree");
    assert_eq!(landed.target_branch, "main");
    assert_eq!(landed.before_oid, built.target_tip_oid);
    assert_eq!(landed.tree_oid, built.tree_oid);
    assert!(landed.proposal_dropped);

    let new_main_oid = crate::engine::git_cli::git_text(repo, &["rev-parse", "refs/heads/main"])
        .unwrap()
        .trim()
        .to_string();
    assert_eq!(new_main_oid, landed.landed_oid);
    let parents = crate::engine::git_cli::git_text(
        repo,
        &["rev-list", "--parents", "-n", "1", &landed.landed_oid],
    )
    .unwrap();
    let parent_parts: Vec<&str> = parents.split_whitespace().collect();
    assert_eq!(
        parent_parts.len(),
        3,
        "merge commit should have two parents"
    );
    assert_eq!(parent_parts[1], built.target_tip_oid);
    assert_eq!(parent_parts[2], built.source_commit_oid);

    let remaining = crate::engine::land_proposals::read_proposal_by_ref(repo, &summary.ref_name)
        .expect("read_proposal_by_ref");
    assert!(
        remaining.is_none(),
        "proposal ref should be dropped after landing"
    );
}
