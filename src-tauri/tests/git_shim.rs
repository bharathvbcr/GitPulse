//! Integration tests for the `lease-bin` `git` shim (`waylode-hook` symlinked as `git`).
//!
//! Verifies at the real executable boundary that:
//! - Read-only git commands (`status`, `diff`, `log`, `rev-parse`) pass through
//!   transparently without recursion.
//! - `git commit --no-verify` with a staged secret or a secret in the commit
//!   message is blocked before invoking the real `git` binary.
//! - `git tag -a ... -m ...` with a secret in the tag message is blocked.
//! - `git push --no-verify` with a secret in an unpushed commit or annotated
//!   tag message is blocked and leaves the remote unchanged.
//! - Clean commits, tags, and pushes pass through transparently.
//! - Forged `WAYLODE_GIT_SHIM_OVERRIDE` values are ignored, while a valid
//!   desktop-issued single-use override token allows one bypass and cannot be
//!   replayed.

#![cfg(unix)]

use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use waylode_lib::hooks::git_shim::issue_human_override_token;
use waylode_lib::hooks::lease_env::{BIN_ENV, GIT_SHIM_ENABLED_ENV, GIT_SHIM_OVERRIDE_ENV};

const HOOK: &str = env!("CARGO_BIN_EXE_waylode-hook");

fn synthetic_github_token() -> String {
    format!("{}{}", "ghp_", "0123456789abcdefghijklmnopqrstuvwxyz")
}

fn config_dir(home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Waylode")
    } else {
        home.join(".config").join("waylode")
    }
}

struct ShimEnv {
    _root: tempfile::TempDir,
    home: PathBuf,
    config: PathBuf,
    lease_bin: PathBuf,
    repo: PathBuf,
    remote: PathBuf,
    shimmed_path: String,
}

impl ShimEnv {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        let home = root.path().join("home");
        let config = config_dir(&home);
        let lease_bin = config.join("lease-bin");
        let repo = root.path().join("repo");
        let remote = root.path().join("remote.git");

        std::fs::create_dir_all(&lease_bin).unwrap();
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&remote).unwrap();

        // Symlink `lease-bin/git -> waylode-hook`.
        symlink(HOOK, lease_bin.join("git")).expect("symlink git -> waylode-hook");

        // Initialize bare remote and local repo using real git.
        Self::raw_git(&remote, &["init", "--bare", "-b", "main"]);
        Self::raw_git(&repo, &["init", "-b", "main"]);
        Self::raw_git(&repo, &["config", "user.name", "Test User"]);
        Self::raw_git(&repo, &["config", "user.email", "test@example.com"]);
        Self::raw_git(
            &repo,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );

        std::fs::write(repo.join("README.md"), "initial\n").unwrap();
        Self::raw_git(&repo, &["add", "README.md"]);
        Self::raw_git(&repo, &["commit", "-m", "initial commit"]);
        Self::raw_git(&repo, &["push", "-u", "origin", "main"]);

        let orig_path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into());
        let shimmed_path = format!("{}:{orig_path}", lease_bin.display());

        Self {
            _root: root,
            home,
            config,
            lease_bin,
            repo,
            remote,
            shimmed_path,
        }
    }

    fn raw_git(dir: &Path, args: &[&str]) -> Output {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .env_remove(GIT_SHIM_ENABLED_ENV)
            .env_remove(GIT_SHIM_OVERRIDE_ENV)
            .output()
            .expect("spawn real git");
        assert!(
            out.status.success(),
            "real git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }

    fn shimmed_git(&self, args: &[&str], extra_env: &[(&str, &str)]) -> Output {
        let mut cmd = Command::new(self.lease_bin.join("git"));
        cmd.current_dir(&self.repo)
            .args(args)
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("PATH", &self.shimmed_path)
            .env(BIN_ENV, &self.lease_bin)
            .env(GIT_SHIM_ENABLED_ENV, "1")
            .env_remove("WAYLODE_GIT_SHIM_HELD")
            .env_remove(GIT_SHIM_OVERRIDE_ENV);
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        cmd.output().expect("spawn shimmed git")
    }

    fn head_oid(&self) -> String {
        let out = Self::raw_git(&self.repo, &["rev-parse", "HEAD"]);
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn remote_main_oid(&self) -> String {
        let out = Self::raw_git(&self.remote, &["rev-parse", "refs/heads/main"]);
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }
}

#[test]
fn git_shim_passes_readonly_and_blocks_no_verify_leaks_on_commit_tag_and_push() {
    let env = ShimEnv::new();
    let token = synthetic_github_token();

    // 1. Read-only commands pass through cleanly without recursion.
    for args in [
        &["status", "--short"][..],
        &["diff"][..],
        &["log", "-n", "1", "--oneline"][..],
        &["rev-parse", "HEAD"][..],
    ] {
        let out = env.shimmed_git(args, &[]);
        assert!(
            out.status.success(),
            "read-only git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // 2. Clean commit through the shim succeeds transparently.
    std::fs::write(env.repo.join("clean.txt"), "hello world\n").unwrap();
    ShimEnv::raw_git(&env.repo, &["add", "clean.txt"]);
    let before_clean = env.head_oid();
    let out = env.shimmed_git(&["commit", "--no-verify", "-m", "add clean file"], &[]);
    assert!(
        out.status.success(),
        "clean commit failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_ne!(env.head_oid(), before_clean);

    // 3. Staged secret is blocked even with `--no-verify`.
    std::fs::write(env.repo.join("leak.txt"), format!("token = {token}\n")).unwrap();
    ShimEnv::raw_git(&env.repo, &["add", "leak.txt"]);
    let before_blocked = env.head_oid();
    let out = env.shimmed_git(&["commit", "--no-verify", "-m", "innocent message"], &[]);
    assert!(
        !out.status.success(),
        "commit with staged secret must be blocked even with --no-verify"
    );
    assert_eq!(env.head_oid(), before_blocked, "HEAD must remain unchanged");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains(&token),
        "refusal message must never echo the secret"
    );

    // 4. Forged override token is rejected.
    let out = env.shimmed_git(
        &["commit", "--no-verify", "-m", "forged override"],
        &[(GIT_SHIM_OVERRIDE_ENV, "1")],
    );
    assert!(
        !out.status.success(),
        "forged override token must not bypass the secret scan"
    );
    assert_eq!(env.head_oid(), before_blocked);

    // Unstage leak.txt and test commit message leak.
    ShimEnv::raw_git(&env.repo, &["reset", "HEAD", "leak.txt"]);
    std::fs::remove_file(env.repo.join("leak.txt")).unwrap();

    // 5. Secret in commit message is blocked even with clean staged file and `--no-verify`.
    std::fs::write(env.repo.join("clean2.txt"), "still clean\n").unwrap();
    ShimEnv::raw_git(&env.repo, &["add", "clean2.txt"]);
    let out = env.shimmed_git(
        &["commit", "--no-verify", "-m", &format!("debug {token}")],
        &[],
    );
    assert!(
        !out.status.success(),
        "commit with secret in commit message must be blocked"
    );
    assert_eq!(env.head_oid(), before_blocked);

    // 6. Secret in annotated tag message is blocked; clean annotated tag succeeds.
    let out = env.shimmed_git(
        &["tag", "-a", "v1.0-leak", "-m", &format!("release {token}")],
        &[],
    );
    assert!(
        !out.status.success(),
        "annotated tag with secret in message must be blocked"
    );
    let out = env.shimmed_git(&["tag", "-a", "v1.0-clean", "-m", "clean release"], &[]);
    assert!(
        out.status.success(),
        "clean annotated tag failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // 7. Clean push succeeds transparently.
    let out = env.shimmed_git(&["push", "--no-verify", "origin", "main"], &[]);
    assert!(
        out.status.success(),
        "clean push failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(env.remote_main_oid(), env.head_oid());

    // 8. Push with a secret in an unpushed commit is blocked even with `--no-verify`.
    std::fs::write(env.repo.join("secret_push.txt"), format!("key={token}\n")).unwrap();
    ShimEnv::raw_git(&env.repo, &["add", "secret_push.txt"]);
    // Simulate a commit made outside the shim (e.g. raw git).
    ShimEnv::raw_git(&env.repo, &["commit", "-m", "unshimmed local commit"]);
    let remote_before = env.remote_main_oid();
    let out = env.shimmed_git(&["push", "--no-verify", "origin", "main"], &[]);
    assert!(
        !out.status.success(),
        "push containing a leaked secret must be blocked even with --no-verify"
    );
    assert_eq!(
        env.remote_main_oid(),
        remote_before,
        "remote must remain unchanged after blocked push"
    );

    // 9. Valid desktop-issued single-use override token allows one bypass, then rejects reuse.
    let override_token = issue_human_override_token(&env.config).expect("issue override token");
    let out = env.shimmed_git(
        &["push", "--no-verify", "origin", "main"],
        &[(GIT_SHIM_OVERRIDE_ENV, &override_token)],
    );
    assert!(
        out.status.success(),
        "desktop-issued human override token must allow push: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(env.remote_main_oid(), env.head_oid());

    // Replay of the same token must fail on a new leaked commit.
    std::fs::write(env.repo.join("secret_replay.txt"), format!("key={token}\n")).unwrap();
    ShimEnv::raw_git(&env.repo, &["add", "secret_replay.txt"]);
    let out = env.shimmed_git(
        &["commit", "--no-verify", "-m", "replay attempt"],
        &[(GIT_SHIM_OVERRIDE_ENV, &override_token)],
    );
    assert!(
        !out.status.success(),
        "replayed override token must be rejected"
    );
}
