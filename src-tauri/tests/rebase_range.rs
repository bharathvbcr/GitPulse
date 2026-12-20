mod common;

use std::fs;
use std::path::Path;
use std::process::Command;
use waylode_lib::commands::cmd_list_rebase_commits;
use waylode_lib::engine::git_writer::{
    list_rebase_commits, GitWriter, RebaseActionKind, RebaseStep,
};
use waylode_lib::procguard::LockedSpawn;

fn git_stdout(cwd: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Test User")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test User")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output_locked()
        .expect("spawn git");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn write_commit(dir: &Path, name: &str, content: &str, message: &str) -> String {
    fs::write(dir.join(name), content).expect("write file");
    common::run_git(dir, &["add", name]);
    common::run_git(dir, &["commit", "-q", "-m", message]);
    git_stdout(dir, &["rev-parse", "HEAD"])
}

fn feature_ahead_of_main(count: usize) -> (tempfile::TempDir, String, Vec<String>) {
    common::unmetered_spawns();
    let dir = tempfile::tempdir().expect("tempdir");
    common::run_git(dir.path(), &["init", "-q", "-b", "main"]);
    common::run_git(dir.path(), &["config", "user.name", "Test User"]);
    common::run_git(dir.path(), &["config", "user.email", "test@example.com"]);
    common::run_git(dir.path(), &["config", "commit.gpgsign", "false"]);
    let base = write_commit(dir.path(), "base.txt", "base\n", "base commit");
    common::run_git(dir.path(), &["checkout", "-q", "-b", "feature"]);
    let commits = (0..count)
        .map(|i| {
            write_commit(
                dir.path(),
                &format!("f{i:03}.txt"),
                &format!("{i}\n"),
                &format!("feature {i:03}"),
            )
        })
        .collect();
    (dir, base, commits)
}

#[test]
fn list_rebase_commits_handles_linear_ranges_0_1_5_and_20() {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    for count in [0usize, 1, 5, 20] {
        let (dir, base, expected_oids) = feature_ahead_of_main(count);
        let repo_str = dir.path().to_str().unwrap();

        let listed = list_rebase_commits(repo_str, "main").expect("linear range should succeed");
        assert_eq!(listed.len(), count);
        let actual_oids: Vec<String> = listed.iter().map(|c| c.id.clone()).collect();
        assert_eq!(actual_oids, expected_oids, "oldest-first order for {count}");
        for (i, commit) in listed.iter().enumerate() {
            assert_eq!(commit.summary, format!("feature {i:03}"));
        }

        // Verify the Tauri command wrapper returns the exact same range.
        let via_cmd = rt
            .block_on(cmd_list_rebase_commits(repo_str.to_string(), base.clone()))
            .expect("cmd_list_rebase_commits should succeed");
        assert_eq!(via_cmd, listed);
    }
}

#[test]
fn listed_20_commit_range_executes_valid_interactive_rebase() {
    let (dir, _base, _commits) = feature_ahead_of_main(20);
    let repo_str = dir.path().to_str().unwrap();

    let listed = list_rebase_commits(repo_str, "main").expect("list 20 commits");
    assert_eq!(listed.len(), 20);

    let mut steps: Vec<RebaseStep> = listed
        .into_iter()
        .map(|c| RebaseStep {
            commit_id: c.id,
            action: RebaseActionKind::Pick,
        })
        .collect();
    steps[3].action = RebaseActionKind::Drop;
    steps[5].action = RebaseActionKind::Squash;

    GitWriter::execute_rebase_sequence(repo_str, "main", &steps)
        .expect("plan seeded from list_rebase_commits must pass require_plan_covers_range");

    let remaining: usize = git_stdout(dir.path(), &["rev-list", "--count", "main..feature"])
        .parse()
        .unwrap();
    assert_eq!(remaining, 18);
    assert!(!dir.path().join("f003.txt").exists());
    assert!(dir.path().join("f005.txt").exists());
}

#[test]
fn list_rebase_commits_rejects_merge_commit_in_range() {
    let (dir, base, _commits) = feature_ahead_of_main(2);
    common::run_git(dir.path(), &["checkout", "-q", "-b", "side", &base]);
    write_commit(dir.path(), "side.txt", "s\n", "side work");
    common::run_git(dir.path(), &["checkout", "-q", "feature"]);
    common::run_git(
        dir.path(),
        &["merge", "-q", "--no-ff", "-m", "merge side", "side"],
    );

    let err = list_rebase_commits(dir.path().to_str().unwrap(), &base)
        .expect_err("merge commit in onto..HEAD must be refused");
    assert!(err.message().contains("merge"), "{}", err.message());
}

#[test]
fn list_rebase_commits_rejects_more_than_200_commits() {
    let (dir, base, _commits) = feature_ahead_of_main(201);
    let err = list_rebase_commits(dir.path().to_str().unwrap(), &base)
        .expect_err("more than 200 commits must be refused");
    assert!(err.message().contains("200"), "{}", err.message());
}

#[test]
fn list_rebase_commits_rejects_invalid_and_unknown_revisions() {
    let (dir, _base, _commits) = feature_ahead_of_main(2);
    let repo_str = dir.path().to_str().unwrap();

    assert!(list_rebase_commits(repo_str, "does-not-exist-branch").is_err());
    assert!(list_rebase_commits(repo_str, "--all").is_err());
    assert!(list_rebase_commits(repo_str, "main..HEAD").is_err());
}
