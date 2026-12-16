use std::process::Command;
use waylode_lib::engine::git_cli::{init_repo, validate_repo_git_safe, validate_repo_path};
use waylode_lib::ipc_error::IpcErrorKind;

#[test]
fn init_repo_rejects_empty_relative_nonexistent_and_file_paths() {
    let err = init_repo("", None, None, false).expect_err("empty path");
    assert!(err.message().contains("Invalid repository path"));

    let err = init_repo("relative/path", None, None, false).expect_err("relative path");
    assert!(err.message().contains("must be absolute"));

    let dir = tempfile::tempdir().expect("tempdir");
    let missing = dir.path().join("does-not-exist");
    let err = init_repo(missing.to_str().unwrap(), None, None, false).expect_err("missing");
    assert!(err.message().contains("Cannot access path"));

    let file = dir.path().join("plain.txt");
    std::fs::write(&file, "hi").expect("write");
    let err = init_repo(file.to_str().unwrap(), None, None, false).expect_err("file");
    assert!(err.message().contains("Not a directory"));
}

#[test]
fn init_repo_rejects_already_initialized_and_nested_directories_without_modifying_disk() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("repo");
    std::fs::create_dir(&root).expect("mkdir");
    let initialized =
        init_repo(root.to_str().unwrap(), Some("main"), None, false).expect("first init succeeds");
    assert_eq!(initialized.repo.name, "repo");

    // Re-initializing the same directory fails without writing .gitignore
    let err = init_repo(root.to_str().unwrap(), Some("main"), Some("node"), false)
        .expect_err("already initialized");
    assert!(err.message().contains("already a Git repository"));
    assert!(!root.join(".gitignore").exists());

    // Nested directory inside the initialized repo fails without creating nested .git
    let nested = root.join("packages").join("app");
    std::fs::create_dir_all(&nested).expect("mkdir nested");
    let err =
        init_repo(nested.to_str().unwrap(), Some("main"), Some("rust"), false).expect_err("nested");
    assert!(err.message().contains("inside existing Git repository"));
    assert!(!nested.join(".git").exists());
    assert!(!nested.join(".gitignore").exists());
}

#[test]
fn init_repo_sets_branch_and_preserves_existing_gitignore() {
    let dir = tempfile::tempdir().expect("tempdir");
    let target = dir.path().join("my-project");
    std::fs::create_dir(&target).expect("mkdir");

    let res = init_repo(
        target.to_str().unwrap(),
        Some("develop"),
        Some("rust"),
        false,
    )
    .expect("init with branch and gitignore");
    assert!(!res.repo.is_bare);
    assert!(res.gitignore_skipped_reason.is_none());
    assert!(target.join(".git").is_dir());
    let head = std::fs::read_to_string(target.join(".git/HEAD")).expect("HEAD");
    assert_eq!(head.trim(), "ref: refs/heads/develop");
    let ignore = std::fs::read_to_string(target.join(".gitignore")).expect(".gitignore");
    assert!(ignore.contains("/target/"));

    // Existing .gitignore must never be overwritten
    let target2 = dir.path().join("existing-ignore");
    std::fs::create_dir(&target2).expect("mkdir");
    std::fs::write(target2.join(".gitignore"), "# custom rules\nsecret.key\n").expect("write");
    let res2 = init_repo(target2.to_str().unwrap(), Some("main"), Some("node"), false)
        .expect("init preserves existing .gitignore");
    assert!(res2.gitignore_skipped_reason.is_some());
    let preserved = std::fs::read_to_string(target2.join(".gitignore")).expect(".gitignore");
    assert_eq!(preserved, "# custom rules\nsecret.key\n");
}

#[test]
fn init_repo_rejects_invalid_branch_and_unknown_template_before_modifying_disk() {
    let dir = tempfile::tempdir().expect("tempdir");
    let target = dir.path().join("bad-args");
    std::fs::create_dir(&target).expect("mkdir");

    let err = init_repo(
        target.to_str().unwrap(),
        Some("--upload-pack=bad"),
        None,
        false,
    )
    .expect_err("flag-like branch");
    assert!(!err.message().is_empty());
    assert!(!target.join(".git").exists());

    let err = init_repo(
        target.to_str().unwrap(),
        Some("main"),
        Some("unknown_tpl"),
        false,
    )
    .expect_err("unknown template");
    assert!(err.message().contains("Unknown .gitignore template"));
    assert!(!target.join(".git").exists());
}

#[test]
fn resolver_distinguishes_standalone_folder_from_nested_worktree_folder() {
    let dir = tempfile::tempdir().expect("tempdir");
    let standalone = dir.path().join("standalone");
    std::fs::create_dir(&standalone).expect("mkdir standalone");

    let err = validate_repo_git_safe(standalone.to_str().unwrap())
        .expect_err("standalone is not a git repo");
    assert_eq!(err.kind(), IpcErrorKind::NotAGitRepository);
    assert!(err.message().starts_with("Not a Git repository:"));

    let repo_root = dir.path().join("outer");
    std::fs::create_dir(&repo_root).expect("mkdir outer");
    init_repo(repo_root.to_str().unwrap(), Some("main"), None, false).expect("init outer");
    let nested = repo_root.join("subdir");
    std::fs::create_dir(&nested).expect("mkdir subdir");

    let nested_err = validate_repo_git_safe(nested.to_str().unwrap())
        .expect_err("nested is not a git repo root");
    assert_eq!(nested_err.kind(), IpcErrorKind::Unclassified);
    assert!(nested_err.message().contains("is inside Git repository"));

    let str_err = validate_repo_path(nested.to_str().unwrap()).expect_err("nested string err");
    assert!(str_err.contains("is inside Git repository"));
}

#[test]
fn init_repo_creates_initial_commit_when_identity_is_configured_and_skips_cleanly_when_missing() {
    // Subtest A: With identity set via env vars -> creates initial commit
    let dir = tempfile::tempdir().expect("tempdir");
    let with_id = dir.path().join("with-identity");
    std::fs::create_dir(&with_id).expect("mkdir");

    // Isolate global gitconfig so host config does not interfere
    let empty_cfg = dir.path().join("empty.gitconfig");
    std::fs::write(&empty_cfg, "").expect("write empty config");

    // Missing identity -> repo still initializes cleanly and reports skip reason
    let prev_cfg = std::env::var("GIT_CONFIG_GLOBAL").ok();
    let prev_name = std::env::var("GIT_AUTHOR_NAME").ok();
    let prev_email = std::env::var("GIT_AUTHOR_EMAIL").ok();
    let prev_cname = std::env::var("GIT_COMMITTER_NAME").ok();
    let prev_cemail = std::env::var("GIT_COMMITTER_EMAIL").ok();

    unsafe {
        std::env::set_var("GIT_CONFIG_GLOBAL", &empty_cfg);
        std::env::set_var("GIT_AUTHOR_NAME", "");
        std::env::set_var("GIT_AUTHOR_EMAIL", "");
    }
    let no_id = dir.path().join("without-identity");
    std::fs::create_dir(&no_id).expect("mkdir");
    let skipped = init_repo(no_id.to_str().unwrap(), Some("main"), Some("general"), true)
        .expect("init succeeds even when identity missing");
    assert!(no_id.join(".git").is_dir());
    assert!(no_id.join(".gitignore").is_file());
    let reason = skipped
        .initial_commit_skipped_reason
        .expect("should explain why initial commit was skipped");
    assert!(reason.contains("user.name"));
    assert!(reason.contains("user.email"));

    // With identity -> creates an actual initial commit
    unsafe {
        std::env::set_var("GIT_AUTHOR_NAME", "Waylode Tester");
        std::env::set_var("GIT_AUTHOR_EMAIL", "tester@waylode.dev");
        std::env::set_var("GIT_COMMITTER_NAME", "Waylode Tester");
        std::env::set_var("GIT_COMMITTER_EMAIL", "tester@waylode.dev");
    }
    let committed = init_repo(
        with_id.to_str().unwrap(),
        Some("main"),
        Some("general"),
        true,
    )
    .expect("init with identity succeeds");
    assert!(
        committed.initial_commit_skipped_reason.is_none(),
        "unexpected skip reason: {:?}",
        committed.initial_commit_skipped_reason
    );
    let log = Command::new("git")
        .current_dir(&with_id)
        .args(["log", "-1", "--pretty=%s"])
        .output()
        .expect("git log");
    assert!(log.status.success());
    assert_eq!(
        String::from_utf8_lossy(&log.stdout).trim(),
        "Initial commit"
    );

    // Restore env
    unsafe {
        match prev_cfg {
            Some(v) => std::env::set_var("GIT_CONFIG_GLOBAL", v),
            None => std::env::remove_var("GIT_CONFIG_GLOBAL"),
        }
        match prev_name {
            Some(v) => std::env::set_var("GIT_AUTHOR_NAME", v),
            None => std::env::remove_var("GIT_AUTHOR_NAME"),
        }
        match prev_email {
            Some(v) => std::env::set_var("GIT_AUTHOR_EMAIL", v),
            None => std::env::remove_var("GIT_AUTHOR_EMAIL"),
        }
        match prev_cname {
            Some(v) => std::env::set_var("GIT_COMMITTER_NAME", v),
            None => std::env::remove_var("GIT_COMMITTER_NAME"),
        }
        match prev_cemail {
            Some(v) => std::env::set_var("GIT_COMMITTER_EMAIL", v),
            None => std::env::remove_var("GIT_COMMITTER_EMAIL"),
        }
    }
}
