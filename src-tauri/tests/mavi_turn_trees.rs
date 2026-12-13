//! Integration tests for Mavi per-turn Git ODB tree capture, historical
//! turn-to-turn diffs, live-turn diffs, `<end_tree_oid>:<path>` context reads,
//! and index/HEAD/secret-scan guardrails.

mod common;

use std::fs;
use std::path::Path;
use std::process::Command;
use waylode_lib::procguard::LockedSpawn;

use waylode_lib::engine::turn_checkpoint::{
    capture_worktree_tree, diff_tree_to_tree, diff_tree_to_worktree, read_tree_file,
    read_worktree_file, CaptureConfig, MAX_DIFF_BYTES,
};

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args([
            "-c",
            "user.email=test@waylode.dev",
            "-c",
            "user.name=Waylode Test",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(repo)
        .output_locked()
        .expect("git command should run");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn init_temp_repo(name: &str) -> tempfile::TempDir {
    let dir = tempfile::Builder::new()
        .prefix(&format!("waylode-mavi-trees-{name}-"))
        .tempdir()
        .expect("tempdir");
    git(dir.path(), &["init", "-q"]);
    fs::write(
        dir.path().join("app.ts"),
        "line 1\nline 2\nline 3\nline 4\nline 5\n",
    )
    .unwrap();
    git(dir.path(), &["add", "app.ts"]);
    git(dir.path(), &["commit", "-q", "-m", "initial commit"]);
    dir
}

#[test]
fn multi_turn_odb_diff_preserves_turn1_after_turn2_overwrites_and_reverts() {
    common::unmetered_spawns();
    let dir = init_temp_repo("multi-turn");
    let repo = dir.path();
    let cfg = CaptureConfig::production();

    // Turn 1 start
    let t1_start = capture_worktree_tree(repo, &cfg).expect("turn 1 start tree");

    // Turn 1 modifies app.ts and creates an untracked generated.ts
    fs::write(
        repo.join("app.ts"),
        "line 1\nline 2 turn1\nline 3\nline 4\nline 5\n",
    )
    .unwrap();
    fs::write(repo.join("generated.ts"), "export const gen = 1;\n").unwrap();

    // Turn 1 end
    let t1_end = capture_worktree_tree(repo, &cfg).expect("turn 1 end tree");
    assert_ne!(t1_start.tree_oid, t1_end.tree_oid);

    // Turn 2 start
    let t2_start = capture_worktree_tree(repo, &cfg).expect("turn 2 start tree");
    assert_eq!(t2_start.tree_oid, t1_end.tree_oid);

    // Turn 2 reverts app.ts completely back to HEAD and overwrites generated.ts
    fs::write(
        repo.join("app.ts"),
        "line 1\nline 2\nline 3\nline 4\nline 5\n",
    )
    .unwrap();
    fs::write(
        repo.join("generated.ts"),
        "export const gen = 2;\nexport const extra = true;\n",
    )
    .unwrap();

    // Turn 2 end
    let t2_end = capture_worktree_tree(repo, &cfg).expect("turn 2 end tree");

    // Even though app.ts now matches HEAD in the worktree, Turn 1's exact diff
    // is preserved in the ODB!
    let (t1_app_patch, truncated) = diff_tree_to_tree(
        repo,
        &t1_start.tree_oid,
        &t1_end.tree_oid,
        "app.ts",
        MAX_DIFF_BYTES,
    )
    .expect("turn 1 app.ts diff");
    assert!(!truncated);
    assert!(t1_app_patch.contains("-line 2\n+line 2 turn1"));

    // Turn 1's untracked generated.ts diff shows its Turn 1 content, not Turn 2's!
    let (t1_gen_patch, _) = diff_tree_to_tree(
        repo,
        &t1_start.tree_oid,
        &t1_end.tree_oid,
        "generated.ts",
        MAX_DIFF_BYTES,
    )
    .expect("turn 1 generated.ts diff");
    assert!(t1_gen_patch.contains("+export const gen = 1;"));
    assert!(!t1_gen_patch.contains("export const gen = 2;"));

    // Turn 2's diff shows the revert on app.ts and update on generated.ts
    let (t2_app_patch, _) = diff_tree_to_tree(
        repo,
        &t2_start.tree_oid,
        &t2_end.tree_oid,
        "app.ts",
        MAX_DIFF_BYTES,
    )
    .expect("turn 2 app.ts diff");
    assert!(t2_app_patch.contains("-line 2 turn1\n+line 2"));

    // Turn-scoped file content for context expansion matches each turn's exact end tree
    let t1_content = read_tree_file(repo, &t1_end.tree_oid, "app.ts", 1024 * 1024)
        .expect("read turn 1 app.ts")
        .expect("app.ts exists in turn 1 end tree");
    assert!(t1_content.contains("line 2 turn1"));

    let t2_content = read_tree_file(repo, &t2_end.tree_oid, "app.ts", 1024 * 1024)
        .expect("read turn 2 app.ts")
        .expect("app.ts exists in turn 2 end tree");
    assert!(!t2_content.contains("line 2 turn1"));
}

#[test]
fn live_turn_diff_reads_tracked_and_new_untracked_changes_against_start_tree() {
    common::unmetered_spawns();
    let dir = init_temp_repo("live-turn");
    let repo = dir.path();
    let cfg = CaptureConfig::production();

    let start = capture_worktree_tree(repo, &cfg).expect("live start tree");

    // Live edits during the turn (before end_tree_oid is recorded)
    fs::write(
        repo.join("app.ts"),
        "line 1\nline 2\nline 3 live\nline 4\nline 5\n",
    )
    .unwrap();
    fs::write(repo.join("new_file.ts"), "export const fresh = 42;\n").unwrap();

    let (tracked_patch, _) = diff_tree_to_worktree(repo, &start.tree_oid, "app.ts", MAX_DIFF_BYTES)
        .expect("live tracked diff");
    assert!(tracked_patch.contains("-line 3\n+line 3 live"));

    let (untracked_patch, _) =
        diff_tree_to_worktree(repo, &start.tree_oid, "new_file.ts", MAX_DIFF_BYTES)
            .expect("live untracked diff");
    assert!(untracked_patch.contains("+export const fresh = 42;"));

    let live_content = read_worktree_file(repo, "app.ts", 1024 * 1024)
        .expect("read live app.ts")
        .expect("app.ts exists");
    assert!(live_content.contains("line 3 live"));
}

#[test]
fn capture_leaves_real_index_head_and_refs_untouched_and_excludes_secrets() {
    common::unmetered_spawns();
    let dir = init_temp_repo("guardrails");
    let repo = dir.path();
    let cfg = CaptureConfig::production();

    // Pre-stage a user change in the real index
    fs::write(repo.join("staged.txt"), "user staged content\n").unwrap();
    git(repo, &["add", "staged.txt"]);

    // Create an untracked .env file and an untracked file containing a secret
    fs::write(repo.join(".env.local"), "API_KEY=supersecret\n").unwrap();
    fs::write(
        repo.join("leaked.txt"),
        "token = ghp_1234567890abcdef1234567890abcdef1234\n",
    )
    .unwrap();
    fs::write(repo.join("safe.txt"), "hello safe world\n").unwrap();

    let head_before = git(repo, &["rev-parse", "HEAD"]);
    let refs_before = git(repo, &["for-each-ref"]);
    let index_status_before = git(repo, &["status", "--porcelain=v1"]);

    let cap = capture_worktree_tree(repo, &cfg).expect("capture tree");
    assert_eq!(cap.omissions.env_files, 1);
    assert_eq!(cap.omissions.secret_flagged, 1);
    assert_eq!(cap.omissions.untracked_admitted, 1);

    // Safe untracked file is in the tree; .env.local and leaked.txt are NOT
    assert!(read_tree_file(repo, &cap.tree_oid, "safe.txt", 1024 * 1024)
        .unwrap()
        .is_some());
    assert!(
        read_tree_file(repo, &cap.tree_oid, ".env.local", 1024 * 1024)
            .unwrap()
            .is_none()
    );
    assert!(
        read_tree_file(repo, &cap.tree_oid, "leaked.txt", 1024 * 1024)
            .unwrap()
            .is_none()
    );

    // Real HEAD, refs, and staged index status are completely untouched
    assert_eq!(git(repo, &["rev-parse", "HEAD"]), head_before);
    assert_eq!(git(repo, &["for-each-ref"]), refs_before);
    assert_eq!(
        git(repo, &["status", "--porcelain=v1"]),
        index_status_before
    );
    let cached = git(repo, &["diff", "--cached", "--name-only"]);
    assert_eq!(cached.trim(), "staged.txt");
}
