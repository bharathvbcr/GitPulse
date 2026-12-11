//! End-to-end verification of the quarantined secret gate across all four
//! hidden snapshot workflows, pre-restore secret scanning, and bounded ODB
//! pruning after hidden-ref deletion.

mod common;

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

use tempfile::TempDir;
use waylode_lib::engine::git_writer::{GitWriter, MAX_OPS, OP_EXPIRY_SECS};
use waylode_lib::engine::handoff;
use waylode_lib::engine::land_proposals::{
    create_proposal, CreateProposalRequest, ProposalSweeper, ProposedFileInput,
};
use waylode_lib::engine::object_quarantine::ObjectQuarantine;
use waylode_lib::engine::odb_prune::{maybe_prune_odb, OdbPruneOutcome};
use waylode_lib::engine::turn_checkpoint::{
    capture_turn_checkpoint, restore_turn_checkpoint, restore_turn_checkpoint_with_override,
    CaptureConfig, CaptureOutcome, CaptureRequest, TurnEvent,
};
use waylode_lib::procguard::LockedSpawn;

fn synthetic_token() -> String {
    format!("{}{}", "ghp_", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8")
}

fn git_stdout(cwd: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Test User")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test User")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output_locked()
        .expect("spawn git");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn loose_objects(repo: &Path) -> BTreeSet<String> {
    let mut oids = BTreeSet::new();
    let objects_dir = repo.join(".git").join("objects");
    let Ok(entries) = std::fs::read_dir(&objects_dir) else {
        return oids;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(prefix) = name.to_str() else {
            continue;
        };
        if prefix.len() != 2 || !prefix.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        if let Ok(subs) = std::fs::read_dir(entry.path()) {
            for sub in subs.flatten() {
                let sname = sub.file_name();
                if let Some(suffix) = sname.to_str() {
                    if (prefix.len() + suffix.len() == 40 || prefix.len() + suffix.len() == 64)
                        && suffix.bytes().all(|b| b.is_ascii_hexdigit())
                    {
                        oids.insert(format!("{prefix}{suffix}").to_ascii_lowercase());
                    }
                }
            }
        }
    }
    oids
}

fn init_clean_repo() -> TempDir {
    common::unmetered_spawns();
    let dir = TempDir::new().expect("tempdir");
    let repo = dir.path();
    common::run_git(repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("app.rs"), "pub fn version() -> u32 { 1 }\n").unwrap();
    std::fs::write(repo.join("clean.rs"), "pub fn clean() -> u32 { 1 }\n").unwrap();
    common::run_git(repo, &["add", "app.rs", "clean.rs"]);
    common::run_git(repo, &["commit", "-m", "initial"]);
    dir
}

#[test]
fn op_snapshot_omits_secret_stash_and_writes_zero_secret_blobs() {
    let dir = init_clean_repo();
    let repo = dir.path();
    let token = synthetic_token();

    // Edit tracked file with a secret without staging it.
    std::fs::write(
        repo.join("app.rs"),
        format!("pub const KEY: &str = \"{token}\";\n"),
    )
    .unwrap();
    let secret_blob_oid = git_stdout(repo, &["hash-object", "app.rs"]);
    assert!(
        !loose_objects(repo).contains(&secret_blob_oid),
        "secret blob must not exist before snapshot"
    );

    let repo_str = repo.to_str().unwrap();
    let summary = GitWriter::record_op_snapshot_with_limits(
        repo_str,
        "git add app.rs",
        None,
        None,
        1_750_000_000_000,
        MAX_OPS,
        OP_EXPIRY_SECS,
    )
    .expect("ref-only op snapshot should succeed");

    assert!(
        summary.stash_oid.is_none(),
        "op snapshot must omit stash_oid when secret gate blocks stash"
    );
    assert!(
        !loose_objects(repo).contains(&secret_blob_oid),
        "plaintext secret blob must never enter .git/objects"
    );
}

#[test]
fn turn_checkpoint_keeps_head_version_of_secret_tracked_files_and_counts_omissions() {
    let dir = init_clean_repo();
    let repo = dir.path();
    let token = synthetic_token();

    std::fs::write(
        repo.join("app.rs"),
        format!("pub const KEY: &str = \"{token}\";\n"),
    )
    .unwrap();
    std::fs::write(repo.join("clean.rs"), "pub fn clean() -> u32 { 2 }\n").unwrap();
    let secret_blob_oid = git_stdout(repo, &["hash-object", "app.rs"]);
    assert!(!loose_objects(repo).contains(&secret_blob_oid));

    let repo_str = repo.to_str().unwrap();
    let res = capture_turn_checkpoint(
        repo_str,
        &CaptureRequest {
            event: TurnEvent::TurnEnd,
            session_id: Some("sess-secret-gate"),
            label: Some("tracked secret"),
        },
        &CaptureConfig::production(),
    );

    assert_eq!(res.outcome, CaptureOutcome::Captured);
    assert_eq!(res.omissions.secret_flagged, 1);
    assert!(res.omissions.is_partial());
    assert!(
        !loose_objects(repo).contains(&secret_blob_oid),
        "plaintext secret blob must never enter .git/objects from turn checkpoint"
    );

    let cp_commit = res.commit.expect("checkpoint commit oid");
    let cp_app = git_stdout(repo, &["show", &format!("{cp_commit}:app.rs")]);
    assert_eq!(
        cp_app, "pub fn version() -> u32 { 1 }",
        "checkpoint tree must retain HEAD version of secret-flagged tracked file"
    );
    let cp_clean = git_stdout(repo, &["show", &format!("{cp_commit}:clean.rs")]);
    assert_eq!(
        cp_clean, "pub fn clean() -> u32 { 2 }",
        "checkpoint tree must still capture clean tracked edits"
    );

    // Also verify staged secret edits keep HEAD version and count in omissions.
    common::run_git(repo, &["add", "app.rs"]);
    std::fs::write(repo.join("clean.rs"), "pub fn clean() -> u32 { 3 }\n").unwrap();
    let res_staged = capture_turn_checkpoint(
        repo_str,
        &CaptureRequest {
            event: TurnEvent::TurnEnd,
            session_id: Some("sess-secret-gate-staged"),
            label: Some("staged secret"),
        },
        &CaptureConfig::production(),
    );
    assert_eq!(res_staged.outcome, CaptureOutcome::Captured);
    assert_eq!(res_staged.omissions.secret_flagged, 1);
    let staged_cp_commit = res_staged.commit.expect("staged checkpoint commit oid");
    let staged_cp_app = git_stdout(repo, &["show", &format!("{staged_cp_commit}:app.rs")]);
    assert_eq!(
        staged_cp_app, "pub fn version() -> u32 { 1 }",
        "checkpoint tree must retain HEAD version of secret-flagged staged file"
    );
}

#[test]
fn handoff_snapshot_refuses_secret_tracked_and_explicit_files_with_zero_new_objects() {
    let dir = init_clean_repo();
    let repo = dir.path();
    let token = synthetic_token();

    // Case 1: tracked file contains a secret.
    std::fs::write(
        repo.join("app.rs"),
        format!("pub const KEY: &str = \"{token}\";\n"),
    )
    .unwrap();
    let before = loose_objects(repo);
    let err = handoff::snapshot_work(repo, "ho-tracked-secret", &[], false)
        .expect_err("handoff must refuse secret-bearing tracked edit");
    assert!(err.contains("app.rs"));
    assert!(
        !err.contains(&token),
        "refusal must never echo secret value"
    );
    assert_eq!(
        loose_objects(repo),
        before,
        "rejected handoff must leave zero new loose objects in .git/objects"
    );

    // Case 2: explicit untracked file contains a secret.
    common::run_git(repo, &["checkout", "--", "app.rs"]);
    std::fs::write(repo.join("notes.txt"), format!("token={token}\n")).unwrap();
    let before_explicit = loose_objects(repo);
    let err_explicit = handoff::snapshot_work(
        repo,
        "ho-explicit-secret",
        &["notes.txt".to_string()],
        false,
    )
    .expect_err("handoff must refuse secret-bearing explicit file");
    assert!(err_explicit.contains("notes.txt"));
    assert!(!err_explicit.contains(&token));
    assert_eq!(
        loose_objects(repo),
        before_explicit,
        "rejected explicit handoff must leave zero new loose objects"
    );
}

#[test]
fn land_proposal_refuses_secret_content_and_filename_with_zero_new_objects() {
    let dir = init_clean_repo();
    let repo = dir.path();
    let head = git_stdout(repo, &["rev-parse", "HEAD"]);
    let token = synthetic_token();

    let before = loose_objects(repo);

    // Case 1: secret content in a normal filename.
    let req_secret = CreateProposalRequest {
        branch: "main".to_string(),
        tip_oid: head.clone(),
        source_commit_oid: head.clone(),
        files: vec![ProposedFileInput {
            path: "app.rs".to_string(),
            mode: "100644".to_string(),
            bytes: format!("pub const KEY: &str = \"{token}\";\n").into_bytes(),
        }],
        resolver: "agent-a".to_string(),
        requested_by: "agent-b".to_string(),
        expected_old_oid: None,
    };
    let err = create_proposal(repo, &req_secret)
        .expect_err("land proposal must fail closed on secret content");
    assert!(err.message().contains("app.rs"));
    assert!(!err.message().contains(&token));
    assert_eq!(
        loose_objects(repo),
        before,
        "ObjectQuarantine must drop cleanly with zero new loose objects"
    );

    // Case 2: secret-like filename with benign content.
    let req_filename = CreateProposalRequest {
        branch: "main".to_string(),
        tip_oid: head.clone(),
        source_commit_oid: head.clone(),
        files: vec![ProposedFileInput {
            path: ".env.production".to_string(),
            mode: "100644".to_string(),
            bytes: b"APP_ENV=prod\n".to_vec(),
        }],
        resolver: "agent-a".to_string(),
        requested_by: "agent-b".to_string(),
        expected_old_oid: None,
    };
    let err_name = create_proposal(repo, &req_filename)
        .expect_err("land proposal must fail closed on secret-like filename");
    assert!(err_name.message().contains(".env.production"));
    assert_eq!(loose_objects(repo), before);
}

#[test]
fn restore_turn_checkpoint_blocks_legacy_secret_unless_overridden() {
    let dir = init_clean_repo();
    let repo = dir.path();
    let head = git_stdout(repo, &["rev-parse", "HEAD"]);
    let token = synthetic_token();

    // Plant a legacy secret-bearing checkpoint commit under refs/gitpulse/turns/*.
    let secret_body = format!("pub const LEGACY_KEY: &str = \"{token}\";\n");
    std::fs::write(repo.join("app.rs"), &secret_body).unwrap();
    let secret_blob = git_stdout(repo, &["hash-object", "-w", "app.rs"]);
    common::run_git(repo, &["checkout", "--", "app.rs"]);

    let clean_blob = git_stdout(repo, &["rev-parse", "HEAD:clean.rs"]);
    let tree_spec =
        format!("100644 blob {secret_blob}\tapp.rs\n100644 blob {clean_blob}\tclean.rs\n");
    let mut tree_out = Command::new("git")
        .args(["mktree"])
        .current_dir(repo)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn mktree");
    {
        use std::io::Write;
        let mut stdin = tree_out.stdin.take().unwrap();
        stdin.write_all(tree_spec.as_bytes()).unwrap();
    }
    let tree_finished = tree_out.wait_with_output().unwrap();
    assert!(tree_finished.status.success());
    let legacy_tree = String::from_utf8_lossy(&tree_finished.stdout)
        .trim()
        .to_string();

    let legacy_commit = git_stdout(
        repo,
        &[
            "commit-tree",
            &legacy_tree,
            "-p",
            &head,
            "-m",
            "legacy turn checkpoint",
        ],
    );
    let legacy_ref = "refs/gitpulse/turns/0123456789abcdef/0000001750000000";
    common::run_git(repo, &["update-ref", legacy_ref, &legacy_commit]);

    // Default restore must block without mutating the clean worktree.
    let blocked = restore_turn_checkpoint(repo, repo, legacy_ref, true)
        .expect_err("restore_turn_checkpoint must block legacy secret checkpoint");
    assert!(blocked.contains("app.rs"));
    assert!(blocked.contains("allow_secrets=true"));
    assert!(!blocked.contains(&token));
    assert_eq!(
        std::fs::read_to_string(repo.join("app.rs")).unwrap(),
        "pub fn version() -> u32 { 1 }\n"
    );

    // Explicit override allows the restore.
    let restored = restore_turn_checkpoint_with_override(repo, repo, legacy_ref, true, true)
        .expect("explicit override must allow restoring legacy checkpoint");
    assert_eq!(restored.commit, legacy_commit);
    assert_eq!(
        std::fs::read_to_string(repo.join("app.rs")).unwrap(),
        secret_body
    );
}

#[test]
fn bounded_odb_pruning_reclaims_expired_snapshot_blobs_and_respects_quarantine() {
    let dir = init_clean_repo();
    let repo = dir.path();

    // Create a clean handoff snapshot carrying a unique blob.
    std::fs::write(repo.join("handoff_only.txt"), "ephemeral handoff payload\n").unwrap();
    let snap = handoff::snapshot_work(
        repo,
        "ho-prune-me",
        &["handoff_only.txt".to_string()],
        false,
    )
    .expect("clean handoff snapshot");
    let blob_oid = git_stdout(
        repo,
        &["rev-parse", &format!("{}:handoff_only.txt", snap.work_oid)],
    );
    assert!(
        loose_objects(repo).contains(&blob_oid),
        "handoff blob should exist in .git/objects before expiry"
    );

    // Active ObjectQuarantine must prevent automatic ODB pruning.
    {
        let _active_q = ObjectQuarantine::new(repo).expect("active quarantine");
        let outcome = maybe_prune_odb(repo, 2_000_000_000);
        assert_eq!(outcome, OdbPruneOutcome::SkippedActiveQuarantine);
    }

    // Sweeping the expired handoff ref triggers bounded ODB pruning that removes
    // the now-unreachable snapshot blob while keeping active branches intact.
    let now_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let future_unix = now_unix + handoff::WORK_REF_MAX_AGE_SECS + 7200;
    let dropped = handoff::sweep_stale_work_refs(
        repo,
        future_unix,
        handoff::WORK_REF_MAX_AGE_SECS,
        &BTreeSet::new(),
    )
    .expect("sweep stale work refs");
    assert_eq!(dropped, vec![snap.work_ref]);
    assert!(
        !loose_objects(repo).contains(&blob_oid),
        "expired unreachable handoff blob must be reclaimed by bounded ODB prune"
    );

    // Active branch and repository integrity remain intact.
    let fsck = git_stdout(repo, &["fsck", "--full"]);
    let _ = fsck;
    assert_eq!(
        git_stdout(repo, &["show", "main:app.rs"]),
        "pub fn version() -> u32 { 1 }"
    );

    // Verify proposal prune path also succeeds cleanly when pruning expired proposals.
    let head = git_stdout(repo, &["rev-parse", "HEAD"]);
    let proposal = create_proposal(
        repo,
        &CreateProposalRequest {
            branch: "main".to_string(),
            tip_oid: head.clone(),
            source_commit_oid: head,
            files: vec![ProposedFileInput {
                path: "proposal_only.txt".to_string(),
                mode: "100644".to_string(),
                bytes: b"clean proposal payload\n".to_vec(),
            }],
            resolver: "agent-a".to_string(),
            requested_by: "agent-b".to_string(),
            expected_old_oid: None,
        },
    )
    .expect("clean proposal");
    assert!(!proposal.proposal_commit_oid.is_empty());
    let prune_report = ProposalSweeper::default()
        .sweep_branch_coalesced_at(repo, "main", future_unix + 86_400)
        .expect("prune proposals");
    assert_eq!(prune_report.deleted_expired, 1);
}
