use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use waylode_lib::hooks::git_shim::{
    invocation, parse_git_invocation, resolve_real_git, CommitOpts, GitAction, PushOpts,
};
use waylode_lib::hooks::lease_env::{GIT_SHIM_BIN_ENV, GIT_SHIM_HELD_ENV};
use waylode_lib::leak_scan::range::{guard_land_range, guard_push_specs};
use waylode_lib::leak_scan::staged::{guard_commit_worktree, Policy};
use waylode_lib::procguard::LockedSpawn;
use waylode_lib::sysload::lease;

const SYNTHETIC_SECRET: &str = "ghp_1234567890abcdefghijklmnopqrstuvwxyz";

fn os(items: &[&str]) -> Vec<OsString> {
    items.iter().map(OsString::from).collect()
}

fn run_real_git(cwd: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(cwd)
        .args(args)
        .env(GIT_SHIM_HELD_ENV, "1")
        .output_locked()
        .expect("spawn real git");
    assert!(
        out.status.success(),
        "real git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_repo(dir: &Path) {
    run_real_git(dir, &["init", "-b", "main"]);
    run_real_git(dir, &["config", "user.name", "Test User"]);
    run_real_git(dir, &["config", "user.email", "test@example.com"]);
    std::fs::write(dir.join("tracked.txt"), "hello\n").unwrap();
    run_real_git(dir, &["add", "tracked.txt"]);
    run_real_git(dir, &["commit", "-m", "initial"]);
}

#[test]
fn git_shim_invocation_and_argv_parsing() {
    assert_eq!(
        invocation(&os(&["git", "status", "-s"])),
        Some(os(&["status", "-s"]))
    );
    assert_eq!(
        invocation(&os(&["waylode-hook", "git-shim", "--", "push", "origin"])),
        Some(os(&["push", "origin"]))
    );
    assert_eq!(invocation(&os(&["waylode-hook", "command-gate"])), None);

    let commit = parse_git_invocation(&os(&[
        "-C", "/repo", "commit", "-anm", "msg", "--", "src/a.rs",
    ]));
    assert_eq!(commit.global.chdirs, vec![PathBuf::from("/repo")]);
    assert_eq!(
        commit.action,
        GitAction::Commit(CommitOpts {
            all: true,
            include: false,
            pathspec_from_file: false,
            has_non_utf8_selector: false,
            pathspecs: vec!["src/a.rs".into()],
        })
    );

    let push = parse_git_invocation(&os(&[
        "push",
        "--no-verify",
        "--tags",
        "origin",
        "main:main",
    ]));
    assert_eq!(
        push.action,
        GitAction::Push(PushOpts {
            remote: Some("origin".into()),
            refspecs: vec!["main:main".into()],
            push_all: false,
            push_tags: true,
            push_mirror: false,
            delete_only: false,
            has_non_utf8_selector: false,
        })
    );

    assert_eq!(
        parse_git_invocation(&os(&["status"])).action,
        GitAction::Passthrough
    );
    assert_eq!(
        parse_git_invocation(&os(&["ci", "-am", "msg"])).action,
        GitAction::CheckAlias {
            subcommand: "ci".into(),
            rest: os(&["-am", "msg"]),
        }
    );
}

#[test]
fn lease_links_include_git_and_launch_env_clears_held_guard() {
    assert!(lease::LINKED_PROGRAMS.contains(&"git"));
    let temp = tempfile::tempdir().unwrap();
    // Without links installed, git_shim_launch_env clears bin and held vars.
    let none =
        lease::git_shim_launch_env(Some(temp.path()), Some(std::ffi::OsStr::new("/usr/bin")));
    assert!(none
        .iter()
        .any(|(k, v)| *k == GIT_SHIM_BIN_ENV && v.is_none()));
    assert!(none
        .iter()
        .any(|(k, v)| *k == GIT_SHIM_HELD_ENV && v.is_none()));
}

#[test]
fn worktree_commit_and_land_range_block_secrets_and_pass_clean_branches() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    init_repo(&repo);

    let base_sha = run_real_git(&repo, &["rev-parse", "HEAD"]);

    // 1. Unstaged tracked modification with a synthetic secret -> blocked by guard_commit_worktree.
    std::fs::write(
        repo.join("tracked.txt"),
        format!("hello\ntoken = \"{SYNTHETIC_SECRET}\"\n"),
    )
    .unwrap();
    let err = guard_commit_worktree(&repo, &[], Policy::Enforce).unwrap_err();
    assert!(
        !err.message().contains(SYNTHETIC_SECRET),
        "raw secret must never appear in refusal message"
    );
    assert!(err.message().contains("secret scan"));

    // 2. Branch with a committed secret -> blocked by guard_land_range.
    run_real_git(&repo, &["checkout", "-b", "secret-lane"]);
    run_real_git(&repo, &["commit", "-am", "commit secret"]);
    let secret_sha = run_real_git(&repo, &["rev-parse", "HEAD"]);

    let land_err = guard_land_range(&repo, &base_sha, &secret_sha, Policy::Enforce).unwrap_err();
    assert!(land_err.message().contains("Landing blocked"));
    assert!(
        !land_err.message().contains(SYNTHETIC_SECRET),
        "raw secret must never appear in landing refusal"
    );

    // 3. Clean branch -> passes guard_land_range.
    run_real_git(&repo, &["checkout", "main"]);
    run_real_git(&repo, &["checkout", "-b", "clean-lane"]);
    std::fs::write(repo.join("tracked.txt"), "hello\nclean line\n").unwrap();
    run_real_git(&repo, &["commit", "-am", "clean commit"]);
    let clean_sha = run_real_git(&repo, &["rev-parse", "HEAD"]);
    guard_land_range(&repo, &base_sha, &clean_sha, Policy::Enforce)
        .expect("clean branch should pass guard_land_range");

    // 4. Push spec gate blocks secret-lane and passes clean-lane.
    let remote = temp.path().join("remote.git");
    std::fs::create_dir_all(&remote).unwrap();
    run_real_git(&remote, &["init", "--bare", "-b", "main"]);
    run_real_git(
        &repo,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    run_real_git(&repo, &["push", "origin", "main"]);

    let push_err = guard_push_specs(
        &repo,
        Some("origin"),
        &["secret-lane:secret-lane".into()],
        false,
        false,
        false,
        Policy::Enforce,
    )
    .unwrap_err();
    assert!(push_err.message().contains("Push blocked"));
    assert!(!push_err.message().contains(SYNTHETIC_SECRET));

    guard_push_specs(
        &repo,
        Some("origin"),
        &["clean-lane:clean-lane".into()],
        false,
        false,
        false,
        Policy::Enforce,
    )
    .expect("clean push spec should pass");
}

#[cfg(unix)]
#[test]
fn end_to_end_shim_preserves_existing_hooks_on_trusted_repo() {
    use std::os::unix::fs::PermissionsExt;

    let hook_bin = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("debug")
        .join("waylode-hook");
    if !hook_bin.is_file() {
        // Only run the spawned binary check when waylode-hook is built.
        return;
    }

    let temp = tempfile::tempdir().unwrap();
    let shim_dir = temp.path().join("lease-bin");
    let repo = temp.path().join("repo");
    let remote = temp.path().join("remote.git");
    std::fs::create_dir_all(&shim_dir).unwrap();
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&remote).unwrap();

    std::os::unix::fs::symlink(&hook_bin, shim_dir.join("git")).unwrap();

    run_real_git(&remote, &["init", "--bare", "-b", "main"]);
    init_repo(&repo);
    run_real_git(
        &repo,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    run_real_git(&repo, &["push", "-u", "origin", "main"]);

    // Install pre-commit and pre-push hooks in the repo. Set local
    // core.hooksPath explicitly so a host/CI global core.hooksPath (such as
    // /dev/null in sandboxes) does not suppress the test repo's hooks.
    run_real_git(
        &repo,
        &["config", "--local", "core.hooksPath", ".git/hooks"],
    );
    let pre_commit_marker = repo.join(".git/pre_commit_marker");
    let pre_commit = repo.join(".git/hooks/pre-commit");
    std::fs::write(
        &pre_commit,
        format!(
            "#!/bin/sh\necho ran > \"{}\"\n",
            pre_commit_marker.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&pre_commit, std::fs::Permissions::from_mode(0o755)).unwrap();

    let pre_push_marker = repo.join(".git/pre_push_marker");
    let pre_push = repo.join(".git/hooks/pre-push");
    std::fs::write(
        &pre_push,
        format!("#!/bin/sh\necho ran > \"{}\"\n", pre_push_marker.display()),
    )
    .unwrap();
    std::fs::set_permissions(&pre_push, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Grant repository trust just as Waylode Desktop does before opening a terminal.
    let repo_str = repo.to_string_lossy().into_owned();
    let preview = waylode_lib::repository_trust::inspect(&repo_str).unwrap();
    waylode_lib::repository_trust::grant(&repo_str, &preview.identity, true).unwrap();

    let inherited_path = std::env::var_os("PATH").unwrap_or_default();
    let shim_path = lease::path_with_bin_first(&shim_dir, Some(&inherited_path));

    // Verify resolve_real_git skips our shim dir.
    let real_git = resolve_real_git(&shim_path, std::slice::from_ref(&shim_dir), Some(&hook_bin));
    assert!(real_git.is_some());
    assert_ne!(real_git.as_deref(), Some(shim_dir.join("git").as_path()));

    // Clean commit and push through the shim -> both succeed and existing hooks run untouched.
    std::fs::write(repo.join("tracked.txt"), "hello\nclean change\n").unwrap();
    let add_status = Command::new(shim_dir.join("git"))
        .current_dir(&repo)
        .args(["add", "tracked.txt"])
        .env("PATH", &shim_path)
        .env(GIT_SHIM_BIN_ENV, &shim_dir)
        .env_remove(GIT_SHIM_HELD_ENV)
        .status_locked()
        .unwrap();
    assert!(add_status.success());

    let commit_out = Command::new(shim_dir.join("git"))
        .current_dir(&repo)
        .args(["commit", "-m", "clean commit"])
        .env("PATH", &shim_path)
        .env(GIT_SHIM_BIN_ENV, &shim_dir)
        .env_remove(GIT_SHIM_HELD_ENV)
        .output_locked()
        .unwrap();
    assert!(
        commit_out.status.success(),
        "clean commit failed: {}",
        String::from_utf8_lossy(&commit_out.stderr)
    );
    assert!(
        repo.join(".git/pre_commit_marker").is_file(),
        "existing pre-commit hook must run untouched"
    );

    let push_out = Command::new(shim_dir.join("git"))
        .current_dir(&repo)
        .args(["push", "origin", "main"])
        .env("PATH", &shim_path)
        .env(GIT_SHIM_BIN_ENV, &shim_dir)
        .env_remove(GIT_SHIM_HELD_ENV)
        .output_locked()
        .unwrap();
    assert!(
        push_out.status.success(),
        "clean push failed: {}",
        String::from_utf8_lossy(&push_out.stderr)
    );
    assert!(
        repo.join(".git/pre_push_marker").is_file(),
        "existing pre-push hook must run untouched"
    );

    // Clean up trust grant.
    let _ = waylode_lib::repository_trust::revoke(&repo_str);
}

#[cfg(unix)]
#[test]
fn end_to_end_shim_blocks_no_verify_commit_all_push_and_aliases() {
    let hook_bin = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("debug")
        .join("waylode-hook");
    if !hook_bin.is_file() {
        return;
    }

    let temp = tempfile::tempdir().unwrap();
    let shim_dir = temp.path().join("lease-bin");
    let repo = temp.path().join("repo");
    let remote = temp.path().join("remote.git");
    std::fs::create_dir_all(&shim_dir).unwrap();
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&remote).unwrap();

    std::os::unix::fs::symlink(&hook_bin, shim_dir.join("git")).unwrap();
    run_real_git(&remote, &["init", "--bare", "-b", "main"]);
    init_repo(&repo);
    run_real_git(
        &repo,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    run_real_git(&repo, &["push", "-u", "origin", "main"]);

    let inherited_path = std::env::var_os("PATH").unwrap_or_default();
    let shim_path = lease::path_with_bin_first(&shim_dir, Some(&inherited_path));
    let head_before = run_real_git(&repo, &["rev-parse", "HEAD"]);

    let run_shim = |args: &[&str]| {
        Command::new(shim_dir.join("git"))
            .current_dir(&repo)
            .args(args)
            .env("PATH", &shim_path)
            .env(GIT_SHIM_BIN_ENV, &shim_dir)
            .env_remove(GIT_SHIM_HELD_ENV)
            .output_locked()
            .unwrap()
    };

    // 1. Staged secret + `git commit --no-verify` -> blocked, redacted, HEAD unchanged.
    std::fs::write(
        repo.join("secret.txt"),
        format!("token = \"{SYNTHETIC_SECRET}\"\n"),
    )
    .unwrap();
    run_real_git(&repo, &["add", "secret.txt"]);
    let out = run_shim(&["commit", "--no-verify", "-m", "leak"]);
    assert!(
        !out.status.success(),
        "commit --no-verify with secret must fail"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("secret scan"), "stderr={stderr}");
    assert!(
        !stderr.contains(SYNTHETIC_SECRET),
        "raw secret leaked in stderr"
    );
    assert_eq!(run_real_git(&repo, &["rev-parse", "HEAD"]), head_before);
    run_real_git(&repo, &["reset", "HEAD", "secret.txt"]);
    std::fs::remove_file(repo.join("secret.txt")).unwrap();

    // 2. Unstaged tracked modification + `git commit -a --no-verify` / `-anm` -> blocked.
    std::fs::write(
        repo.join("tracked.txt"),
        format!("hello\ntoken = \"{SYNTHETIC_SECRET}\"\n"),
    )
    .unwrap();
    for args in [
        &["commit", "-a", "--no-verify", "-m", "leak -a"][..],
        &["commit", "-anm", "leak -anm"][..],
        &[
            "commit",
            "--no-verify",
            "-m",
            "leak pathspec",
            "tracked.txt",
        ][..],
    ] {
        let out = run_shim(args);
        assert!(!out.status.success(), "{args:?} must fail");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("secret scan"),
            "{args:?} must fail via secret gate, stderr={stderr}"
        );
        assert!(!stderr.contains(SYNTHETIC_SECRET));
        assert_eq!(run_real_git(&repo, &["rev-parse", "HEAD"]), head_before);
    }

    // 3. Committed secret + `git push --no-verify` -> blocked, remote ref unchanged.
    run_real_git(&repo, &["commit", "-a", "-m", "bypassed secret commit"]);
    let remote_before = run_real_git(&remote, &["rev-parse", "refs/heads/main"]);
    let out = run_shim(&["push", "--no-verify", "origin", "main"]);
    assert!(
        !out.status.success(),
        "push --no-verify with secret must fail"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("Push blocked"), "stderr={stderr}");
    assert!(!stderr.contains(SYNTHETIC_SECRET));
    assert_eq!(
        run_real_git(&remote, &["rev-parse", "refs/heads/main"]),
        remote_before
    );

    // 4. Git alias indirections (`alias.ci = commit`, `alias.evil = !git commit ...`) -> blocked.
    run_real_git(&repo, &["reset", "--hard", &head_before]);
    run_real_git(&repo, &["config", "alias.ci", "commit"]);
    run_real_git(
        &repo,
        &["config", "alias.evil", "!git commit --no-verify -m nope"],
    );
    std::fs::write(
        repo.join("alias.txt"),
        format!("token = \"{SYNTHETIC_SECRET}\"\n"),
    )
    .unwrap();
    run_real_git(&repo, &["add", "alias.txt"]);
    let ci_out = run_shim(&["ci", "--no-verify", "-m", "via alias"]);
    assert!(!ci_out.status.success());
    let ci_stderr = String::from_utf8_lossy(&ci_out.stderr);
    assert!(
        ci_stderr.contains("secret scan"),
        "alias.ci must fail via secret gate, stderr={ci_stderr}"
    );
    assert!(!ci_stderr.contains(SYNTHETIC_SECRET));

    let evil_out = run_shim(&["evil"]);
    assert!(!evil_out.status.success());
    let evil_stderr = String::from_utf8_lossy(&evil_out.stderr);
    assert!(
        evil_stderr.contains("secret scan"),
        "alias.evil must fail via secret gate, stderr={evil_stderr}"
    );

    // 5. Alternate GIT_INDEX_FILE override -> fail closed rather than scanning a different index.
    let alt_index_out = Command::new(shim_dir.join("git"))
        .current_dir(&repo)
        .args(["commit", "-m", "alt index"])
        .env("PATH", &shim_path)
        .env(GIT_SHIM_BIN_ENV, &shim_dir)
        .env("GIT_INDEX_FILE", repo.join(".git/alt-index"))
        .env_remove(GIT_SHIM_HELD_ENV)
        .output_locked()
        .unwrap();
    assert!(!alt_index_out.status.success());
    let alt_stderr = String::from_utf8_lossy(&alt_index_out.stderr);
    assert!(
        alt_stderr.contains("GIT_INDEX_FILE"),
        "GIT_INDEX_FILE override must fail closed, stderr={alt_stderr}"
    );
}
