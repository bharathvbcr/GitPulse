use std::fs;
use std::path::Path;
use std::process::Command;

use waylode_lib::engine::turn_checkpoint::{
    capture_turn_checkpoint, list_post_checkpoint_untracked, restore_turn_checkpoint_paths,
    restore_turn_checkpoint_with_cleanup, CaptureRequest, TurnCheckpointSettings, TurnEvent,
};

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git command should run");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
}

fn init_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    git(dir.path(), &["init", "-b", "main"]);
    git(dir.path(), &["config", "user.name", "Test User"]);
    git(dir.path(), &["config", "user.email", "test@example.com"]);
    fs::write(dir.path().join(".gitignore"), "build/\n").unwrap();
    fs::write(dir.path().join("a.txt"), "a-v1\n").unwrap();
    fs::write(dir.path().join("b.txt"), "b-v1\n").unwrap();
    git(dir.path(), &["add", "."]);
    git(dir.path(), &["commit", "-m", "initial"]);
    dir
}

fn capture(repo: &Path, label: &str, event: TurnEvent) -> String {
    let req = CaptureRequest {
        repo_path: repo,
        worktree_path: None,
        label: label.to_string(),
        event: Some(event),
        session_id: Some("sess-test".to_string()),
        settings: TurnCheckpointSettings::default(),
    };
    let summary = capture_turn_checkpoint(&req).expect("capture checkpoint");
    summary.ref_name
}

#[test]
fn path_scoped_restore_restores_only_requested_file_and_removes_absent_file() {
    let dir = init_repo();
    let repo = dir.path();

    let cp_ref = capture(repo, "turn 1 start", TurnEvent::TurnStart);

    fs::write(repo.join("a.txt"), "a-v2\n").unwrap();
    fs::write(repo.join("b.txt"), "b-v2\n").unwrap();
    fs::write(repo.join("c.txt"), "c-new\n").unwrap();

    // Restore only a.txt: b.txt and c.txt must stay untouched.
    let res = restore_turn_checkpoint_paths(repo, None, &cp_ref, &["a.txt".to_string()])
        .expect("restore a.txt");
    assert_eq!(res.restored_paths, vec!["a.txt"]);
    assert!(res.removed_paths.is_empty());
    assert!(res.op_snapshot_seq > 0);
    assert!(res.backup_checkpoint_ref.is_some());
    assert_eq!(fs::read_to_string(repo.join("a.txt")).unwrap(), "a-v1\n");
    assert_eq!(fs::read_to_string(repo.join("b.txt")).unwrap(), "b-v2\n");
    assert_eq!(fs::read_to_string(repo.join("c.txt")).unwrap(), "c-new\n");

    // Restore c.txt which did not exist in the checkpoint: it must be removed.
    let res_c = restore_turn_checkpoint_paths(repo, None, &cp_ref, &["c.txt".to_string()])
        .expect("remove c.txt");
    assert!(res_c.restored_paths.is_empty());
    assert_eq!(res_c.removed_paths, vec!["c.txt"]);
    assert!(!repo.join("c.txt").exists());
    assert_eq!(fs::read_to_string(repo.join("b.txt")).unwrap(), "b-v2\n");
}

#[test]
fn path_scoped_restore_rejects_traversal_absolute_git_and_symlink_escape() {
    let dir = init_repo();
    let repo = dir.path();
    let outside = tempfile::tempdir().expect("outside dir");
    let outside_file = outside.path().join("secret.txt");
    fs::write(&outside_file, "do-not-touch\n").unwrap();

    let cp_ref = capture(repo, "turn 1 start", TurnEvent::TurnStart);

    // Parent traversal
    assert!(
        restore_turn_checkpoint_paths(repo, None, &cp_ref, &["../escape.txt".to_string()]).is_err()
    );
    // Absolute path
    assert!(
        restore_turn_checkpoint_paths(repo, None, &cp_ref, &["/etc/passwd".to_string()]).is_err()
    );
    // .git internal path
    assert!(
        restore_turn_checkpoint_paths(repo, None, &cp_ref, &[".git/config".to_string()]).is_err()
    );

    // Symlink pointing outside the worktree root
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside_file, repo.join("escape_link")).unwrap();
        assert!(
            restore_turn_checkpoint_paths(repo, None, &cp_ref, &["escape_link".to_string()])
                .is_err()
        );
        assert_eq!(fs::read_to_string(&outside_file).unwrap(), "do-not-touch\n");
    }
}

#[test]
fn post_checkpoint_untracked_skips_protected_paths_and_cleanup_removes_only_selected() {
    let dir = init_repo();
    let repo = dir.path();

    let cp_ref = capture(repo, "turn 1 end", TurnEvent::TurnEnd);

    // Create post-checkpoint untracked files, including protected ones.
    fs::write(repo.join("created_after.txt"), "new\n").unwrap();
    fs::write(repo.join("also_created.txt"), "keep\n").unwrap();
    fs::write(repo.join(".env"), "API_KEY=secret\n").unwrap();
    fs::write(repo.join(".env.local"), "TOKEN=secret\n").unwrap();
    fs::create_dir_all(repo.join(".devcouncil")).unwrap();
    fs::write(repo.join(".devcouncil/state.json"), "{}\n").unwrap();
    fs::create_dir_all(repo.join(".devmap")).unwrap();
    fs::write(repo.join(".devmap/index.json"), "{}\n").unwrap();
    fs::create_dir_all(repo.join("build")).unwrap();
    fs::write(repo.join("build/out.js"), "console.log(1);\n").unwrap();

    let untracked = list_post_checkpoint_untracked(repo, None, &cp_ref)
        .expect("list post-checkpoint untracked");
    assert!(untracked.contains(&"created_after.txt".to_string()));
    assert!(untracked.contains(&"also_created.txt".to_string()));
    assert!(!untracked.iter().any(|p| p.starts_with(".env")));
    assert!(!untracked.iter().any(|p| p.starts_with(".devcouncil")));
    assert!(!untracked.iter().any(|p| p.starts_with(".devmap")));
    assert!(!untracked.iter().any(|p| p.starts_with("build/")));

    // Modify a.txt and restore with opt-in cleanup for only created_after.txt.
    fs::write(repo.join("a.txt"), "a-v3\n").unwrap();
    let restored = restore_turn_checkpoint_with_cleanup(
        repo,
        None,
        &cp_ref,
        false,
        &["created_after.txt".to_string()],
    )
    .expect("restore with cleanup");

    assert_eq!(restored.removed_untracked, vec!["created_after.txt"]);
    assert_eq!(fs::read_to_string(repo.join("a.txt")).unwrap(), "a-v1\n");
    assert!(!repo.join("created_after.txt").exists());
    assert!(repo.join("also_created.txt").exists());
    assert!(repo.join(".env").exists());
    assert!(repo.join(".devcouncil/state.json").exists());
    assert!(repo.join(".devmap/index.json").exists());
}
