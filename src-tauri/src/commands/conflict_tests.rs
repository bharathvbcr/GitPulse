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
            expected_proposal_commit_oid: Some(summary.proposal_commit_oid.clone()),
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
    assert_eq!(snapshot.target_branch.as_deref(), Some("main"));

    // Model-originated tree without matching verified_tree_oid must be refused by decide_land.
    let model_err = tauri::async_runtime::block_on(cmd_land_resolved_proposal(
        repo_str.clone(),
        LandResolvedProposalInput {
            proposal_ref: summary.ref_name.clone(),
            target_branch: Some("main".to_string()),
            expected_proposal_commit_oid: Some(summary.proposal_commit_oid.clone()),
            expected_tip_oid: Some(snapshot.tip_oid.clone()),
            candidate_tree_oid: Some(built.tree_oid.clone()),
            verified_tree_oid: None,
            resolutions: None,
            origin: Some("model".to_string()),
            verify_in_scratch: false,
            commit_message: None,
        },
    ));
    assert!(
        model_err.is_err(),
        "unverified model-originated proposal must be refused"
    );

    // Detach HEAD and write an unrelated dirty file before landing to prove pure-ODB
    // proposal commit creation and ref update never mutate the working tree or .git/index.
    crate::test_support::git_in(repo, &["checkout", "-q", "--detach", "HEAD"]);
    std::fs::write(repo.join("unrelated-dirty.txt"), "dirty-working-tree\n").unwrap();
    let index_before = std::fs::read(repo.join(".git/index")).unwrap();

    let landed = tauri::async_runtime::block_on(cmd_land_resolved_proposal(
        repo_str.clone(),
        LandResolvedProposalInput {
            proposal_ref: summary.ref_name.clone(),
            target_branch: Some("main".to_string()),
            expected_proposal_commit_oid: Some(summary.proposal_commit_oid.clone()),
            expected_tip_oid: Some(snapshot.tip_oid.clone()),
            candidate_tree_oid: Some(built.tree_oid.clone()),
            verified_tree_oid: None,
            resolutions: None,
            origin: Some("human".to_string()),
            verify_in_scratch: false,
            commit_message: Some("Land resolved conflict proposal".to_string()),
        },
    ))
    .expect("cmd_land_resolved_proposal");

    assert_eq!(landed.output.target_branch, "main");
    assert_eq!(landed.output.tree_oid, built.tree_oid);
    assert!(!landed.output.outcome.landed_oid.is_empty());

    // Working tree and index remain completely untouched.
    assert_eq!(
        std::fs::read_to_string(repo.join("unrelated-dirty.txt")).unwrap(),
        "dirty-working-tree\n"
    );
    assert_eq!(
        std::fs::read(repo.join(".git/index")).unwrap(),
        index_before
    );

    // Target branch advanced to a two-parent merge commit with the resolved tree, and proposal ref was dropped.
    let new_main = crate::engine::git_cli::git_text(repo, &["rev-parse", "refs/heads/main"])
        .unwrap()
        .trim()
        .to_string();
    assert_eq!(new_main, landed.output.outcome.landed_oid);
    let parents =
        crate::engine::git_cli::git_text(repo, &["rev-list", "--parents", "-n", "1", &new_main])
            .unwrap();
    assert_eq!(
        parents.split_whitespace().count(),
        3,
        "landing commit must have two parents: {parents}"
    );
    let dropped_check =
        crate::engine::land_proposals::read_proposal_by_ref(repo, &summary.ref_name)
            .expect("read_proposal_by_ref after land");
    assert!(
        dropped_check.is_none(),
        "proposal ref must be dropped after landing"
    );
}
