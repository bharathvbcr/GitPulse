// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

mod common;

use std::path::Path;
use std::time::Instant;
use waylode_lib::engine::worktree::{
    list_worktrees, move_worktree, move_worktree_argv, repair_worktree, repair_worktree_argv,
};

fn canonical(path: &Path) -> std::path::PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn init_repo_with_linked_worktree(
    branch: &str,
) -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    common::unmetered_spawns();
    let dir = tempfile::tempdir().expect("tempdir");
    let main_dir = dir.path().join("main");
    let linked_dir = dir.path().join("linked-a");
    std::fs::create_dir_all(&main_dir).unwrap();
    common::run_git(&main_dir, &["init", "-q", "-b", "main"]);
    std::fs::write(main_dir.join("seed.txt"), "seed\n").unwrap();
    common::run_git(&main_dir, &["add", "-A"]);
    common::run_git(&main_dir, &["commit", "-q", "-m", "init"]);
    common::run_git(
        &main_dir,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            branch,
            linked_dir.to_str().unwrap(),
        ],
    );
    common::trust_repo(&main_dir);
    common::trust_repo(&linked_dir);
    (dir, main_dir, linked_dir)
}

#[test]
fn move_and_repair_argv_parity_integration() {
    let move_cmd = move_worktree_argv("/tmp/wt-src", "/tmp/wt-dst");
    assert!(move_cmd.vouched());
    assert_eq!(
        &*move_cmd.line(),
        &["git", "worktree", "move", "/tmp/wt-src", "/tmp/wt-dst"]
    );

    let repair_empty = repair_worktree_argv(&[]);
    assert!(repair_empty.vouched());
    assert_eq!(&*repair_empty.line(), &["git", "worktree", "repair"]);

    let repair_paths = vec!["/tmp/wt-a".to_string(), "/tmp/wt-b".to_string()];
    let repair_cmd = repair_worktree_argv(&repair_paths);
    assert!(repair_cmd.vouched());
    assert_eq!(
        &*repair_cmd.line(),
        &["git", "worktree", "repair", "/tmp/wt-a", "/tmp/wt-b"]
    );
}

#[test]
fn move_and_repair_path_validation_and_main_refusal_integration() {
    let (dir, main_dir, _linked_dir) = init_repo_with_linked_worktree("feature/validate");
    let repo_str = main_dir.to_str().unwrap();
    let valid_dest = dir.path().join("dest");
    let valid_dest_str = valid_dest.to_str().unwrap();

    for bad in ["", "relative/path", "-flag", "--force", "/tmp/bad\0path"] {
        assert!(
            move_worktree(repo_str, bad, valid_dest_str).is_err(),
            "source path {bad:?} must be rejected"
        );
        assert!(
            move_worktree(repo_str, valid_dest_str, bad).is_err(),
            "destination path {bad:?} must be rejected"
        );
        assert!(
            repair_worktree(repo_str, &[bad.to_string()]).is_err(),
            "repair path {bad:?} must be rejected"
        );
    }

    let err = move_worktree(repo_str, repo_str, valid_dest_str)
        .expect_err("moving main worktree must be refused")
        .into_message();
    assert!(
        err.contains("primary checkout"),
        "expected primary checkout refusal, got: {err}"
    );
}

#[test]
fn move_and_repair_lifecycle_and_backlink_recovery_integration() {
    let (dir, main_dir, linked_dir) = init_repo_with_linked_worktree("feature/move");
    let moved_dir = dir.path().join("linked-b");
    let manually_moved_dir = dir.path().join("linked-c");
    let repo_str = main_dir.to_str().unwrap();

    move_worktree(
        repo_str,
        linked_dir.to_str().unwrap(),
        moved_dir.to_str().unwrap(),
    )
    .expect("move_worktree succeeds");
    assert!(!linked_dir.exists());
    assert!(moved_dir.is_dir());

    let listed = list_worktrees(repo_str).expect("list worktrees after move");
    assert!(
        listed
            .iter()
            .any(|wt| canonical(Path::new(&wt.path)) == canonical(&moved_dir)),
        "moved path must appear in list_worktrees: {listed:?}"
    );

    // Manually rename directory to break worktree backlink, then repair it.
    std::fs::rename(&moved_dir, &manually_moved_dir).expect("manual rename");
    repair_worktree(
        repo_str,
        &[manually_moved_dir.to_str().unwrap().to_string()],
    )
    .expect("repair_worktree with explicit path succeeds");
    let repaired = list_worktrees(repo_str).expect("list worktrees after repair");
    assert!(
        repaired
            .iter()
            .any(|wt| canonical(Path::new(&wt.path)) == canonical(&manually_moved_dir)),
        "repaired path must appear in list_worktrees: {repaired:?}"
    );
    common::run_git(&manually_moved_dir, &["status", "--short"]);

    // Empty path list repairs main repository and known worktrees.
    repair_worktree(repo_str, &[]).expect("repair_worktree with empty paths succeeds");
}

#[test]
fn move_and_repair_repeated_run_latency_5_runs() {
    let (dir, main_dir, mut current) = init_repo_with_linked_worktree("feature/bench");
    let repo_str = main_dir.to_str().unwrap();

    let mut move_ms = Vec::with_capacity(5);
    for i in 1..=5 {
        let next = dir.path().join(format!("wt-{i}"));
        let start = Instant::now();
        move_worktree(repo_str, current.to_str().unwrap(), next.to_str().unwrap())
            .expect("repeated move_worktree");
        move_ms.push(start.elapsed().as_secs_f64() * 1000.0);
        current = next;
    }

    let mut repair_ms = Vec::with_capacity(5);
    for _ in 0..5 {
        let start = Instant::now();
        repair_worktree(repo_str, &[]).expect("repeated repair_worktree");
        repair_ms.push(start.elapsed().as_secs_f64() * 1000.0);
    }

    move_ms.sort_by(|a, b| a.total_cmp(b));
    repair_ms.sort_by(|a, b| a.total_cmp(b));
    let move_median = move_ms[2];
    let move_spread = move_ms[4] - move_ms[0];
    let repair_median = repair_ms[2];
    let repair_spread = repair_ms[4] - repair_ms[0];
    assert_eq!(move_ms.len(), 5);
    assert_eq!(repair_ms.len(), 5);
    assert!(move_median > 0.0 && move_spread >= 0.0);
    assert!(repair_median > 0.0 && repair_spread >= 0.0);
    eprintln!(
        "worktree_latency_5runs move_median_ms={move_median:.2} move_spread_ms={move_spread:.2} repair_median_ms={repair_median:.2} repair_spread_ms={repair_spread:.2}"
    );
}
