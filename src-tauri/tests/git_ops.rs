// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;
use waylode_lib::analyzer::CoverageScanner;
use waylode_lib::diff::PatchBuilder;
use waylode_lib::diff::{DiffLineType, FilePatch, UnifiedDiffHunk, UnifiedDiffLine};
use waylode_lib::engine::git_cli::{resolve_git_dir, sandbox_join, sandbox_write, validate_repo};
use waylode_lib::engine::git_reader::FirstParentChain;
use waylode_lib::engine::git_writer::MergeMode;
use waylode_lib::engine::{GitReader, GitWriter, RebaseActionKind, RebaseStep};
use waylode_lib::github::parse_github_remote_url;
use waylode_lib::graph::{LaneSolver, RefScope};
use waylode_lib::procguard::LockedSpawn;

mod common;
use common::run_git;

#[test]
fn shared_fixture_can_commit_without_global_identity() {
    let dir = tempfile::TempDir::new().unwrap();
    run_git(dir.path(), &["init", "-b", "main"]);
    // Not the hermetic config: that one carries an identity of its own
    // (`GIT_IDENTITY_PIN`), and with it this commit would succeed even if
    // `run_git` stopped persisting the repository's. Written through
    // `write_git_config` so it keeps the maintenance pin.
    let globals = tempfile::TempDir::new().unwrap();
    let empty_global = globals.path().join("gitconfig");
    common::env::write_git_config(&empty_global, "").unwrap();
    std::fs::write(dir.path().join("file"), "content\n").unwrap();
    run_git(dir.path(), &["add", "file"]);
    let output = std::process::Command::new("git")
        .args([
            "-c",
            "user.useConfigOnly=true",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            "fixture identity",
        ])
        .current_dir(dir.path())
        .env("GIT_CONFIG_GLOBAL", &empty_global)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_AUTHOR_NAME")
        .env_remove("GIT_AUTHOR_EMAIL")
        .env_remove("GIT_COMMITTER_NAME")
        .env_remove("GIT_COMMITTER_EMAIL")
        .output_locked()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let author = std::process::Command::new("git")
        .args(["log", "-1", "--format=%an <%ae>"])
        .current_dir(dir.path())
        .env("GIT_CONFIG_GLOBAL", &empty_global)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output_locked()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&author.stdout).trim(),
        "Test User <test@example.com>",
        "the commit took its identity from somewhere other than the repository"
    );
}

struct TestRepo {
    dir: TempDir,
}

impl TestRepo {
    fn init() -> Self {
        Self::init_with(&[])
    }

    fn init_with(extra_init_args: &[&str]) -> Self {
        // These tests are about git operation behaviour, not the production
        // spawn rate. Every test that reaches the gate starts here and the
        // suite shares one process gate, so a parallel run otherwise spends
        // the burst and defers git mid-operation.
        waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
        let dir = TempDir::new().expect("tempdir");
        let mut args = vec!["init", "-b", "main"];
        args.extend_from_slice(extra_init_args);
        run_git(dir.path(), &args);
        run_git(dir.path(), &["config", "user.email", "test@example.com"]);
        run_git(dir.path(), &["config", "user.name", "Test User"]);
        run_git(dir.path(), &["config", "commit.gpgsign", "false"]);
        // Windows installs git with core.autocrlf=true in its system config,
        // so a fixture inherits it and checkout rewrites LF to CRLF — breaking
        // the byte-exact working-tree assertions these stash tests make.
        run_git(dir.path(), &["config", "core.autocrlf", "false"]);
        Self { dir }
    }

    fn path_str(&self) -> String {
        self.dir.path().to_string_lossy().into_owned()
    }

    fn write(&self, rel: &str, content: &str) {
        let dest = self.dir.path().join(rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(dest, content).unwrap();
    }

    fn commit_all(&self, message: &str) {
        run_git(self.dir.path(), &["add", "-A"]);
        run_git(self.dir.path(), &["commit", "-m", message]);
    }
}

#[test]
fn release_unstage_before_first_commit_preserves_working_file() {
    let repo = TestRepo::init();
    repo.write("new.txt", "staged\n");
    GitWriter::stage_file(&repo.path_str(), "new.txt").unwrap();
    repo.write("new.txt", "newer working content\n");
    GitWriter::unstage_file(&repo.path_str(), "new.txt").unwrap();
    let statuses = GitReader::get_status(&repo.path_str()).unwrap();
    assert!(statuses.iter().all(|s| !s.is_staged), "{statuses:?}");
    assert_eq!(
        fs::read_to_string(repo.dir.path().join("new.txt")).unwrap(),
        "newer working content\n"
    );
}

#[test]
fn release_missing_branch_never_discards_a_same_named_file() {
    let repo = TestRepo::init();
    repo.write("topic", "committed\n");
    repo.commit_all("seed");
    repo.write("topic", "precious uncommitted work\n");
    let result = GitWriter::checkout_branch(&repo.path_str(), "topic");
    let content = fs::read_to_string(repo.dir.path().join("topic")).unwrap();
    assert_eq!(
        content, "precious uncommitted work\n",
        "checkout result: {result:?}"
    );
    assert!(result.is_err(), "a filename is not a branch: {result:?}");
}

#[test]
fn release_selected_file_commit_preserves_unrelated_index() {
    let repo = TestRepo::init();
    repo.write("selected.txt", "old selected\n");
    repo.write("unrelated.txt", "old unrelated\n");
    repo.commit_all("seed");
    repo.write("unrelated.txt", "staged unrelated\n");
    GitWriter::stage_file(&repo.path_str(), "unrelated.txt").unwrap();
    repo.write("unrelated.txt", "unstaged unrelated\n");
    repo.write("selected.txt", "new selected\n");
    GitWriter::commit_files(&repo.path_str(), "selected only", &["selected.txt".into()]).unwrap();
    let head = GitReader::head_id(&repo.path_str()).unwrap();
    let changes = GitReader::get_commit_files(&repo.path_str(), &head).unwrap();
    assert_eq!(
        changes.len(),
        1,
        "unrelated staged work entered the commit: {changes:?}"
    );
    let indexed = Command::new("git")
        .args(["show", ":unrelated.txt"])
        .current_dir(repo.dir.path())
        .output_locked()
        .unwrap();
    assert!(indexed.status.success());
    assert_eq!(indexed.stdout, b"staged unrelated\n");
    assert_eq!(
        fs::read_to_string(repo.dir.path().join("unrelated.txt")).unwrap(),
        "unstaged unrelated\n"
    );
}

#[cfg(unix)]
#[test]
fn release_selected_file_commit_treats_wildcards_literally() {
    let repo = TestRepo::init();
    repo.write("*", "selected\n");
    repo.write("unrelated.txt", "leave alone\n");
    GitWriter::commit_files(&repo.path_str(), "literal star", &["*".into()]).unwrap();
    let files = Command::new("git")
        .args(["ls-tree", "--name-only", "HEAD"])
        .current_dir(repo.dir.path())
        .output_locked()
        .unwrap();
    assert!(files.status.success());
    assert_eq!(files.stdout, b"*\n");
}

#[test]
fn release_amend_without_message_retains_the_previous_message() {
    let repo = TestRepo::init();
    repo.write("file", "old\n");
    repo.commit_all("preserve this message");
    repo.write("file", "new\n");
    GitWriter::stage_file(&repo.path_str(), "file").unwrap();
    GitWriter::commit(&repo.path_str(), "", true).unwrap();
    let output = Command::new("git")
        .args(["log", "-1", "--format=%s"])
        .current_dir(repo.dir.path())
        .output_locked()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"preserve this message\n");
}

#[test]
fn release_batch_index_roundtrip_is_bounded_and_preserves_unselected_work() {
    use waylode_lib::engine::git_writer::IndexAction;
    let repo = TestRepo::init();
    let files: Vec<String> = (0..1025)
        .map(|i| format!("changes/file {i} [日本語].txt"))
        .collect();
    for file in &files {
        repo.write(file, "staged content\n");
    }
    repo.write("unselected.txt", "never staged\n");
    let mut judged = Vec::new();
    let (_, count) =
        GitWriter::change_index_with(&repo.path_str(), &files, IndexAction::Stage, |argv| {
            judged.push(argv.iter().map(|s| s.to_string()).collect::<Vec<_>>());
            Ok(())
        })
        .unwrap();
    assert_eq!(count, files.len());
    assert_eq!(
        judged.len(),
        9,
        "1025 files need nine 128-path chunks, not 1025 processes"
    );
    assert!(judged
        .iter()
        .all(|args| args.len() <= 131 && args[0..3] == ["git", "add", "--"]));
    assert!(judged
        .iter()
        .flat_map(|args| &args[3..])
        .all(|p| p.starts_with(":(literal)")));
    let statuses = GitReader::get_status(&repo.path_str()).unwrap();
    assert_eq!(statuses.iter().filter(|s| s.is_staged).count(), files.len());
    assert!(statuses
        .iter()
        .any(|s| s.path == "unselected.txt" && !s.is_staged));
    for file in &files {
        repo.write(file, "newer working content\n");
    }
    let (_, count) =
        GitWriter::change_index_with(&repo.path_str(), &files, IndexAction::Unstage, |_| Ok(()))
            .unwrap();
    assert_eq!(count, files.len());
    assert!(GitReader::get_status(&repo.path_str())
        .unwrap()
        .iter()
        .all(|s| !s.is_staged));
    for file in &files {
        assert_eq!(
            fs::read_to_string(repo.dir.path().join(file)).unwrap(),
            "newer working content\n"
        );
    }
}

#[test]
fn release_batch_checks_every_path_and_policy_before_mutating() {
    use waylode_lib::engine::git_writer::IndexAction;
    let repo = TestRepo::init();
    repo.write("valid", "preserve\n");
    for bad in [
        "".to_string(),
        "../escape".into(),
        "bad\0path".into(),
        "x".repeat(4097),
    ] {
        let mut judged = false;
        assert!(GitWriter::change_index_with(
            &repo.path_str(),
            &["valid".into(), bad],
            IndexAction::Stage,
            |_| {
                judged = true;
                Ok(())
            }
        )
        .is_err());
        assert!(!judged, "invalid requests must not reach policy or Git");
    }
    let too_many = vec!["valid".to_string(); 20_001];
    assert!(
        GitWriter::change_index_with(&repo.path_str(), &too_many, IndexAction::Stage, |_| Ok(()))
            .is_err()
    );
    let files: Vec<String> = (0..129).map(|i| format!("file-{i}")).collect();
    for file in &files {
        repo.write(file, "work\n");
    }
    let mut calls = 0;
    let result = GitWriter::change_index_with(&repo.path_str(), &files, IndexAction::Stage, |_| {
        calls += 1;
        if calls == 2 {
            Err("policy unavailable".to_string().into())
        } else {
            Ok(())
        }
    });
    assert_eq!(result.unwrap_err(), "policy unavailable");
    assert!(GitReader::get_status(&repo.path_str())
        .unwrap()
        .iter()
        .all(|s| !s.is_staged));
}

#[test]
fn release_batch_deduplicates_and_a_git_failure_leaves_the_index_untouched() {
    use waylode_lib::engine::git_writer::IndexAction;
    let repo = TestRepo::init();
    repo.write("valid", "work\n");
    let (_, count) = GitWriter::change_index_with(
        &repo.path_str(),
        &["valid".into(), "valid".into()],
        IndexAction::Stage,
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!(count, 1);
    let mut files: Vec<String> = (0..128).map(|i| format!("file-{i}")).collect();
    for file in &files {
        repo.write(file, "work\n");
    }
    files.push("missing-file".into());
    let error =
        GitWriter::change_index_with(&repo.path_str(), &files, IndexAction::Stage, |_| Ok(()))
            .unwrap_err();
    // One git process applies the whole selection under one lock, so a path
    // git refuses fails the batch and none of the 128 valid ones is staged
    // (the chunked form stopped partway and left 128 of them behind).
    assert!(
        error.contains("Index update failed for the 129 selected paths"),
        "{error}",
        error = error.message()
    );
    assert_eq!(
        GitReader::get_status(&repo.path_str())
            .unwrap()
            .iter()
            .filter(|s| s.is_staged)
            .count(),
        1,
        "only the earlier, successful `valid` is staged"
    );
    let lock = repo.dir.path().join(".git/index.lock");
    fs::write(&lock, "another writer").unwrap();
    let error = GitWriter::change_index_with(
        &repo.path_str(),
        &["valid".into()],
        IndexAction::Unstage,
        |_| Ok(()),
    )
    .unwrap_err();
    assert!(
        error.contains("Index update failed for the 1 selected paths"),
        "{error}",
        error = error.message()
    );
    assert_eq!(fs::read_to_string(lock).unwrap(), "another writer");
}

#[test]
fn release_stash_options_keep_staged_work_and_leave_untracked_files() {
    use waylode_lib::engine::git_writer::StashSaveOptions;
    let repo = TestRepo::init();
    repo.write("staged", "old\n");
    repo.write("unstaged", "old\n");
    repo.commit_all("seed");
    repo.write("staged", "ready\n");
    GitWriter::stage_file(&repo.path_str(), "staged").unwrap();
    repo.write("unstaged", "set aside\n");
    repo.write("untracked", "leave here\n");
    let options = StashSaveOptions {
        include_untracked: false,
        keep_index: true,
        staged_only: false,
        paths: Vec::new(),
    };
    assert_eq!(
        options.argv(Some("--literal-message")),
        [
            "git",
            "stash",
            "push",
            "--keep-index",
            "-m",
            "--literal-message"
        ]
    );
    GitWriter::stash_save_with(&repo.path_str(), Some("ready work"), options).unwrap();
    assert_eq!(
        fs::read_to_string(repo.dir.path().join("staged")).unwrap(),
        "ready\n"
    );
    assert_eq!(
        fs::read_to_string(repo.dir.path().join("unstaged")).unwrap(),
        "old\n"
    );
    assert_eq!(
        fs::read_to_string(repo.dir.path().join("untracked")).unwrap(),
        "leave here\n"
    );
    assert!(GitReader::get_status(&repo.path_str())
        .unwrap()
        .iter()
        .any(|s| s.path == "staged" && s.is_staged));
}

#[test]
fn staged_only_stash_sets_aside_only_staged_changes_and_rejects_conflicting_flags() {
    use waylode_lib::engine::git_writer::StashSaveOptions;
    let repo = TestRepo::init();
    repo.write("staged.txt", "base\n");
    repo.write("unstaged.txt", "base\n");
    repo.commit_all("seed");

    repo.write("staged.txt", "staged change\n");
    GitWriter::stage_file(&repo.path_str(), "staged.txt").unwrap();
    repo.write("unstaged.txt", "unstaged edit\n");
    repo.write("untracked.txt", "brand new\n");

    let with_untracked = StashSaveOptions {
        include_untracked: true,
        keep_index: false,
        staged_only: true,
        paths: Vec::new(),
    };
    let err = GitWriter::stash_save_with(&repo.path_str(), Some("bad"), with_untracked)
        .expect_err("staged_only + include_untracked must be rejected");
    assert!(err.message().to_lowercase().contains("staged"));

    let with_keep_index = StashSaveOptions {
        include_untracked: false,
        keep_index: true,
        staged_only: true,
        paths: Vec::new(),
    };
    let err = GitWriter::stash_save_with(&repo.path_str(), Some("bad"), with_keep_index)
        .expect_err("staged_only + keep_index must be rejected");
    assert!(err.message().to_lowercase().contains("staged"));

    let staged_opts = StashSaveOptions {
        include_untracked: false,
        keep_index: false,
        staged_only: true,
        paths: Vec::new(),
    };
    assert_eq!(
        staged_opts.argv(Some("only staged")),
        ["git", "stash", "push", "--staged", "-m", "only staged"]
    );
    GitWriter::stash_save_with(&repo.path_str(), Some("only staged"), staged_opts)
        .expect("staged-only stash push should succeed");

    assert_eq!(
        fs::read_to_string(repo.dir.path().join("staged.txt")).unwrap(),
        "base\n"
    );
    assert_eq!(
        fs::read_to_string(repo.dir.path().join("unstaged.txt")).unwrap(),
        "unstaged edit\n"
    );
    assert_eq!(
        fs::read_to_string(repo.dir.path().join("untracked.txt")).unwrap(),
        "brand new\n"
    );
    assert!(!GitReader::get_status(&repo.path_str())
        .unwrap()
        .iter()
        .any(|s| s.is_staged));
    let listed = waylode_lib::engine::stash::list(&repo.path_str()).unwrap();
    assert_eq!(listed.entries.len(), 1);
    assert!(listed.entries[0].subject.contains("only staged"));
}

#[test]
fn stash_clear_with_removes_all_entries_and_refuses_stale_or_empty_stack() {
    use waylode_lib::engine::stash::{clear_with, list};

    let repo = TestRepo::init();
    repo.write("a.txt", "base\n");
    repo.commit_all("seed");

    // Empty stack is refused with StaleStash before judge runs.
    let mut judge_called = false;
    let err = clear_with(
        &repo.path_str(),
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        |_| {
            judge_called = true;
            Ok(())
        },
    )
    .expect_err("empty stack must be refused");
    assert!(!judge_called);
    assert!(err.contains("already empty"), "unexpected error: {err:?}");
    assert!(
        err.contains("Refresh the stash list"),
        "unexpected error: {err:?}"
    );

    // Push two stashes, capture top oid, then push a third to make it stale.
    repo.write("a.txt", "one\n");
    GitWriter::stash_save(&repo.path_str(), Some("first")).unwrap();
    repo.write("a.txt", "two\n");
    GitWriter::stash_save(&repo.path_str(), Some("second")).unwrap();
    let stale_top = list(&repo.path_str()).unwrap().entries[0].oid.clone();

    repo.write("a.txt", "three\n");
    GitWriter::stash_save(&repo.path_str(), Some("third")).unwrap();
    let current = list(&repo.path_str()).unwrap();
    assert_eq!(current.entries.len(), 3);

    // Stale top oid is refused with StaleStash without calling judge or clearing.
    let err = clear_with(&repo.path_str(), &stale_top, |_| {
        judge_called = true;
        Ok(())
    })
    .expect_err("stale top oid must be refused");
    assert!(!judge_called);
    assert!(
        err.contains("changed since it was listed"),
        "unexpected error: {err:?}"
    );
    assert!(
        err.contains("Refresh the stash list"),
        "unexpected error: {err:?}"
    );
    assert_eq!(list(&repo.path_str()).unwrap().entries.len(), 3);

    // Matching top oid judges exact argv and clears all entries.
    let mut judged: Vec<String> = Vec::new();
    let (verdict, _) = clear_with(&repo.path_str(), &current.entries[0].oid, |argv| {
        judged = argv.iter().map(|s| (*s).to_string()).collect();
        Ok("allowed")
    })
    .expect("matching top oid should clear all stashes");
    assert_eq!(verdict, "allowed");
    assert_eq!(judged, vec!["git", "stash", "clear"]);
    assert!(list(&repo.path_str()).unwrap().entries.is_empty());
}

#[test]
fn release_concurrent_clones_never_remove_another_clones_repository() {
    let source = TestRepo::init();
    for i in 0..256 {
        source.write(&format!("file-{i}.txt"), &"data\n".repeat(2048));
    }
    source.commit_all("source");
    let expected = GitReader::head_id(&source.path_str()).unwrap();
    let parent = TempDir::new().unwrap();
    for round in 0..3 {
        let target = parent.path().join(format!("clone-{round}"));
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let mut workers = Vec::new();
        for _ in 0..8 {
            let barrier = barrier.clone();
            let url = source.path_str();
            let dest = target.to_string_lossy().into_owned();
            workers.push(std::thread::spawn(move || {
                barrier.wait();
                GitWriter::clone_repo(&url, &dest)
            }));
        }
        let outcomes: Vec<_> = workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect();
        assert!(
            outcomes.iter().any(Result::is_ok),
            "no clone completed: {outcomes:?}"
        );
        common::trust_repo(&target);
        assert_eq!(
            GitReader::head_id(target.to_str().unwrap()).unwrap_or_else(|e| panic!(
                "a failed contender damaged the destination: {e}; {outcomes:?}",
                e = e.message()
            )),
            expected
        );
        for path in outcomes.iter().filter_map(|outcome| outcome.as_ref().ok()) {
            assert_eq!(
                GitReader::head_id(path).unwrap(),
                expected,
                "every reported successful clone must survive the other callers"
            );
        }
    }
}

/// Regression (NUL-safe record framing): a commit subject containing a raw
/// 0x01 byte used to be able to split the `log` stream into bogus records
/// when 0x01 was the record terminator. Framing now terminates records with
/// %x00 (subjects may legally contain any byte except NUL), so a hostile
/// subject must never desync the commits that follow it.
#[test]
fn history_survives_0x01_byte_inside_commit_subject() {
    let repo = TestRepo::init();
    repo.write("src/lib.rs", "fn first() {}\n");
    repo.commit_all("feat: clean first");

    // Commit whose subject embeds the field separator byte. argv may carry
    // any byte except NUL, and git accepts it verbatim.
    let hostile = "feat: \u{1} embedded separator \u{1} end";
    let output = Command::new("git")
        .args(["commit", "--allow-empty", "-m", hostile])
        .current_dir(repo.dir.path())
        .env("GIT_AUTHOR_NAME", "Test User")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test User")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output_locked()
        .expect("spawn hostile commit");
    assert!(
        output.status.success(),
        "git must accept a 0x01-bearing subject: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    // A clean commit AFTER the hostile subject is the actual regression:
    // \x01 record framing used to swallow everything that followed.
    repo.write("src/lib.rs", "fn after() {}\n");
    repo.commit_all("feat: clean after");

    let path = repo.path_str();
    let history = GitReader::read_commit_history(&path, 10, None).expect("history");
    assert_eq!(
        history.len(),
        3,
        "a 0x01 inside one subject must not fabricate or swallow records: {history:?}"
    );
    assert_eq!(history[0].summary, "feat: clean after");
    assert_eq!(history[1].summary, hostile);
    assert!(history[1].id.len() == 40 || history[1].id.len() == 64);
    assert_eq!(history[2].summary, "feat: clean first");
    assert_ne!(history[0].id, history[1].id);
    assert_ne!(history[1].id, history[2].id);
}

/// Regression (\x01-safe field framing, live-git half): a 0x01 byte inside an
/// AUTHOR NAME used to shift every later positional field — the email came
/// back as a fragment of the name. The record's risky fields are parsed from
/// the right now, so the timestamp and email must survive intact.
#[test]
fn history_survives_0x01_byte_inside_author_name() {
    let repo = TestRepo::init();
    repo.write("src/lib.rs", "fn first() {}\n");
    repo.commit_all("feat: clean seed");

    let output = Command::new("git")
        .args(["commit", "--allow-empty", "-m", "feat: hostile author"])
        .current_dir(repo.dir.path())
        .env("GIT_AUTHOR_NAME", "Ev\u{1}il Name")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test User")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output_locked()
        .expect("spawn hostile-author commit");
    assert!(
        output.status.success(),
        "git must accept a 0x01-bearing author name: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let path = repo.path_str();
    let history = GitReader::read_commit_history(&path, 10, None).expect("history");
    assert_eq!(history.len(), 2, "{history:?}");
    // Newest row is the hostile-author commit.
    let hostile = &history[0];
    // A 0x01 inside the author name may leave that name's leading fragment
    // glued to the summary text (bounded degradation, documented); the
    // structurally protected fields must still come back exact.
    assert!(
        hostile.summary.starts_with("feat: hostile author"),
        "summary must keep the subject text: {:?}",
        hostile.summary
    );
    assert!(
        hostile.timestamp > 0,
        "timestamp must be structurally immune to author-name corruption"
    );
    assert_eq!(
        hostile.author_email, "test@example.com",
        "email is the record's final field and must not shift"
    );
}

/// Regression (revision parity for path filtering): the path-limited walk must
/// cover the same revisions the unfiltered graph walk does — `--all` by
/// default, the user's revision when one is given. A HEAD-only path walk drops
/// every other-branch commit touching the path and whole lanes vanish.
#[test]
fn path_walk_honors_all_and_selected_revision() {
    let repo = TestRepo::init();
    repo.write("shared.txt", "base\n");
    repo.commit_all("feat: base shared");
    let base_commit = GitReader::read_commit_history(&repo.path_str(), 1, None)
        .expect("base tip")
        .remove(0);

    run_git(repo.dir.path(), &["checkout", "-q", "-b", "feature"]);
    repo.write("shared.txt", "base\nfeature edit\n");
    repo.commit_all("feat: feature edits shared");
    let feature_edit = GitReader::read_commit_history(&repo.path_str(), 1, None)
        .expect("feature tip")
        .remove(0);
    // Back on main: the feature commit is invisible to HEAD.
    run_git(repo.dir.path(), &["checkout", "-q", "main"]);

    let path = repo.path_str();

    // Default semantics must match the graph walk (`--all`): branch commits
    // touching the path stay in the allow-set.
    let all = GitReader::read_commit_history_paged(
        &path,
        0,
        10,
        None,
        Some("shared.txt"),
        RefScope::Named,
    )
    .expect("--all walk");
    let all_ids: Vec<&str> = all.iter().map(|c| c.id.as_str()).collect();
    assert!(
        all_ids.contains(&feature_edit.id.as_str()),
        "--all walk must include other-branch commits touching the path: {all_ids:?}"
    );
    assert!(all_ids.contains(&base_commit.id.as_str()));

    // An explicit revision keeps HEAD-only semantics available.
    let head_only = GitReader::read_commit_history_paged(
        &path,
        0,
        10,
        Some("HEAD"),
        Some("shared.txt"),
        RefScope::Named,
    )
    .expect("HEAD walk");
    let head_ids: Vec<&str> = head_only.iter().map(|c| c.id.as_str()).collect();
    assert!(
        !head_ids.contains(&feature_edit.id.as_str()),
        "explicit HEAD must stay a HEAD-only walk: {head_ids:?}"
    );
    assert!(head_ids.contains(&base_commit.id.as_str()));
}

/// Regression (path-filtered graphs rendered as disconnected stubs): the graph
/// walked ALL history and then retained only the commits that touched the
/// path, so every survivor kept naming parents that had just been filtered
/// out — the lane solver marked those edges dangling and a path-filtered
/// history drew as a list of stubs. A path-limited `git log --parents`
/// rewrites each survivor's parents to its nearest surviving ancestors, so the
/// rows stay connected.
#[test]
fn path_walk_rewrites_parents_to_the_nearest_surviving_ancestor() {
    let repo = TestRepo::init();
    let tip = || {
        GitReader::read_commit_history(&repo.path_str(), 1, None)
            .expect("tip")
            .remove(0)
            .id
    };
    repo.write("f.txt", "a\n");
    repo.commit_all("feat: A touches f");
    let a_id = tip();
    // B sits BETWEEN the two f.txt commits and never touches f.txt: it is the
    // parent history simplification has to rewrite away.
    repo.write("other.txt", "b\n");
    repo.commit_all("chore: B touches other only");
    let b_id = tip();
    repo.write("f.txt", "a\nc\n");
    repo.commit_all("feat: C touches f");
    let c_id = tip();

    let path = repo.path_str();
    let rows =
        GitReader::read_commit_history_paged(&path, 0, 50, None, Some("f.txt"), RefScope::Named)
            .expect("path walk");
    let ids: Vec<&str> = rows.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![c_id.as_str(), a_id.as_str()],
        "path walk returns exactly [C, A], newest first"
    );
    assert!(!ids.contains(&b_id.as_str()), "B never touched f.txt");
    assert_eq!(
        rows[0].parent_ids,
        vec![a_id.clone()],
        "C's parent must be REWRITTEN from B (dropped) to A: {:?}",
        rows[0].parent_ids
    );

    let solved = LaneSolver::new(12).solve(rows.to_vec());
    assert_eq!(solved.len(), 2);
    assert_eq!(
        solved[0].connections.len(),
        1,
        "C draws exactly one edge: {:?}",
        solved[0].connections
    );
    assert!(
        !solved[0].connections[0].is_dangling,
        "C -> A must be a live edge, not a stub: {:?}",
        solved[0].connections
    );
    assert_eq!(
        solved[0].connections[0].to_row_offset, 1,
        "the live edge lands on A's row"
    );
}

/// Regression (same root cause, across a merge): history simplification drops
/// a merge that is TREESAME to one parent for the filtered path, so the commit
/// below it must be re-linked to the nearest ancestor that DID touch the path.
/// Retaining rows from a full walk left it pointing at the dropped merge.
#[test]
fn path_walk_relinks_across_a_simplified_merge() {
    let repo = TestRepo::init();
    repo.write("f.txt", "a\n");
    repo.commit_all("feat: A touches f");
    run_git(repo.dir.path(), &["checkout", "-q", "-b", "feature"]);
    repo.write("f.txt", "a\nfeature\n");
    repo.commit_all("feat: F touches f");
    run_git(repo.dir.path(), &["checkout", "-q", "main"]);
    repo.write("other.txt", "m\n");
    repo.commit_all("chore: M touches other only");
    // The merge takes feature's f.txt verbatim, so it is TREESAME to that
    // parent for this path and git simplifies it away.
    run_git(
        repo.dir.path(),
        &["merge", "-q", "--no-ff", "-m", "merge: feature", "feature"],
    );
    repo.write("f.txt", "a\nfeature\ntail\n");
    repo.commit_all("feat: C touches f");

    let path = repo.path_str();
    let rows =
        GitReader::read_commit_history_paged(&path, 0, 50, None, Some("f.txt"), RefScope::Named)
            .expect("path walk");
    let summaries: Vec<&str> = rows.iter().map(|c| c.summary.as_str()).collect();
    assert_eq!(
        summaries,
        vec![
            "feat: C touches f",
            "feat: F touches f",
            "feat: A touches f"
        ],
        "the merge and the other-file commit are simplified out"
    );

    // The window holds the whole simplified history, so no rewritten parent may
    // name a commit outside the returned set.
    let ids: HashSet<&str> = rows.iter().map(|c| c.id.as_str()).collect();
    for commit in &rows {
        for parent in &commit.parent_ids {
            assert!(
                ids.contains(parent.as_str()),
                "{} names parent {} outside the returned set: {summaries:?}",
                commit.summary,
                parent
            );
        }
    }

    let solved = LaneSolver::new(12).solve(rows.to_vec());
    for row in &solved {
        if row.parent_ids.is_empty() {
            continue;
        }
        assert!(
            row.connections.iter().any(|c| !c.is_dangling),
            "{} must keep at least one live edge: {:?}",
            row.summary,
            row.connections
        );
    }
}

#[test]
fn test_open_repo_history_status_and_details() {
    let repo = TestRepo::init();
    repo.write("src/lib.rs", "fn first() {}\n");
    repo.commit_all("feat: initial library");
    repo.write("src/lib.rs", "fn first() {}\nfn second() {}\n");
    repo.commit_all("feat: add second function");

    let path = repo.path_str();
    let history = GitReader::read_commit_history(&path, 50, None).expect("history");
    assert_eq!(history.len(), 2);
    assert!(history[0].summary.contains("second"));
    assert_eq!(history[0].author_name, "Test User");

    let branches = GitReader::list_branches(&path).expect("branches");
    assert!(branches
        .iter()
        .any(|b| b.is_current && (b.name == "main" || b.name == "master")));

    let files = GitReader::get_commit_files(&path, &history[0].id).expect("files");
    assert!(files.iter().any(|f| f.path.contains("lib.rs")));
    assert!(files.iter().any(|f| f.additions > 0));

    let details = GitReader::get_commit_details(&path, &history[0].id).expect("details");
    assert_eq!(details.summary, history[0].summary);
    let verdict =
        waylode_lib::engine::commit_signature::verify_commit_signature(&path, &history[0].id)
            .expect("verify an unsigned commit");
    assert_eq!(
        verdict.signature,
        waylode_lib::engine::CommitSignature::None
    );
    assert_eq!(verdict.status, waylode_lib::engine::SignatureStatus::None);

    let stats = GitReader::get_repo_language_stats(&path)
        .expect("stats")
        .stats;
    let rust = stats
        .iter()
        .find(|s| s.language == "Rust")
        .expect("rust language");
    assert_eq!(rust.category, "programming");
    assert!(rust.file_count >= 1);

    let reflog = GitReader::get_reflog(&path, 20).expect("reflog");
    assert!(!reflog.is_empty());
}

#[test]
fn test_stage_commit_and_selective_patch() {
    let repo = TestRepo::init();
    repo.write("app.txt", "alpha\n");
    repo.commit_all("chore: seed");
    repo.write("app.txt", "alpha\nbeta\ngamma\n");

    let path = repo.path_str();
    GitWriter::stage_file(&path, "app.txt").expect("stage");
    let status = GitReader::get_status(&path).expect("status");
    assert!(status.iter().any(|s| s.path == "app.txt" && s.is_staged));

    GitWriter::unstage_file(&path, "app.txt").expect("unstage");
    GitWriter::stage_file(&path, "app.txt").expect("stage again");
    GitWriter::commit(&path, "feat: append lines", false).expect("commit");

    let history = GitReader::read_commit_history(&path, 10, None).unwrap();
    assert!(history[0].summary.starts_with("feat:"));
}

#[test]
fn test_patch_builder_applies_selected_line() {
    let repo = TestRepo::init();
    repo.write("src/main.rs", "fn main() {\n}\n");
    repo.commit_all("chore: start");
    repo.write(
        "src/main.rs",
        "fn main() {\n    println!(\"First\");\n    println!(\"Second\");\n}\n",
    );

    let file_patch = FilePatch {
        old_path: "src/main.rs".into(),
        new_path: "src/main.rs".into(),
        hunks: vec![UnifiedDiffHunk {
            old_start: 1,
            old_lines: 2,
            new_start: 1,
            new_lines: 4,
            header: String::new(),
            lines: vec![
                UnifiedDiffLine {
                    line_type: DiffLineType::Context,
                    old_line_no: Some(1),
                    new_line_no: Some(1),
                    content: "fn main() {".into(),
                    is_selected: false,
                    no_newline: false,
                },
                UnifiedDiffLine {
                    line_type: DiffLineType::Addition,
                    old_line_no: None,
                    new_line_no: Some(2),
                    content: "    println!(\"First\");".into(),
                    is_selected: true,
                    no_newline: false,
                },
                UnifiedDiffLine {
                    line_type: DiffLineType::Addition,
                    old_line_no: None,
                    new_line_no: Some(3),
                    content: "    println!(\"Second\");".into(),
                    is_selected: false,
                    no_newline: false,
                },
                UnifiedDiffLine {
                    line_type: DiffLineType::Context,
                    old_line_no: Some(2),
                    new_line_no: Some(4),
                    content: "}".into(),
                    is_selected: false,
                    no_newline: false,
                },
            ],
        }],
    };

    let patch = PatchBuilder::build_selective_patch(&file_patch, true);
    GitWriter::apply_patch_to_index(&repo.path_str(), &patch).expect("apply patch");
    GitWriter::commit(&repo.path_str(), "feat: stage first println only", false).expect("commit");

    let head = GitReader::read_commit_history(&repo.path_str(), 1, None).unwrap();
    let blob =
        GitReader::get_file_blob(&repo.path_str(), "src/main.rs", Some(&head[0].id)).unwrap();
    let text = blob.text.unwrap();
    assert!(text.contains("First"));
    assert!(!text.contains("Second"));
}

#[test]
fn test_sandbox_rejects_path_escape() {
    let repo = TestRepo::init();
    repo.write("ok.txt", "ok\n");
    repo.commit_all("chore: ok");
    let path = repo.path_str();
    let repo_path = PathBuf::from(&path);
    assert!(sandbox_join(&repo_path, "../secret").is_err());
    assert!(sandbox_write(&path, "../outside.txt", "nope").is_err());
    sandbox_write(&path, "ok.txt", "updated\n").expect("write inside repo");
    validate_repo(&path).expect("valid repo");
}

#[test]
fn test_branch_create_checkout_and_stack() {
    let repo = TestRepo::init();
    repo.write("a.txt", "root\n");
    repo.commit_all("chore: root");
    let path = repo.path_str();

    GitWriter::create_branch(&path, "feat-auth", None).expect("create");
    GitWriter::checkout_branch(&path, "feat-auth").expect("checkout");
    repo.write("a.txt", "auth\n");
    repo.commit_all("feat: auth");

    GitWriter::create_branch(&path, "feat-oauth", None).expect("create oauth");
    GitWriter::checkout_branch(&path, "feat-oauth").expect("checkout oauth");
    repo.write("a.txt", "oauth\n");
    repo.commit_all("feat: oauth");

    let branches = GitReader::list_branches(&path).unwrap();
    assert!(branches
        .iter()
        .any(|b| b.name == "feat-oauth" && b.is_current));
}

#[test]
fn test_branch_line_changes_rename_and_revision_history() {
    let repo = TestRepo::init();
    repo.write("app.txt", "one\n");
    repo.commit_all("chore: root");
    let path = repo.path_str();

    GitWriter::create_branch(&path, "feat/lines", None).expect("create");
    GitWriter::checkout_branch(&path, "feat/lines").expect("checkout");
    repo.write("app.txt", "one\ntwo\nthree\n");
    repo.commit_all("feat: add lines");

    GitWriter::checkout_branch(&path, "main").expect("back to main");
    repo.write("main-only.txt", "only on main\n");
    repo.commit_all("chore: main only");

    let branches = GitReader::list_branches(&path).expect("branches");
    let main = branches.iter().find(|b| b.name == "main").expect("main");
    assert!(main.is_default);

    // Churn left the listing's critical path by design: line counts are zero
    // on BranchInfo and arrive through branch_stats instead.
    let feature = branches
        .iter()
        .find(|b| b.name == "feat/lines")
        .expect("feature");
    assert_eq!(
        (feature.additions, feature.deletions, feature.files_changed),
        (0, 0, 0),
        "list_branches must not block on churn subprocesses"
    );
    assert!(feature.commits_ahead_of_base >= 1);
    assert_eq!(feature.compared_to.as_deref(), Some("main"));

    let stats = GitReader::branch_stats(&path).expect("branch stats");
    assert_eq!(stats.compared_to, "main");
    let feature_stats = stats
        .updates
        .iter()
        .find(|u| u.name == "feat/lines")
        .expect("feat/lines stats");
    assert!(
        feature_stats.additions >= 2,
        "expected committed line additions on feat/lines, got {}",
        feature_stats.additions
    );
    assert!(feature_stats.commits_ahead_of_base >= 1);

    GitWriter::rename_branch(&path, "feat/lines", "feat/renamed").expect("rename");
    let renamed = GitReader::list_branches(&path).expect("after rename");
    assert!(renamed.iter().any(|b| b.name == "feat/renamed"));
    assert!(!renamed.iter().any(|b| b.name == "feat/lines"));

    let feature_history =
        GitReader::read_commit_history(&path, 20, Some("feat/renamed")).expect("feature history");
    assert!(
        feature_history
            .iter()
            .all(|c| !c.summary.contains("main only")),
        "branch-filtered history must not include commits unique to main"
    );
    let all_history = GitReader::read_commit_history(&path, 20, None).expect("all history");
    assert!(all_history.iter().any(|c| c.summary.contains("main only")));

    let range = GitReader::get_range_diff(&path, "main", "feat/renamed")
        .expect("range diff")
        .text;
    assert!(range.contains("two") || range.contains("three") || range.contains("app.txt"));
}

#[test]
fn test_github_url_parser_integration_shape() {
    let parsed = parse_github_remote_url("https://github.com/acme/gitpulse.git").unwrap();
    assert_eq!(parsed.slug(), "acme/gitpulse");
}

#[test]
fn test_discover_github_origin_remote() {
    let repo = TestRepo::init();
    repo.write("README.md", "pulse\n");
    repo.commit_all("chore: readme");
    run_git(
        repo.dir.path(),
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/acme/gitpulse.git",
        ],
    );
    let discovered = waylode_lib::github::discover_github_remote(&repo.path_str())
        .expect("discover")
        .expect("remote");
    assert_eq!(discovered.slug(), "acme/gitpulse");
}

#[test]
fn test_clone_into_parent_directory() {
    let src = TestRepo::init();
    src.write("hello.txt", "cloned\n");
    src.commit_all("chore: seed clone");
    let parent = TempDir::new().expect("parent");
    let cloned =
        GitWriter::clone_repo(&src.path_str(), parent.path().to_str().unwrap()).expect("clone");
    assert!(Path::new(&cloned).join(".git").exists());
    common::trust_repo(Path::new(&cloned));
    let history = GitReader::read_commit_history(&cloned, 10, None).expect("history");
    assert_eq!(history.len(), 1);
}

#[test]
fn test_merge_conflict_parse_and_resolve() {
    let repo = TestRepo::init();
    repo.write("app.txt", "base\n");
    repo.commit_all("chore: base");
    let path = repo.path_str();

    GitWriter::create_branch(&path, "theirs", None).unwrap();
    GitWriter::checkout_branch(&path, "theirs").unwrap();
    repo.write("app.txt", "theirs change\n");
    repo.commit_all("feat: theirs");

    GitWriter::checkout_branch(&path, "main").unwrap();
    repo.write("app.txt", "ours change\n");
    repo.commit_all("feat: ours");

    let merge = GitWriter::merge_branch(&path, "theirs", MergeMode::Default, &mut |_| Ok(()));
    assert!(
        merge.is_err()
            || GitReader::get_status(&path)
                .unwrap()
                .iter()
                .any(|s| s.is_conflicted)
    );

    let content = GitReader::get_file_content(&path, "app.txt", None).unwrap();
    let doc = waylode_lib::diff::ConflictResolver::parse("app.txt", &content);
    assert!(doc.total_conflicts >= 1);

    let mut resolved = doc.clone();
    for seg in &mut resolved.segments {
        if let waylode_lib::diff::FileSegment::Conflict(chunk) = seg {
            chunk.resolution = waylode_lib::diff::ConflictResolutionChoice::AcceptOurs;
        }
    }
    let text = waylode_lib::diff::ConflictResolver::render_resolved(&resolved).unwrap();
    assert!(text.contains("ours change"));
}

#[test]
fn quick_commit_refuses_unmerged_paths_and_leaves_the_tree() {
    let repo = TestRepo::init();
    repo.write("app.txt", "base\n");
    repo.commit_all("chore: base");
    let path = repo.path_str();

    GitWriter::create_branch(&path, "theirs", None).unwrap();
    GitWriter::checkout_branch(&path, "theirs").unwrap();
    repo.write("app.txt", "theirs change\n");
    repo.commit_all("feat: theirs");

    GitWriter::checkout_branch(&path, "main").unwrap();
    repo.write("app.txt", "ours change\n");
    repo.commit_all("feat: ours");

    let _ = GitWriter::merge_branch(&path, "theirs", MergeMode::Default, &mut |_| Ok(()));
    let conflicted = GitReader::get_status(&path)
        .unwrap()
        .iter()
        .any(|s| s.is_conflicted);
    assert!(conflicted, "expected unmerged paths after the merge");

    let err = GitWriter::quick_commit(&path, "feat: should not land")
        .expect_err("conflicted tree must refuse");
    assert!(
        err.message().to_lowercase().contains("conflict"),
        "refusal must name the conflict, got {err}",
        err = err.message()
    );
    let history = GitReader::read_commit_history(&path, 5, None).expect("history");
    assert!(
        !history
            .iter()
            .any(|c| c.summary.contains("should not land")),
        "quick commit must not create a commit on a conflicted tree"
    );
}

#[test]
fn test_image_blob_and_head_revision() {
    let repo = TestRepo::init();
    let png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0];
    let dest = repo.dir.path().join("logo.png");
    std::fs::write(dest, png).unwrap();
    repo.commit_all("chore: add logo");
    let blob = GitReader::get_file_blob(&repo.path_str(), "logo.png", Some("HEAD")).unwrap();
    assert!(blob.is_image);
    assert!(blob.base64.is_some());
}

#[test]
fn test_validate_repo_accepts_normal_and_bare() {
    let repo = TestRepo::init();
    let canonical = validate_repo(&repo.path_str()).expect("normal repo");
    assert!(canonical.join(".git").exists());

    let git_dir = resolve_git_dir(&canonical).expect("git dir");
    assert!(git_dir.ends_with(".git"));
    assert!(git_dir.is_dir());

    let bare = TempDir::new().expect("bare tempdir");
    run_git(bare.path(), &["init", "--bare"]);
    let bare_canonical = validate_repo(&bare.path().to_string_lossy()).expect("bare repo");
    assert!(bare_canonical.join("HEAD").is_file());
    assert!(bare_canonical.join("objects").is_dir());
    assert!(!bare_canonical.join(".git").exists());
    let bare_git_dir = resolve_git_dir(&bare_canonical).expect("bare git dir");
    assert_eq!(bare_git_dir, bare_canonical);
}

#[test]
fn test_rebase_restores_branch_and_can_drop_a_commit() {
    let repo = TestRepo::init();
    repo.write("a.txt", "root\n");
    repo.commit_all("chore: root");
    let path = repo.path_str();

    GitWriter::create_branch(&path, "feat-rebase", None).unwrap();
    GitWriter::checkout_branch(&path, "feat-rebase").unwrap();
    repo.write("b.txt", "bravo\n");
    repo.commit_all("feat: bravo");
    repo.write("c.txt", "charlie\n");
    repo.commit_all("feat: charlie");
    repo.write("d.txt", "delta\n");
    repo.commit_all("feat: delta");

    let history = GitReader::read_commit_history(&path, 20, Some("feat-rebase")).unwrap();
    let bravo = history
        .iter()
        .find(|c| c.summary.contains("bravo"))
        .expect("bravo")
        .id
        .clone();
    let charlie = history
        .iter()
        .find(|c| c.summary.contains("charlie"))
        .expect("charlie")
        .id
        .clone();
    let delta = history
        .iter()
        .find(|c| c.summary.contains("delta"))
        .expect("delta")
        .id
        .clone();

    GitWriter::execute_rebase_sequence(
        &path,
        "main",
        &[
            RebaseStep {
                commit_id: bravo,
                action: RebaseActionKind::Pick,
            },
            RebaseStep {
                commit_id: charlie,
                action: RebaseActionKind::Drop,
            },
            RebaseStep {
                commit_id: delta,
                action: RebaseActionKind::Pick,
            },
        ],
    )
    .expect("rebase");

    let branches = GitReader::list_branches(&path).unwrap();
    let current = branches.iter().find(|b| b.is_current).expect("current");
    assert_eq!(current.name, "feat-rebase");

    let after = GitReader::read_commit_history(&path, 20, Some("feat-rebase")).unwrap();
    assert!(after.iter().any(|c| c.summary.contains("bravo")));
    assert!(after.iter().any(|c| c.summary.contains("delta")));
    assert!(!after.iter().any(|c| c.summary.contains("charlie")));

    let empty = GitWriter::execute_rebase_sequence(&path, "main", &[]);
    assert!(empty.is_err());
}

#[test]
fn test_rebase_failed_step_restores_original_branch() {
    let repo = TestRepo::init();
    repo.write("a.txt", "root\n");
    repo.commit_all("chore: root");
    let path = repo.path_str();
    GitWriter::create_branch(&path, "feat-keep", None).unwrap();
    GitWriter::checkout_branch(&path, "feat-keep").unwrap();

    let err = GitWriter::execute_rebase_sequence(
        &path,
        "main",
        &[RebaseStep {
            commit_id: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
            action: RebaseActionKind::Pick,
        }],
    );
    assert!(err.is_err());
    let branches = GitReader::list_branches(&path).unwrap();
    assert!(branches
        .iter()
        .any(|b| b.is_current && b.name == "feat-keep"));
}

#[test]
fn test_coverage_scan_of_rust_lcov_in_opened_repo() {
    let repo = TestRepo::init();
    // Two lines on disk: the scanner drops hits past the end of the file.
    repo.write("src/lib.rs", "pub fn x() {}\npub fn y() {}\n");
    repo.write(
        "lcov.info",
        "SF:src/lib.rs\nDA:1,1\nDA:2,0\nend_of_record\n",
    );
    let report = CoverageScanner::scan(&repo.path_str()).expect("scan");
    assert!(report
        .families
        .iter()
        .any(|f| f.family == "rust" && f.found));
    assert!(report.files.iter().any(|f| f.path == "src/lib.rs"));
    assert_eq!(report.overall.lines_found, 2);
    assert_eq!(report.overall.lines_hit, 1);
}

/// Regression (M1+M11): in porcelain v1 `-z` output a rename record is
/// `XY <new>\0<old>\0`, and its second NUL field must be consumed or every
/// later entry desyncs. The unstaged edit staged AFTER the rename proves the
/// cursor survived the two-field record.
#[test]
fn test_get_status_rename_order_and_cursor_alignment() {
    let repo = TestRepo::init();
    repo.write("original.txt", "one\ntwo\n");
    repo.write("other.txt", "stable\n");
    repo.commit_all("chore: seed");

    run_git(repo.dir.path(), &["mv", "original.txt", "renamed.txt"]);
    repo.write("other.txt", "stable\nchanged\n");

    let status = GitReader::get_status(&repo.path_str()).expect("status");
    let renamed = status
        .iter()
        .find(|s| s.path == "renamed.txt")
        .expect("rename keyed on NEW path");
    assert_eq!(renamed.old_path.as_deref(), Some("original.txt"));
    assert!(renamed.status_code.starts_with('R'));
    assert!(renamed.is_staged);
    assert!(!status
        .iter()
        .any(|s| s.old_path.as_deref() == Some("renamed.txt")));

    let after = status
        .iter()
        .find(|s| s.path == "other.txt")
        .expect("record following the rename must still parse");
    assert!(!after.is_staged, "got: {after:?}");
    assert!(
        after.additions >= 1,
        "numstat churn must join on the parsed path: {after:?}"
    );
}

/// Regression (M1+M11, copy half): with `status.renames=copies` and a changed
/// source, a staged duplicate arrives as `C  <new>\0<orig>\0`; the parser must
/// consume both fields so the trailing `M` record stays aligned.
#[test]
fn test_get_status_copy_record_keeps_cursor_aligned() {
    let repo = TestRepo::init();
    repo.write("orig.txt", "same\nlines\n");
    repo.commit_all("chore: seed");
    run_git(repo.dir.path(), &["config", "status.renames", "copies"]);
    fs::copy(
        repo.dir.path().join("orig.txt"),
        repo.dir.path().join("dup.txt"),
    )
    .unwrap();
    repo.write("orig.txt", "same\nlines\nplus one\n");
    run_git(repo.dir.path(), &["add", "-A"]);

    let status = GitReader::get_status(&repo.path_str()).expect("status");
    let copy = status
        .iter()
        .find(|s| s.status_code.starts_with('C'))
        .expect("copy entry");
    assert_eq!(copy.path, "dup.txt");
    assert_eq!(copy.old_path.as_deref(), Some("orig.txt"));

    let modified = status
        .iter()
        .find(|s| s.path == "orig.txt")
        .expect("record following the copy pair must parse");
    assert_eq!(modified.status_code, "M ");
}

/// Content search over real `git grep`: the explorer's file set (tracked and
/// untracked, never ignored), a revision's tree, and every bounded answer
/// marked with why.
#[test]
fn content_search_is_bounded_and_says_why() {
    use waylode_lib::engine::content_search::{search, ContentSearchOptions};
    let repo = TestRepo::init();
    repo.write(".gitignore", "*.log\n");
    repo.write("src/a.rs", "let needle = 1;\nother\n");
    repo.commit_all("seed");
    repo.write("src/a.rs", "let needle = 2;\nother\n");
    repo.write("notes with space.txt", "-dash needle here\n");
    repo.write("build.log", "needle in ignored\n");
    let never = || false;
    let opts = ContentSearchOptions::default();

    let found = search(&repo.path_str(), "needle", &opts, &never).expect("search");
    assert!(
        !found.truncated && found.truncated_reason.is_none(),
        "{found:?}"
    );
    let mut paths: Vec<_> = found.matches.iter().map(|m| m.path.as_str()).collect();
    paths.sort();
    assert_eq!(
        paths,
        ["notes with space.txt", "src/a.rs"],
        "untracked yes, ignored no"
    );
    let a = found.matches.iter().find(|m| m.path == "src/a.rs").unwrap();
    assert_eq!(
        (a.line, a.column, a.text.as_str()),
        (1, 5, "let needle = 2;")
    );
    assert_eq!(found.files, 2);

    let at_head = search(
        &repo.path_str(),
        "needle = 1",
        &ContentSearchOptions {
            revision: Some("HEAD".into()),
            fixed_strings: true,
            ..Default::default()
        },
        &never,
    )
    .expect("revision search");
    assert_eq!(at_head.matches.len(), 1);
    assert_eq!(at_head.matches[0].path, "src/a.rs");
    assert_eq!(at_head.revision.as_deref().map(str::len), Some(40));

    let dash = search(
        &repo.path_str(),
        "-dash",
        &ContentSearchOptions {
            fixed_strings: true,
            ..Default::default()
        },
        &never,
    )
    .expect("a leading dash is a pattern");
    assert_eq!(dash.matches.len(), 1);

    let none =
        search(&repo.path_str(), "zzz-not-here", &opts, &never).expect("no match is an answer");
    assert!(none.matches.is_empty() && !none.truncated);

    repo.write("many.txt", &"hit\n".repeat(200));
    let capped = search(
        &repo.path_str(),
        "hit",
        &ContentSearchOptions {
            max_matches: Some(10),
            ..Default::default()
        },
        &never,
    )
    .expect("capped");
    assert_eq!(capped.matches.len(), 10);
    assert_eq!(
        (capped.truncated, capped.truncated_reason.as_deref()),
        (true, Some("match_limit"))
    );

    let exact = search(
        &repo.path_str(),
        "hit",
        &ContentSearchOptions {
            max_matches: Some(200),
            ..Default::default()
        },
        &never,
    )
    .expect("exactly at the limit");
    assert_eq!(exact.matches.len(), 200);
    assert!(
        !exact.truncated,
        "200 matches under a 200 limit is complete"
    );

    let always = || true;
    let stopped = search(&repo.path_str(), "hit", &opts, &always).expect("a cancel is an answer");
    assert_eq!(
        (stopped.truncated, stopped.truncated_reason.as_deref()),
        (true, Some("cancelled"))
    );

    assert!(search(&repo.path_str(), "(", &opts, &never)
        .unwrap_err()
        .contains("Search failed"));
    assert!(search(
        &repo.path_str(),
        "x",
        &ContentSearchOptions {
            revision: Some("nosuch".into()),
            ..Default::default()
        },
        &never
    )
    .is_err());
    assert!(search(&repo.path_str(), "", &opts, &never).is_err());
}

fn staged_names(repo: &TestRepo) -> String {
    waylode_lib::engine::git_cli::git_text(
        repo.dir.path(),
        &["diff", "--cached", "--name-status", "-M"],
    )
    .unwrap()
}

/// The file tree's rename: tracked content moves with a staged `git mv`,
/// untracked content with a plain rename, and the gate sees which one before
/// anything moves — a refusal leaves the tree untouched.
#[test]
fn move_path_picks_git_mv_or_a_rename_and_gates_it_first() {
    use waylode_lib::engine::git_writer::MovePlan;
    let repo = TestRepo::init();
    repo.write("src/a.txt", "a\n");
    repo.commit_all("seed");
    repo.write("src/untracked.txt", "u\n");
    repo.write("loose.txt", "l\n");

    let refused = GitWriter::move_path(&repo.path_str(), "src/a.txt", "src/b.txt", |_| {
        Err("blocked by policy".into())
    });
    assert_eq!(refused.unwrap_err(), "blocked by policy");
    assert!(
        repo.dir.path().join("src/a.txt").exists(),
        "a refusal moves nothing"
    );

    let mut seen = None;
    let plan = GitWriter::move_path(&repo.path_str(), "src/a.txt", "lib/b.txt", |plan| {
        seen = Some(plan.clone());
        Ok(())
    })
    .expect("tracked move");
    assert_eq!(Some(&plan), seen.as_ref());
    assert_eq!(
        plan,
        MovePlan::Git {
            argv: ["git", "mv", "--", "src/a.txt", "lib/b.txt"]
                .map(String::from)
                .to_vec()
        }
    );
    assert!(
        staged_names(&repo).contains("R100\tsrc/a.txt\tlib/b.txt"),
        "{}",
        staged_names(&repo)
    );

    let plan = GitWriter::move_path(&repo.path_str(), "loose.txt", "dir/loose.txt", |_| Ok(()))
        .expect("untracked move");
    assert!(matches!(plan, MovePlan::Untracked { .. }));
    assert_eq!(
        fs::read_to_string(repo.dir.path().join("dir/loose.txt")).unwrap(),
        "l\n"
    );

    for (from, to) in [
        ("lib/b.txt", "dir/loose.txt"),
        ("missing.txt", "x.txt"),
        ("lib", "lib/inner"),
        ("lib/b.txt", "../escape.txt"),
        ("lib/b.txt", "lib/b.txt"),
    ] {
        assert!(
            GitWriter::move_path(&repo.path_str(), from, to, |_| Ok(())).is_err(),
            "{from} -> {to} must be refused"
        );
    }
}

/// The file tree's delete: tracked files leave with a staged `git rm`, the
/// untracked ones with `git clean`, ignored files are never touched, and a
/// file with unsaved-to-git changes refuses the whole delete.
#[test]
fn delete_path_removes_tracked_and_untracked_but_never_ignored() {
    let repo = TestRepo::init();
    repo.write(".gitignore", "*.log\n");
    repo.write("dir/tracked.txt", "t\n");
    repo.write("keep.txt", "k\n");
    repo.commit_all("seed");
    repo.write("dir/new.txt", "n\n");
    repo.write("dir/build.log", "ignored\n");

    let mut plans = Vec::new();
    let refused = GitWriter::delete_path(&repo.path_str(), "dir", |plan| {
        plans = plan.to_vec();
        Err("blocked".into())
    });
    assert!(refused.is_err());
    assert_eq!(
        plans,
        [
            ["git", "rm", "-r", "-q", "--", ":(literal)dir"]
                .map(String::from)
                .to_vec(),
            ["git", "clean", "-f", "-d", "-q", "--", ":(literal)dir"]
                .map(String::from)
                .to_vec(),
        ]
    );
    assert!(
        repo.dir.path().join("dir/new.txt").exists(),
        "a refusal deletes nothing"
    );

    let outcome = GitWriter::delete_path(&repo.path_str(), "dir", |_| Ok(())).expect("delete dir");
    assert_eq!((outcome.tracked_removed, outcome.untracked_removed), (1, 1));
    assert!(
        outcome.left_behind,
        "the ignored log stays, and is reported"
    );
    assert!(repo.dir.path().join("dir/build.log").exists());
    assert!(!repo.dir.path().join("dir/new.txt").exists());
    assert!(staged_names(&repo).contains("D\tdir/tracked.txt"));

    repo.write("keep.txt", "edited\n");
    let modified = GitWriter::delete_path(&repo.path_str(), "keep.txt", |_| Ok(()));
    assert!(
        modified.is_err(),
        "git rm refuses a file with local changes"
    );
    assert_eq!(
        fs::read_to_string(repo.dir.path().join("keep.txt")).unwrap(),
        "edited\n"
    );

    repo.write("scratch.txt", "s\n");
    let untracked =
        GitWriter::delete_path(&repo.path_str(), "scratch.txt", |_| Ok(())).expect("untracked");
    assert_eq!(
        (
            untracked.tracked_removed,
            untracked.untracked_removed,
            untracked.left_behind
        ),
        (0, 1, false)
    );

    assert!(
        GitWriter::delete_path(&repo.path_str(), "dir", |_| Ok(())).is_err(),
        "only ignored files left"
    );
    for bad in ["", ".", "../x", "nope.txt"] {
        assert!(
            GitWriter::delete_path(&repo.path_str(), bad, |_| Ok(())).is_err(),
            "{bad:?}"
        );
    }
}

/// The reset preview names the commits a rewind takes off the branch, says
/// how many no other ref still reaches, and refuses to call a failed read
/// "detached".
#[test]
fn reset_preview_names_what_a_rewind_leaves_behind() {
    let repo = TestRepo::init();
    repo.write("f.txt", "1\n");
    repo.commit_all("base");
    let base = waylode_lib::engine::git_cli::git_text(repo.dir.path(), &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string();
    repo.write("f.txt", "2\n");
    repo.commit_all("shared with keep");
    run_git(repo.dir.path(), &["branch", "keep"]);
    repo.write("f.txt", "3\n");
    repo.commit_all("only on main");

    let preview = GitReader::reset_preview(&repo.path_str(), &base).expect("preview");
    assert_eq!(preview.branch.as_deref(), Some("main"));
    assert_eq!(preview.target, base);
    assert_eq!(preview.leaving_total, 2);
    assert_eq!(
        preview
            .leaving
            .iter()
            .map(|c| c.summary.as_str())
            .collect::<Vec<_>>(),
        ["only on main", "shared with keep"]
    );
    assert_eq!(
        preview.unreachable_total, 1,
        "`keep` still holds one of them"
    );
    assert_eq!(preview.gaining_total, 0);

    // Moving forward again loses nothing and gains what the rewind dropped.
    run_git(repo.dir.path(), &["reset", "--hard", &base]);
    let forward = GitReader::reset_preview(&repo.path_str(), "keep").expect("forward");
    assert_eq!((forward.leaving_total, forward.gaining_total), (0, 1));

    run_git(repo.dir.path(), &["checkout", "--detach", "keep"]);
    let detached = GitReader::reset_preview(&repo.path_str(), &base).expect("detached");
    assert_eq!(detached.branch, None);
    assert_eq!(detached.unreachable_total, 0, "`keep` still reaches it");

    for bad in ["-x", "a..b", "HEAD:f.txt", "nosuch"] {
        assert!(
            GitReader::reset_preview(&repo.path_str(), bad).is_err(),
            "{bad}"
        );
    }
}

/// Blame at a revision reads the file as that commit recorded it, and each
/// line carries the parent to step to — including across a rename, where the
/// parent's path is the old name.
#[test]
fn blame_at_revision_steps_to_the_parent_across_a_rename() {
    // The quotes make git C-quote the name in its porcelain output, which the
    // parser must undo. `"` is not a legal Windows filename (`git mv` fails
    // with "Invalid argument"), so there the rename target is a plain name
    // with a space, and the quoted-name parse is exercised off Windows only.
    let new_name = if cfg!(windows) {
        "new q.txt"
    } else {
        "new \"q\".txt"
    };
    let repo = TestRepo::init();
    repo.write("old name.txt", "one\ntwo\n");
    repo.commit_all("c1");
    run_git(repo.dir.path(), &["mv", "old name.txt", new_name]);
    repo.write(new_name, "one\nTWO\n");
    repo.commit_all("c2");
    // The working tree moves on; a revision blame must not see it.
    repo.write(new_name, "one\nTWO\nthree\n");

    let at_head =
        GitReader::get_file_blame(&repo.path_str(), new_name, Some("HEAD")).expect("blame");
    assert_eq!(at_head.len(), 2, "HEAD has two lines, the worktree three");
    assert_eq!(at_head[1].content, "TWO");
    let parent = at_head[1].previous_commit.clone().expect("c2 has a parent");
    assert_eq!(at_head[1].previous_path.as_deref(), Some("old name.txt"));
    // c1 is a root commit: nothing to step to.
    assert!(at_head[0].previous_commit.is_none());
    assert!(at_head[0].previous_path.is_none());

    let at_parent =
        GitReader::get_file_blame(&repo.path_str(), "old name.txt", Some(&parent)).expect("parent");
    assert_eq!(
        at_parent
            .iter()
            .map(|l| l.content.as_str())
            .collect::<Vec<_>>(),
        ["one", "two"]
    );

    // The working-tree form is unchanged by the new argument.
    assert_eq!(
        GitReader::get_file_blame(&repo.path_str(), new_name, None)
            .expect("worktree")
            .len(),
        3
    );
    for bad in ["-p", "HEAD..main", "HEAD:old name.txt", "", "nosuchref"] {
        assert!(
            GitReader::get_file_blame(&repo.path_str(), "old name.txt", Some(bad)).is_err(),
            "{bad:?} must be refused"
        );
    }
    assert!(GitReader::get_file_blame(&repo.path_str(), "../x", Some("HEAD")).is_err());
}

/// Regression (m2): blame header detection hardcoded SHA-1's 40-char oid and
/// rejected every record in a SHA-256 repository.
#[test]
fn test_get_file_blame_sha256_repo() {
    let repo = TestRepo::init_with(&["--object-format=sha256"]);
    repo.write("story.txt", "first line\nsecond line\n");
    repo.commit_all("feat: sha256 story");

    let blame = GitReader::get_file_blame(&repo.path_str(), "story.txt", None).expect("blame");
    assert_eq!(blame.len(), 2);
    for line in &blame {
        assert_eq!(
            line.commit_id.len(),
            64,
            "sha256 oids are 64 hex chars: {}",
            line.commit_id
        );
        assert!(line.commit_id.chars().all(|c| c.is_ascii_hexdigit()));
    }
    assert_eq!(blame[0].content, "first line");
    assert_eq!(blame[1].line_no, 2);
    assert_eq!(blame[0].author_name, "Test User");
}

#[test]
fn blame_new_files_are_uncommitted_without_mutating_the_index() {
    for seeded in [false, true] {
        for staged in [false, true] {
            let repo = TestRepo::init();
            if seeded {
                repo.write("seed.txt", "seed\n");
                repo.commit_all("seed");
            }
            #[cfg(not(windows))]
            let path = ".devcouncil/weird [*] ü.yaml";
            #[cfg(windows)]
            let path = ".devcouncil/weird [x] ü.yaml";
            repo.write(path, "first\n\nlast");
            if staged {
                run_git(repo.dir.path(), &["add", "--", path]);
            }
            let before = git_out(repo.dir.path(), &["status", "--porcelain=v1"]);
            let lines =
                GitReader::get_file_blame(&repo.path_str(), path, None).expect("new file blame");
            assert_eq!(
                lines.iter().map(|l| l.content.as_str()).collect::<Vec<_>>(),
                ["first", "", "last"]
            );
            assert!(lines
                .iter()
                .all(|l| l.commit_id.chars().all(|c| c == '0') && l.commit_id.len() == 40));
            assert_eq!(
                lines.iter().map(|l| l.line_no).collect::<Vec<_>>(),
                [1, 2, 3]
            );
            assert_eq!(
                git_out(repo.dir.path(), &["status", "--porcelain=v1"]),
                before
            );
        }
    }
}

#[test]
fn blame_new_empty_files_succeed_but_missing_and_binary_files_do_not() {
    let repo = TestRepo::init();
    repo.write("empty.txt", "");
    assert!(
        GitReader::get_file_blame(&repo.path_str(), "empty.txt", None)
            .expect("empty file")
            .is_empty()
    );
    assert!(GitReader::get_file_blame(&repo.path_str(), "absent.txt", None).is_err());
    repo.write("binary.dat", "a\0b");
    assert!(GitReader::get_file_blame(&repo.path_str(), "binary.dat", None).is_err());
}

#[test]
fn blame_new_paths_and_hash_formats_preserve_content() {
    for format in ["sha1", "sha256"] {
        let repo = TestRepo::init_with(&[&format!("--object-format={format}")]);
        let paths = [
            "--option.txt",
            "space [x].txt",
            "文档.md",
            #[cfg(not(windows))]
            "a\tb.txt",
            #[cfg(not(windows))]
            "line\nbreak.txt",
        ];
        for path in paths {
            repo.write(path, "alpha\r\n\r\nω-last");
            let lines =
                GitReader::get_file_blame(&repo.path_str(), path, None).expect("literal new path");
            assert_eq!(
                lines.iter().map(|l| l.content.as_str()).collect::<Vec<_>>(),
                ["alpha", "", "ω-last"]
            );
            assert!(lines
                .iter()
                .all(|l| l.commit_id.len() == if format == "sha256" { 64 } else { 40 }));
        }
        repo.write(".gitignore", "ignored.txt\n");
        repo.write("ignored.txt", "ignored content\n");
        assert_eq!(
            GitReader::get_file_blame(&repo.path_str(), "ignored.txt", None).unwrap()[0].content,
            "ignored content"
        );
    }
}

#[test]
fn blame_keeps_committed_authorship_through_edits() {
    let repo = TestRepo::init();
    repo.write("old.txt", "kept\noriginal\n");
    repo.commit_all("seed");
    let head = git_out(repo.dir.path(), &["rev-parse", "HEAD"]);
    repo.write("old.txt", "kept\nchanged\n");
    let lines = GitReader::get_file_blame(&repo.path_str(), "old.txt", None).expect("edited blame");
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0].commit_id, head);
    assert!(lines[1].commit_id.chars().all(|c| c == '0'));
    assert_eq!(lines[1].content, "changed");
}

#[test]
fn blame_new_file_budgets_and_invalid_inputs_fail_explicitly() {
    let repo = TestRepo::init();
    let large = std::fs::File::create(repo.dir.path().join("large.txt")).unwrap();
    large.set_len(9 * 1024 * 1024).unwrap();
    assert!(
        GitReader::get_file_blame(&repo.path_str(), "large.txt", None)
            .unwrap_err()
            .contains("limit")
    );
    repo.write("many.txt", &"\n".repeat(200_000));
    let result = GitReader::get_file_blame(&repo.path_str(), "many.txt", None);
    assert!(matches!(result, Err(error) if error.contains("budget")));
    fs::write(repo.dir.path().join("invalid.txt"), [0xff, 0xfe]).unwrap();
    assert!(
        GitReader::get_file_blame(&repo.path_str(), "invalid.txt", None)
            .unwrap_err()
            .contains("UTF-8")
    );
    assert!(GitReader::get_file_blame(&repo.path_str(), ".", None).is_err());
    assert!(GitReader::get_file_blame(&repo.path_str(), "../escape.txt", None).is_err());
}

#[test]
fn blame_corrupt_history_is_not_misclassified_as_a_new_file() {
    let repo = TestRepo::init();
    repo.write("tracked.txt", "committed\n");
    repo.commit_all("seed");
    let head = git_out(repo.dir.path(), &["rev-parse", "HEAD"]);
    fs::remove_file(
        repo.dir
            .path()
            .join(".git/objects")
            .join(&head[..2])
            .join(&head[2..]),
    )
    .unwrap();
    repo.write("new.txt", "new\n");
    assert!(GitReader::get_file_blame(&repo.path_str(), "new.txt", None).is_err());
}

/// Regression (item 5): glob metacharacters in a filename must not widen the
/// pathspec used by log/diff queries.
#[test]
fn test_glob_shaped_paths_match_literally() {
    // `*` cannot appear in a Windows filename at all, so the fixture names a
    // metacharacter that can: git reads `[X]` in a pathspec as a character
    // class just as it reads `*`, so a widened match would still reach the
    // sibling and the property under test is unchanged.
    #[cfg(windows)]
    let globbish = "weird[X].txt";
    #[cfg(not(windows))]
    let globbish = "weird*.txt";

    let repo = TestRepo::init();
    repo.write(globbish, "literal star\n");
    repo.commit_all("chore: literal star file");
    repo.write("weirdX.txt", "glob sibling\n");
    repo.commit_all("chore: sibling file");
    repo.write(globbish, "literal star\nedited\n");

    let path = repo.path_str();

    // A widened glob would match both files' history; literal matches only
    // the star-named file's single commit.
    let touching =
        GitReader::read_commit_history_paged(&path, 0, 10, None, Some(globbish), RefScope::Named)
            .expect("log pathspec");
    assert_eq!(
        touching.len(),
        1,
        "pathspec must stay literal: {touching:?}"
    );

    let diff = GitReader::get_file_diff(&path, globbish, false, false)
        .expect("diff")
        .text;
    assert!(
        diff.contains("edited"),
        "must diff the literal file: {diff}"
    );
    assert!(!diff.contains("weirdX"), "sibling file leaked into diff");

    // blame treats its <file> argument literally already; it must keep doing
    // so (and NOT receive pathspec magic, which git rejects there).
    let blame = GitReader::get_file_blame(&path, globbish, None).expect("blame");
    assert_eq!(blame.len(), 2);
    assert!(blame
        .iter()
        .all(|l| l.content.contains("literal star") || l.content.contains("edited")));
}

/// Working-tree readers refuse external symlink traversal. History queries
/// inspect only Git objects; an untracked outside path has no history and
/// must never cause the external file's contents to be read.
#[cfg(unix)]
#[test]
fn test_reader_read_paths_refuse_symlink_escape() {
    let outside = TempDir::new().expect("outside tempdir");
    fs::write(outside.path().join("secret.txt"), "top secret").unwrap();

    let repo = TestRepo::init();
    repo.write("keep.txt", "inside\n");
    repo.commit_all("chore: keep");
    std::os::unix::fs::symlink(outside.path(), repo.dir.path().join("leak")).unwrap();

    let path = repo.path_str();
    let err = GitReader::get_file_diff(&path, "leak/secret.txt", false, false)
        .expect_err("symlink escape must fail");
    assert!(
        err.contains("escapes the repository"),
        "got: {err}",
        err = err.message()
    );
    assert!(GitReader::read_commit_history_paged(
        &path,
        0,
        10,
        None,
        Some("leak/secret.txt"),
        RefScope::Named
    )
    .expect("Git-only history query")
    .is_empty());
    assert!(GitReader::get_file_blame(&path, "leak/secret.txt", None).is_err());
    assert!(GitReader::get_file_content(&path, "leak/secret.txt", None).is_err());
    assert_eq!(
        fs::read_to_string(outside.path().join("secret.txt")).unwrap(),
        "top secret"
    );
}

/// Regression (m3c): a failing `git show --numstat` must surface through
/// get_commit_details instead of reporting silently-empty changed_files.
#[test]
fn test_get_commit_details_surfaces_missing_blob_failure() {
    let repo = TestRepo::init();
    repo.write("data.bin", "payload\n");
    repo.commit_all("chore: payload");
    let path = repo.path_str();

    let output = Command::new("git")
        .args(["rev-parse", "HEAD:data.bin"])
        .current_dir(repo.dir.path())
        .output_locked()
        .expect("rev-parse");
    assert!(output.status.success());
    let blob_sha = String::from_utf8_lossy(&output.stdout).trim().to_string();

    // Remove the loose blob backing the committed file; metadata still parses
    // but the numstat walk cannot read the object any more.
    let object = repo
        .dir
        .path()
        .join(".git/objects")
        .join(&blob_sha[0..2])
        .join(&blob_sha[2..]);
    fs::remove_file(&object)
        .unwrap_or_else(|e| panic!("expected loose object at {}: {e}", object.display()));

    let head = GitReader::head_id(&path).expect("head id");
    let details = GitReader::get_commit_details(&path, &head)
        .expect_err("missing blob must fail the whole detail report");
    assert!(!details.message().is_empty());

    assert!(GitReader::get_commit_files(&path, &head).is_err());
}

// ---------------------------------------------------------------------------
// Audit fixes: destructive-delete guard, restack fork point, rebase step
// ancestry, reword body preservation, start-point revisions.
// ---------------------------------------------------------------------------

fn git_out(cwd: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output_locked()
        .expect("spawn git");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

#[test]
fn force_delete_refuses_default_branch() {
    let repo = TestRepo::init();
    repo.write("f.txt", "one\n");
    repo.commit_all("chore: first");
    // Detach so no worktree holds `main`: only the default-branch rule can
    // refuse the delete (native git would happily run `branch -D main` here).
    run_git(repo.dir.path(), &["checkout", "--detach"]);
    let path = repo.path_str();

    let err = GitWriter::delete_branch(&path, "main", true)
        .expect_err("force-deleting the default branch must be refused");
    assert!(
        err.contains("refusing to force-delete") && err.contains("default branch"),
        "error must name the default-branch refusal: {err}",
        err = err.message()
    );
    // The branch must still exist after the refusal.
    assert!(git_out(repo.dir.path(), &["rev-parse", "--verify", "main"]).len() == 40);
}

#[test]
fn force_delete_refuses_branch_checked_out_in_linked_worktree() {
    let repo = TestRepo::init();
    repo.write("f.txt", "one\n");
    repo.commit_all("chore: first");

    let work_parent = TempDir::new().expect("worktree parent");
    let work_path = work_parent.path().join("linked");
    run_git(
        repo.dir.path(),
        &[
            "worktree",
            "add",
            "-b",
            "feature",
            work_path.to_str().unwrap(),
        ],
    );

    let path = repo.path_str();
    let err = GitWriter::delete_branch(&path, "feature", true)
        .expect_err("force-deleting a branch checked out in a worktree must be refused");
    assert!(
        err.contains("checked out"),
        "error must name the worktree conflict: {err}",
        err = err.message()
    );
    // Non-forced delete keeps git's native safety net and also fails.
    assert!(GitWriter::delete_branch(&path, "feature", false).is_err());
}

#[test]
fn normal_delete_of_merged_branch_still_succeeds() {
    let repo = TestRepo::init();
    repo.write("f.txt", "one\n");
    repo.commit_all("chore: first");
    run_git(repo.dir.path(), &["checkout", "-b", "feature"]);
    repo.write("g.txt", "g\n");
    repo.commit_all("feat: g");
    run_git(repo.dir.path(), &["checkout", "main"]);
    run_git(repo.dir.path(), &["merge", "--ff-only", "feature"]);

    let tip = GitWriter::delete_branch(&repo.path_str(), "feature", false)
        .expect("deleting a merged branch with -d must succeed");
    assert_eq!(tip.len(), 40);
}

#[test]
fn deleted_branch_tip_is_durable_for_restore_after_toast_death() {
    // The sidebar Undo toast holds the tip in memory. This test drops that
    // handle on purpose and restores only from the ledger before_ref that
    // delete_branch wrote — the same path a restart must use.
    let repo = TestRepo::init();
    repo.write("f.txt", "one\n");
    repo.commit_all("chore: first");
    run_git(repo.dir.path(), &["checkout", "-b", "feature"]);
    repo.write("g.txt", "g\n");
    repo.commit_all("feat: g");
    let tip_before = git_out(repo.dir.path(), &["rev-parse", "feature"]);
    run_git(repo.dir.path(), &["checkout", "main"]);
    run_git(repo.dir.path(), &["merge", "--ff-only", "feature"]);

    let path = repo.path_str();
    let returned =
        GitWriter::delete_branch(&path, "feature", false).expect("merged branch must delete");
    assert_eq!(returned, tip_before);

    // Process would have dropped the toast here. Read the durable tip.
    let events = waylode_lib::ledger::tail(&path, 0, 100).expect("ledger tail");
    let recorded = events
        .iter()
        .rev()
        .find(|e| {
            e.object.as_deref() == Some("feature")
                && e.before_ref.is_some()
                && e.detail_json
                    .as_deref()
                    .is_some_and(|d| d.contains("branch.delete"))
        })
        .expect("delete must journal before_ref for restore");
    let tip = recorded
        .before_ref
        .as_deref()
        .expect("before_ref is the restore SHA");
    assert_eq!(tip, tip_before);

    let missing = std::process::Command::new("git")
        .args(["rev-parse", "--verify", "refs/heads/feature"])
        .current_dir(repo.dir.path())
        .output_locked()
        .expect("spawn");
    assert!(
        !missing.status.success(),
        "feature must be gone before restore"
    );

    GitWriter::create_branch(&path, "feature", Some(tip)).expect("restore from ledger tip");
    assert_eq!(
        git_out(repo.dir.path(), &["rev-parse", "feature"]),
        tip_before,
        "restored branch must point at the deleted tip"
    );
}

#[test]
fn restack_after_parent_rewrite_replays_only_new_commits() {
    let repo = TestRepo::init();
    repo.write("base.txt", "b\n");
    repo.commit_all("root");
    repo.write("f.txt", "v1\n");
    repo.commit_all("commit one");
    run_git(repo.dir.path(), &["checkout", "-b", "feature"]);
    repo.write("g.txt", "g\n");
    repo.commit_all("commit two");

    // Rewrite the parent branch by amending its tip.
    run_git(repo.dir.path(), &["checkout", "main"]);
    repo.write("f.txt", "v1 changed\n");
    run_git(repo.dir.path(), &["add", "-A"]);
    run_git(
        repo.dir.path(),
        &["commit", "--amend", "-m", "commit one prime"],
    );

    GitWriter::restack(&repo.path_str(), "feature", "main")
        .expect("restack over a rewritten parent must succeed");

    let count = git_out(repo.dir.path(), &["rev-list", "--count", "main..feature"]);
    assert_eq!(
        count, "1",
        "only the child's own commit may sit on the rewritten parent"
    );
    let tip_parent = git_out(repo.dir.path(), &["rev-parse", "feature^"]);
    let main_tip = git_out(repo.dir.path(), &["rev-parse", "main"]);
    assert_eq!(tip_parent, main_tip, "feature must sit directly on main");
    let subjects = git_out(repo.dir.path(), &["log", "--format=%s", "main..feature"]);
    assert_eq!(
        subjects, "commit two",
        "no stale pre-image commit may remain"
    );
}

#[test]
fn rebase_sequence_refuses_foreign_commit_without_moving_branch() {
    let repo = TestRepo::init();
    repo.write("base.txt", "b\n");
    repo.commit_all("root");
    run_git(repo.dir.path(), &["checkout", "-b", "side"]);
    repo.write("side.txt", "s\n");
    repo.commit_all("side commit");
    let foreign = git_out(repo.dir.path(), &["rev-parse", "side"]);
    run_git(repo.dir.path(), &["checkout", "main"]);
    repo.write("main2.txt", "m\n");
    repo.commit_all("main work");
    let onto = git_out(repo.dir.path(), &["rev-parse", "HEAD~1"]);
    let main_before = git_out(repo.dir.path(), &["rev-parse", "main"]);

    let err = GitWriter::execute_rebase_sequence(
        &repo.path_str(),
        &onto,
        &[RebaseStep {
            commit_id: foreign.clone(),
            action: RebaseActionKind::Pick,
        }],
    )
    .expect_err("a commit from another branch must not transplant");
    assert!(
        err.contains(&format!("{:.7}", &foreign[..7])) || err.contains(&foreign),
        "error must name the offending step: {err}",
        err = err.message()
    );
    assert_eq!(
        git_out(repo.dir.path(), &["rev-parse", "main"]),
        main_before,
        "branch must be untouched after refusal"
    );
    assert_eq!(
        git_out(repo.dir.path(), &["symbolic-ref", "--short", "HEAD"]),
        "main"
    );
}

#[test]
fn rebase_reword_preserves_commit_body() {
    let repo = TestRepo::init();
    repo.write("base.txt", "b\n");
    repo.commit_all("root");
    repo.write("d.txt", "d\n");
    run_git(repo.dir.path(), &["add", "-A"]);
    run_git(
        repo.dir.path(),
        &["commit", "-m", "subject line", "-m", "body text here"],
    );
    let target = git_out(repo.dir.path(), &["rev-parse", "HEAD"]);
    let root = git_out(repo.dir.path(), &["rev-parse", "HEAD~1"]);

    GitWriter::execute_rebase_sequence(
        &repo.path_str(),
        &root,
        &[RebaseStep {
            commit_id: target,
            action: RebaseActionKind::Reword("new subject".into()),
        }],
    )
    .expect("reword sequence must succeed");

    let message = git_out(repo.dir.path(), &["log", "-1", "--format=%B"]);
    assert_eq!(
        message, "new subject\n\nbody text here",
        "reword replaces only the subject; body must survive"
    );
}

#[test]
fn create_branch_accepts_head_ancestor_start_point() {
    let repo = TestRepo::init();
    repo.write("f.txt", "one\n");
    repo.commit_all("first");
    let first = git_out(repo.dir.path(), &["rev-parse", "HEAD"]);
    repo.write("g.txt", "two\n");
    repo.commit_all("second");

    GitWriter::create_branch(&repo.path_str(), "backdated", Some("HEAD~1"))
        .expect("revision-style start points must be accepted");
    assert_eq!(
        git_out(repo.dir.path(), &["rev-parse", "backdated"]),
        first,
        "branch must point at the resolved start point"
    );
}

/// `--numstat -z` round-trip through real git: rename entries must surface
/// under their post-image path with status R, and non-ASCII filenames must
/// arrive raw (never C-quoted) because NUL framing needs no escaping.
#[test]
fn commit_files_parses_renames_and_unicode_paths_from_real_git() {
    let repo = TestRepo::init();
    let unicode_old = "dir/naïve-файл.txt";
    let unicode_new = "dir/renamed-ünïcode.txt";
    repo.write(unicode_old, "content\n");
    repo.write("plain.txt", "one\n");
    repo.commit_all("chore: seed");

    run_git(repo.dir.path(), &["mv", unicode_old, unicode_new]);
    repo.write("plain.txt", "two\n");
    // Binary content so numstat emits "-" counts.
    std::fs::write(repo.dir.path().join("blob.bin"), [0u8, 159, 146, 150]).unwrap();
    repo.commit_all("feat: rename and edit");

    let head = git_out(repo.dir.path(), &["rev-parse", "HEAD"]);
    let files = GitReader::get_commit_files(&repo.path_str(), &head).expect("commit files");

    let renamed = files
        .iter()
        .find(|f| f.path == unicode_new)
        .expect("rename must be reported under its exact post-image path");
    assert_eq!(renamed.status_code, "R");
    let plain = files
        .iter()
        .find(|f| f.path == "plain.txt")
        .expect("edited file must be listed");
    assert_eq!(plain.status_code, "M");
    assert!(plain.additions > 0 && plain.deletions > 0);
    let binary = files
        .iter()
        .find(|f| f.path == "blob.bin")
        .expect("binary file must be listed");
    assert_eq!(binary.status_code, "B");
    assert_eq!((binary.additions, binary.deletions), (0, 0));
}

#[test]
fn get_commit_file_diff_returns_only_the_requested_path() {
    let repo = TestRepo::init();
    repo.write("keep.txt", "keep-old\n");
    repo.write("other.txt", "other-old\n");
    repo.commit_all("chore: seed");
    repo.write("keep.txt", "keep-new\n");
    repo.write("other.txt", "other-new\n");
    repo.commit_all("feat: edit both");

    let head = git_out(repo.dir.path(), &["rev-parse", "HEAD"]);
    let one = GitReader::get_commit_file_diff(&repo.path_str(), &head, "keep.txt")
        .expect("path-scoped commit diff")
        .text;
    assert!(one.contains("keep-new") || one.contains("+keep-new"));
    assert!(
        !one.contains("other-new") && !one.contains("other-old"),
        "scoped diff must not carry the sibling file: {one}"
    );
}

#[test]
fn empty_selective_patch_is_rejected_before_git_apply() {
    let file_patch = FilePatch {
        old_path: "app.txt".into(),
        new_path: "app.txt".into(),
        hunks: vec![UnifiedDiffHunk {
            old_start: 1,
            old_lines: 1,
            new_start: 1,
            new_lines: 1,
            header: String::new(),
            lines: vec![UnifiedDiffLine {
                line_type: DiffLineType::Addition,
                old_line_no: None,
                new_line_no: Some(1),
                content: "nope".into(),
                is_selected: false,
                no_newline: false,
            }],
        }],
    };
    let err = PatchBuilder::validate_file_patch(&file_patch).expect_err("empty selection");
    assert!(err.to_lowercase().contains("no lines selected"));
}

#[test]
fn github_ssh_url_with_explicit_port_strips_the_port() {
    let parsed = parse_github_remote_url("ssh://git@github.com:22/acme/gitpulse.git").unwrap();
    assert_eq!(parsed.host, "github.com");
    assert_eq!(parsed.owner, "acme");
    assert_eq!(parsed.name, "gitpulse");
    assert_eq!(parsed.slug(), "acme/gitpulse");
}

#[test]
fn rebase_rejects_squash_as_the_first_step() {
    let repo = TestRepo::init();
    repo.write("a.txt", "root\n");
    repo.commit_all("chore: root");
    repo.write("b.txt", "feature\n");
    repo.commit_all("feat: feature");
    let path = repo.path_str();
    let head = git_out(repo.dir.path(), &["rev-parse", "HEAD"]);
    let onto = git_out(repo.dir.path(), &["rev-parse", "HEAD~1"]);
    let err = GitWriter::execute_rebase_sequence(
        &path,
        &onto,
        &[RebaseStep {
            commit_id: head,
            action: RebaseActionKind::Squash,
        }],
    )
    .expect_err("squash with no previous commit must be refused");
    assert!(
        err.message().to_lowercase().contains("squash"),
        "error must name the illegal first action, got: {err}",
        err = err.message()
    );
}

#[test]
fn selective_staging_new_file_via_dev_null() {
    let repo = TestRepo::init();
    repo.write("seed.txt", "seed\n");
    repo.commit_all("chore: seed");
    let file_patch = FilePatch {
        old_path: "/dev/null".into(),
        new_path: "fresh.txt".into(),
        hunks: vec![UnifiedDiffHunk {
            old_start: 0,
            old_lines: 0,
            new_start: 1,
            new_lines: 1,
            header: String::new(),
            lines: vec![UnifiedDiffLine {
                line_type: DiffLineType::Addition,
                old_line_no: None,
                new_line_no: Some(1),
                content: "hello from patch".into(),
                is_selected: true,
                no_newline: false,
            }],
        }],
    };
    PatchBuilder::validate_file_patch(&file_patch).expect("new-file /dev/null must validate");
    let patch = PatchBuilder::build_selective_patch(&file_patch, true);
    GitWriter::apply_patch_to_index(&repo.path_str(), &patch).expect("apply new-file patch");
    let status = git_out(repo.dir.path(), &["status", "--porcelain"]);
    assert!(
        status.contains("fresh.txt"),
        "new file must be staged, status was: {status}"
    );
}

#[test]
fn linked_worktree_mutations_serialize_without_lock_failures() {
    let repo = TestRepo::init();
    repo.write("f.txt", "one\n");
    repo.commit_all("chore: first");
    let work_parent = TempDir::new().expect("worktree parent");
    let work_path = work_parent.path().join("linked");
    run_git(
        repo.dir.path(),
        &[
            "worktree",
            "add",
            "-b",
            "wt-main",
            work_path.to_str().unwrap(),
        ],
    );

    common::trust_repo(&work_path);
    let main_path = repo.path_str();
    let wt_path = work_path.to_string_lossy().into_owned();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let b_main = barrier.clone();
    let b_wt = barrier.clone();
    let h_main = std::thread::spawn(move || {
        b_main.wait();
        GitWriter::create_branch(&main_path, "from-main", None)
    });
    let h_wt = std::thread::spawn(move || {
        b_wt.wait();
        GitWriter::create_branch(&wt_path, "from-wt", None)
    });
    h_main
        .join()
        .expect("main thread")
        .expect("create branch from main checkout");
    h_wt.join()
        .expect("worktree thread")
        .expect("create branch from linked worktree");
    let branches = git_out(repo.dir.path(), &["branch", "--list"]);
    assert!(branches.contains("from-main"), "got: {branches}");
    assert!(branches.contains("from-wt"), "got: {branches}");
}

// ---------------------------------------------------------------------------
// Stack page: restack hardening + deep-history ancestry walk
// ---------------------------------------------------------------------------

/// The targeted first-parent walk must stop AT a known tip (inclusive) and
/// return oldest-first, so consecutive pairs are parent edges the hierarchy
/// engine can consume directly.
#[test]
fn first_parent_chain_stops_at_known_tip_oldest_first() {
    let repo = TestRepo::init();
    repo.write("base.txt", "b\n");
    repo.commit_all("root");
    let root = git_out(repo.dir.path(), &["rev-parse", "HEAD"]);
    repo.write("mid.txt", "m\n");
    repo.commit_all("mid");
    repo.write("top.txt", "t\n");
    repo.commit_all("top");
    let tip = git_out(repo.dir.path(), &["rev-parse", "HEAD"]);

    let pass = GitReader::first_parent_pass(
        &repo.path_str(),
        std::slice::from_ref(&tip),
        100,
        std::time::Duration::from_secs(30),
    )
    .expect("pass succeeds");
    let stop: std::collections::HashSet<String> = [root.clone()].into_iter().collect();
    // Oldest-first: root (the stop id) -> mid -> tip.
    let mid = git_out(repo.dir.path(), &["rev-parse", "HEAD~"]);
    assert_eq!(
        pass.chain(&tip, &stop),
        FirstParentChain::Reached(vec![root.clone(), mid, tip.clone()])
    );

    // A stop set that never matches reaches the root and reports it as such —
    // "no discoverable base", never a fabricated one.
    let miss: std::collections::HashSet<String> = ["deadbeef".to_string()].into_iter().collect();
    assert_eq!(pass.chain(&tip, &miss), FirstParentChain::Rooted);
    assert!(!pass.truncated());

    // A pass cut by its commit cap says so, and a chain it did not finish is
    // unknown, not rooted.
    let cut = GitReader::first_parent_pass(
        &repo.path_str(),
        std::slice::from_ref(&tip),
        1,
        std::time::Duration::from_secs(30),
    )
    .expect("capped pass succeeds");
    assert!(cut.truncated());
    assert_eq!(cut.chain(&tip, &stop), FirstParentChain::Unfinished);

    // An argument that is not a commit id never reaches git.
    let hostile = GitReader::first_parent_pass(
        &repo.path_str(),
        &["--all".to_string()],
        100,
        std::time::Duration::from_secs(30),
    );
    assert!(hostile.is_err());
}

/// Regression (audit dirty-tree): restacking with an overlapping uncommitted
/// change falls back from ODB replay and is refused before any state moves.
#[test]
fn restack_refuses_dirty_worktree_without_moving_refs() {
    let repo = TestRepo::init();
    repo.write("f.txt", "one\n");
    repo.commit_all("base");
    run_git(repo.dir.path(), &["checkout", "-b", "feature"]);
    repo.write("g.txt", "g\n");
    repo.commit_all("feature work");
    let feature_before = git_out(repo.dir.path(), &["rev-parse", "feature"]);

    // Advance `main` on `dirty.txt` so an uncommitted `dirty.txt` in `feature`
    // overlaps incoming changes and cannot advance safely via ODB fast path.
    run_git(repo.dir.path(), &["checkout", "main"]);
    repo.write("dirty.txt", "main version\n");
    repo.commit_all("main touches dirty.txt");
    run_git(repo.dir.path(), &["checkout", "feature"]);
    repo.write("dirty.txt", "uncommitted\n");

    let err = GitWriter::restack(&repo.path_str(), "feature", "main")
        .expect_err("overlapping dirty tree must be refused");
    assert!(
        err.contains("uncommitted"),
        "error must name the real cause: {err}",
        err = err.message()
    );
    let feature_after = git_out(repo.dir.path(), &["rev-parse", "feature"]);
    assert_eq!(feature_before, feature_after, "refs must not move");
    assert_eq!(
        fs::read_to_string(repo.dir.path().join("dirty.txt")).unwrap(),
        "uncommitted\n"
    );
}

#[test]
fn restack_disjoint_dirty_worktree_succeeds_via_odb_fast_path_and_preserves_dirt() {
    let repo = TestRepo::init();
    repo.write("f.txt", "one\n");
    repo.commit_all("base");
    run_git(repo.dir.path(), &["checkout", "-b", "feature"]);
    repo.write("g.txt", "g\n");
    repo.commit_all("feature work");
    run_git(repo.dir.path(), &["checkout", "main"]);
    repo.write("main_only.txt", "main advance\n");
    repo.commit_all("main advance");
    let main_tip = git_out(repo.dir.path(), &["rev-parse", "main"]);

    run_git(repo.dir.path(), &["checkout", "feature"]);
    repo.write("disjoint.txt", "keep me\n");

    GitWriter::restack(&repo.path_str(), "feature", "main")
        .expect("disjoint dirty worktree should restack via ODB fast path");
    assert_eq!(
        git_out(repo.dir.path(), &["rev-parse", "feature^"]),
        main_tip
    );
    assert_eq!(
        fs::read_to_string(repo.dir.path().join("disjoint.txt")).unwrap(),
        "keep me\n"
    );
    assert_eq!(
        fs::read_to_string(repo.dir.path().join("main_only.txt")).unwrap(),
        "main advance\n"
    );
}

/// A conflicting rebase must roll back cleanly: no half-applied state, HEAD
/// back where the user was, branch ref untouched, error says what happened.
#[test]
fn restack_conflict_aborts_and_restores_original_checkout() {
    let repo = TestRepo::init();
    repo.write("shared.txt", "base\n");
    repo.commit_all("base");
    run_git(repo.dir.path(), &["checkout", "-b", "feature"]);
    repo.write("shared.txt", "feature version\n");
    repo.commit_all("feature edit");
    let feature_before = git_out(repo.dir.path(), &["rev-parse", "feature"]);
    run_git(repo.dir.path(), &["checkout", "main"]);
    repo.write("other.txt", "main advance\n");
    repo.commit_all("main work");
    // main's new commit conflicts with feature's edit of shared.txt
    repo.write("shared.txt", "main version\n");
    repo.commit_all("main conflicts");
    let main_tip = git_out(repo.dir.path(), &["rev-parse", "HEAD"]);

    let err = GitWriter::restack(&repo.path_str(), "feature", "main")
        .expect_err("conflicting restack must fail");
    assert!(
        err.contains("rolled back"),
        "error must promise rollback: {err}",
        err = err.message()
    );
    // No rebase may linger mid-flight.
    assert!(
        !repo.dir.path().join(".git").join("rebase-merge").exists(),
        "rebase-merge state must be gone"
    );
    // The user was on main when they clicked restack; they must still be.
    let head_branch = git_out(repo.dir.path(), &["symbolic-ref", "--short", "HEAD"]);
    assert_eq!(head_branch, "main");
    // And feature must point exactly where it did before.
    let feature_after = git_out(repo.dir.path(), &["rev-parse", "feature"]);
    assert_eq!(feature_before, feature_after);
    // Sanity: the conflicting base really was main's new tip.
    assert_ne!(main_tip, feature_before);
}

/// Success path: rebase leaves `branch` checked out by default, which would
/// silently switch the user's working copy; the original checkout must come
/// back.
#[test]
fn restack_success_restores_previous_checkout() {
    let repo = TestRepo::init();
    repo.write("f.txt", "v1\n");
    repo.commit_all("base");
    run_git(repo.dir.path(), &["checkout", "-b", "feature"]);
    repo.write("g.txt", "g\n");
    repo.commit_all("feature work");
    run_git(repo.dir.path(), &["checkout", "main"]);
    repo.write("f.txt", "v1 changed\n");
    repo.commit_all("rewrite base content");

    GitWriter::restack(&repo.path_str(), "feature", "main")
        .expect("non-conflicting restack must succeed");

    // The user was on main; rebase would have left them on feature.
    let current = git_out(repo.dir.path(), &["branch", "--show-current"]);
    assert_eq!(current, "main", "original checkout must be restored");

    // And the child really moved onto the rewritten parent.
    let count = git_out(repo.dir.path(), &["rev-list", "--count", "main..feature"]);
    assert_eq!(count, "1");
}

/// An in-progress rebase must be detected and refused instead of corrupted.
#[test]
fn restack_refuses_when_a_rebase_is_already_in_progress() {
    let repo = TestRepo::init();
    repo.write("f.txt", "one\n");
    repo.commit_all("base");
    run_git(repo.dir.path(), &["checkout", "-b", "feature"]);
    repo.write("f.txt", "feature version\n");
    repo.write("g.txt", "g\n");
    repo.commit_all("feature work");
    run_git(repo.dir.path(), &["checkout", "main"]);
    repo.write("f.txt", "conflicting one\n");
    repo.commit_all("conflict on f");

    // Manufacture a mid-rebase state that the client did not create: main
    // replayed onto feature collides on f.txt.
    run_git_expect_failure(repo.dir.path(), &["rebase", "feature"]);
    assert!(repo.dir.path().join(".git").join("rebase-merge").exists());

    let err = GitWriter::restack(&repo.path_str(), "feature", "main")
        .expect_err("must refuse while another rebase is in flight");
    assert!(
        err.contains("already in progress"),
        "error must name the blocker: {err}",
        err = err.message()
    );

    // Clean up for the temp dir assertion hygiene.
    run_git(repo.dir.path(), &["rebase", "--abort"]);
}

fn run_git_expect_failure(cwd: &Path, args: &[&str]) {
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
        !output.status.success(),
        "git {args:?} was expected to fail but succeeded"
    );
}

/// A commit's changed-file list crosses IPC in full, so a vendored-dependency
/// drop or an initial import shipped an unbounded payload. The frontend has
/// rendered a "+only first N listed" notice from `files_list_truncated` since
/// hardening wave 2 — but the backend never set the flag, so the notice could
/// not fire and the list was never cut.
///
/// Fails before the cap landed: the two fields did not exist backend-side, so
/// `changed_files` held every entry and the flag was permanently false.
#[test]
fn commit_details_caps_a_massive_file_list_and_reports_the_true_total() {
    const OVER_CAP: usize = 5_001;
    const CAP: usize = 5_000;
    let repo = TestRepo::init();
    for i in 0..OVER_CAP {
        repo.write(&format!("files/{i:05}.txt"), "one line\n");
    }
    repo.commit_all("import a vendored tree");
    let head = GitReader::read_commit_history(&repo.path_str(), 1, None).expect("history")[0]
        .id
        .clone();

    let details = GitReader::get_commit_details(&repo.path_str(), &head).expect("details");
    assert!(
        details.files_list_truncated,
        "a commit over the cap must say so"
    );
    assert_eq!(details.files_total_count, Some(OVER_CAP));
    assert_eq!(
        details.changed_files.len(),
        CAP,
        "the list is cut to the cap"
    );
    // The trap this guards: summing the *truncated* slice would understate a
    // huge commit's churn while the header still read as fact. One line lands
    // per file, so the total must count every file, capped list or not.
    assert_eq!(details.total_additions, OVER_CAP);
}

/// The uncapped path is the common one, and both fields are declared optional
/// in TypeScript ("absent otherwise"), so they must be absent from the wire
/// rather than serialized as `null`/`false`.
#[test]
fn commit_details_omits_the_truncation_fields_for_an_ordinary_commit() {
    let repo = TestRepo::init();
    repo.write("src/lib.rs", "fn main() {}\n");
    repo.commit_all("feat: ordinary");
    let head = GitReader::read_commit_history(&repo.path_str(), 1, None).expect("history")[0]
        .id
        .clone();

    let details = GitReader::get_commit_details(&repo.path_str(), &head).expect("details");
    assert!(!details.files_list_truncated);
    assert_eq!(details.files_total_count, None);

    let wire = serde_json::to_value(&details).expect("serialize");
    assert!(
        wire.get("files_list_truncated").is_none(),
        "absent, not false: the TS property is optional"
    );
    assert!(wire.get("files_total_count").is_none(), "absent, not null");
}

/// Run git with a distinct author and committer, which the shared helper
/// cannot do: it sets both identities to the same person, so a swapped pair
/// in a `--format` string looks identical either way.
fn run_git_with_identities(cwd: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Ada Author")
        .env("GIT_AUTHOR_EMAIL", "ada@authors.invalid")
        .env("GIT_AUTHOR_DATE", "2021-01-02T03:04:05+00:00")
        .env("GIT_COMMITTER_NAME", "Cy Committer")
        .env("GIT_COMMITTER_EMAIL", "cy@committers.invalid")
        .env("GIT_COMMITTER_DATE", "2022-06-07T08:09:10+00:00")
        .output_locked()
        .expect("spawn git");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
}

/// `get_commit_details` reads ten NUL-separated fields out of one
/// `--format` string by position: %H %P %an %ae %ad %cn %ce %cd %s %b.
/// The format string and the indices that read it sit in different places, so
/// reordering two placeholders assigns one field's value to another — no
/// error, no panic, just an author's email rendered as their commit date.
///
/// Every other test in this suite commits with the same name and address for
/// author and committer, which makes exactly that swap invisible. This one
/// gives all ten fields distinguishable values.
#[test]
fn commit_details_assigns_every_format_field_to_its_own_slot() {
    let repo = TestRepo::init();
    repo.write("first.txt", "one\n");
    repo.commit_all("feat: the parent commit");
    let parent = GitReader::read_commit_history(&repo.path_str(), 1, None).expect("history")[0]
        .id
        .clone();

    repo.write("second.txt", "two\n");
    run_git_with_identities(repo.dir.path(), &["add", "-A"]);
    run_git_with_identities(
        repo.dir.path(),
        &[
            "commit",
            "-m",
            "subject stays on its own line\n\nbody first paragraph\n\nbody second paragraph",
        ],
    );

    let head = GitReader::read_commit_history(&repo.path_str(), 1, None).expect("history")[0]
        .id
        .clone();
    let details = GitReader::get_commit_details(&repo.path_str(), &head).expect("details");

    assert_eq!(details.id, head, "%H");
    assert_eq!(details.parent_ids, vec![parent], "%P");
    assert_eq!(details.author_name, "Ada Author", "%an");
    assert_eq!(details.author_email, "ada@authors.invalid", "%ae");
    assert_eq!(details.committer_name, "Cy Committer", "%cn");
    assert_eq!(details.committer_email, "cy@committers.invalid", "%ce");

    // Dates are asserted by year rather than by git's exact rendering, which
    // varies with format config; the point is only that they do not swap.
    assert!(
        details.author_date.contains("2021") && !details.author_date.contains("2022"),
        "%ad landed in the wrong slot: {}",
        details.author_date
    );
    assert!(
        details.committer_date.contains("2022") && !details.committer_date.contains("2021"),
        "%cd landed in the wrong slot: {}",
        details.committer_date
    );

    assert_eq!(details.summary, "subject stays on its own line", "%s");
    assert!(
        details.body.contains("body first paragraph")
            && details.body.contains("body second paragraph"),
        "%b lost part of the message: {:?}",
        details.body
    );
    // %s must not leak into %b, which a missing separator would cause.
    assert!(
        !details.body.contains("subject stays on its own line"),
        "the subject leaked into the body: {:?}",
        details.body
    );
}

/// The reflog reader splits three positional fields out of one `--format`
/// string, `%H %gd %gs`, and reads the move's time out of `%gd` rendered with
/// `--date=unix`. The only existing coverage asserted the list was
/// non-empty, so every one of those three could have swapped places without a
/// test noticing — a selector rendered as a commit id, a timestamp parsed out
/// of hex and silently falling back to 0.
///
/// Each field is checked by a property only it can satisfy, so this holds
/// without pinning git's exact reflog wording.
#[test]
fn reflog_assigns_every_format_field_to_its_own_slot() {
    let repo = TestRepo::init();
    repo.write("a.txt", "one\n");
    repo.commit_all("feat: first");
    repo.write("b.txt", "two\n");
    repo.commit_all("feat: second");

    let entries = GitReader::get_reflog(&repo.path_str(), 10).expect("reflog");
    assert!(!entries.is_empty(), "the reflog must have entries to check");
    let newest = &entries[0];

    assert_eq!(newest.index, 0, "entries are indexed newest-first");
    // %H: a full object id, which nothing else in this record looks like.
    assert_eq!(
        newest.commit_id.len(),
        40,
        "commit_id: {}",
        newest.commit_id
    );
    assert!(
        newest.commit_id.chars().all(|c| c.is_ascii_hexdigit()),
        "commit_id is not hex: {}",
        newest.commit_id
    );
    // %gd: the selector, which is the only field shaped like HEAD@{n}. It is
    // read under `--date=unix` for its time, and stays positional: the pane
    // hands it back to git as a revision.
    assert_eq!(newest.selector, "HEAD@{0}", "selector");
    // %gs: the subject, split at its first colon into action and message.
    assert!(
        newest.action.starts_with("commit"),
        "action came from the wrong field: {}",
        newest.action
    );
    assert_eq!(newest.message, "feat: second", "message");
    // The reflog's own time, in seconds since the epoch, read out of the
    // dated selector. A hex object id parsed here yields 0, and any real move
    // made after 2001 is well past this floor.
    assert!(
        newest.timestamp > 1_000_000_000,
        "timestamp did not come from the dated selector: {}",
        newest.timestamp
    );
}

/// The history reader splits six positional fields out of one `--format`
/// string: %H %P %ct %s %an %ae. Existing coverage asserted the summary and
/// the author name, leaving four that could swap unnoticed — an email
/// rendered as a name, a timestamp read out of a subject line and quietly
/// becoming 0.
///
/// The author's name and address are deliberately unlike each other here, and
/// unlike the summary, so no two fields could pass each other's assertion.
#[test]
fn history_assigns_every_format_field_to_its_own_slot() {
    let repo = TestRepo::init();
    repo.write("first.txt", "one\n");
    repo.commit_all("feat: the parent commit");
    let parent = GitReader::read_commit_history(&repo.path_str(), 1, None).expect("history")[0]
        .id
        .clone();

    repo.write("second.txt", "two\n");
    run_git_with_identities(repo.dir.path(), &["add", "-A"]);
    run_git_with_identities(repo.dir.path(), &["commit", "-m", "feat: the child commit"]);

    let history = GitReader::read_commit_history(&repo.path_str(), 5, None).expect("history");
    let newest = &history[0];

    assert_eq!(newest.id.len(), 40, "%H: {}", newest.id);
    assert!(
        newest.id.chars().all(|c| c.is_ascii_hexdigit()),
        "%H: {}",
        newest.id
    );
    assert_eq!(newest.parent_ids, vec![parent], "%P");
    assert_eq!(newest.summary, "feat: the child commit", "%s");
    assert_eq!(newest.author_name, "Ada Author", "%an");
    assert_eq!(newest.author_email, "ada@authors.invalid", "%ae");
    // %ct is the *committer* timestamp, not the author's — `%at` would be the
    // author's. The two are set to different years here precisely so the
    // difference is visible: this is what the graph orders rows by, and
    // reading the author date instead would reorder history whenever a commit
    // was rebased or amended long after it was written.
    assert_eq!(
        newest.timestamp, 1_654_589_350,
        "%ct must be the committer date (2022), not the author date (2021)"
    );
}

/// Cascading a stack: main moves, the stack's root is rebased onto it, and
/// every branch above the root must follow.
///
/// The child has to be replayed from the tip its parent carried *before* the
/// cascade started. Computing that fork point works only while `parent`'s
/// reflog still holds the pre-rebase tip — it does not in a fresh clone, in a
/// bare repository (`core.logAllRefUpdates` defaults off there), or once
/// `gc.reflogExpire` has run. Plain `merge-base` then collapses to the trunk,
/// and git is told to replay the parent's own commits onto the parent. Patch
/// id equivalence usually hides that; it stops hiding it the moment the
/// parent's commits were revised while the stack was being updated, which is
/// the ordinary way a stack gets updated.
///
/// This builds exactly that repository and asserts both halves: the computed
/// fork point drags the parent's stale pre-image into the child and conflicts
/// on a file the child never touched, and the recorded tip replays only the
/// child's own commit.
#[test]
fn cascading_a_stack_replays_each_child_from_its_recorded_parent_tip() {
    let repo = TestRepo::init();
    repo.write("base.txt", "base\n");
    repo.commit_all("root");

    // parent: root -> "parent work", touching p.txt
    run_git(repo.dir.path(), &["checkout", "-b", "parent"]);
    repo.write("p.txt", "p v1\n");
    repo.commit_all("parent work");

    // child: stacked directly on parent's tip. This is the tip a reader of
    // the stack records, and the only thing that still names where the child
    // was cut once the reflog cannot answer.
    run_git(repo.dir.path(), &["checkout", "-b", "child"]);
    repo.write("c.txt", "c\n");
    repo.commit_all("child work");
    let recorded_parent_tip = git_out(repo.dir.path(), &["rev-parse", "parent"]);

    // main moves on, so the whole stack is behind it.
    run_git(repo.dir.path(), &["checkout", "main"]);
    repo.write("m.txt", "m\n");
    repo.commit_all("main moves");

    let canon = validate_repo(&repo.path_str()).expect("repo");

    // Step one: the root of the stack onto the new main. Nothing is recorded
    // for a root — it forks from the trunk, and the computed value is right.
    let root_upstream =
        GitWriter::prepare_restack(&canon, "parent", "main", None).expect("plan root restack");
    GitWriter::execute_restack(&canon, "parent", "main", &root_upstream).expect("restack root");
    // The parent's work is revised as part of updating it, so its patch id no
    // longer matches the pre-image the child still carries.
    run_git(repo.dir.path(), &["checkout", "parent"]);
    repo.write("p.txt", "p v2 revised during the update\n");
    run_git(repo.dir.path(), &["add", "-A"]);
    run_git(repo.dir.path(), &["commit", "--amend", "-m", "parent work"]);
    run_git(repo.dir.path(), &["checkout", "main"]);

    // A clone, a bare repository, or an expiry run: the reflog can no longer
    // say where the child was cut.
    run_git(
        repo.dir.path(),
        &[
            "reflog",
            "expire",
            "--expire=now",
            "--expire-unreachable=now",
            "--all",
        ],
    );

    // What the computed fork point now plans, and what it costs.
    let collapsed =
        GitWriter::prepare_restack(&canon, "child", "parent", None).expect("plan child restack");
    assert_ne!(
        collapsed, recorded_parent_tip,
        "with no reflog, merge-base can no longer see where the child was cut"
    );
    let collapsed_err = GitWriter::execute_restack(&canon, "child", "parent", &collapsed)
        .expect_err("replaying from the collapsed fork point drags in the parent's pre-image");
    assert!(
        collapsed_err.contains("rolled back"),
        "a failed restack must roll back and say so: {collapsed_err}",
        collapsed_err = collapsed_err.message()
    );

    // The recorded tip is still an ancestor of the child, so it is honoured,
    // and it replays only the child's own commit.
    let recorded = GitWriter::prepare_restack(
        &canon,
        "child",
        "parent",
        Some(recorded_parent_tip.as_str()),
    )
    .expect("plan child restack from the recorded tip");
    assert_eq!(recorded, recorded_parent_tip);
    GitWriter::execute_restack(&canon, "child", "parent", &recorded).expect("restack child");

    let subjects = git_out(repo.dir.path(), &["log", "--format=%s", "parent..child"]);
    assert_eq!(
        subjects, "child work",
        "only the child's own commit may sit above the rebased parent"
    );
    let child_parent = git_out(repo.dir.path(), &["rev-parse", "child^"]);
    let parent_tip = git_out(repo.dir.path(), &["rev-parse", "parent"]);
    assert_eq!(child_parent, parent_tip, "child must sit on the new parent");
    // And the whole stack really did move onto main.
    let main_tip = git_out(repo.dir.path(), &["rev-parse", "main"]);
    let parent_base = git_out(repo.dir.path(), &["rev-parse", "parent^"]);
    assert_eq!(parent_base, main_tip, "the stack root must sit on main");
}

/// A fork point the caller recorded from a stack that has since moved must be
/// refused, not silently widened into a bigger rewrite than was planned.
#[test]
fn a_fork_point_that_is_not_an_ancestor_is_refused_rather_than_replaced() {
    let repo = TestRepo::init();
    repo.write("base.txt", "base\n");
    repo.commit_all("root");
    run_git(repo.dir.path(), &["checkout", "-b", "sibling"]);
    repo.write("s.txt", "s\n");
    repo.commit_all("sibling work");
    let sibling_tip = git_out(repo.dir.path(), &["rev-parse", "sibling"]);
    run_git(repo.dir.path(), &["checkout", "main"]);
    run_git(repo.dir.path(), &["checkout", "-b", "feature"]);
    repo.write("f.txt", "f\n");
    repo.commit_all("feature work");

    let canon = validate_repo(&repo.path_str()).expect("repo");
    let err = GitWriter::prepare_restack(&canon, "feature", "main", Some(sibling_tip.as_str()))
        .expect_err("a fork point off another branch must be refused");
    assert!(
        err.contains("no longer the stack on disk"),
        "{err}",
        err = err.message()
    );
}

#[test]
fn release_partial_staging_exposes_both_sides_without_double_counting_files() {
    let repo = TestRepo::init();
    repo.write("mixed.txt", "before\n");
    repo.commit_all("seed");
    repo.write("mixed.txt", "staged\n");
    GitWriter::stage_file(&repo.path_str(), "mixed.txt").unwrap();
    repo.write("mixed.txt", "working\nextra\n");
    let statuses = GitReader::get_status(&repo.path_str()).unwrap();
    assert_eq!(statuses.len(), 1);
    let value = serde_json::to_value(&statuses[0]).unwrap();
    assert_eq!(value["status_code"], "MM");
    assert_eq!(value["staged_additions"], 1);
    assert_eq!(value["staged_deletions"], 1);
    assert_eq!(value["unstaged_additions"], 2);
    assert_eq!(value["unstaged_deletions"], 1);
    assert_eq!(value["additions"], 3);
    use waylode_lib::engine::git_writer::IndexAction;
    GitWriter::change_index_with(
        &repo.path_str(),
        &["mixed.txt".into()],
        IndexAction::Stage,
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!(git_out(repo.dir.path(), &["diff", "--", "mixed.txt"]), "");
    assert_eq!(
        fs::read_to_string(repo.dir.path().join("mixed.txt")).unwrap(),
        "working\nextra\n"
    );
}

#[test]
fn release_unmerged_entries_are_not_reported_as_staged_changes() {
    let repo = TestRepo::init();
    repo.write("conflict.txt", "base\n");
    repo.commit_all("seed");
    run_git(repo.dir.path(), &["checkout", "-b", "feature"]);
    repo.write("conflict.txt", "feature\n");
    repo.commit_all("feature");
    run_git(repo.dir.path(), &["checkout", "main"]);
    repo.write("conflict.txt", "main\n");
    repo.commit_all("main");
    let merge = Command::new("git")
        .args(["merge", "feature"])
        .current_dir(repo.dir.path())
        .output_locked()
        .unwrap();
    assert!(!merge.status.success());
    let statuses = GitReader::get_status(&repo.path_str()).unwrap();
    assert_eq!(statuses.len(), 1);
    assert!(statuses[0].is_conflicted);
    assert!(
        !statuses[0].is_staged,
        "unmerged entries must remain in conflict review, not ready to commit: {statuses:?}"
    );
}

// ------------------------------------------------------------------ tags ---

/// `git <args>` in `dir`, stdout split into lines. A failing git is a failed
/// test: these helpers only read state the assertions then compare.
fn git_lines(dir: &Path, args: &[&str]) -> Vec<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output_locked()
        .expect("spawn git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_string)
        .collect()
}

fn tags_of(dir: &Path) -> Vec<String> {
    git_lines(dir, &["tag", "--list"])
}

/// A seeded repository whose `origin` is a local bare repository.
fn repo_with_bare_origin() -> (TestRepo, TempDir) {
    let repo = TestRepo::init();
    repo.write("seed.txt", "seed\n");
    repo.commit_all("seed");
    let bare = TempDir::new().expect("bare tempdir");
    run_git(bare.path(), &["init", "--bare", "-b", "main"]);
    run_git(
        repo.dir.path(),
        &["remote", "add", "origin", &bare.path().to_string_lossy()],
    );
    (repo, bare)
}

#[test]
fn delete_tag_removes_only_the_named_tag() {
    let repo = TestRepo::init();
    repo.write("seed.txt", "seed\n");
    repo.commit_all("seed");
    for tag in ["v1", "v1-rc", "v2"] {
        run_git(repo.dir.path(), &["tag", tag]);
    }

    GitWriter::delete_tag(&repo.path_str(), "v1").expect("delete the named tag");

    assert_eq!(
        tags_of(repo.dir.path()),
        ["v1-rc", "v2"],
        "a tag sharing the prefix, and every other tag, must survive"
    );
}

#[test]
fn delete_tag_refuses_flags_and_patterns_and_a_missing_tag() {
    let repo = TestRepo::init();
    repo.write("seed.txt", "seed\n");
    repo.commit_all("seed");
    for tag in ["a", "ab", "b"] {
        run_git(repo.dir.path(), &["tag", tag]);
    }

    for refused in ["-f", "-d", "--force", "*", "a*", "[ab]", "a b", ""] {
        let error = GitWriter::delete_tag(&repo.path_str(), refused)
            .expect_err(&format!("{refused:?} must be refused"));
        assert!(
            error.message().starts_with("Invalid ref name"),
            "{refused:?} was refused for the wrong reason: {error}",
            error = error.message()
        );
        assert_eq!(
            tags_of(repo.dir.path()),
            ["a", "ab", "b"],
            "refusing {refused:?} must delete nothing"
        );
    }

    let error = GitWriter::delete_tag(&repo.path_str(), "never-created")
        .expect_err("a tag that does not exist is an error, not a silent success");
    assert!(
        error.contains("never-created"),
        "{error}",
        error = error.message()
    );
    assert_eq!(tags_of(repo.dir.path()), ["a", "ab", "b"]);
}

#[test]
fn push_tag_publishes_exactly_the_tag_ref_and_no_branch() {
    let (repo, bare) = repo_with_bare_origin();
    // Names that exist as BOTH a branch and a tag, plus a branch and a tag
    // that must stay home: only `refs/tags/dup` may reach the remote.
    run_git(repo.dir.path(), &["tag", "dup"]);
    run_git(repo.dir.path(), &["branch", "dup"]);
    run_git(repo.dir.path(), &["branch", "side"]);
    run_git(repo.dir.path(), &["tag", "stays-home"]);

    GitWriter::push_tag(&repo.path_str(), "origin", "dup").expect("push the tag");

    assert_eq!(
        git_lines(bare.path(), &["for-each-ref", "--format=%(refname)"]),
        ["refs/tags/dup"],
        "the remote holds that one tag ref and no branch"
    );
    let local_tag = git_lines(repo.dir.path(), &["rev-parse", "refs/tags/dup"]);
    let remote_tag = git_lines(bare.path(), &["rev-parse", "refs/tags/dup"]);
    assert_eq!(local_tag, remote_tag, "the same object was published");
}

#[test]
fn push_tag_refuses_an_unconfigured_remote_a_flag_and_a_missing_tag() {
    let (repo, bare) = repo_with_bare_origin();
    run_git(repo.dir.path(), &["tag", "v1"]);
    let before = git_lines(bare.path(), &["for-each-ref"]);

    let error = GitWriter::push_tag(&repo.path_str(), "elsewhere", "v1")
        .expect_err("an unconfigured remote");
    assert!(
        error.contains("not a configured remote"),
        "{error}",
        error = error.message()
    );
    // A path is a repository, but not a configured remote name.
    let error = GitWriter::push_tag(&repo.path_str(), &bare.path().to_string_lossy(), "v1")
        .expect_err("a URL or path in the remote slot");
    assert!(
        error.contains("not a configured remote"),
        "{error}",
        error = error.message()
    );
    let error = GitWriter::push_tag(&repo.path_str(), "origin", "--delete")
        .expect_err("a flag in the tag slot");
    assert!(
        error.message().starts_with("Invalid ref name"),
        "{error}",
        error = error.message()
    );
    GitWriter::push_tag(&repo.path_str(), "origin", "no-such-tag")
        .expect_err("a tag that does not exist locally");

    assert_eq!(
        git_lines(bare.path(), &["for-each-ref"]),
        before,
        "every refusal left the remote untouched"
    );
}

#[test]
fn a_tag_and_a_branch_survive_a_create_then_delete_round_trip() {
    let repo = TestRepo::init();
    repo.write("seed.txt", "seed\n");
    repo.commit_all("seed");
    let head = git_lines(repo.dir.path(), &["rev-parse", "HEAD"]).remove(0);
    let path = repo.path_str();

    GitWriter::create_tag(&path, "light", Some(&head), None, false, None).expect("lightweight tag");
    GitWriter::create_tag(&path, "noted", None, Some("a message"), false, None)
        .expect("annotated tag");
    GitWriter::create_branch(&path, "topic", Some("HEAD")).expect("branch");
    assert_eq!(tags_of(repo.dir.path()), ["light", "noted"]);
    assert_eq!(
        git_lines(repo.dir.path(), &["cat-file", "-t", "refs/tags/noted"]),
        ["tag"],
        "a message makes the tag annotated"
    );
    assert_eq!(
        git_lines(repo.dir.path(), &["cat-file", "-t", "refs/tags/light"]),
        ["commit"]
    );

    GitWriter::delete_tag(&path, "light").expect("delete light");
    GitWriter::delete_tag(&path, "noted").expect("delete noted");
    GitWriter::delete_branch(&path, "topic", false).expect("delete branch");
    assert!(tags_of(repo.dir.path()).is_empty());
    assert_eq!(
        git_lines(repo.dir.path(), &["branch", "--format=%(refname:short)"]),
        ["main"]
    );

    // The names are free again.
    GitWriter::create_tag(&path, "light", Some(&head), None, false, None)
        .expect("recreate the tag");
    assert_eq!(tags_of(repo.dir.path()), ["light"]);
}

#[test]
fn ignore_whitespace_suppresses_whitespace_only_hunks_across_diff_paths() {
    let repo = TestRepo::init();
    repo.write("ws.txt", "alpha\nbeta\n");
    repo.write("code.txt", "let x = 1;\n");
    repo.commit_all("base");
    let base_oid = git_lines(repo.dir.path(), &["rev-parse", "HEAD"]).remove(0);

    run_git(repo.dir.path(), &["checkout", "-b", "feat/ws"]);
    repo.write("ws.txt", "  alpha  \n\tbeta\n");
    repo.write("code.txt", "let x = 2;\n");
    repo.commit_all("whitespace and semantic changes");
    let head_oid = git_lines(repo.dir.path(), &["rev-parse", "HEAD"]).remove(0);
    let path = repo.path_str();

    // Commit diff: -w drops ws.txt hunks while keeping code.txt.
    let commit_raw =
        GitReader::get_commit_diff_with_options(&path, &head_oid, false, None).expect("raw commit");
    let commit_ws =
        GitReader::get_commit_diff_with_options(&path, &head_oid, true, None).expect("ws commit");
    assert!(commit_raw.text.contains("-alpha"));
    assert!(!commit_ws.text.contains("-alpha"));
    assert!(commit_ws.text.contains("+let x = 2;"));

    // Commit file diff: whitespace-only file produces no hunks under -w.
    let file_raw =
        GitReader::get_commit_file_diff_with_options(&path, &head_oid, "ws.txt", false, None)
            .expect("raw commit file");
    let file_ws =
        GitReader::get_commit_file_diff_with_options(&path, &head_oid, "ws.txt", true, None)
            .expect("ws commit file");
    assert!(file_raw.text.contains("-alpha"));
    assert!(!file_ws.text.contains("-alpha"));

    // Compare diff & compare file diff.
    let cmp_raw = GitReader::get_compare_diff_with_options(&path, &base_oid, &head_oid, false)
        .expect("raw compare");
    let cmp_ws = GitReader::get_compare_diff_with_options(&path, &base_oid, &head_oid, true)
        .expect("ws compare");
    assert!(cmp_raw.text.contains("-alpha"));
    assert!(!cmp_ws.text.contains("-alpha"));
    assert!(cmp_ws.text.contains("+let x = 2;"));

    let cmp_file_ws =
        GitReader::get_compare_file_diff_with_options(&path, &base_oid, &head_oid, "ws.txt", true)
            .expect("ws compare file");
    assert!(!cmp_file_ws.text.contains("-alpha"));

    // Range diff (main...feat/ws).
    let range_raw =
        GitReader::get_range_diff_with_options(&path, "main", "feat/ws", false).expect("raw range");
    let range_ws =
        GitReader::get_range_diff_with_options(&path, "main", "feat/ws", true).expect("ws range");
    assert!(range_raw.text.contains("-alpha"));
    assert!(!range_ws.text.contains("-alpha"));
    assert!(range_ws.text.contains("+let x = 2;"));
}

#[test]
fn merge_commit_parent_index_switches_diff_rename_pairing_and_files() {
    let repo = TestRepo::init();
    repo.write("shared.txt", "base\n");
    repo.write(
        "rename_me.txt",
        "line 1\nline 2\nline 3\nline 4\nline 5\nline 6\n",
    );
    repo.commit_all("base");

    run_git(repo.dir.path(), &["checkout", "-b", "topic"]);
    repo.write("topic_only.txt", "from topic\n");
    repo.commit_all("topic work");

    run_git(repo.dir.path(), &["checkout", "main"]);
    repo.write("main_only.txt", "from main\n");
    run_git(
        repo.dir.path(),
        &["mv", "rename_me.txt", "renamed_on_main.txt"],
    );
    repo.commit_all("main work with rename");

    run_git(
        repo.dir.path(),
        &["merge", "--no-ff", "topic", "-m", "merge topic into main"],
    );
    let merge_oid = git_lines(repo.dir.path(), &["rev-parse", "HEAD"]).remove(0);
    let path = repo.path_str();

    // Parent 1 (None and Some(1)) shows topic's changes relative to main.
    let diff_default =
        GitReader::get_commit_diff_with_options(&path, &merge_oid, false, None).expect("default");
    let diff_p1 =
        GitReader::get_commit_diff_with_options(&path, &merge_oid, false, Some(1)).expect("p1");
    assert_eq!(diff_default.text, diff_p1.text);
    assert!(diff_p1.text.contains("topic_only.txt"));
    assert!(!diff_p1.text.contains("main_only.txt"));

    // Parent 2 shows main's changes (including the rename) relative to topic.
    let diff_p2 =
        GitReader::get_commit_diff_with_options(&path, &merge_oid, false, Some(2)).expect("p2");
    assert!(diff_p2.text.contains("main_only.txt"));
    assert!(diff_p2.text.contains("renamed_on_main.txt"));
    assert!(!diff_p2.text.contains("topic_only.txt"));

    // Rename pairing works against Parent 2 in single-file commit diff.
    let renamed_p2 = GitReader::get_commit_file_diff_with_options(
        &path,
        &merge_oid,
        "renamed_on_main.txt",
        false,
        Some(2),
    )
    .expect("renamed file p2");
    assert!(
        renamed_p2.text.contains("rename from rename_me.txt")
            && renamed_p2.text.contains("rename to renamed_on_main.txt"),
        "expected rename pairing against parent 2, got:\n{}",
        renamed_p2.text
    );

    // Changed files and CommitDetails agree with Parent 2.
    let files_p2 =
        GitReader::get_commit_files_for_parent(&path, &merge_oid, Some(2)).expect("files p2");
    let paths_p2: Vec<&str> = files_p2.iter().map(|f| f.path.as_str()).collect();
    assert!(paths_p2.contains(&"main_only.txt"));
    assert!(!paths_p2.contains(&"topic_only.txt"));

    let details_p2 =
        GitReader::get_commit_details_for_parent(&path, &merge_oid, Some(2)).expect("details p2");
    assert_eq!(details_p2.parent_ids.len(), 2);
    assert!(details_p2
        .changed_files
        .iter()
        .any(|f| f.path == "main_only.txt"));
    assert!(!details_p2
        .changed_files
        .iter()
        .any(|f| f.path == "topic_only.txt"));

    // Invalid indices (0 and out-of-range) return errors.
    assert!(GitReader::get_commit_diff_with_options(&path, &merge_oid, false, Some(0)).is_err());
    assert!(GitReader::get_commit_diff_with_options(&path, &merge_oid, false, Some(3)).is_err());
    assert!(GitReader::get_commit_files_for_parent(&path, &merge_oid, Some(0)).is_err());
    assert!(GitReader::get_commit_files_for_parent(&path, &merge_oid, Some(3)).is_err());
    assert!(GitReader::get_commit_details_for_parent(&path, &merge_oid, Some(0)).is_err());
    assert!(GitReader::get_commit_details_for_parent(&path, &merge_oid, Some(3)).is_err());
}

#[test]
fn octopus_merge_supports_third_parent_and_rejects_fourth() {
    let repo = TestRepo::init();
    repo.write("base.txt", "base\n");
    repo.commit_all("base");

    run_git(repo.dir.path(), &["checkout", "-b", "b2"]);
    repo.write("b2.txt", "two\n");
    repo.commit_all("b2");

    run_git(repo.dir.path(), &["checkout", "main"]);
    run_git(repo.dir.path(), &["checkout", "-b", "b3"]);
    repo.write("b3.txt", "three\n");
    repo.commit_all("b3");

    run_git(repo.dir.path(), &["checkout", "main"]);
    repo.write("b1.txt", "one\n");
    repo.commit_all("b1");

    run_git(
        repo.dir.path(),
        &["merge", "--no-ff", "b2", "b3", "-m", "octopus merge"],
    );
    let merge_oid = git_lines(repo.dir.path(), &["rev-parse", "HEAD"]).remove(0);
    let path = repo.path_str();

    let details_p3 =
        GitReader::get_commit_details_for_parent(&path, &merge_oid, Some(3)).expect("p3 details");
    assert_eq!(details_p3.parent_ids.len(), 3);
    assert!(details_p3.changed_files.iter().any(|f| f.path == "b1.txt"));
    assert!(details_p3.changed_files.iter().any(|f| f.path == "b2.txt"));
    assert!(!details_p3.changed_files.iter().any(|f| f.path == "b3.txt"));

    assert!(GitReader::get_commit_details_for_parent(&path, &merge_oid, Some(4)).is_err());
}
