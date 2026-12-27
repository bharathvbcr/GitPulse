// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use std::path::Path;

use super::*;
use crate::test_support::{git_in, trust_repo};

fn write(root: &Path, path: &str, text: &str) {
    let file = root.join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

fn read(root: &Path, path: &str) -> String {
    std::fs::read_to_string(root.join(path)).unwrap()
}

fn repo(files: &[&str]) -> tempfile::TempDir {
    let dir = crate::test_support::git_repo();
    git_in(dir.path(), &["config", "core.autocrlf", "false"]);
    for file in files {
        write(dir.path(), file, "base\n");
    }
    git_in(dir.path(), &["add", "-A"]);
    git_in(dir.path(), &["commit", "-q", "-m", "base"]);
    dir
}

fn root(dir: &tempfile::TempDir) -> &str {
    dir.path().to_str().unwrap()
}

fn shown(plan: &DiscardPlan) -> Vec<ShownFile> {
    plan.files
        .iter()
        .map(|file| ShownFile {
            path: file.path.clone(),
            token: file.token.clone(),
        })
        .collect()
}

fn allow(repo_path: &str, files: &[ShownFile]) -> Result<Discarded, CommandError> {
    discard_with(repo_path, files, |_, _| Ok(()), |_| Ok(())).map(|(_, done)| done)
}

fn paths(plan: &DiscardPlan) -> Vec<&str> {
    plan.files.iter().map(|file| file.path.as_str()).collect()
}

#[test]
fn takes_awkward_names_and_new_files_and_apply_brings_every_one_back() {
    let names = ["a b.txt", "café.txt", "-dash.txt", "star[1].txt"];
    let dir = repo(&[names[0], names[1], names[2], names[3], "gone.txt"]);
    for name in names {
        write(dir.path(), name, "edited\n");
    }
    std::fs::remove_file(dir.path().join("gone.txt")).unwrap();
    write(dir.path(), "sub dir/new ü.txt", "new\n");
    write(dir.path(), "-new", "new\n");

    let plan = plan(root(&dir), false).unwrap();
    assert_eq!(
        paths(&plan),
        [
            "-dash.txt",
            "-new",
            "a b.txt",
            "café.txt",
            "gone.txt",
            "star[1].txt",
            "sub dir/new ü.txt"
        ]
    );
    assert_eq!(plan.files[1].kind, DiscardKind::New);
    assert_eq!(plan.files[4].kind, DiscardKind::Deleted);

    let done = allow(root(&dir), &shown(&plan)).unwrap();
    assert_eq!((done.discarded, done.new_files), (7, 2));
    assert_eq!(done.remaining, Some(Vec::new()));
    assert!(done
        .stash_message
        .starts_with("Waylode discard: 7 files from "));
    for name in names {
        assert_eq!(read(dir.path(), name), "base\n");
    }
    assert_eq!(read(dir.path(), "gone.txt"), "base\n");
    assert!(!dir.path().join("-new").exists());
    assert!(!dir.path().join("sub dir/new ü.txt").exists());

    git_in(
        dir.path(),
        &["stash", "apply", "-q", done.stash_oid.as_deref().unwrap()],
    );
    for name in names {
        assert_eq!(read(dir.path(), name), "edited\n");
    }
    assert!(!dir.path().join("gone.txt").exists());
    assert_eq!(read(dir.path(), "-new"), "new\n");
    assert_eq!(read(dir.path(), "sub dir/new ü.txt"), "new\n");
}

#[test]
fn a_file_changed_after_the_list_stops_the_whole_discard() {
    let dir = repo(&["one.txt", "two.txt"]);
    write(dir.path(), "one.txt", "edited\n");
    write(dir.path(), "two.txt", "edited\n");
    let listed = shown(&plan(root(&dir), false).unwrap());
    write(dir.path(), "two.txt", "edited again\n");

    let error = allow(root(&dir), &listed).unwrap_err();
    assert!(error
        .message()
        .contains("two.txt changed after the list was shown"));
    assert_eq!(read(dir.path(), "one.txt"), "edited\n");
    assert_eq!(read(dir.path(), "two.txt"), "edited again\n");
    assert!(crate::engine::stash::tip(dir.path()).unwrap().is_none());
}

#[test]
fn a_file_made_after_the_list_is_not_touched() {
    let dir = repo(&["one.txt"]);
    write(dir.path(), "one.txt", "edited\n");
    let listed = shown(&plan(root(&dir), false).unwrap());
    write(dir.path(), "later.txt", "later\n");

    allow(root(&dir), &listed).unwrap();
    assert_eq!(read(dir.path(), "later.txt"), "later\n");
}

#[test]
fn only_the_checkout_that_was_listed_is_touched() {
    let dir = repo(&["one.txt"]);
    let parent = tempfile::TempDir::new().unwrap();
    let other = parent.path().join("other");
    git_in(
        dir.path(),
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "other",
            other.to_str().unwrap(),
        ],
    );
    trust_repo(&other);
    write(dir.path(), "one.txt", "main edit\n");
    write(&other, "one.txt", "other edit\n");

    let listed = plan(other.to_str().unwrap(), false).unwrap();
    assert!(listed.checkout.ends_with("other"));
    let done = allow(other.to_str().unwrap(), &shown(&listed)).unwrap();
    assert!(done.stash_message.ends_with("other"));
    assert_eq!(read(dir.path(), "one.txt"), "main edit\n");
    assert_eq!(read(&other, "one.txt"), "base\n");
    // The same list is not good for the other checkout.
    assert!(allow(root(&dir), &shown(&listed)).is_err());
    assert_eq!(read(dir.path(), "one.txt"), "main edit\n");
}

#[test]
fn a_refused_file_stops_the_whole_discard_and_is_named() {
    let dir = repo(&["one.txt"]);
    write(dir.path(), "one.txt", "edited\n");
    write(dir.path(), "folder/.env", "SECRET=1\n");
    let plan = plan(root(&dir), false).unwrap();
    assert_eq!(paths(&plan), ["folder/.env", "one.txt"]);

    let mut asked = Vec::new();
    let error = discard_with(
        root(&dir),
        &shown(&plan),
        |path, op| {
            asked.push((path.to_string(), op));
            if path.ends_with(".env") {
                Err(CommandError::from("secret paths are never writable"))
            } else {
                Ok(())
            }
        },
        |_| Ok(()),
    )
    .unwrap_err();
    assert_eq!(asked, [("folder/.env".to_string(), "delete")]);
    assert!(error.message().contains("folder/.env"));
    assert_eq!(read(dir.path(), "one.txt"), "edited\n");
    assert_eq!(read(dir.path(), "folder/.env"), "SECRET=1\n");
}

#[test]
fn a_refused_command_line_writes_nothing() {
    let dir = repo(&["one.txt"]);
    write(dir.path(), "one.txt", "edited\n");
    let listed = shown(&plan(root(&dir), false).unwrap());
    let mut judged = String::new();
    let result = discard_with(
        root(&dir),
        &listed,
        |_, _| Ok(()),
        |argv| {
            judged = argv.full().join(" ");
            Err::<(), _>(CommandError::from("no"))
        },
    );
    assert!(result.is_err());
    assert!(judged.starts_with("git stash push -u -m "));
    assert!(judged.ends_with("-- :(literal)one.txt"));
    assert_eq!(read(dir.path(), "one.txt"), "edited\n");
}

#[test]
fn files_git_cannot_give_back_exactly_are_left_and_named() {
    let dir = repo(&["both.txt", "ignored.log", "fine.txt"]);
    write(dir.path(), "both.txt", "staged\n");
    git_in(dir.path(), &["add", "both.txt"]);
    write(dir.path(), "both.txt", "staged and more\n");
    write(dir.path(), ".git/info/exclude", "*.log\n");
    write(dir.path(), "ignored.log", "edited\n");
    write(dir.path(), "fine.txt", "edited\n");

    let plan = plan(root(&dir), false).unwrap();
    assert_eq!(paths(&plan), ["fine.txt"]);
    let mut left: Vec<&str> = plan.left.iter().map(|file| file.path.as_str()).collect();
    left.sort_unstable();
    assert_eq!(left, ["both.txt", "ignored.log"]);

    allow(root(&dir), &shown(&plan)).unwrap();
    assert_eq!(read(dir.path(), "both.txt"), "staged and more\n");
    assert_eq!(read(dir.path(), "ignored.log"), "edited\n");
}

#[test]
fn staged_work_in_other_files_stays_staged() {
    let dir = repo(&["staged.txt", "one.txt"]);
    write(dir.path(), "staged.txt", "staged\n");
    git_in(dir.path(), &["add", "staged.txt"]);
    write(dir.path(), "one.txt", "edited\n");

    let plan = plan(root(&dir), false).unwrap();
    assert_eq!(paths(&plan), ["one.txt"]);
    let done = allow(root(&dir), &shown(&plan)).unwrap();
    assert!(done.holds_staged);
    let status = git_text(dir.path(), &["status", "--porcelain=v1"]).unwrap();
    assert_eq!(status, "M  staged.txt\n");
    git_in(
        dir.path(),
        &["stash", "apply", "-q", done.stash_oid.as_deref().unwrap()],
    );
    assert_eq!(read(dir.path(), "one.txt"), "edited\n");
}

#[test]
fn new_only_lists_new_files_and_keeps_ignored_ones() {
    let dir = repo(&["one.txt"]);
    write(dir.path(), "one.txt", "edited\n");
    write(dir.path(), ".git/info/exclude", "*.log\n");
    write(dir.path(), "kept.log", "log\n");
    write(dir.path(), "new.txt", "new\n");

    let plan = plan(root(&dir), true).unwrap();
    assert_eq!(paths(&plan), ["new.txt"]);
    allow(root(&dir), &shown(&plan)).unwrap();
    assert_eq!(read(dir.path(), "one.txt"), "edited\n");
    assert_eq!(read(dir.path(), "kept.log"), "log\n");
}

#[test]
fn too_many_files_are_refused_with_both_numbers() {
    let dir = repo(&["one.txt"]);
    for i in 0..=MAX_DISCARD_FILES {
        write(dir.path(), &format!("new-{i}"), "n\n");
    }
    let error = plan(root(&dir), false).unwrap_err();
    assert!(error.message().contains("201 files"));
    assert!(error.message().contains("at most 200"));

    let listed: Vec<ShownFile> = (0..=MAX_DISCARD_FILES)
        .map(|i| ShownFile {
            path: format!("new-{i}"),
            token: String::new(),
        })
        .collect();
    let error = allow(root(&dir), &listed).unwrap_err();
    assert!(error.message().contains("201 files"));
    assert!(dir.path().join("new-0").exists());
}

#[test]
fn names_too_long_for_one_command_are_refused_with_both_numbers() {
    let long = "n".repeat(200);
    let listed: Vec<ShownFile> = (0..100)
        .map(|i| ShownFile {
            path: format!("{long}-{i}"),
            token: String::new(),
        })
        .collect();
    let dir = repo(&["one.txt"]);
    let error = allow(root(&dir), &listed).unwrap_err();
    assert!(error.message().contains("100 selected files"));
    assert!(error.message().contains(&MAX_INDEX_ARGV_BYTES.to_string()));
}

#[test]
fn a_folder_is_listed_file_by_file_and_a_protected_one_keeps_them_all() {
    let dir = repo(&["one.txt"]);
    write(dir.path(), "new dir/.env", "SECRET=1\n");
    write(dir.path(), "new dir/deep/a.txt", "a\n");
    write(dir.path(), "new dirt.txt", "outside\n");
    assert!(is_folder(root(&dir), "new dir/").unwrap());
    assert!(!is_folder(root(&dir), "one.txt").unwrap());

    let files = in_folder(root(&dir), "new dir/").unwrap();
    let listed: Vec<&str> = files.iter().map(|file| file.path.as_str()).collect();
    assert_eq!(listed, ["new dir/.env", "new dir/deep/a.txt"]);

    let refused = discard_with(
        root(&dir),
        &files,
        |path, _| {
            if path.ends_with(".env") {
                Err(CommandError::from("secret"))
            } else {
                Ok(())
            }
        },
        |_| Ok(()),
    );
    assert!(refused.unwrap_err().message().contains("new dir/.env"));
    assert_eq!(read(dir.path(), "new dir/.env"), "SECRET=1\n");
    assert_eq!(read(dir.path(), "new dir/deep/a.txt"), "a\n");
}

#[test]
fn a_folder_with_a_file_that_cannot_be_taken_or_too_many_files_is_refused() {
    let dir = repo(&["sub/both.txt"]);
    write(dir.path(), "sub/both.txt", "staged\n");
    git_in(dir.path(), &["add", "-A"]);
    write(dir.path(), "sub/both.txt", "staged and more\n");
    write(dir.path(), "sub/new.txt", "new\n");
    let error = in_folder(root(&dir), "sub").unwrap_err();
    assert!(error.message().contains("sub/both.txt"));

    for i in 0..=MAX_DISCARD_FILES {
        write(dir.path(), &format!("many/{i}"), "n\n");
    }
    let error = in_folder(root(&dir), "many").unwrap_err();
    assert!(error.message().contains("201 files"));
    assert!(error.message().contains("at most 200"));
    assert!(in_folder(root(&dir), "absent").is_err());
}

#[test]
fn a_file_only_marked_to_be_added_refuses_the_whole_discard_and_is_named() {
    let dir = repo(&["one.txt"]);
    write(dir.path(), "one.txt", "edited\n");
    let listed = shown(&plan(root(&dir), false).unwrap());
    write(dir.path(), "marked.txt", "new\n");
    git_in(dir.path(), &["add", "-N", "marked.txt"]);

    for error in [
        plan(root(&dir), false).unwrap_err(),
        plan(root(&dir), true).unwrap_err(),
        allow(root(&dir), &listed).unwrap_err(),
    ] {
        assert!(error
            .message()
            .contains("marked.txt is only marked to be added"));
    }
    assert_eq!(read(dir.path(), "one.txt"), "edited\n");
}

#[test]
fn a_tracked_folder_replaced_by_a_file_is_left_and_named() {
    let dir = repo(&["d/f", "one.txt"]);
    std::fs::remove_dir_all(dir.path().join("d")).unwrap();
    write(dir.path(), "d", "a file\n");
    write(dir.path(), "one.txt", "edited\n");

    let plan = plan(root(&dir), false).unwrap();
    assert_eq!(paths(&plan), ["one.txt"]);
    let mut left: Vec<(&str, &str)> = plan
        .left
        .iter()
        .map(|file| (file.path.as_str(), file.reason.as_str()))
        .collect();
    left.sort_unstable();
    assert_eq!(
        left,
        [
            ("d", "it stands where a tracked folder was"),
            ("d/f", "a file now stands where its folder was"),
        ]
    );
    let done = allow(root(&dir), &shown(&plan)).unwrap();
    assert!(!done.holds_staged);
    assert_eq!(read(dir.path(), "d"), "a file\n");
}

#[test]
fn one_path_is_listed_alone_even_among_more_changes_than_a_discard_takes() {
    let dir = repo(&["one.txt", "two.txt"]);
    for i in 0..MAX_DISCARD_FILES {
        write(dir.path(), &format!("new-{i}"), "new\n");
    }
    write(dir.path(), "one.txt", "edited\n");
    assert!(plan(root(&dir), false).is_err());

    let one = plan_path(root(&dir), "one.txt").unwrap();
    assert_eq!(paths(&one), ["one.txt"]);
    assert!(one.left.is_empty());
    let clean = plan_path(root(&dir), "two.txt").unwrap();
    assert!(clean.files.is_empty() && clean.left.is_empty());
    assert!(plan_path(root(&dir), "../out").is_err());

    allow(root(&dir), &shown(&one)).unwrap();
    assert_eq!(read(dir.path(), "one.txt"), "base\n");
    assert!(dir.path().join("new-0").exists());
}

#[test]
fn a_folder_path_lists_its_own_files_only() {
    let dir = repo(&["one.txt"]);
    write(dir.path(), "one.txt", "edited\n");
    write(dir.path(), "sub/a.txt", "a\n");
    write(dir.path(), "sub/deep/b.txt", "b\n");
    write(dir.path(), "subway.txt", "no\n");
    for path in ["sub", "sub/"] {
        let plan = plan_path(root(&dir), path).unwrap();
        assert_eq!(paths(&plan), ["sub/a.txt", "sub/deep/b.txt"], "{path}");
    }
}

/// Where Git cannot save the file, the plan says so instead of failing: the
/// person can still discard it, told that there is no way back.
#[test]
fn a_path_git_cannot_stash_is_left_with_the_reason() {
    let left = |dir: &tempfile::TempDir, path: &str| {
        let plan = plan_path(root(dir), path).unwrap();
        assert!(plan.files.is_empty());
        assert_eq!(plan.left.len(), 1);
        assert_eq!(plan.left[0].path, path);
        plan.left[0].reason.clone()
    };

    let dir = repo(&["one.txt", "both.txt"]);
    write(dir.path(), "both.txt", "staged\n");
    git_in(dir.path(), &["add", "both.txt"]);
    write(dir.path(), "both.txt", "staged and more\n");
    write(dir.path(), "one.txt", "edited\n");
    assert_eq!(left(&dir, "both.txt"), "it has staged changes as well");

    write(dir.path(), "marked.txt", "new\n");
    git_in(dir.path(), &["add", "-N", "marked.txt"]);
    let reason = left(&dir, "one.txt");
    assert!(reason.starts_with("marked.txt is only marked"), "{reason}");

    let unborn = crate::test_support::git_repo();
    write(unborn.path(), "new.txt", "new\n");
    assert!(left(&unborn, "new.txt").contains("no commit yet"));

    let parked = crate::test_support::repo_parked_in_a_sequence(false);
    write(parked.path(), "new.txt", "new\n");
    let reason = left(&parked, "new.txt");
    assert!(reason.starts_with("Cannot stash while"), "{reason}");
}
