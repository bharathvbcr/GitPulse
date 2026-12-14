//! Integration tests for:
//! - `leak_scan::range` scanning commit messages and annotated tag messages
//! - `waylode-hook git-pre-commit`, `git-commit-msg`, and `git-pre-push`
//! - Non-destructive `hooks::git_hooks::install_git_hooks` / `uninstall_git_hooks`
//!   chaining pre-existing user hooks without overwriting them.

#![cfg(unix)]

mod common;
#[path = "common/process_trust.rs"]
mod process_trust;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use waylode_lib::hooks::git_hooks::{
    install_git_hooks, uninstall_git_hooks, HookInstallAction, InstallOptions, CHAINED_SUFFIX,
    SKIP_HOOKS_ENV,
};
use waylode_lib::leak_scan::range::{guard_push, PushRefs};
use waylode_lib::leak_scan::staged::Policy;
use waylode_lib::procguard::LockedSpawn;

const HOOK_BIN: &str = env!("CARGO_BIN_EXE_waylode-hook");

fn synthetic_github_pat() -> String {
    format!("{}_{}", "ghp", "aB3dE5gH7jK9mN1pQ3sT5vW7yZ9bC1dE3fG5")
}

fn synthetic_bearer() -> String {
    format!(
        "{}.{}.{}",
        "eyJhbGciOiJIUzI1NiJ9", "payload987654", "sig123456"
    )
}

fn run_git(repo: &Path, home: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new("git");
    cmd.args(args)
        .current_dir(repo)
        .envs(process_trust::profile_env(home));
    cmd.output_locked().expect("git executes")
}

fn run_git_ok(repo: &Path, home: &Path, args: &[&str]) -> String {
    let out = run_git(repo, home, args);
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_trusted_repo(home: &Path) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    run_git_ok(dir.path(), home, &["init", "-q", "-b", "main"]);
    run_git_ok(dir.path(), home, &["config", "user.name", "Hook Test"]);
    run_git_ok(
        dir.path(),
        home,
        &["config", "user.email", "hook@example.com"],
    );
    run_git_ok(dir.path(), home, &["config", "commit.gpgsign", "false"]);
    run_git_ok(dir.path(), home, &["config", "tag.gpgsign", "false"]);
    std::fs::write(dir.path().join("README.md"), "hello\n").unwrap();
    run_git_ok(dir.path(), home, &["add", "README.md"]);
    run_git_ok(dir.path(), home, &["commit", "-q", "-m", "init"]);
    process_trust::approve(dir.path(), home);
    let path_str = dir.path().to_str().unwrap();
    let view = waylode_lib::repository_trust::inspect(path_str).unwrap();
    waylode_lib::repository_trust::grant(path_str, &view.identity, false).unwrap();
    dir
}

fn init_bare_remote(home: &Path) -> tempfile::TempDir {
    let bare = tempfile::tempdir().unwrap();
    run_git_ok(bare.path(), home, &["init", "--bare", "-q", "-b", "main"]);
    bare
}

#[test]
fn range_scan_refuses_secrets_in_commit_messages_and_annotated_tag_messages() {
    let home = tempfile::tempdir().unwrap();
    let repo = init_trusted_repo(home.path());
    let bare = init_bare_remote(home.path());
    run_git_ok(
        repo.path(),
        home.path(),
        &["remote", "add", "origin", bare.path().to_str().unwrap()],
    );
    run_git_ok(
        repo.path(),
        home.path(),
        &["push", "-q", "-u", "origin", "main"],
    );

    // 1. Clean file, but commit message contains a contextual secret.
    let bearer = synthetic_bearer();
    std::fs::write(repo.path().join("notes.txt"), "clean body\n").unwrap();
    run_git_ok(repo.path(), home.path(), &["add", "notes.txt"]);
    run_git_ok(
        repo.path(),
        home.path(),
        &[
            "commit",
            "-q",
            "-m",
            &format!("chore: debug\n\nAuthorization: Bearer {bearer}"),
        ],
    );

    // Note: guard_push uses repository_trust in-process, so ensure repo is approved
    // in this process's hermetic home as well.
    let err = guard_push(
        repo.path(),
        Some("origin"),
        PushRefs::Branch(Some("main")),
        Policy::Enforce,
    )
    .expect_err("push with secret in commit message must be blocked");
    let msg = err.message();
    assert!(
        msg.contains("<commit-message>"),
        "expected commit-message hit in refusal: {msg}"
    );
    assert!(
        !msg.contains(&bearer),
        "refusal must never echo secret value"
    );

    // 2. Annotated tag on an ALREADY-PUSHED commit, with a secret in the tag message.
    let pat = synthetic_github_pat();
    run_git_ok(
        repo.path(),
        home.path(),
        &[
            "tag",
            "-a",
            "v1.0-leak",
            "origin/main",
            "-m",
            &format!("release notes token={pat}"),
        ],
    );
    let tag_err = guard_push(
        repo.path(),
        Some("origin"),
        PushRefs::Tag("v1.0-leak"),
        Policy::Enforce,
    )
    .expect_err("push of annotated tag with secret in tag message must be blocked");
    let tag_msg = tag_err.message();
    assert!(
        tag_msg.contains("tag:refs/tags/v1.0-leak"),
        "expected tag hit in refusal: {tag_msg}"
    );
    assert!(
        !tag_msg.contains(&pat),
        "refusal must never echo secret value"
    );
}

#[test]
fn git_hooks_block_raw_shell_commit_and_push_and_chain_existing_hooks() {
    let home = tempfile::tempdir().unwrap();
    let repo = init_trusted_repo(home.path());
    let bare = init_bare_remote(home.path());
    run_git_ok(
        repo.path(),
        home.path(),
        &["remote", "add", "origin", bare.path().to_str().unwrap()],
    );
    run_git_ok(
        repo.path(),
        home.path(),
        &["push", "-q", "-u", "origin", "main"],
    );

    // Pre-existing user hooks that record their execution (including pre-push stdin).
    let hooks_dir = repo.path().join(".git").join("hooks");
    let pre_commit_marker = repo.path().join(".user-pre-commit-ran");
    let commit_msg_marker = repo.path().join(".user-commit-msg-ran");
    let pre_push_marker = repo.path().join(".user-pre-push-stdin");

    let write_user_hook = |name: &str, body: &str| {
        let p = hooks_dir.join(name);
        std::fs::write(&p, body).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    write_user_hook(
        "pre-commit",
        &format!("#!/bin/sh\necho ran > '{}'\n", pre_commit_marker.display()),
    );
    write_user_hook(
        "commit-msg",
        &format!(
            "#!/bin/sh\necho \"$1\" > '{}'\n",
            commit_msg_marker.display()
        ),
    );
    write_user_hook(
        "pre-push",
        &format!("#!/bin/sh\ncat > '{}'\n", pre_push_marker.display()),
    );

    // Opt-out installs nothing and leaves existing hooks untouched.
    let opt_out = install_git_hooks(
        repo.path(),
        &InstallOptions {
            hook_binary: Some(PathBuf::from(HOOK_BIN)),
            opt_out: true,
        },
    )
    .expect("opt-out succeeds");
    assert!(opt_out
        .actions
        .iter()
        .all(|(_, a)| *a == HookInstallAction::SkippedOptOut));
    assert!(!hooks_dir
        .join(format!("pre-commit{CHAINED_SUFFIX}"))
        .exists());

    // Real install chains all three pre-existing user hooks.
    let report = install_git_hooks(
        repo.path(),
        &InstallOptions {
            hook_binary: Some(PathBuf::from(HOOK_BIN)),
            opt_out: false,
        },
    )
    .expect("install succeeds");
    assert!(report
        .actions
        .iter()
        .all(|(_, a)| *a == HookInstallAction::ChainedExisting));

    // Re-running install is idempotent (updates shims without clobbering backups).
    let report2 = install_git_hooks(
        repo.path(),
        &InstallOptions {
            hook_binary: Some(PathBuf::from(HOOK_BIN)),
            opt_out: false,
        },
    )
    .expect("re-install succeeds");
    assert!(report2
        .actions
        .iter()
        .all(|(_, a)| *a == HookInstallAction::Updated));

    // 1. Raw shell `git commit` with a contextual secret in staged file is blocked by pre-commit.
    let secret_pw = "prod_db_password_987654321";
    std::fs::write(
        repo.path().join("config.env"),
        format!("password={secret_pw}\n"),
    )
    .unwrap();
    run_git_ok(repo.path(), home.path(), &["add", "config.env"]);
    let blocked_commit = run_git(repo.path(), home.path(), &["commit", "-m", "add config"]);
    assert!(
        !blocked_commit.status.success(),
        "pre-commit hook must block staged contextual secret"
    );
    let stderr = String::from_utf8_lossy(&blocked_commit.stderr);
    assert!(
        stderr.contains("Commit blocked by the secret scan"),
        "expected refusal banner in stderr: {stderr}"
    );
    assert!(
        !stderr.contains(secret_pw),
        "pre-commit refusal must never echo secret value"
    );
    assert!(
        !pre_commit_marker.exists(),
        "chained user pre-commit hook should not run when waylode-hook blocks"
    );

    // 2. Replace with clean file, but put a secret in the commit message -> blocked by commit-msg.
    std::fs::write(repo.path().join("config.env"), "password=<redacted>\n").unwrap();
    run_git_ok(repo.path(), home.path(), &["add", "config.env"]);
    let pat = synthetic_github_pat();
    let blocked_msg = run_git(
        repo.path(),
        home.path(),
        &["commit", "-m", &format!("chore: use {pat}")],
    );
    assert!(
        !blocked_msg.status.success(),
        "commit-msg hook must block secret in commit message"
    );
    let msg_stderr = String::from_utf8_lossy(&blocked_msg.stderr);
    assert!(
        msg_stderr.contains("<commit-message>"),
        "expected commit-message refusal: {msg_stderr}"
    );
    assert!(
        !msg_stderr.contains(&pat),
        "commit-msg refusal must never echo secret value"
    );
    assert!(
        pre_commit_marker.exists(),
        "chained user pre-commit hook must have run on clean staged diff"
    );
    assert!(
        !commit_msg_marker.exists(),
        "chained user commit-msg hook should not run when waylode-hook blocks"
    );

    // 3. Clean commit + clean push succeeds and chains all three user hooks (including pre-push stdin!).
    run_git_ok(
        repo.path(),
        home.path(),
        &["commit", "-m", "chore: sanitized config"],
    );
    assert!(
        commit_msg_marker.exists(),
        "chained user commit-msg hook must run on clean commit message"
    );
    run_git_ok(repo.path(), home.path(), &["push", "-q", "origin", "main"]);
    let chained_stdin =
        std::fs::read_to_string(&pre_push_marker).expect("chained pre-push hook ran");
    assert!(
        chained_stdin.contains("refs/heads/main"),
        "chained pre-push hook must receive original git stdin: {chained_stdin:?}"
    );

    // 4. Bypass local commit hooks via WAYLODE_SKIP_GIT_HOOKS=1 to create a commit with a secret,
    //    then confirm raw shell `git push` is still blocked by `waylode-hook git-pre-push`!
    let mut bypass_cmd = Command::new("git");
    bypass_cmd
        .args(["commit", "--allow-empty", "-m", &format!("leak {pat}")])
        .current_dir(repo.path())
        .envs(process_trust::profile_env(home.path()))
        .env(SKIP_HOOKS_ENV, "1");
    let bypass_out = bypass_cmd.output_locked().expect("git commit");
    assert!(
        bypass_out.status.success(),
        "WAYLODE_SKIP_GIT_HOOKS=1 should allow local commit opt-out"
    );

    let blocked_push = run_git(repo.path(), home.path(), &["push", "origin", "main"]);
    assert!(
        !blocked_push.status.success(),
        "pre-push hook must block commit with secret in message"
    );
    let push_stderr = String::from_utf8_lossy(&blocked_push.stderr);
    assert!(
        push_stderr.contains("Push blocked by the secret scan"),
        "expected push refusal banner: {push_stderr}"
    );
    assert!(
        !push_stderr.contains(&pat),
        "pre-push refusal must never echo secret value"
    );

    // 5. Uninstall removes shims and restores the user's original hooks intact.
    let uninstalled = uninstall_git_hooks(repo.path()).expect("uninstall succeeds");
    assert_eq!(uninstalled.removed.len(), 3);
    assert_eq!(uninstalled.restored.len(), 3);
    let restored_pre_commit = std::fs::read_to_string(hooks_dir.join("pre-commit")).unwrap();
    assert!(
        restored_pre_commit.contains(".user-pre-commit-ran"),
        "original user pre-commit hook must be restored"
    );
    assert!(!hooks_dir
        .join(format!("pre-commit{CHAINED_SUFFIX}"))
        .exists());
}
