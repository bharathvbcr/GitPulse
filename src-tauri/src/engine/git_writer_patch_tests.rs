use super::*;
use crate::engine::repo_op::{self, OperationAction, OperationKind};
use crate::procguard::LockedSpawn;
use std::path::Path;

fn run_git(dir: &Path, args: &[&str]) -> String {
    let mut command = std::process::Command::new("git");
    crate::test_support::pin_git(&mut command);
    let output = command
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Patch Tester")
        .env("GIT_AUTHOR_EMAIL", "tester@example.com")
        .env("GIT_COMMITTER_NAME", "Patch Tester")
        .env("GIT_COMMITTER_EMAIL", "tester@example.com")
        .output_locked()
        .expect("git runs");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn init_repo() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    run_git(dir.path(), &["init", "-b", "main"]);
    run_git(dir.path(), &["config", "user.email", "tester@example.com"]);
    run_git(dir.path(), &["config", "user.name", "Patch Tester"]);
    run_git(dir.path(), &["config", "commit.gpgsign", "false"]);
    crate::test_support::trust_repo(dir.path());
    std::fs::write(dir.path().join("notes.txt"), "line one\nline two\n").unwrap();
    run_git(dir.path(), &["add", "notes.txt"]);
    run_git(dir.path(), &["commit", "-m", "chore: seed notes"]);
    let repo = dir.path().to_string_lossy().into_owned();
    (dir, repo)
}

fn make_format_patch(
    dir: &tempfile::TempDir,
    new_content: &str,
    author: &str,
    subject: &str,
) -> Vec<u8> {
    std::fs::write(dir.path().join("notes.txt"), new_content).unwrap();
    run_git(dir.path(), &["add", "notes.txt"]);
    run_git(dir.path(), &["commit", "--author", author, "-m", subject]);
    let patch = run_git(dir.path(), &["format-patch", "--stdout", "-1", "HEAD"]);
    run_git(dir.path(), &["reset", "--hard", "HEAD~1"]);
    patch.into_bytes()
}

#[test]
fn check_patch_reports_clean_stats_without_mutating_worktree() {
    let (dir, repo) = init_repo();
    let patch = make_format_patch(
        &dir,
        "line one\nline two\nline three\n",
        "Alice <alice@example.com>",
        "feat: add line three",
    );

    let report =
        GitWriter::check_patch(&repo, &patch, PatchApplyMode::WorkingTree).expect("dry run");
    assert!(report.clean);
    assert_eq!(report.files_changed, 1);
    assert_eq!(report.additions, 1);
    assert_eq!(report.deletions, 0);
    assert!(report.warnings.is_empty());
    assert_eq!(
        std::fs::read_to_string(dir.path().join("notes.txt")).unwrap(),
        "line one\nline two\n",
        "dry run must not mutate working tree"
    );
}

#[test]
fn check_patch_reports_conflict_warnings_and_preserves_numstat() {
    let (dir, repo) = init_repo();
    let patch = make_format_patch(
        &dir,
        "line one\nline two modified\n",
        "Alice <alice@example.com>",
        "feat: modify line two",
    );
    // Diverge the target line so the patch cannot apply cleanly.
    std::fs::write(dir.path().join("notes.txt"), "line one\nconflicting line\n").unwrap();
    run_git(dir.path(), &["add", "notes.txt"]);
    run_git(dir.path(), &["commit", "-m", "chore: diverge"]);

    let report =
        GitWriter::check_patch(&repo, &patch, PatchApplyMode::WorkingTree).expect("dry run");
    assert!(!report.clean);
    assert_eq!(report.files_changed, 1);
    assert_eq!(report.additions, 1);
    assert_eq!(report.deletions, 1);
    assert!(!report.warnings.is_empty());
}

#[test]
fn apply_external_patch_supports_working_tree_and_index_modes() {
    let (dir, repo) = init_repo();
    let patch = make_format_patch(
        &dir,
        "line one\nline two\nline three\n",
        "Alice <alice@example.com>",
        "feat: add line three",
    );

    // Working tree apply: unstaged change only.
    let wt_outcome =
        GitWriter::apply_external_patch(&repo, &patch, PatchApplyMode::WorkingTree, false)
            .expect("working tree apply");
    assert!(wt_outcome.applied);
    assert!(!wt_outcome.conflicted);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("notes.txt")).unwrap(),
        "line one\nline two\nline three\n"
    );
    assert!(run_git(dir.path(), &["diff", "--cached"]).trim().is_empty());

    // Reset and apply to index only (--cached).
    run_git(dir.path(), &["checkout", "--", "notes.txt"]);
    let idx_outcome = GitWriter::apply_external_patch(&repo, &patch, PatchApplyMode::Index, false)
        .expect("index apply");
    assert!(idx_outcome.applied);
    assert!(!idx_outcome.conflicted);
    assert!(
        run_git(dir.path(), &["diff", "--cached"]).contains("+line three"),
        "index must contain the applied patch"
    );
}

#[test]
fn apply_mailbox_creates_commit_with_preserved_author_metadata() {
    let (dir, repo) = init_repo();
    let patch = make_format_patch(
        &dir,
        "line one\nline two\nauthored line\n",
        "Grace Hopper <grace@navy.mil>",
        "feat: preserve author metadata",
    );

    let outcome = GitWriter::apply_external_patch(&repo, &patch, PatchApplyMode::Mailbox, true)
        .expect("git am clean");
    assert!(outcome.applied);
    assert!(!outcome.conflicted);

    let log_author = run_git(dir.path(), &["log", "-1", "--format=%an <%ae> %s"]);
    assert_eq!(
        log_author.trim(),
        "Grace Hopper <grace@navy.mil> feat: preserve author metadata"
    );
}

#[test]
fn apply_mailbox_conflict_triggers_apply_mailbox_recovery_operation() {
    let (dir, repo) = init_repo();
    let patch = make_format_patch(
        &dir,
        "line one\npatch version of line two\n",
        "Grace Hopper <grace@navy.mil>",
        "feat: conflicting change",
    );
    std::fs::write(
        dir.path().join("notes.txt"),
        "line one\nmainline version of line two\n",
    )
    .unwrap();
    run_git(dir.path(), &["add", "notes.txt"]);
    run_git(dir.path(), &["commit", "-m", "chore: mainline edit"]);

    let outcome = GitWriter::apply_external_patch(&repo, &patch, PatchApplyMode::Mailbox, true)
        .expect("git am conflict returns structured outcome");
    assert!(!outcome.applied);
    assert!(outcome.conflicted);

    let op = repo_op::detect(dir.path())
        .expect("detect op")
        .expect("ApplyMailbox operation must be active");
    assert_eq!(op.kind, OperationKind::ApplyMailbox);
    assert!(op.has_conflicts());
    assert!(op.available.contains(&OperationAction::Abort));
    assert!(op.available.contains(&OperationAction::Skip));
    assert!(!op.available.contains(&OperationAction::Continue));

    // Once conflicts are resolved and staged, Continue becomes available.
    std::fs::write(
        dir.path().join("notes.txt"),
        "line one\nresolved line two\n",
    )
    .unwrap();
    run_git(dir.path(), &["add", "notes.txt"]);
    let resolved_op = repo_op::detect(dir.path())
        .expect("detect op after resolution")
        .expect("ApplyMailbox still parked until Continue or Abort");
    assert_eq!(resolved_op.kind, OperationKind::ApplyMailbox);
    assert!(resolved_op.available.contains(&OperationAction::Continue));

    // Abort cleanly leaves the repo idle again.
    repo_op::run_action_with(&repo, OperationAction::Abort, |_| Ok(())).expect("abort git am");
    assert!(
        repo_op::detect(dir.path())
            .expect("detect after abort")
            .is_none(),
        "abort should clear ApplyMailbox state"
    );
}
