// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Stashing only what is staged, with the real git.

use std::path::Path;

use super::push_tests::{committed, disk, status, write};
use crate::engine::git_cli::{git_text, GitPreflight, GitPreflightStatus};
use crate::engine::git_writer::{GitWriter, StashSaveOptions};
use crate::test_support::{git_in, git_stdout};

/// A change made to a fixture, with the name a failure is reported under.
type Change<'a> = (&'a str, &'a dyn Fn(&Path));

/// The same, with what the refusal says.
type Place<'a> = (&'a str, &'a str, &'a dyn Fn(&Path));

fn staged_only() -> StashSaveOptions {
    StashSaveOptions {
        include_untracked: false,
        staged_only: true,
        ..StashSaveOptions::default()
    }
}

fn stash(root: &Path) -> Result<String, String> {
    GitWriter::stash_save_with(root.to_str().unwrap(), Some("part"), staged_only())
        .map_err(|e| e.message().to_string())
}

fn read(root: &Path, path: &str) -> String {
    std::fs::read_to_string(root.join(path)).unwrap()
}

fn entries(root: &Path) -> usize {
    git_stdout(root, &["stash", "list"]).lines().count()
}

/// Refused with `says`, with no entry and with the index and the disk as they
/// were.
fn refused(dir: &tempfile::TempDir, says: &str) {
    let root = dir.path();
    let before = (status(root), disk(root));
    let error = stash(root).unwrap_err();
    assert!(error.starts_with("Nothing was stashed."), "{error}");
    assert!(error.contains(says), "{error}");
    assert_eq!((status(root), disk(root)), before, "{says}");
    assert_eq!(entries(root), 0, "{says}");
}

#[test]
fn what_is_staged_is_saved_and_the_rest_is_left() {
    let dir = committed(&["a", "b", "gone", "d/t"]);
    let root = dir.path();
    write(root, "a", "staged\n");
    write(root, "n", "new\n");
    git_in(root, &["add", "a", "n"]);
    git_in(root, &["rm", "-q", "gone", "d/t"]);
    write(root, "b", "edited\n");
    write(root, "u", "untracked\n");

    assert_eq!(stash(root).unwrap(), "");
    assert_eq!(entries(root), 1);
    assert_eq!(read(root, "a"), "base\n");
    assert_eq!(read(root, "gone"), "base\n");
    assert_eq!(read(root, "d/t"), "base\n");
    assert_eq!(read(root, "b"), "edited\n");
    assert_eq!(read(root, "u"), "untracked\n");
    assert!(!root.join("n").exists());

    // What the form says Apply and Pop bring back.
    git_in(root, &["stash", "apply", "-q"]);
    let back = git_stdout(root, &["status", "--porcelain=v1", "--untracked-files=no"]);
    for line in [" M a", "A  n", " D gone", " D d/t"] {
        assert!(back.lines().any(|found| found == line), "{line}: {back}");
    }
}

#[test]
fn an_edit_to_an_unrelated_marked_file_stays_and_does_not_stop_it() {
    for mark in ["--assume-unchanged", "--skip-worktree"] {
        let dir = committed(&["a", "b"]);
        let root = dir.path();
        write(root, "a", "staged\n");
        git_in(root, &["add", "a"]);
        git_in(root, &["update-index", mark, "b"]);
        write(root, "b", "kept\n");
        stash(root).unwrap();
        assert_eq!(read(root, "b"), "kept\n", "{mark}");
        assert_eq!(entries(root), 1);
    }
}

#[test]
fn a_name_added_with_intent_to_add_is_reported_and_its_file_stays() {
    let dir = committed(&["a"]);
    let root = dir.path();
    write(root, "a", "staged\n");
    git_in(root, &["add", "a"]);
    write(root, "n", "new\n");
    git_in(root, &["add", "-N", "n"]);
    let note = stash(root).unwrap();
    assert!(
        note.starts_with("1 file added with intent to add"),
        "{note}"
    );
    assert_eq!(read(root, "n"), "new\n");
    assert!(git_stdout(root, &["ls-files", "n"]).is_empty());
}

/// `apply.whitespace` is read by the `git apply` inside the push.
#[test]
fn the_setting_for_whitespace_changes_neither_the_file_nor_the_outcome() {
    for setting in ["fix", "error", "error-all"] {
        let dir = committed(&["a"]);
        let root = dir.path();
        write(root, "a", "trailing   \n");
        git_in(root, &["commit", "-q", "-a", "-m", "blanks"]);
        git_in(root, &["config", "apply.whitespace", setting]);
        write(root, "a", "changed\n");
        git_in(root, &["add", "a"]);
        stash(root).unwrap_or_else(|e| panic!("{setting}: {e}"));
        assert_eq!(read(root, "a"), "trailing   \n", "{setting}");
    }
}

/// Git would succeed here and forget the operation that is under way.
#[test]
fn a_resolved_but_unfinished_operation_is_refused() {
    for (operation, marker) in [
        ("merge", "MERGE_HEAD"),
        ("cherry-pick", "CHERRY_PICK_HEAD"),
        ("revert", "REVERT_HEAD"),
        ("rebase", "rebase-merge"),
    ] {
        let dir = committed(&["a"]);
        let root = dir.path();
        git_in(root, &["checkout", "-q", "-b", "other"]);
        write(root, "a", "other\n");
        git_in(root, &["commit", "-q", "-a", "-m", "other"]);
        write(root, "a", "again\n");
        git_in(root, &["commit", "-q", "-a", "-m", "again"]);
        git_in(root, &["checkout", "-q", "main"]);
        write(root, "a", "main\n");
        git_in(root, &["commit", "-q", "-a", "-m", "main"]);
        let stopped = match operation {
            // Undoing the older of two changes to one line conflicts.
            "revert" => {
                git_in(root, &["checkout", "-q", "other"]);
                git_text(root, &["revert", "--no-edit", "HEAD~1"])
            }
            "cherry-pick" => git_text(root, &["cherry-pick", "other~1"]),
            _ => git_text(root, &[operation, "other"]),
        };
        assert!(stopped.is_err(), "{operation} did not stop");
        write(root, "a", "resolved\n");
        git_in(root, &["add", "a"]);
        assert!(root.join(".git").join(marker).exists(), "{operation}");
        let before = (status(root), disk(root));

        // Refused before any option is looked at, in the words every stash
        // has for this.
        assert_eq!(
            stash(root).unwrap_err(),
            format!("Cannot stash while a {operation} is in progress. Finish or abort it first.")
        );
        assert_eq!((status(root), disk(root)), before, "{operation}");
        assert_eq!(entries(root), 0, "{operation}");
        assert!(root.join(".git").join(marker).exists(), "{operation}");
    }
}

#[test]
fn an_unresolved_conflict_is_refused() {
    let dir = committed(&["a", "b"]);
    let root = dir.path();
    git_in(root, &["checkout", "-q", "-b", "other"]);
    write(root, "a", "other\n");
    git_in(root, &["commit", "-q", "-a", "-m", "other"]);
    git_in(root, &["checkout", "-q", "main"]);
    write(root, "a", "main\n");
    git_in(root, &["commit", "-q", "-a", "-m", "main"]);
    assert!(git_text(root, &["merge", "other"]).is_err());
    // The conflict stays in the index with no merge left to finish.
    for marker in ["MERGE_HEAD", "MERGE_MSG", "MERGE_MODE"] {
        std::fs::remove_file(root.join(".git").join(marker)).unwrap();
    }
    write(root, "b", "staged\n");
    git_in(root, &["add", "b"]);
    refused(&dir, "a has an unresolved conflict");
}

/// Git follows a symbolic `refs/stash` as it stores the entry.
#[test]
fn a_stash_list_that_points_at_a_branch_is_left_alone() {
    for target in ["refs/heads/keep", "refs/heads/not-there"] {
        let dir = committed(&["a"]);
        let root = dir.path();
        git_in(root, &["branch", "keep"]);
        git_in(root, &["symbolic-ref", "refs/stash", target]);
        write(root, "a", "staged\n");
        git_in(root, &["add", "a"]);
        let branches = git_stdout(root, &["for-each-ref", "refs/heads"]);
        let error = stash(root).unwrap_err();
        assert!(error.contains(target), "{error}");
        assert_eq!(git_stdout(root, &["for-each-ref", "refs/heads"]), branches);
        assert_eq!(read(root, "a"), "staged\n");
    }
}

/// `a` is committed with twelve lines and `b` beside it.
fn lines() -> tempfile::TempDir {
    let dir = committed(&["a", "b"]);
    let root = dir.path();
    write(root, "a", "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n");
    git_in(root, &["commit", "-q", "-a", "-m", "lines"]);
    dir
}

#[test]
fn a_file_that_is_staged_and_differs_on_disk_is_refused() {
    let edits: [Change; 6] = [
        // Git can exit 0 on this and lose the later state of the file.
        ("a line moved after staging", &|root| {
            write(root, "a", "1\nTWO\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n");
            git_in(root, &["add", "a"]);
            write(root, "a", "1\n3\n4\n5\n6\n7\n8\n9\n10\n11\nTWO\n12\n");
        }),
        ("deleted on disk", &|root| {
            write(root, "a", "staged\n");
            git_in(root, &["add", "a"]);
            std::fs::remove_file(root.join("a")).unwrap();
        }),
        ("marked assume-unchanged and edited", &|root| {
            write(root, "a", "staged\n");
            git_in(root, &["add", "a"]);
            git_in(root, &["update-index", "--assume-unchanged", "a"]);
            write(root, "a", "disk\n");
        }),
        ("marked skip-worktree and edited", &|root| {
            write(root, "a", "staged\n");
            git_in(root, &["add", "a"]);
            git_in(root, &["update-index", "--skip-worktree", "a"]);
            write(root, "a", "disk\n");
        }),
        ("marked skip-worktree and not on disk", &|root| {
            write(root, "a", "staged\n");
            git_in(root, &["add", "a"]);
            git_in(root, &["update-index", "--skip-worktree", "a"]);
            std::fs::remove_file(root.join("a")).unwrap();
        }),
        ("new, then edited", &|root| {
            git_in(root, &["rm", "-q", "--cached", "a"]);
            git_in(root, &["commit", "-q", "-m", "untrack"]);
            git_in(root, &["add", "a"]);
            write(root, "a", "later\n");
        }),
    ];
    for (name, edit) in edits {
        let dir = lines();
        edit(dir.path());
        eprintln!("{name}");
        refused(&dir, "a is staged and also differs on disk");
    }
}

#[cfg(unix)]
#[test]
fn a_mode_changed_after_staging_is_refused() {
    use std::os::unix::fs::PermissionsExt;
    let dir = committed(&["a"]);
    let root = dir.path();
    git_in(root, &["config", "core.filemode", "true"]);
    write(root, "a", "staged\n");
    git_in(root, &["add", "a"]);
    std::fs::set_permissions(root.join("a"), std::fs::Permissions::from_mode(0o755)).unwrap();
    refused(&dir, "a is staged and also differs on disk");
}

/// Git saves the entry and then stops at each of these.
#[test]
fn something_in_the_place_of_a_staged_deletion_is_refused() {
    let places: [Place; 2] = [
        (
            "an ignored file at the path",
            "a is staged as deleted",
            &|root| {
                git_in(root, &["rm", "-q", "--cached", "a"]);
                write(root, ".git/info/exclude", "a\n");
            },
        ),
        (
            "an ignored file where its folder was",
            "d/t is staged as deleted",
            &|root| {
                git_in(root, &["rm", "-q", "-r", "d"]);
                write(root, ".git/info/exclude", "d\n");
                write(root, "d", "precious\n");
            },
        ),
    ];
    for (name, says, place) in places {
        let dir = committed(&["a", "d/t"]);
        place(dir.path());
        eprintln!("{name}");
        refused(&dir, says);
    }
}

#[cfg(unix)]
#[test]
fn a_link_where_the_folder_of_a_staged_deletion_was_is_refused() {
    let dir = committed(&["a", "d/t"]);
    let root = dir.path();
    let elsewhere = tempfile::tempdir().unwrap();
    write(elsewhere.path(), "other", "theirs\n");
    git_in(root, &["rm", "-q", "-r", "d"]);
    write(root, ".git/info/exclude", "d\n");
    std::os::unix::fs::symlink(elsewhere.path(), root.join("d")).unwrap();
    let error = stash(root).unwrap_err();
    assert!(error.contains("d/t is staged as deleted"), "{error}");
    assert_eq!(entries(root), 0);
    assert!(std::fs::symlink_metadata(root.join("d"))
        .unwrap()
        .is_symlink());
}

/// A repository in the folder `s`, staged as a submodule at its first commit,
/// with a second commit staged over it.
fn submodule() -> tempfile::TempDir {
    let dir = committed(&["a"]);
    let root = dir.path();
    let inner = root.join("s");
    std::fs::create_dir(&inner).unwrap();
    git_in(&inner, &["init", "-q"]);
    git_in(&inner, &["commit", "-q", "--allow-empty", "-m", "one"]);
    git_in(root, &["add", "s"]);
    git_in(root, &["commit", "-q", "-m", "submodule"]);
    git_in(&inner, &["commit", "-q", "--allow-empty", "-m", "two"]);
    git_in(root, &["add", "s"]);
    dir
}

#[test]
fn nothing_git_would_save_is_refused_before_git_runs() {
    refused(&committed(&["a"]), "Nothing is staged.");
    // Git says success here and saves nothing.
    refused(&submodule(), "Only submodules are staged");

    let dir = crate::test_support::git_repo();
    write(dir.path(), "a", "new\n");
    git_in(dir.path(), &["add", "a"]);
    refused(&dir, "no commit at HEAD");
}

fn push_args() -> [&'static str; 5] {
    ["stash", "push", "--staged", "-m", "part"]
}

/// The checks leave no known way to these, so the run is called without them.
#[test]
fn a_success_that_saved_nothing_is_reported() {
    let dir = submodule();
    let before = super::before(dir.path()).unwrap();
    let outcome = super::run_staged(dir.path(), &push_args(), "part", &before);
    let error = match outcome {
        Err(super::PushError::NothingSaved(error)) => error,
        other => panic!("{other:?}"),
    };
    assert!(
        error.message().starts_with("Git saved nothing."),
        "{error:?}"
    );
}

/// An entry that isn't this push's appeared, so the list can't show that none
/// was saved.
#[test]
fn a_success_with_no_entry_of_its_own_on_a_changed_list_is_not_called_nothing() {
    let dir = submodule();
    let root = dir.path();
    let before = super::before(root).unwrap();
    // Git makes no stash of a submodule alone, so the other entry is put
    // together: a stash is a commit on `HEAD` and on a commit of the index.
    let commit = |parents: &[&str]| {
        let mut args = vec!["commit-tree", "-m", "other"];
        for parent in parents {
            args.extend(["-p", parent]);
        }
        args.push("HEAD^{tree}");
        git_stdout(root, &args).trim().to_string()
    };
    let index = commit(&["HEAD"]);
    let other = commit(&["HEAD", &index]);
    git_in(root, &["stash", "store", "-m", "other", &other]);
    let outcome = super::run_staged(root, &push_args(), "part", &before);
    let error = match outcome {
        Err(super::PushError::Saved(error)) => error,
        other => panic!("{other:?}"),
    };
    assert!(
        error
            .message()
            .contains("couldn't tell whether something was saved"),
        "{error:?}"
    );
    assert!(!error.message().contains("Git saved nothing"), "{error:?}");
}

#[test]
fn a_failure_after_saving_names_the_entry_and_is_not_tried_again() {
    let dir = committed(&["a"]);
    let root = dir.path();
    write(root, "a", "staged\n");
    git_in(root, &["add", "a"]);
    write(root, "a", "later\n");
    let before = super::before(root).unwrap();
    let outcome = super::run_staged(root, &push_args(), "part", &before);
    let error = match outcome {
        Err(super::PushError::Saved(error)) => error,
        other => panic!("{other:?}"),
    };
    let entry = super::tip(root).unwrap().expect("git saved an entry");
    assert!(error.message().contains(&entry[..10]), "{error:?}");
    assert!(error
        .message()
        .contains("Trying again can save another entry."));
    assert_eq!(entries(root), 1);
    assert_eq!(read(root, "a"), "later\n");
}

#[test]
fn the_line_is_the_one_form_and_takes_no_other_option() {
    let words = |message: Option<&str>| -> Vec<String> {
        staged_only()
            .argv(message)
            .iter()
            .map(ToString::to_string)
            .collect()
    };
    assert_eq!(
        words(Some("mine")),
        ["git", "stash", "push", "--staged", "-m", "mine"]
    );
    for none in [None, Some(""), Some("  ")] {
        assert_eq!(words(none)[5], "Staged changes", "{none:?}");
    }

    let dir = committed(&["a"]);
    let root = dir.path();
    write(root, "a", "staged\n");
    git_in(root, &["add", "a"]);
    let with = |change: &dyn Fn(&mut StashSaveOptions)| {
        let mut options = staged_only();
        change(&mut options);
        GitWriter::stash_save_with(root.to_str().unwrap(), None, options).unwrap_err()
    };
    for error in [
        with(&|o| o.include_untracked = true),
        with(&|o| o.keep_index = true),
        with(&|o| o.paths = vec!["a".into()]),
    ] {
        assert!(error.message().contains("can't be combined"), "{error:?}");
    }
    assert_eq!(entries(root), 0);

    // With no message typed, the entry carries the one that stands in.
    GitWriter::stash_save_with(root.to_str().unwrap(), None, staged_only()).unwrap();
    assert!(git_stdout(root, &["stash", "list"])
        .trim_end()
        .ends_with("On main: Staged changes"));
}

#[test]
fn a_git_without_the_option_is_refused() {
    let git = |version: &str| GitPreflight {
        status: GitPreflightStatus::Ok,
        version: Some(format!("git version {version}")),
        message: None,
    };
    let error = super::require_git_for_staged(&git("2.34.1")).unwrap_err();
    assert!(error.message().contains("2.35"), "{error:?}");
    assert!(error.message().contains("this one is 2.34.1"), "{error:?}");
    super::require_git_for_staged(&git("2.35.0")).unwrap();

    let unread = GitPreflight {
        status: GitPreflightStatus::Broken,
        version: None,
        message: Some("The probe timed out.".into()),
    };
    let error = super::require_git_for_staged(&unread).unwrap_err();
    assert!(error.message().contains("couldn't tell"), "{error:?}");
    assert!(
        error.message().contains("The probe timed out."),
        "{error:?}"
    );
}

#[test]
fn a_line_a_filter_drops_is_not_stashed_away_with_what_is_staged() {
    let dir = committed(&["a"]);
    let root = dir.path();
    git_in(root, &["config", "filter.strip.clean", "sed /secret/d"]);
    write(root, ".git/info/attributes", "a filter=strip\n");
    write(root, "a", "staged\nsecret\n");
    git_in(root, &["add", "a"]);
    refused(&dir, "a holds something");
}

/// The comparison runs a filter's smudge command, which here commits: `HEAD`
/// moves while the checks run, every time and with no race.
#[test]
fn a_head_that_moves_during_the_checks_does_not_lose_the_entry() {
    let dir = committed(&["a"]);
    let root = dir.path();
    write(root, ".git/info/attributes", "a filter=moves\n");
    git_in(root, &["config", "filter.moves.clean", "cat"]);
    git_in(
        root,
        &[
            "config",
            "filter.moves.smudge",
            "test -e .git/moved || { : > .git/moved; git update-ref HEAD \
             \"$(git commit-tree -p HEAD -m moved 'HEAD^{tree}')\"; }; cat",
        ],
    );
    write(root, "a", "staged\n");
    git_in(root, &["add", "a"]);
    let head = || git_stdout(root, &["rev-parse", "HEAD"]);
    let before = head();
    stash(root).unwrap();
    assert_ne!(head(), before, "HEAD did not move");
    assert_eq!(entries(root), 1);
    assert_eq!(read(root, "a"), "base\n");
}
