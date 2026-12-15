//! Integration tests for `LandQueueRegistry` (`submit`, `submit_batch`) and
//! `land_proposals` (`decide_land`, `create_proposal`, `read_proposal`,
//! `list_proposals`, `drop_proposal`).

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use tempfile::TempDir;
use waylode_lib::engine::land_proposals::{
    create_proposal, decide_land, drop_proposal, list_proposals, read_proposal, ConflictFileKey,
    CreateProposalRequest, FileResolutionVerdict, LandAnswer, LandDecisionInput, ProposedFileInput,
};
use waylode_lib::engine::land_queue::{LandError, LandQueueConfig, LandQueueRegistry, LandRequest};
use waylode_lib::procguard::LockedSpawn;

fn git_stdout(cwd: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output_locked()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_repo() -> (TempDir, PathBuf) {
    common::unmetered_spawns();
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).expect("mkdir repo");
    common::run_git(&repo, &["init", "-q", "-b", "main"]);
    common::run_git(&repo, &["config", "--local", "commit.gpgsign", "false"]);
    std::fs::write(repo.join("shared.txt"), "base line\n").expect("write shared.txt");
    common::run_git(&repo, &["add", "."]);
    common::run_git(&repo, &["commit", "-q", "-m", "chore: initial"]);
    (dir, repo)
}

fn make_branch_commit(repo: &Path, base: &str, branch: &str, file: &str, content: &str) -> String {
    let wt_dir = repo
        .parent()
        .expect("repo parent")
        .join(format!("wt_{}", branch.replace('/', "_")));
    let wt_str = wt_dir.to_str().expect("utf8");
    common::run_git(repo, &["worktree", "add", "-q", "-b", branch, wt_str, base]);
    std::fs::write(wt_dir.join(file), content).expect("write branch file");
    common::run_git(&wt_dir, &["add", "."]);
    common::run_git(
        &wt_dir,
        &[
            "commit",
            "-q",
            "-m",
            &format!("feat: {branch} edits {file}"),
        ],
    );
    let oid = git_stdout(&wt_dir, &["rev-parse", "HEAD"]);
    common::run_git(repo, &["worktree", "remove", "--force", wt_str]);
    let _ = std::fs::remove_dir_all(&wt_dir);
    oid
}

fn land_request(repo: &Path, branch: &str, source_oid: &str) -> LandRequest {
    LandRequest {
        repo: repo.to_path_buf(),
        branch: branch.to_string(),
        target_branch: "main".to_string(),
        source_oid: source_oid.to_string(),
        squash: false,
        commit_message: None,
        allow_solo_hook_fallback: false,
        hot_files: Vec::new(),
        branch_wide_ticket: false,
        verify_in_scratch: false,
        cancel: None,
    }
}

#[test]
fn land_queue_submit_lands_single_clean_lane() {
    let (_dir, repo) = init_repo();
    let base = git_stdout(&repo, &["rev-parse", "main"]);
    let lane_oid = make_branch_commit(&repo, &base, "lane/solo", "solo.txt", "solo change\n");

    let registry = Arc::new(LandQueueRegistry::new(LandQueueConfig::default()));
    let outcome = registry
        .submit(land_request(&repo, "lane/solo", &lane_oid))
        .expect("clean lane should land");
    registry.close();

    assert_eq!(outcome.branch, "lane/solo");
    assert_eq!(outcome.target_branch, "main");
    assert!(!outcome.already_landed);
    let new_main = git_stdout(&repo, &["rev-parse", "main"]);
    assert_eq!(new_main, outcome.landed_oid);
    let landed_blob = git_stdout(&repo, &["show", "main:solo.txt"]);
    assert_eq!(landed_blob, "solo change");
}

#[test]
fn land_queue_submit_batch_coalesces_disjoint_lanes() {
    let (_dir, repo) = init_repo();
    let base = git_stdout(&repo, &["rev-parse", "main"]);
    let oid_a = make_branch_commit(&repo, &base, "lane/alpha", "alpha.txt", "alpha\n");
    let oid_b = make_branch_commit(&repo, &base, "lane/beta", "beta.txt", "beta\n");
    let oid_c = make_branch_commit(&repo, &base, "lane/gamma", "gamma.txt", "gamma\n");

    let registry = Arc::new(LandQueueRegistry::new(LandQueueConfig::default()));
    let outcomes = registry.submit_batch(vec![
        land_request(&repo, "lane/alpha", &oid_a),
        land_request(&repo, "lane/beta", &oid_b),
        land_request(&repo, "lane/gamma", &oid_c),
    ]);
    registry.close();

    assert_eq!(outcomes.len(), 3);
    for (idx, res) in outcomes.iter().enumerate() {
        assert!(res.is_ok(), "lane {idx} failed to land: {res:?}");
    }
    assert_eq!(git_stdout(&repo, &["show", "main:alpha.txt"]), "alpha");
    assert_eq!(git_stdout(&repo, &["show", "main:beta.txt"]), "beta");
    assert_eq!(git_stdout(&repo, &["show", "main:gamma.txt"]), "gamma");
}

#[test]
fn land_queue_submit_batch_isolates_conflicting_lane() {
    let (_dir, repo) = init_repo();
    let base = git_stdout(&repo, &["rev-parse", "main"]);
    let oid_first = make_branch_commit(&repo, &base, "lane/first", "shared.txt", "first edit\n");
    let oid_conflict = make_branch_commit(
        &repo,
        &base,
        "lane/conflict",
        "shared.txt",
        "conflicting edit\n",
    );
    let oid_clean = make_branch_commit(&repo, &base, "lane/clean", "clean.txt", "clean edit\n");

    let registry = Arc::new(LandQueueRegistry::new(LandQueueConfig::default()));
    let outcomes = registry.submit_batch(vec![
        land_request(&repo, "lane/first", &oid_first),
        land_request(&repo, "lane/conflict", &oid_conflict),
        land_request(&repo, "lane/clean", &oid_clean),
    ]);
    registry.close();

    assert_eq!(outcomes.len(), 3);
    // `submit_batch` submits concurrently, so either `lane/first` or
    // `lane/conflict` may enter the batch first; exactly one must land and
    // the other must fail with `LandError::Conflict` on `shared.txt`.
    let (winner_content, conflict_err) = match (&outcomes[0], &outcomes[1]) {
        (Ok(_), Err(err)) => ("first edit", err),
        (Err(err), Ok(_)) => ("conflicting edit", err),
        other => panic!("expected exactly one of first/conflict to land, got: {other:?}"),
    };
    assert!(
        matches!(conflict_err, LandError::Conflict { paths, .. } if paths.iter().any(|p| p == "shared.txt")),
        "conflicting lane must fail with Conflict on shared.txt, got: {conflict_err:?}"
    );
    assert!(
        outcomes[2].is_ok(),
        "clean lane should still land: {:?}",
        outcomes[2]
    );
    assert_eq!(
        git_stdout(&repo, &["show", "main:shared.txt"]),
        winner_content
    );
    assert_eq!(git_stdout(&repo, &["show", "main:clean.txt"]), "clean edit");
}

#[test]
fn land_proposals_decide_land_and_odb_lifecycle() {
    let (_dir, repo) = init_repo();
    let tip_oid = git_stdout(&repo, &["rev-parse", "main"]);
    let source_oid = make_branch_commit(
        &repo,
        &tip_oid,
        "lane/proposed",
        "shared.txt",
        "proposed change\n",
    );

    let key = ConflictFileKey::new(
        "shared.txt",
        "1111111111111111111111111111111111111111",
        "2222222222222222222222222222222222222222",
        "3333333333333333333333333333333333333333",
        "100644",
        "100644",
        "100644",
    );
    let candidate_tree = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let mismatched_tree = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    // 1. Missing answer is blocked.
    let missing = decide_land(&LandDecisionInput {
        answer: None,
        candidate_tree_oid: candidate_tree,
        verified_tree_oid: Some(candidate_tree),
        verify_required: false,
    });
    assert!(!missing.allowed);

    // 2. Held disagreement is blocked even with exact matching verified tree.
    let mut held_verdict = FileResolutionVerdict::proposed_by_model(
        key.clone(),
        Some("100644".into()),
        Some(b"resolved\n".to_vec()),
    );
    held_verdict.hold_reason = Some("dual-model disagreement".into());
    let held_answer = LandAnswer {
        files: vec![held_verdict],
    };
    let held = decide_land(&LandDecisionInput {
        answer: Some(&held_answer),
        candidate_tree_oid: candidate_tree,
        verified_tree_oid: Some(candidate_tree),
        verify_required: true,
    });
    assert!(!held.allowed);
    assert!(held
        .reason_message()
        .unwrap_or_default()
        .contains("dual-model disagreement"));

    // 3. Model proposal requires exact verified tree OID match.
    let model_answer = LandAnswer {
        files: vec![FileResolutionVerdict::proposed_by_model(
            key.clone(),
            Some("100644".into()),
            Some(b"merged\n".to_vec()),
        )],
    };
    let unverified = decide_land(&LandDecisionInput {
        answer: Some(&model_answer),
        candidate_tree_oid: candidate_tree,
        verified_tree_oid: None,
        verify_required: false,
    });
    assert!(!unverified.allowed);
    assert!(unverified.proposes);

    let mismatch = decide_land(&LandDecisionInput {
        answer: Some(&model_answer),
        candidate_tree_oid: candidate_tree,
        verified_tree_oid: Some(mismatched_tree),
        verify_required: false,
    });
    assert!(!mismatch.allowed);

    let verified = decide_land(&LandDecisionInput {
        answer: Some(&model_answer),
        candidate_tree_oid: candidate_tree,
        verified_tree_oid: Some(candidate_tree),
        verify_required: true,
    });
    assert!(verified.allowed);
    assert!(verified.proposes);

    // 4. Deterministic rule resolution passes when verify_required is false.
    let rule_answer = LandAnswer {
        files: vec![FileResolutionVerdict::resolved_by_rule(
            key,
            Some("100644".into()),
            Some(b"rule\n".to_vec()),
        )],
    };
    let rule_ok = decide_land(&LandDecisionInput {
        answer: Some(&rule_answer),
        candidate_tree_oid: candidate_tree,
        verified_tree_oid: None,
        verify_required: false,
    });
    assert!(rule_ok.allowed);
    assert!(!rule_ok.proposes);

    // 5. ODB proposal create / read / list / drop lifecycle.
    let created = create_proposal(
        &repo,
        &CreateProposalRequest {
            branch: "lane/proposed".to_string(),
            tip_oid: tip_oid.clone(),
            source_commit_oid: source_oid.clone(),
            resolver: "model-a".to_string(),
            requested_by: "integration-test".to_string(),
            files: vec![ProposedFileInput {
                path: "shared.txt".to_string(),
                mode: "100644".to_string(),
                bytes: b"resolved content\n".to_vec(),
            }],
            expected_old_oid: None,
        },
    )
    .expect("create_proposal");
    assert_eq!(created.tip_oid, tip_oid);
    assert_eq!(created.source_commit_oid, source_oid);

    let read_back = read_proposal(&repo, "lane/proposed", &source_oid)
        .expect("read_proposal")
        .expect("proposal must exist");
    assert_eq!(read_back.summary.ref_name, created.ref_name);
    assert_eq!(read_back.files.len(), 1);
    assert_eq!(read_back.files[0].path, "shared.txt");
    assert_eq!(read_back.files[0].bytes, b"resolved content\n");

    let listed = list_proposals(&repo, None).expect("list_proposals");
    assert!(listed.iter().any(|p| p.ref_name == created.ref_name));

    let dropped = drop_proposal(&repo, "lane/proposed", &source_oid).expect("drop_proposal");
    assert!(dropped);
    assert!(read_proposal(&repo, "lane/proposed", &source_oid)
        .expect("read after drop")
        .is_none());
}
