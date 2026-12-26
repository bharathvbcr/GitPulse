// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Integration tests for cherry-pick `-x` (`record_origin`) and oldest-first
//! multi-commit batch replay via [`GitWriter::cherry_pick`].

#![cfg(unix)]

use std::path::{Path, PathBuf};
use waylode_lib::engine::git_cli::git_text;
use waylode_lib::engine::git_writer::GitWriter;

mod common;

struct RepoFixture {
    _dir: tempfile::TempDir,
    repo: PathBuf,
    repo_str: String,
    base_oid: String,
    feature_commits: Vec<String>,
}

fn setup_feature_branch(count: usize) -> RepoFixture {
    common::unmetered_spawns();
    let dir = tempfile::TempDir::new().unwrap();
    let repo = dir.path().canonicalize().unwrap();
    common::run_git(&repo, &["init", "-q", "-b", "main"]);
    common::run_git(&repo, &["config", "user.name", "Ada Lovelace"]);
    common::run_git(&repo, &["config", "user.email", "ada@example.com"]);
    common::run_git(&repo, &["config", "commit.gpgsign", "false"]);
    common::trust_repo(&repo);

    std::fs::write(repo.join("base.txt"), "base\n").unwrap();
    common::run_git(&repo, &["add", "base.txt"]);
    common::run_git(&repo, &["commit", "-q", "-m", "base commit"]);
    let base_oid = git_text(&repo, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string();

    common::run_git(&repo, &["checkout", "-q", "-b", "feature"]);
    let mut feature_commits = Vec::with_capacity(count);
    for i in 0..count {
        let name = format!("f{i:02}.txt");
        std::fs::write(repo.join(&name), format!("content {i}\n")).unwrap();
        common::run_git(&repo, &["add", &name]);
        common::run_git(&repo, &["commit", "-q", "-m", &format!("feature {i:02}")]);
        let oid = git_text(&repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        feature_commits.push(oid);
    }

    common::run_git(&repo, &["checkout", "-q", "main"]);
    let repo_str = repo.to_string_lossy().into_owned();
    RepoFixture {
        _dir: dir,
        repo,
        repo_str,
        base_oid,
        feature_commits,
    }
}

fn commit_body(repo: &Path, oid: &str) -> String {
    git_text(repo, &["log", "-1", "--format=%B", oid]).unwrap()
}

#[test]
fn replay_argv_emits_x_only_when_cherry_pick_commits_with_origin() {
    let commits = vec!["1111111".to_string(), "2222222".to_string()];
    assert_eq!(
        GitWriter::replay_argv("cherry-pick", &commits, false, true, None).unwrap(),
        vec![
            "git",
            "cherry-pick",
            "--no-edit",
            "-x",
            "1111111",
            "2222222"
        ]
    );
    assert_eq!(
        GitWriter::replay_argv("cherry-pick", &commits, false, false, None).unwrap(),
        vec!["git", "cherry-pick", "--no-edit", "1111111", "2222222"]
    );
    assert_eq!(
        GitWriter::replay_argv("cherry-pick", &commits, true, true, None).unwrap(),
        vec!["git", "cherry-pick", "--no-commit", "1111111", "2222222"]
    );
    assert_eq!(
        GitWriter::replay_argv("revert", &commits, false, true, None).unwrap(),
        vec!["git", "revert", "--no-edit", "1111111", "2222222"]
    );
}

#[test]
fn cherry_pick_rejects_origin_with_no_commit() {
    let fx = setup_feature_branch(1);
    let err = GitWriter::cherry_pick(&fx.repo_str, &fx.feature_commits, true, true, None)
        .expect_err("combining record_origin with no_commit must fail");
    assert!(
        err.message().contains("-x") && err.message().contains("--no-commit"),
        "unexpected error: {}",
        err.message()
    );
}

#[test]
fn cherry_pick_batch_oldest_first_writes_origin_trailers() {
    let fx = setup_feature_branch(3);
    GitWriter::cherry_pick(&fx.repo_str, &fx.feature_commits, false, true, None)
        .expect("oldest-first batch cherry-pick with -x should succeed");

    let replayed: Vec<String> = git_text(
        &fx.repo,
        &["rev-list", "--reverse", &format!("{}..HEAD", fx.base_oid)],
    )
    .unwrap()
    .lines()
    .map(str::to_string)
    .collect();
    assert_eq!(replayed.len(), 3);

    for (i, (replayed_oid, source_oid)) in
        replayed.iter().zip(fx.feature_commits.iter()).enumerate()
    {
        let body = commit_body(&fx.repo, replayed_oid);
        let expected = format!("(cherry picked from commit {source_oid})");
        assert!(
            body.contains(&expected),
            "replayed commit {i} missing {expected:?}; got {body:?}"
        );
        assert!(fx.repo.join(format!("f{i:02}.txt")).exists());
    }
}
