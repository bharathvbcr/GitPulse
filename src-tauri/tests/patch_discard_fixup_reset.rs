use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;
use waylode_lib::diff::{DiffLineType, FilePatch, PatchBuilder, UnifiedDiffHunk, UnifiedDiffLine};
use waylode_lib::engine::git_writer::SecretPolicy;
use waylode_lib::engine::{CommitTargetMode, GitReader, GitWriter};

fn run_git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("git command should execute");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn init_repo() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    run_git(dir.path(), &["init", "-b", "main"]);
    run_git(dir.path(), &["config", "user.name", "Waylode Tester"]);
    run_git(dir.path(), &["config", "user.email", "tester@waylode.dev"]);
    dir
}

fn make_single_hunk_addition_patch(path: &str) -> FilePatch {
    FilePatch {
        old_path: path.to_string(),
        new_path: path.to_string(),
        hunks: vec![UnifiedDiffHunk {
            old_start: 1,
            old_lines: 3,
            new_start: 1,
            new_lines: 4,
            header: "@@ -1,3 +1,4 @@".to_string(),
            lines: vec![
                UnifiedDiffLine {
                    line_type: DiffLineType::Context,
                    old_line_no: Some(1),
                    new_line_no: Some(1),
                    content: "line1".to_string(),
                    is_selected: false,
                    no_newline: false,
                },
                UnifiedDiffLine {
                    line_type: DiffLineType::Addition,
                    old_line_no: None,
                    new_line_no: Some(2),
                    content: "debug_added".to_string(),
                    is_selected: true,
                    no_newline: false,
                },
                UnifiedDiffLine {
                    line_type: DiffLineType::Context,
                    old_line_no: Some(2),
                    new_line_no: Some(3),
                    content: "line2".to_string(),
                    is_selected: false,
                    no_newline: false,
                },
                UnifiedDiffLine {
                    line_type: DiffLineType::Context,
                    old_line_no: Some(3),
                    new_line_no: Some(4),
                    content: "line3".to_string(),
                    is_selected: false,
                    no_newline: false,
                },
            ],
        }],
    }
}

#[test]
fn selective_worktree_discard_and_undo_round_trip() {
    let dir = init_repo();
    let root = dir.path().to_string_lossy().to_string();
    let file = dir.path().join("notes.txt");
    fs::write(&file, "line1\nline2\nline3\n").unwrap();
    run_git(dir.path(), &["add", "notes.txt"]);
    run_git(dir.path(), &["commit", "-m", "init notes"]);

    // Add a debug line in the working tree.
    fs::write(&file, "line1\ndebug_added\nline2\nline3\n").unwrap();

    let patch = make_single_hunk_addition_patch("notes.txt");
    PatchBuilder::validate_file_patch(&patch).unwrap();
    let forward = PatchBuilder::build_selective_patch(&patch, true);
    let reverse = PatchBuilder::build_selective_patch(&patch, false);

    let blob_oid = GitWriter::store_discard_undo_patch(&root, &forward).unwrap();
    GitWriter::apply_patch_to_worktree(&root, &reverse).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), "line1\nline2\nline3\n");

    // Undo restores the discarded line cleanly.
    let restored_patch = GitWriter::read_discard_undo_patch(&root, &blob_oid).unwrap();
    assert_eq!(restored_patch, forward);
    GitWriter::apply_patch_to_worktree(&root, &restored_patch).unwrap();
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "line1\ndebug_added\nline2\nline3\n"
    );
}

#[test]
fn selective_worktree_undo_fails_cleanly_on_conflicting_edits() {
    let dir = init_repo();
    let root = dir.path().to_string_lossy().to_string();
    let file = dir.path().join("notes.txt");
    fs::write(&file, "line1\nline2\nline3\n").unwrap();
    run_git(dir.path(), &["add", "notes.txt"]);
    run_git(dir.path(), &["commit", "-m", "init notes"]);

    fs::write(&file, "line1\ndebug_added\nline2\nline3\n").unwrap();

    let patch = make_single_hunk_addition_patch("notes.txt");
    let forward = PatchBuilder::build_selective_patch(&patch, true);
    let reverse = PatchBuilder::build_selective_patch(&patch, false);

    let blob_oid = GitWriter::store_discard_undo_patch(&root, &forward).unwrap();
    GitWriter::apply_patch_to_worktree(&root, &reverse).unwrap();

    // Conflicting edit overwrites the same lines before Undo is clicked.
    fs::write(&file, "rewritten1\nrewritten2\nrewritten3\n").unwrap();
    let stored = GitWriter::read_discard_undo_patch(&root, &blob_oid).unwrap();
    let err = GitWriter::apply_patch_to_worktree(&root, &stored);
    assert!(
        err.is_err(),
        "re-applying stale patch after conflicting edit must fail"
    );
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "rewritten1\nrewritten2\nrewritten3\n",
        "failed undo must not corrupt newer working-tree edits"
    );
}

#[test]
fn fixup_and_squash_commits_create_valid_commits_and_reject_amend() {
    let dir = init_repo();
    let root = dir.path().to_string_lossy().to_string();
    let file = dir.path().join("app.rs");
    fs::write(&file, "fn main() {}\n").unwrap();
    run_git(dir.path(), &["add", "app.rs"]);
    run_git(dir.path(), &["commit", "-m", "feat: initial app"]);
    let target_oid = run_git(dir.path(), &["rev-parse", "HEAD"]);

    // Reject combining --amend with --fixup.
    let err = GitWriter::commit_argv("", true, Some(&CommitTargetMode::Fixup(target_oid.clone())));
    assert!(err.is_err());

    // Fixup commit.
    fs::write(&file, "fn main() { println!(\"fix\"); }\n").unwrap();
    run_git(dir.path(), &["add", "app.rs"]);
    let fixup_mode = CommitTargetMode::Fixup(target_oid.clone());
    assert_eq!(
        GitWriter::commit_argv("", false, Some(&fixup_mode)).unwrap(),
        vec![
            "git".to_string(),
            "commit".to_string(),
            format!("--fixup={target_oid}"),
            "--no-edit".to_string()
        ]
    );
    GitWriter::commit_with_policy_and_target(
        &root,
        "",
        false,
        Some(&fixup_mode),
        SecretPolicy::Enforce,
    )
    .unwrap();
    assert_eq!(
        run_git(dir.path(), &["log", "-1", "--format=%s"]),
        "fixup! feat: initial app"
    );

    // Squash commit with extra message body.
    fs::write(&file, "fn main() { println!(\"squash\"); }\n").unwrap();
    run_git(dir.path(), &["add", "app.rs"]);
    let squash_mode = CommitTargetMode::Squash(target_oid.clone());
    GitWriter::commit_with_policy_and_target(
        &root,
        "add extra context",
        false,
        Some(&squash_mode),
        SecretPolicy::Enforce,
    )
    .unwrap();
    let body = run_git(dir.path(), &["log", "-1", "--format=%B"]);
    assert!(body.contains("squash! feat: initial app"));
    assert!(body.contains("add extra context"));
}

#[test]
fn search_fixup_targets_filters_by_subject_and_hash() {
    let dir = init_repo();
    let root = dir.path().to_string_lossy().to_string();
    let file = dir.path().join("log.txt");

    fs::write(&file, "1\n").unwrap();
    run_git(dir.path(), &["add", "log.txt"]);
    run_git(dir.path(), &["commit", "-m", "feat: alpha parser"]);
    let alpha_oid = run_git(dir.path(), &["rev-parse", "HEAD"]);

    fs::write(&file, "2\n").unwrap();
    run_git(dir.path(), &["add", "log.txt"]);
    run_git(dir.path(), &["commit", "-m", "fix: beta renderer"]);

    let all = GitReader::search_fixup_targets(&root, None, Some(10)).unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].summary, "fix: beta renderer");
    assert_eq!(all[1].summary, "feat: alpha parser");

    let by_subject = GitReader::search_fixup_targets(&root, Some("ALPHA"), Some(10)).unwrap();
    assert_eq!(by_subject.len(), 1);
    assert_eq!(by_subject[0].oid, alpha_oid);

    let by_hash = GitReader::search_fixup_targets(&root, Some(&alpha_oid[..7]), Some(10)).unwrap();
    assert_eq!(by_hash.len(), 1);
    assert_eq!(by_hash[0].oid, alpha_oid);
}

#[test]
fn reset_preview_reports_dirty_staged_and_unstaged_counts() {
    let dir = init_repo();
    let root = dir.path().to_string_lossy().to_string();
    let a = dir.path().join("a.txt");
    let b = dir.path().join("b.txt");
    fs::write(&a, "a1\n").unwrap();
    fs::write(&b, "b1\n").unwrap();
    run_git(dir.path(), &["add", "."]);
    run_git(dir.path(), &["commit", "-m", "first"]);
    let first_oid = run_git(dir.path(), &["rev-parse", "HEAD"]);

    fs::write(&a, "a2\n").unwrap();
    run_git(dir.path(), &["add", "a.txt"]);
    run_git(dir.path(), &["commit", "-m", "second"]);

    // Stage a change to a.txt, leave b.txt unstaged, and add an untracked c.txt.
    fs::write(&a, "a3\n").unwrap();
    run_git(dir.path(), &["add", "a.txt"]);
    fs::write(&b, "b2\n").unwrap();
    fs::write(dir.path().join("c.txt"), "untracked\n").unwrap();

    let preview = GitReader::reset_preview(&root, &first_oid).unwrap();
    assert_eq!(preview.leaving_total, 1);
    assert_eq!(preview.dirty_staged_count, 1);
    assert_eq!(preview.dirty_unstaged_count, 2);
}
