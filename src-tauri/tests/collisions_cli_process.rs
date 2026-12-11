//! Headless integration tests for the standalone `waylode-collisions` CLI binary.
//!
//! Exercises exit codes `0` (clean), `1` (conflicts), `2` (usage), `3` (incomplete scan),
//! `4` (timeout), and `10` (internal runtime error), SARIF 2.1.0 output validation,
//! `--path` and `--layers` filtering, and `install-hook` (including `--dry-run`).

// The hermetic test environment: a per-process home, git config and trust
// store, rewritten before `main`. See `src/test_support/env.rs`.
#[path = "../src/test_support/env.rs"]
mod hermetic_env;

use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;
use waylode_lib::procguard::LockedSpawn;

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_waylode-collisions"))
}

fn run_cli(args: &[&str]) -> Output {
    let log_dir = tempfile::tempdir().expect("temp log dir");
    Command::new(bin())
        .args(args)
        .env(waylode_lib::logging::LOG_DIR_ENV, log_dir.path())
        .output_locked()
        .expect("spawn waylode-collisions")
}

fn git_ok(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output_locked()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed in {}:\nstdout: {}\nstderr: {}",
        args,
        dir.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn init_repo(dir: &Path) {
    fs::create_dir_all(dir).expect("mkdir repo");
    git_ok(dir, &["init", "-q", "-b", "main"]);
    git_ok(dir, &["config", "user.name", "Test User"]);
    git_ok(dir, &["config", "user.email", "test@example.com"]);
    fs::write(dir.join("shared.rs"), "pub fn alpha() -> i32 { 1 }\n").expect("write shared.rs");
    fs::write(dir.join("other.rs"), "pub fn beta() -> i32 { 2 }\n").expect("write other.rs");
    git_ok(dir, &["add", "shared.rs", "other.rs"]);
    git_ok(dir, &["commit", "-q", "-m", "initial"]);
}

fn add_worktree(repo: &Path, wt_dir: &Path, branch: &str) {
    git_ok(
        repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            branch,
            wt_dir.to_str().expect("utf8 path"),
        ],
    );
}

#[test]
fn clean_repo_exits_0_across_table_json_and_sarif() {
    let sandbox = TempDir::new().expect("sandbox");
    let repo = sandbox.path().join("repo");
    init_repo(&repo);
    let repo_s = repo.to_str().unwrap();

    // Table format
    let table = run_cli(&["--repo", repo_s, "--format", "table", "--no-color"]);
    assert_eq!(
        table.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&table.stderr)
    );
    let stdout = String::from_utf8_lossy(&table.stdout);
    assert!(stdout.contains("CLEAN"), "{stdout}");

    // JSON format
    let json_out = run_cli(&["--repo", repo_s, "--format", "json"]);
    assert_eq!(json_out.status.code(), Some(0));
    let parsed: Value = serde_json::from_slice(&json_out.stdout).expect("valid json");
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["exit_code"], 0);
    assert_eq!(parsed["summary"]["total_conflicts"], 0);

    // SARIF 2.1.0 format
    let sarif_out = run_cli(&["--repo", repo_s, "--format", "sarif"]);
    assert_eq!(sarif_out.status.code(), Some(0));
    let sarif: Value = serde_json::from_slice(&sarif_out.stdout).expect("valid sarif");
    assert_eq!(
        sarif["$schema"],
        "https://json.schemastore.org/sarif-2.1.0.json"
    );
    assert_eq!(sarif["version"], "2.1.0");
    assert_eq!(sarif["runs"][0]["results"].as_array().unwrap().len(), 0);
    assert_eq!(
        sarif["runs"][0]["tool"]["driver"]["name"],
        "waylode-collisions"
    );

    // Quiet mode prints nothing on stdout when clean
    let quiet_out = run_cli(&["--repo", repo_s, "--quiet"]);
    assert_eq!(quiet_out.status.code(), Some(0));
    assert!(quiet_out.stdout.is_empty());
}

#[test]
fn overlapping_dirty_files_and_merge_conflicts_exit_1_with_valid_sarif() {
    let sandbox = TempDir::new().expect("sandbox");
    let repo = sandbox.path().join("repo");
    let wt = sandbox.path().join("wt-feat");
    init_repo(&repo);
    add_worktree(&repo, &wt, "feat/conflict");

    // Create a committed 3-way merge conflict on other.rs
    fs::write(repo.join("other.rs"), "pub fn beta() -> i32 { 10 }\n").expect("write main other");
    git_ok(&repo, &["add", "other.rs"]);
    git_ok(&repo, &["commit", "-q", "-m", "main change"]);

    fs::write(wt.join("other.rs"), "pub fn beta() -> i32 { 20 }\n").expect("write wt other");
    git_ok(&wt, &["add", "other.rs"]);
    git_ok(&wt, &["commit", "-q", "-m", "feat change"]);

    // Create an uncommitted file overlap on shared.rs across both worktrees
    fs::write(repo.join("shared.rs"), "pub fn alpha() -> i32 { 100 }\n").expect("dirty main");
    fs::write(wt.join("shared.rs"), "pub fn alpha() -> i32 { 200 }\n").expect("dirty wt");

    let sarif_path = sandbox.path().join("collisions.sarif");
    let out = run_cli(&[
        "--repo",
        repo.to_str().unwrap(),
        "--format",
        "sarif",
        "--output",
        sarif_path.to_str().unwrap(),
    ]);
    assert_eq!(
        out.status.code(),
        Some(1),
        "expected exit 1 on conflicts; stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let sarif_raw = fs::read_to_string(&sarif_path).expect("read sarif file");
    let sarif: Value = serde_json::from_str(&sarif_raw).expect("parse sarif");
    assert_eq!(sarif["version"], "2.1.0");
    let results = sarif["runs"][0]["results"].as_array().unwrap();
    assert!(
        results.iter().any(|r| {
            r["ruleId"] == "WL-COL-001"
                && r["locations"][0]["physicalLocation"]["artifactLocation"]["uri"] == "shared.rs"
        }),
        "expected WL-COL-001 on shared.rs: {sarif}"
    );
    assert!(
        results.iter().any(|r| {
            r["ruleId"] == "WL-COL-004"
                && r["locations"][0]["physicalLocation"]["artifactLocation"]["uri"] == "other.rs"
        }),
        "expected WL-COL-004 on other.rs: {sarif}"
    );

    // --path filter narrows to only shared.rs
    let filtered = run_cli(&[
        "--repo",
        repo.to_str().unwrap(),
        "--path",
        "shared.rs",
        "--format",
        "json",
    ]);
    assert_eq!(filtered.status.code(), Some(1));
    let filtered_json: Value = serde_json::from_slice(&filtered.stdout).expect("parse json");
    assert_eq!(filtered_json["summary"]["file_overlaps"], 1);
    assert_eq!(filtered_json["summary"]["merge_conflicts"], 0);
}

#[test]
fn invalid_cli_usage_exits_2() {
    for args in [
        vec!["--does-not-exist"],
        vec!["--format", "yaml"],
        vec!["--layers", "invalid"],
        vec!["--timeout-ms", "0"],
    ] {
        let out = run_cli(&args);
        assert_eq!(
            out.status.code(),
            Some(2),
            "expected exit 2 for {args:?}, got {:?}, stderr: {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn incomplete_scan_without_conflicts_exits_3() {
    let sandbox = TempDir::new().expect("sandbox");
    let repo = sandbox.path().join("repo");
    let wt = sandbox.path().join("wt-gone");
    init_repo(&repo);
    add_worktree(&repo, &wt, "feat/gone");

    // Remove the sibling worktree directory so radar cannot scan it (`worktrees_unscanned >= 1`).
    fs::remove_dir_all(&wt).expect("remove sibling worktree");

    let out = run_cli(&[
        "--repo",
        repo.to_str().unwrap(),
        "--layers",
        "claims,symbols",
        "--format",
        "json",
    ]);
    assert_eq!(
        out.status.code(),
        Some(3),
        "expected exit 3 on partial radar scan; stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("worktrees_unscanned"),
        "expected diagnostic warning on stderr: {stderr}"
    );
    let parsed: Value = serde_json::from_slice(&out.stdout).expect("parse json");
    assert_eq!(parsed["ok"], false);
    assert_eq!(parsed["exit_code"], 3);
}

#[test]
fn timeout_exceeded_exits_4() {
    let sandbox = TempDir::new().expect("sandbox");
    let repo = sandbox.path().join("repo");
    let wt = sandbox.path().join("wt-timeout");
    init_repo(&repo);
    add_worktree(&repo, &wt, "feat/timeout");

    // 1ms is far below the time required to spawn git worktree/status/merge-tree subprocesses.
    let out = run_cli(&[
        "--repo",
        repo.to_str().unwrap(),
        "--timeout-ms",
        "1",
        "--format",
        "json",
    ]);
    assert_eq!(
        out.status.code(),
        Some(4),
        "expected exit 4 on timeout; stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("timed out"), "{stderr}");
}

#[test]
fn internal_runtime_error_exits_10() {
    let sandbox = TempDir::new().expect("sandbox");
    let missing = sandbox.path().join("does-not-exist");
    let out = run_cli(&["--repo", missing.to_str().unwrap()]);
    assert_eq!(
        out.status.code(),
        Some(10),
        "expected exit 10 on missing repo; stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let repo = sandbox.path().join("repo");
    init_repo(&repo);
    let unwritable = sandbox.path().join("no-such-dir").join("out.sarif");
    let out2 = run_cli(&[
        "--repo",
        repo.to_str().unwrap(),
        "--format",
        "sarif",
        "--output",
        unwritable.to_str().unwrap(),
    ]);
    assert_eq!(
        out2.status.code(),
        Some(10),
        "expected exit 10 on unwritable output path; stderr: {}",
        String::from_utf8_lossy(&out2.stderr)
    );
}

#[test]
fn install_hook_supports_dry_run_and_idempotent_install() {
    let sandbox = TempDir::new().expect("sandbox");
    let repo = sandbox.path().join("repo");
    init_repo(&repo);
    let repo_s = repo.to_str().unwrap();
    let hook_path = repo.join(".git").join("hooks").join("pre-push");

    // Dry run does not write the hook file.
    let dry = run_cli(&["install-hook", "--repo", repo_s, "--dry-run"]);
    assert_eq!(
        dry.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&dry.stderr)
    );
    assert!(!hook_path.exists(), "dry-run must not write hook file");
    let dry_stdout = String::from_utf8_lossy(&dry.stdout);
    assert!(
        dry_stdout.contains("waylode-collisions --quiet"),
        "{dry_stdout}"
    );

    // Real install creates the hook.
    let install = run_cli(&["install-hook", "--repo", repo_s]);
    assert_eq!(
        install.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&install.stderr)
    );
    let first_content = fs::read_to_string(&hook_path).expect("read installed hook");
    assert!(first_content.contains("waylode-collisions --quiet"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&hook_path).unwrap().permissions().mode();
        assert_ne!(mode & 0o111, 0, "installed hook must be executable");
    }

    // Re-running install-hook is idempotent.
    let reinstall = run_cli(&["install-hook", "--repo", repo_s]);
    assert_eq!(reinstall.status.code(), Some(0));
    let second_content = fs::read_to_string(&hook_path).expect("read reinstalled hook");
    assert_eq!(first_content, second_content);
}
