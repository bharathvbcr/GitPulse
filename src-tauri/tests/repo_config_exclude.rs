// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Integration tests and warm read latency checks for per-repository Git config
//! and `$GIT_COMMON_DIR/info/exclude` operations.

#[path = "../src/test_support/env.rs"]
mod hermetic_env;

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};
use waylode_lib::engine::git_reader::ConfigScope;
use waylode_lib::engine::GitWriter;
use waylode_lib::procguard::LockedSpawn;

fn run_git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output_locked()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn trust_repo(dir: &Path) {
    let path = dir.to_str().expect("fixture path");
    let preview = waylode_lib::repository_trust::inspect(path).expect("inspect fixture");
    waylode_lib::repository_trust::grant(path, &preview.identity, false).expect("approve fixture");
}

fn init_repo() -> tempfile::TempDir {
    let dir = tempfile::TempDir::new().unwrap();
    run_git(dir.path(), &["init", "-q", "-b", "main"]);
    trust_repo(dir.path());
    std::fs::write(dir.path().join("tracked.txt"), "base\n").unwrap();
    run_git(
        dir.path(),
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.org",
            "add",
            "--",
            "tracked.txt",
        ],
    );
    run_git(
        dir.path(),
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.org",
            "commit",
            "-q",
            "-m",
            "init",
        ],
    );
    dir
}

#[test]
fn repo_config_lists_sets_unsets_and_rejects_blocked_keys() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let dir = init_repo();
    let path = dir.path().to_str().unwrap();

    for blocked in [
        "core.hooksPath",
        "core.sshCommand",
        "core.fsmonitor",
        "credential.helper",
        "credential.https://example.com.helper",
        "alias.co",
        "filter.lfs.clean",
        "diff.custom.textconv",
        "merge.custom.driver",
        "include.path",
        "includeIf.gitdir:/tmp/.path",
        "gpg.program",
    ] {
        let set_err = GitWriter::set_repo_config_value(path, blocked, "echo pwned")
            .expect_err("blocked key must fail on set");
        assert!(
            set_err.message().contains("not permitted"),
            "{blocked}: {set_err:?}"
        );
        let unset_err = GitWriter::unset_repo_config_value(path, blocked)
            .expect_err("blocked key must fail on unset");
        assert!(
            unset_err.message().contains("not permitted"),
            "{blocked}: {unset_err:?}"
        );
    }

    GitWriter::set_repo_config_value(path, "pull.rebase", "true").unwrap();
    GitWriter::set_repo_config_value(path, "fetch.prune", "true").unwrap();
    GitWriter::set_repo_config_value(path, "core.autocrlf", "input").unwrap();
    GitWriter::set_repo_config_value(path, "rerere.enabled", "true").unwrap();
    GitWriter::set_repo_config_value(path, "user.name", "Ada Lovelace").unwrap();
    GitWriter::set_repo_config_value(path, "user.email", "ada@example.org").unwrap();

    let entries = GitWriter::list_repo_config(path).unwrap();
    let find_local = |k: &str| {
        entries
            .iter()
            .rev()
            .find(|e| e.scope == ConfigScope::Local && e.key == k)
            .map(|e| e.value.as_str())
    };
    assert_eq!(find_local("pull.rebase"), Some("true"));
    assert_eq!(find_local("fetch.prune"), Some("true"));
    assert_eq!(find_local("core.autocrlf"), Some("input"));
    assert_eq!(find_local("rerere.enabled"), Some("true"));
    assert_eq!(find_local("user.name"), Some("Ada Lovelace"));
    assert_eq!(find_local("user.email"), Some("ada@example.org"));

    GitWriter::unset_repo_config_value(path, "pull.rebase").unwrap();
    GitWriter::unset_repo_config_value(path, "pull.rebase").unwrap();
    let after = GitWriter::list_repo_config(path).unwrap();
    assert!(
        !after
            .iter()
            .any(|e| e.scope == ConfigScope::Local && e.key == "pull.rebase"),
        "pull.rebase local override should be removed"
    );
}

#[test]
fn git_exclude_reads_writes_worktrees_and_enforces_safety_caps() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let dir = init_repo();
    let path = dir.path().to_str().unwrap();

    let info_dir = dir.path().join(".git").join("info");
    let _ = std::fs::remove_dir_all(&info_dir);
    assert_eq!(GitWriter::read_git_exclude(path).unwrap(), "");

    GitWriter::write_git_exclude(path, "*.local\n.env.secret\n").unwrap();
    assert_eq!(
        GitWriter::read_git_exclude(path).unwrap(),
        "*.local\n.env.secret\n"
    );

    let host = tempfile::TempDir::new().unwrap();
    let linked = host.path().join("linked-wt");
    run_git(
        dir.path(),
        &[
            "worktree",
            "add",
            "-b",
            "wt-branch",
            linked.to_str().unwrap(),
        ],
    );
    trust_repo(&linked);
    let linked_path = linked.to_str().unwrap();

    assert_eq!(
        GitWriter::read_git_exclude(linked_path).unwrap(),
        "*.local\n.env.secret\n"
    );
    GitWriter::write_git_exclude(linked_path, "*.local\nfrom-worktree/\n").unwrap();
    assert_eq!(
        GitWriter::read_git_exclude(path).unwrap(),
        "*.local\nfrom-worktree/\n"
    );

    let exclude_file = info_dir.join("exclude");
    let invalid_bytes = vec![0xff, 0xfe, b'\n'];
    std::fs::write(&exclude_file, &invalid_bytes).unwrap();
    let utf8_err = GitWriter::read_git_exclude(path).expect_err("non-UTF-8 must fail");
    assert!(utf8_err.message().contains("UTF-8"), "{utf8_err:?}");
    assert_eq!(std::fs::read(&exclude_file).unwrap(), invalid_bytes);

    let oversized = vec![b'a'; GitWriter::GIT_EXCLUDE_CAP + 1];
    std::fs::write(&exclude_file, &oversized).unwrap();
    let cap_err = GitWriter::read_git_exclude(path).expect_err("oversized exclude must fail");
    assert!(cap_err.message().contains("limit"), "{cap_err:?}");
    assert_eq!(
        std::fs::read(&exclude_file).unwrap().len(),
        GitWriter::GIT_EXCLUDE_CAP + 1
    );

    let write_cap_err =
        GitWriter::write_git_exclude(path, &"x".repeat(GitWriter::GIT_EXCLUDE_CAP + 1))
            .expect_err("oversized write must fail");
    assert!(
        write_cap_err.message().contains("limit"),
        "{write_cap_err:?}"
    );

    run_git(
        dir.path(),
        &["worktree", "remove", "--force", linked.to_str().unwrap()],
    );
}

#[test]
fn repo_config_and_exclude_warm_reads_cost_at_most_a_few_git_starts() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let dir = init_repo();
    let path = dir.path().to_str().unwrap();
    GitWriter::set_repo_config_value(path, "pull.rebase", "true").unwrap();
    GitWriter::write_git_exclude(path, "*.tmp\n.env.local\n").unwrap();

    let host = tempfile::TempDir::new().unwrap();
    let linked = host.path().join("timing-wt");
    run_git(
        dir.path(),
        &[
            "worktree",
            "add",
            "-b",
            "timing-branch",
            linked.to_str().unwrap(),
        ],
    );
    trust_repo(&linked);
    let linked_path = linked.to_str().unwrap();

    // Warm-up reads.
    let _ = GitWriter::list_repo_config(path).unwrap();
    let _ = GitWriter::read_git_exclude(path).unwrap();
    let _ = GitWriter::list_repo_config(linked_path).unwrap();
    let _ = GitWriter::read_git_exclude(linked_path).unwrap();

    // Under 50 ms, or on a machine where starting git alone takes that long, no more
    // than three such starts, timed in between so both see the same load. That the reads
    // start one process or none is counted in `engine::git_writer`'s own tests.
    let measure = |label: &str, f: &dyn Fn()| {
        let mut samples = Vec::with_capacity(10);
        let mut git_starts = Vec::with_capacity(10);
        for _ in 0..10 {
            let start = Instant::now();
            run_git(dir.path(), &["config", "--list", "-z"]);
            git_starts.push(start.elapsed());
            let start = Instant::now();
            f();
            samples.push(start.elapsed());
        }
        samples.sort_unstable();
        git_starts.sort_unstable();
        let (median, p95, git) = (samples[5], samples[9], git_starts[5]);
        println!("[timing] {label}: median={median:?} p95={p95:?} one git={git:?}");
        assert!(
            p95 < Duration::from_millis(50) || median < 3 * git,
            "{label}: warm median {median:?}, p95 {p95:?}, against {git:?} for one git start"
        );
    };

    measure("list_repo_config (standard)", &|| {
        let _ = GitWriter::list_repo_config(path).unwrap();
    });
    measure("read_git_exclude (standard)", &|| {
        let _ = GitWriter::read_git_exclude(path).unwrap();
    });
    measure("list_repo_config (worktree)", &|| {
        let _ = GitWriter::list_repo_config(linked_path).unwrap();
    });
    measure("read_git_exclude (worktree)", &|| {
        let _ = GitWriter::read_git_exclude(linked_path).unwrap();
    });

    run_git(
        dir.path(),
        &["worktree", "remove", "--force", linked.to_str().unwrap()],
    );
}
