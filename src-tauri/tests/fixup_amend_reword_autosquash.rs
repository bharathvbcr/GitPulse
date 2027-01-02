// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! End-to-end integration tests for `--fixup=amend:<oid>`,
//! `--fixup=reword:<oid>`, and `RebaseActionKind::FixupAmend` (`fixup -C`).

use std::path::{Path, PathBuf};
use std::process::Command;
use waylode_lib::engine::git_writer::{
    CommitOptions, FixupMode, GitWriter, RebaseActionKind, RebaseOutcomeStatus, RebaseStep,
    SecretPolicy,
};
use waylode_lib::procguard::LockedSpawn;

fn trust_repo(repo: &Path) {
    let path = repo.to_str().expect("repo path is UTF-8");
    let preview = waylode_lib::repository_trust::inspect(path).expect("inspect repo");
    waylode_lib::repository_trust::grant(path, &preview.identity, cfg!(unix))
        .expect("approve repo");
}

fn git(dir: &Path, args: &[&str]) -> String {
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
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn init_trusted_repo() -> (tempfile::TempDir, PathBuf) {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let tmp = tempfile::Builder::new()
        .prefix("fixup-modes-")
        .tempdir()
        .expect("tempdir");
    let root = tmp.path().join("repo");
    std::fs::create_dir_all(&root).expect("mkdir repo");
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["config", "user.name", "Fixup Tester"]);
    git(&root, &["config", "user.email", "fixup@example.com"]);
    git(&root, &["config", "commit.gpgsign", "false"]);
    trust_repo(&root);
    (tmp, root)
}

fn write_commit(repo: &Path, file: &str, content: &str, msg: &str) -> String {
    std::fs::write(repo.join(file), content).expect("write file");
    git(repo, &["add", file]);
    git(repo, &["commit", "-q", "-m", msg]);
    git(repo, &["rev-parse", "HEAD"]).trim().to_string()
}

#[test]
fn commit_argv_and_fixup_mode_validation() {
    assert_eq!(FixupMode::parse(None).unwrap(), FixupMode::Standard);
    assert_eq!(FixupMode::parse(Some("amend")).unwrap(), FixupMode::Amend);
    assert_eq!(FixupMode::parse(Some("reword")).unwrap(), FixupMode::Reword);
    assert!(FixupMode::parse(Some("bogus")).is_err());

    let amend_argv = GitWriter::commit_argv(
        "feat: updated subject",
        false,
        false,
        Some("deadbeef"),
        FixupMode::Amend,
        None,
        CommitOptions::default(),
    )
    .unwrap();
    assert_eq!(
        amend_argv,
        vec![
            "git",
            "commit",
            "--fixup=amend:deadbeef",
            "--cleanup=whitespace"
        ]
    );

    let reword_argv = GitWriter::commit_argv(
        "feat: reworded subject",
        false,
        true,
        Some("deadbeef"),
        FixupMode::Reword,
        None,
        CommitOptions::default(),
    )
    .unwrap();
    assert_eq!(
        reword_argv,
        vec![
            "git",
            "commit",
            "--fixup=reword:deadbeef",
            "--allow-empty",
            "--cleanup=whitespace",
            "--no-verify"
        ]
    );

    // Reject empty message, missing target, and colon in target
    assert!(GitWriter::commit_argv(
        "   ",
        false,
        false,
        Some("deadbeef"),
        FixupMode::Amend,
        None,
        CommitOptions::default(),
    )
    .is_err());
    assert!(GitWriter::commit_argv(
        "",
        false,
        false,
        Some("deadbeef"),
        FixupMode::Reword,
        None,
        CommitOptions::default(),
    )
    .is_err());
    assert!(GitWriter::commit_argv(
        "feat: orphan",
        false,
        false,
        None,
        FixupMode::Amend,
        None,
        CommitOptions::default(),
    )
    .is_err());
    assert!(GitWriter::commit_argv(
        "feat: colon target",
        false,
        false,
        Some("amend:deadbeef"),
        FixupMode::Standard,
        None,
        CommitOptions::default(),
    )
    .is_err());
}

#[test]
fn cmd_commit_creates_fixup_amend_and_empty_fixup_reword_commits() {
    let (_tmp, repo) = init_trusted_repo();
    let repo_str = repo.to_str().unwrap().to_string();
    let target = write_commit(&repo, "feature.txt", "v1\n", "feat: original subject");

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(async {
        // Empty-index --fixup=reword:<oid> succeeds via cmd_commit
        waylode_lib::commands::cmd_commit(
            repo_str.clone(),
            "feat: reworded via ipc\n\nBody details".to_string(),
            false,
            None,
            None,
            None,
            Some(target.clone()),
            Some("reword".to_string()),
            None,
            None,
            None,
        )
        .await
        .expect("cmd_commit fixup=reword should succeed with zero staged files");
        let reword_msg = git(&repo, &["log", "-1", "--format=%B"]);
        assert_eq!(
            reword_msg.trim(),
            "amend! feat: original subject\n\nfeat: reworded via ipc\n\nBody details"
        );

        // Staged --fixup=amend:<oid> succeeds via cmd_commit with signoff
        std::fs::write(repo.join("feature.txt"), "v2\n").unwrap();
        git(&repo, &["add", "feature.txt"]);
        waylode_lib::commands::cmd_commit(
            repo_str.clone(),
            "feat: amended via ipc\n\nWith staged diff".to_string(),
            false,
            None,
            None,
            None,
            Some(target.clone()),
            Some("amend".to_string()),
            None,
            Some(true),
            None,
        )
        .await
        .expect("cmd_commit fixup=amend should succeed with staged files");
        let amend_msg = git(&repo, &["log", "-1", "--format=%B"]);
        assert!(amend_msg.starts_with(
            "amend! feat: original subject\n\nfeat: amended via ipc\n\nWith staged diff"
        ));
        assert!(amend_msg.contains("Signed-off-by: Fixup Tester <fixup@example.com>"));
    });
}

#[test]
fn rebase_fixup_amend_folds_diff_replaces_message_and_handles_bodyless_fallback() {
    let (_tmp, repo) = init_trusted_repo();
    let repo_str = repo.to_str().unwrap();
    let base = write_commit(&repo, "base.txt", "base\n", "base commit");
    let target = write_commit(&repo, "feature.txt", "v1\n", "feat: original subject");

    // 1. Create a fixup=amend! commit with staged diff + replacement message
    std::fs::write(repo.join("feature.txt"), "v2\n").unwrap();
    git(&repo, &["add", "feature.txt"]);
    GitWriter::commit_with_options(
        repo_str,
        "feat: updated subject\n\nUpdated body",
        false,
        SecretPolicy::Enforce,
        false,
        None,
        Some(&target),
        FixupMode::Amend,
        None,
        CommitOptions::default(),
    )
    .unwrap();
    let amend_oid = git(&repo, &["rev-parse", "HEAD"]).trim().to_string();

    // 2. Create an empty fixup=reword! commit on top
    GitWriter::commit_with_options(
        repo_str,
        "feat: final reworded subject\n\nFinal body",
        false,
        SecretPolicy::Enforce,
        false,
        None,
        Some(&target),
        FixupMode::Reword,
        None,
        CommitOptions::default(),
    )
    .unwrap();
    let reword_oid = git(&repo, &["rev-parse", "HEAD"]).trim().to_string();

    // 3. Create a bodyless amend! commit (edge case)
    let bodyless_oid = write_commit(
        &repo,
        "extra.txt",
        "extra\n",
        "amend! feat: original subject",
    );

    let outcome = GitWriter::execute_rebase_sequence(
        repo_str,
        &base,
        &[
            RebaseStep {
                commit_id: target,
                action: RebaseActionKind::Pick,
            },
            RebaseStep {
                commit_id: amend_oid,
                action: RebaseActionKind::FixupAmend,
            },
            RebaseStep {
                commit_id: reword_oid,
                action: RebaseActionKind::FixupAmend,
            },
            RebaseStep {
                commit_id: bodyless_oid,
                action: RebaseActionKind::FixupAmend,
            },
        ],
    )
    .expect("rebase with FixupAmend steps should succeed");
    assert_eq!(outcome.status, RebaseOutcomeStatus::Completed);

    let count = git(&repo, &["rev-list", "--count", &format!("{base}..HEAD")])
        .trim()
        .to_string();
    assert_eq!(count, "1");
    let final_msg = git(&repo, &["log", "-1", "--format=%B"]);
    assert_eq!(
        final_msg.trim(),
        "feat: final reworded subject\n\nFinal body",
        "bodyless amend! falls back to preserving previous replacement message"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("feature.txt")).unwrap(),
        "v2\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("extra.txt")).unwrap(),
        "extra\n"
    );
}
