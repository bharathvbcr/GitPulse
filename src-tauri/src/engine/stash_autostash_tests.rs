// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A stopped pull or merge must not leave autostashed changes where only Git
//! would look. Real Git, in throwaway repositories with their own hooks.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::AUTOSTASH_ENTRY;
use crate::engine::git_cli::git_text;
use crate::engine::git_cli::hooks::with_hook_timeout;
use crate::engine::git_writer::{GitWriter, MergeMode, PullOptions};
use crate::ipc_error::{CommandError, IpcErrorKind};
use crate::test_support::{git_in, sh_quote, trust_repo, write_git_script};

const MINE: &str = "not committed\n";

/// A clone one commit behind its origin, with an uncommitted edit to `f`.
struct Behind {
    _root: tempfile::TempDir,
    clone: PathBuf,
}

fn commit(repo: &Path, file: &str) {
    std::fs::write(repo.join(file), "committed\n").unwrap();
    git_in(repo, &["add", file]);
    git_in(repo, &["commit", "-q", "-m", file]);
}

fn identify(repo: &Path) {
    git_in(repo, &["config", "user.name", "Ada"]);
    git_in(repo, &["config", "user.email", "ada@example.org"]);
}

fn behind() -> Behind {
    let root = tempfile::tempdir().unwrap();
    let origin = root.path().join("origin");
    std::fs::create_dir(&origin).unwrap();
    git_in(&origin, &["init", "-q", "-b", "main"]);
    identify(&origin);
    commit(&origin, "f");
    git_in(root.path(), &["clone", "-q", "origin", "clone"]);
    let clone = root.path().join("clone").canonicalize().unwrap();
    identify(&clone);
    trust_repo(&clone);
    commit(&origin, "theirs");
    std::fs::write(clone.join("f"), MINE).unwrap();
    Behind { _root: root, clone }
}

/// A hook that says it started and then waits to be stopped.
fn waiting_hook(clone: &Path, name: &str) -> PathBuf {
    let started = clone.join(".git/hook-started");
    write_git_script(
        &clone.join(".git/hooks").join(name),
        &format!("#!/bin/sh\ntouch {}\nsleep 30\n", sh_quote(&started)),
        true,
    );
    started
}

/// Pulls `repo` and cancels once `started` shows that the hook is running.
fn cancelled_pull(repo: &Path, started: PathBuf, options: PullOptions) -> CommandError {
    let canonical = repo.to_path_buf();
    let canceller = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !started.exists() {
            assert!(Instant::now() < deadline, "the hook never started");
            std::thread::sleep(Duration::from_millis(20));
        }
        crate::engine::git_cli::cancel_hooked_git(&canonical)
    });
    let error = GitWriter::pull(repo.to_str().unwrap(), None, None, options).unwrap_err();
    assert_eq!(canceller.join().unwrap(), 1, "{}", error.message());
    error
}

fn autostashing() -> PullOptions {
    PullOptions {
        autostash: true,
        ..PullOptions::default()
    }
}

fn marker(repo: &Path) -> Option<String> {
    git_text(repo, &["rev-parse", "-q", "--verify", "MERGE_AUTOSTASH"])
        .ok()
        .map(|oid| oid.trim().to_string())
}

/// The changes are on the stash list, the marker is gone, the message says so
/// and they come back.
fn assert_kept(repo: &Path, error: &CommandError) {
    let message = error.message();
    assert!(
        message.starts_with("Your uncommitted changes may not be back."),
        "{message}"
    );
    assert_eq!(marker(repo), None, "{message}");
    let list = git_text(repo, &["stash", "list"]).unwrap();
    assert!(list.contains(AUTOSTASH_ENTRY), "{list}");
    let top = git_text(repo, &["rev-parse", "refs/stash"]).unwrap();
    assert!(message.contains(&top[..12]), "{message}");
    git_in(repo, &["stash", "pop", "-q"]);
    assert_eq!(std::fs::read_to_string(repo.join("f")).unwrap(), MINE);
}

#[test]
fn a_pull_cancelled_in_post_merge_keeps_the_autostash_on_the_stash_list() {
    let repo = behind();
    let started = waiting_hook(&repo.clone, "post-merge");
    let error = cancelled_pull(&repo.clone, started, autostashing());
    assert_eq!(error.kind(), IpcErrorKind::RemoteCancelled);
    assert!(
        error.message().contains("post-merge"),
        "{}",
        error.message()
    );
    assert_kept(&repo.clone, &error);
}

#[test]
fn an_autostash_from_the_configuration_is_kept_too() {
    let repo = behind();
    git_in(&repo.clone, &["config", "merge.autostash", "true"]);
    let started = waiting_hook(&repo.clone, "post-merge");
    let error = cancelled_pull(&repo.clone, started, PullOptions::default());
    assert_kept(&repo.clone, &error);
}

#[test]
fn a_pull_past_its_deadline_keeps_the_autostash() {
    let repo = behind();
    waiting_hook(&repo.clone, "post-merge");
    let error = with_hook_timeout(Duration::from_secs(5), || {
        GitWriter::pull(repo.clone.to_str().unwrap(), None, None, autostashing())
    })
    .unwrap_err();
    assert!(error.contains("timed out"), "{}", error.message());
    assert_kept(&repo.clone, &error);
}

#[test]
fn a_linked_worktree_keeps_its_own_autostash() {
    let repo = behind();
    let started = waiting_hook(&repo.clone, "post-merge");
    let linked = repo.clone.parent().unwrap().join("linked");
    std::fs::write(repo.clone.join("f"), "committed\n").unwrap();
    git_in(&repo.clone, &["switch", "-q", "-c", "aside"]);
    git_in(
        &repo.clone,
        &["worktree", "add", "-q", linked.to_str().unwrap(), "main"],
    );
    let linked = linked.canonicalize().unwrap();
    trust_repo(&linked);
    std::fs::write(linked.join("f"), MINE).unwrap();
    let error = cancelled_pull(&linked, started, autostashing());
    assert_kept(&linked, &error);
}

#[test]
fn a_rebase_stopped_before_it_started_keeps_the_autostash_and_leaves_no_directory() {
    let repo = behind();
    commit(&repo.clone, "own");
    let started = waiting_hook(&repo.clone, "pre-rebase");
    let options = PullOptions {
        rebase: Some(true),
        ..autostashing()
    };
    let error = cancelled_pull(&repo.clone, started, options);
    assert!(!repo.clone.join(".git/rebase-merge").exists());
    // The hook that ran is named, not reported as not installed.
    assert!(
        error.message().contains("its pre-rebase hook"),
        "{}",
        error.message()
    );
    assert_kept(&repo.clone, &error);
}

#[test]
fn an_unfinished_rebase_keeps_its_autostash_and_the_message_names_it() {
    let repo = behind();
    commit(&repo.clone, "own");
    let started = waiting_hook(&repo.clone, "post-checkout");
    let options = PullOptions {
        rebase: Some(true),
        ..autostashing()
    };
    let error = cancelled_pull(&repo.clone, started, options);
    let held = std::fs::read_to_string(repo.clone.join(".git/rebase-merge/autostash")).unwrap();
    let message = error.message();
    assert!(message.contains("unfinished rebase"), "{message}");
    assert!(message.contains(held.trim()), "{message}");
    assert_eq!(git_text(&repo.clone, &["stash", "list"]).unwrap(), "");
    // The way out that the message names works.
    std::fs::remove_file(repo.clone.join(".git/hooks/post-checkout")).unwrap();
    git_in(&repo.clone, &["rebase", "--quit"]);
    git_in(&repo.clone, &["stash", "pop", "-q"]);
    assert_eq!(std::fs::read_to_string(repo.clone.join("f")).unwrap(), MINE);
}

/// The apply backend records no branch name, so what tells a rebase under way
/// apart is what else its directory holds, and where HEAD is.
#[test]
fn an_unfinished_rebase_of_the_apply_backend_keeps_its_autostash() {
    for hook in ["post-checkout", "post-rewrite"] {
        let repo = behind();
        commit(&repo.clone, "own");
        git_in(&repo.clone, &["config", "rebase.backend", "apply"]);
        let started = waiting_hook(&repo.clone, hook);
        let options = PullOptions {
            rebase: Some(true),
            ..autostashing()
        };
        let error = cancelled_pull(&repo.clone, started, options);
        let held = std::fs::read_to_string(repo.clone.join(".git/rebase-apply/autostash"))
            .unwrap_or_else(|e| panic!("{hook}: {e}: {}", error.message()));
        let message = error.message();
        assert!(message.contains("unfinished rebase"), "{hook}: {message}");
        assert!(message.contains(held.trim()), "{hook}: {message}");
        assert_eq!(git_text(&repo.clone, &["stash", "list"]).unwrap(), "");
    }
}

/// A rebase that replays a merge stops with MERGE_HEAD inside the rebase. The
/// autostash is the rebase's, and `git merge --quit` would lose the merge.
#[test]
fn a_rebase_stopped_on_a_merge_step_is_named_as_the_rebase() {
    let repo = behind();
    let clone = &repo.clone;
    git_in(clone, &["checkout", "-q", "--", "f"]);
    git_in(clone, &["switch", "-q", "-c", "side"]);
    std::fs::write(clone.join("c"), "side\n").unwrap();
    git_in(clone, &["add", "c"]);
    git_in(clone, &["commit", "-q", "-m", "side"]);
    git_in(clone, &["switch", "-q", "main"]);
    commit(clone, "c");
    assert!(git_text(clone, &["merge", "side"]).is_err(), "both added c");
    std::fs::write(clone.join("c"), "resolved\n").unwrap();
    git_in(clone, &["add", "c"]);
    git_in(clone, &["commit", "-q", "-m", "merge side"]);
    std::fs::write(clone.join("f"), MINE).unwrap();
    git_in(clone, &["config", "pull.rebase", "merges"]);

    let path = clone.to_str().unwrap();
    let error = GitWriter::pull(path, None, None, autostashing()).unwrap_err();
    assert!(
        clone.join(".git/MERGE_HEAD").exists(),
        "{}",
        error.message()
    );
    let held = std::fs::read_to_string(clone.join(".git/rebase-merge/autostash")).unwrap();
    let message = error.message();
    assert!(message.contains("unfinished rebase"), "{message}");
    assert!(message.contains(held.trim()), "{message}");
    assert!(!message.contains("git merge --quit"), "{message}");

    // A MERGE_AUTOSTASH beside it is not the rebase's to move, and no command
    // that would delete MERGE_HEAD is named for it.
    std::fs::write(clone.join(".git/MERGE_AUTOSTASH"), &held).unwrap();
    let error = super::keep_autostash(clone, CommandError::plain("stopped"));
    let message = error.message();
    assert!(!message.contains("git merge --quit"), "{message}");
    assert!(clone.join(".git/MERGE_AUTOSTASH").exists(), "{message}");
}

#[test]
fn a_marker_git_removed_meanwhile_is_not_said_to_be_still_there() {
    let repo = behind();
    let started = waiting_hook(&repo.clone, "post-merge");
    // Stands for the other Git: removes the marker once the entry is stored.
    write_git_script(
        &repo.clone.join(".git/hooks/reference-transaction"),
        "#!/bin/sh\nif [ \"$1\" = committed ] && grep -q refs/stash; then\n\
         rm -f .git/MERGE_AUTOSTASH\nfi\n",
        true,
    );
    let error = cancelled_pull(&repo.clone, started, autostashing());
    let message = error.message();
    assert!(message.contains("the entry is a copy"), "{message}");
    assert!(!message.contains("may apply them again"), "{message}");
}

#[test]
fn a_leftover_index_lock_is_named_with_the_way_back() {
    let repo = behind();
    let started = repo.clone.join(".git/hook-started");
    write_git_script(
        &repo.clone.join(".git/hooks/post-merge"),
        &format!(
            "#!/bin/sh\n: > .git/index.lock\ntouch {}\nsleep 30\n",
            sh_quote(&started)
        ),
        true,
    );
    let error = cancelled_pull(&repo.clone, started, autostashing());
    let message = error.message();
    assert!(message.contains("index.lock has to go"), "{message}");
    assert!(repo.clone.join(".git/index.lock").exists(), "{message}");
}

#[test]
fn when_storing_fails_the_marker_stays_and_the_message_names_the_commit() {
    let repo = behind();
    let started = waiting_hook(&repo.clone, "post-merge");
    std::fs::write(repo.clone.join(".git/refs/stash.lock"), "").unwrap();
    let error = cancelled_pull(&repo.clone, started, autostashing());
    let oid = marker(&repo.clone).expect("the marker stays");
    let message = error.message();
    assert!(message.contains("are not on the stash list"), "{message}");
    assert!(
        message.contains(&format!("git stash apply {oid}")),
        "{message}"
    );
    git_in(&repo.clone, &["stash", "apply", "-q", &oid]);
    assert_eq!(std::fs::read_to_string(repo.clone.join("f")).unwrap(), MINE);
}

/// Every checkout shares the list, so an entry can come on top at any moment.
#[test]
fn a_kept_autostash_is_found_below_a_newer_entry() {
    let repo = behind();
    let clone = &repo.clone;
    let kept = git_text(clone, &["stash", "create"]).unwrap();
    let kept = kept.trim();
    assert!(super::on_the_list(clone, kept).is_err());
    git_in(clone, &["stash", "store", "-m", AUTOSTASH_ENTRY, kept]);
    std::fs::write(clone.join("f"), "somebody else's\n").unwrap();
    git_in(clone, &["stash", "push", "-q"]);
    assert_ne!(super::tip(clone).unwrap().as_deref(), Some(kept));
    super::on_the_list(clone, kept).unwrap();
}

#[test]
fn a_stopped_pull_with_nothing_stashed_says_nothing_about_a_stash() {
    let repo = behind();
    std::fs::write(repo.clone.join("f"), "committed\n").unwrap();
    // A branch of the marker's name is not the marker.
    git_in(&repo.clone, &["branch", "MERGE_AUTOSTASH"]);
    let started = waiting_hook(&repo.clone, "post-merge");
    let error = cancelled_pull(&repo.clone, started, autostashing());
    assert!(
        error.message().starts_with("git pull"),
        "{}",
        error.message()
    );
    assert_eq!(git_text(&repo.clone, &["stash", "list"]).unwrap(), "");
}

#[test]
fn a_merge_cancelled_in_post_merge_keeps_the_autostash() {
    let repo = behind();
    git_in(&repo.clone, &["fetch", "-q"]);
    git_in(&repo.clone, &["config", "merge.autostash", "true"]);
    let started = waiting_hook(&repo.clone, "post-merge");
    let canonical = repo.clone.clone();
    let canceller = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !started.exists() {
            assert!(Instant::now() < deadline, "the hook never started");
            std::thread::sleep(Duration::from_millis(20));
        }
        crate::engine::git_cli::cancel_hooked_git(&canonical)
    });
    let error = GitWriter::merge_branch(
        repo.clone.to_str().unwrap(),
        "origin/main",
        MergeMode::Default,
        &mut |_| Ok(()),
    )
    .unwrap_err();
    assert_eq!(canceller.join().unwrap(), 1, "{}", error.message());
    assert_kept(&repo.clone, &error);
}

/// A hook that outlives the deadline a test sets.
fn slow_hook(repo: &Path, name: &str) {
    write_git_script(
        &repo.join(".git/hooks").join(name),
        "#!/bin/sh\nsleep 30\n",
        true,
    );
}

/// A merge stopped on a conflict, with an edit to `f` set aside by an
/// autostash, and the conflict resolved.
fn resolved_autostash_merge() -> Behind {
    let repo = behind();
    let clone = &repo.clone;
    git_in(clone, &["checkout", "-q", "--", "f"]);
    git_in(clone, &["switch", "-q", "-c", "side"]);
    std::fs::write(clone.join("c"), "side\n").unwrap();
    git_in(clone, &["add", "c"]);
    git_in(clone, &["commit", "-q", "-m", "side"]);
    git_in(clone, &["switch", "-q", "main"]);
    commit(clone, "c");
    std::fs::write(clone.join("f"), MINE).unwrap();
    assert!(
        git_text(clone, &["merge", "--autostash", "side"]).is_err(),
        "both added c"
    );
    std::fs::write(clone.join("c"), "resolved\n").unwrap();
    git_in(clone, &["add", "c"]);
    slow_hook(clone, "post-commit");
    repo
}

#[test]
fn a_commit_that_concludes_an_autostashed_merge_keeps_it_when_stopped() {
    let repo = resolved_autostash_merge();
    let error = with_hook_timeout(Duration::from_secs(5), || {
        GitWriter::commit(repo.clone.to_str().unwrap(), "merge side", false)
    })
    .unwrap_err();
    assert_kept(&repo.clone, &error);
}

#[test]
fn continuing_an_autostashed_merge_keeps_it_when_stopped() {
    let repo = resolved_autostash_merge();
    let error = with_hook_timeout(Duration::from_secs(5), || {
        crate::engine::repo_op::run_action_with(
            repo.clone.to_str().unwrap(),
            crate::engine::repo_op::OperationAction::Continue,
            |_| Ok(()),
        )
    })
    .unwrap_err();
    assert_kept(&repo.clone, &error);
}

#[test]
fn a_squash_merge_stopped_in_post_merge_keeps_the_autostash() {
    let repo = behind();
    git_in(&repo.clone, &["fetch", "-q"]);
    git_in(&repo.clone, &["config", "merge.autostash", "true"]);
    slow_hook(&repo.clone, "post-merge");
    let error = with_hook_timeout(Duration::from_secs(5), || {
        GitWriter::merge_branch(
            repo.clone.to_str().unwrap(),
            "origin/main",
            MergeMode::Squash,
            &mut |_| Ok(()),
        )
    })
    .unwrap_err();
    assert_kept(&repo.clone, &error);
}

/// A squash that has nothing to commit: Git keeps the autostash for the commit,
/// which never comes.
#[test]
fn a_squash_with_nothing_to_commit_does_not_leave_the_autostash_behind() {
    let repo = behind();
    let clone = &repo.clone;
    git_in(clone, &["checkout", "-q", "--", "f"]);
    git_in(clone, &["switch", "-q", "-c", "side"]);
    commit(clone, "c");
    git_in(clone, &["switch", "-q", "main"]);
    std::fs::write(clone.join("c"), "committed\n").unwrap();
    git_in(clone, &["add", "c"]);
    git_in(clone, &["commit", "-q", "-m", "the same, again"]);
    git_in(clone, &["config", "merge.autostash", "true"]);
    std::fs::write(clone.join("f"), MINE).unwrap();

    let said = GitWriter::merge_branch(
        clone.to_str().unwrap(),
        "side",
        MergeMode::Squash,
        &mut |_| Ok(()),
    )
    .unwrap();

    assert!(said.contains("Nothing to squash"), "{said}");
    assert!(said.contains("on the stash list"), "{said}");
    assert_eq!(marker(clone), None, "{said}");
    git_in(clone, &["stash", "pop", "-q"]);
    assert_eq!(std::fs::read_to_string(clone.join("f")).unwrap(), MINE);
}
