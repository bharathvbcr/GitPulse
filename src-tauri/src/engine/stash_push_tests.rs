// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What `git stash push` is refused for, with the real git.

use std::path::Path;

use crate::engine::git_cli::git_text;
use crate::engine::git_writer::{Autostash, GitWriter, StashSaveOptions};
use crate::procguard::LockedSpawn;
use crate::test_support::{git_in, git_repo};

/// A change made to a fixture, with the name a failure is reported under.
type Change<'a> = (&'a str, &'a dyn Fn(&Path));

/// Makes a fixture, and the paths chosen in it.
type Selection<'a> = (&'a dyn Fn() -> tempfile::TempDir, &'a [&'a str]);

/// Git settings, the command they are read for, and whether it would stash.
type Setting<'a> = (&'a [(&'a str, &'a str)], Autostash, bool);

pub(super) fn write(root: &Path, path: &str, text: &str) {
    let file = root.join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

/// A repository whose commit holds `files`, each with "base".
pub(super) fn committed(files: &[&str]) -> tempfile::TempDir {
    let dir = git_repo();
    let root = dir.path();
    git_in(root, &["config", "core.autocrlf", "false"]);
    for file in files {
        write(root, file, "base\n");
    }
    git_in(root, &["add", "-A"]);
    git_in(root, &["commit", "-q", "-m", "base"]);
    dir
}

/// `a` has a staged change and an unstaged one, `b` and `d/t` are committed.
fn half_staged() -> tempfile::TempDir {
    let dir = committed(&["a", "b", "d/t"]);
    let root = dir.path();
    write(root, "a", "staged\n");
    git_in(root, &["add", "a"]);
    write(root, "a", "staged\nunstaged\n");
    dir
}

pub(super) fn status(root: &Path) -> String {
    git_text(root, &["status", "--porcelain=v1", "--untracked-files=all"]).unwrap()
}

/// With "Include untracked files" on, as the form starts.
fn push(root: &Path, keep_index: bool, paths: &[&str]) -> Result<String, String> {
    push_with(root, true, keep_index, paths)
}

fn push_with(
    root: &Path,
    include_untracked: bool,
    keep_index: bool,
    paths: &[&str],
) -> Result<String, String> {
    let options = StashSaveOptions {
        include_untracked,
        keep_index,
        paths: paths.iter().map(ToString::to_string).collect(),
        staged_only: false,
    };
    GitWriter::stash_save_with(root.to_str().unwrap(), Some("part"), options)
        .map_err(|e| e.message().to_string())
}

#[test]
fn keeping_the_index_refuses_chosen_new_files_before_git_runs() {
    for chosen in [&["a", "n"][..], &["n"], &["a", "new dir"], &["new dir/n"]] {
        let dir = half_staged();
        write(dir.path(), "n", "new\n");
        write(dir.path(), "new dir/n", "new\n");
        let before = status(dir.path());

        let error = push(dir.path(), true, chosen).unwrap_err();
        assert!(error.starts_with("Nothing was stashed."), "{error}");
        assert!(error.contains("Leave out \"Keep staged changes\" or the new files"));
        assert_eq!(status(dir.path()), before);
        assert!(super::tip(dir.path()).unwrap().is_none());
    }
}

/// What the refusal must not catch: Git takes each of these.
#[test]
fn keeping_the_index_still_takes_what_git_can() {
    let dir = half_staged();
    write(dir.path(), "d/t", "edited\n");
    write(dir.path(), "d/n", "new\n");
    write(dir.path(), "added", "new\n");
    git_in(dir.path(), &["add", "added"]);
    push(dir.path(), true, &["a", "d", "added"]).unwrap();
    assert!(!dir.path().join("d/n").exists());

    let dir = half_staged();
    write(dir.path(), "n", "new\n");
    push(dir.path(), true, &[]).unwrap();
    assert!(!dir.path().join("n").exists());

    let dir = half_staged();
    write(dir.path(), "n", "new\n");
    push(dir.path(), false, &["a", "n"]).unwrap();
    assert!(!dir.path().join("n").exists());
}

/// A tracked file in an ignored folder makes `git stash push -u` save the
/// entry and then fail.
#[test]
fn a_push_that_fails_after_saving_names_the_entry_and_promises_no_command_to_apply_it() {
    let dir = committed(&["a", "build/f"]);
    write(dir.path(), ".git/info/exclude", "build/\n");
    write(dir.path(), "a", "edited\n");
    write(dir.path(), "build/f", "edited\n");

    let error = push(dir.path(), false, &["build/f", "a"]).unwrap_err();
    let entry = super::tip(dir.path()).unwrap().expect("git saved an entry");
    assert!(error.contains("\"On main: part\""), "{error}");
    assert!(error.contains("nothing in it is lost"));
    assert!(error.contains(&format!(
        "git stash show -p --include-untracked {}",
        &entry[..10]
    )));
    assert!(!error.contains("stash apply"));
}

/// Every file and link below `root` with its content, `.git` at the top aside.
pub(super) fn disk(root: &Path) -> Vec<(String, String)> {
    fn walk(root: &Path, folder: &Path, found: &mut Vec<(String, String)>) {
        for entry in std::fs::read_dir(folder).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if folder == root && entry.file_name() == ".git" {
                continue;
            }
            if entry.file_type().unwrap().is_dir() {
                walk(root, &path, found);
            } else {
                let name = path.strip_prefix(root).unwrap().to_string_lossy();
                let text = String::from_utf8_lossy(&std::fs::read(&path).unwrap()).into_owned();
                found.push((name.replace('\\', "/"), text));
            }
        }
    }
    let mut found = Vec::new();
    walk(root, root, &mut found);
    found.sort();
    found
}

/// `p`, `d/f` and `a` committed, `*.ig` ignored, `a` edited, then `change`.
fn swapped(change: &dyn Fn(&Path)) -> tempfile::TempDir {
    let dir = committed(&["a", "d/f", "p"]);
    let root = dir.path();
    write(root, ".git/info/exclude", "*.ig\nignored\n");
    write(root, "a", "edited\n");
    change(root);
    dir
}

/// Refused, with the disk as it was and no entry.
fn refuses(dir: &tempfile::TempDir, include_untracked: bool, paths: &[&str], place: &str) {
    let root = dir.path();
    let before = disk(root);
    let error = push_with(root, include_untracked, false, paths).unwrap_err();
    assert!(
        error.starts_with(&format!("Nothing was stashed. {place}")),
        "{paths:?}: {error}"
    );
    assert!(error.contains("or stage and commit the change"), "{error}");
    assert!(!error.contains("whole working tree"), "{error}");
    assert!(error.chars().count() <= 240, "{error}");
    assert_eq!(disk(root), before, "{paths:?}");
    assert!(super::tip(root).unwrap().is_none(), "{paths:?}");
}

/// Refused for a selection and for the whole tree.
#[test]
fn a_folder_where_git_has_a_file_stops_every_stash() {
    let changes: [Change; 7] = [
        ("new file", &|root| {
            std::fs::remove_file(root.join("p")).unwrap();
            write(root, "p/x", "new\n");
        }),
        ("ignored only", &|root| {
            std::fs::remove_file(root.join("p")).unwrap();
            write(root, "p/y.ig", "kept nowhere\n");
        }),
        ("ignored beside new", &|root| {
            std::fs::remove_file(root.join("p")).unwrap();
            write(root, "p/x", "new\n");
            write(root, "p/y.ig", "kept nowhere\n");
        }),
        ("its own repository", &|root| {
            std::fs::remove_file(root.join("p")).unwrap();
            write(root, "p/z", "kept nowhere\n");
            git_in(&root.join("p"), &["init", "-q"]);
        }),
        ("staged removal", &|root| {
            git_in(root, &["rm", "-q", "p"]);
            write(root, "p/y.ig", "kept nowhere\n");
        }),
        ("staged file to folder", &|root| {
            git_in(root, &["rm", "-q", "p"]);
            write(root, "p/x", "new\n");
            git_in(root, &["add", "p/x"]);
            write(root, "p/y.ig", "kept nowhere\n");
        }),
        ("unseen by status", &|root| {
            git_in(root, &["update-index", "--assume-unchanged", "p"]);
            std::fs::remove_file(root.join("p")).unwrap();
            write(root, "p/x", "new\n");
        }),
    ];
    for (name, change) in changes {
        for include_untracked in [false, true] {
            for chosen in [&[][..], &["p", "a"]] {
                // With `-u` the path the index no longer has is refused first,
                // with its own message.
                if include_untracked && name == "staged removal" && !chosen.is_empty() {
                    continue;
                }
                eprintln!("{name} untracked={include_untracked} {chosen:?}");
                refuses(
                    &swapped(change),
                    include_untracked,
                    chosen,
                    "p is now a folder",
                );
            }
        }
    }
}

#[test]
fn a_file_where_git_has_a_folder_stops_every_stash() {
    let changes: [&dyn Fn(&Path); 3] = [
        &|root| {
            std::fs::remove_dir_all(root.join("d")).unwrap();
            write(root, "d", "file\n");
        },
        &|root| {
            git_in(root, &["rm", "-q", "-r", "d"]);
            write(root, "d", "file\n");
        },
        &|root| {
            git_in(root, &["rm", "-q", "-r", "d"]);
            write(root, ".git/info/exclude", "d\n");
            write(root, "d", "kept nowhere\n");
        },
    ];
    for change in changes {
        for include_untracked in [false, true] {
            refuses(&swapped(change), include_untracked, &[], "d is now a file");
        }
    }
    for change in &changes[..2] {
        refuses(&swapped(change), true, &["d", "a"], "d is now a file");
    }
}

/// A swap that is not chosen is left alone, and so is a new file chosen inside
/// it. Looked at on the disk and in the entry.
#[test]
fn a_swap_outside_the_selection_stays_on_the_disk() {
    let change = |root: &Path| {
        std::fs::remove_file(root.join("p")).unwrap();
        write(root, "p/x", "new\n");
        write(root, "p/y.ig", "kept nowhere\n");
    };
    let holds = |root: &Path, spec: &str, text: &str| {
        assert_eq!(git_text(root, &["show", spec]).unwrap(), text, "{spec}");
    };

    let dir = swapped(&change);
    push_with(dir.path(), false, false, &["a"]).unwrap();
    holds(dir.path(), "stash@{0}:a", "edited\n");
    assert_eq!(
        disk(dir.path()),
        [
            ("a", "base\n"),
            ("d/f", "base\n"),
            ("p/x", "new\n"),
            ("p/y.ig", "kept nowhere\n")
        ]
        .map(|(p, t)| (p.to_string(), t.to_string()))
    );

    let dir = swapped(&change);
    push_with(dir.path(), true, false, &["p/x", "a"]).unwrap();
    holds(dir.path(), "stash@{0}:a", "edited\n");
    holds(dir.path(), "stash@{0}^3:p/x", "new\n");
    assert_eq!(
        disk(dir.path()),
        [
            ("a", "base\n"),
            ("d/f", "base\n"),
            ("p/y.ig", "kept nowhere\n")
        ]
        .map(|(p, t)| (p.to_string(), t.to_string()))
    );
}

/// An empty folder holds nothing to lose.
#[test]
fn an_empty_folder_where_git_has_a_file_is_stashed_over() {
    let dir = swapped(&|root| {
        std::fs::remove_file(root.join("p")).unwrap();
        std::fs::create_dir(root.join("p")).unwrap();
    });
    push_with(dir.path(), true, false, &[]).unwrap();
    assert!(dir.path().join("p").is_file());
}

#[test]
fn with_untracked_files_a_path_the_index_has_nothing_at_is_refused() {
    let removed = || {
        let dir = committed(&["a", "b"]);
        git_in(dir.path(), &["rm", "-q", "b"]);
        write(dir.path(), "a", "edited\n");
        dir
    };
    let unindexed = || {
        let dir = committed(&["a", "b"]);
        git_in(dir.path(), &["rm", "-q", "--cached", "b"]);
        write(dir.path(), "a", "edited\n");
        dir
    };
    let refused: [Selection; 3] = [
        (&removed, &["b", "a"]),
        (&removed, &["absent", "a"]),
        (&unindexed, &["b"]),
    ];
    for (make, chosen) in refused {
        let dir = make();
        let before = status(dir.path());
        let error = push(dir.path(), false, chosen).unwrap_err();
        assert!(
            error.starts_with("Nothing was stashed."),
            "{chosen:?}: {error}"
        );
        assert_eq!(status(dir.path()), before);
        assert!(super::tip(dir.path()).unwrap().is_none());
    }
    // Beside a file the index has, Git takes it.
    push(unindexed().path(), false, &["b", "a"]).unwrap();
}

/// Another checkout can stash between the two readings of the list.
#[test]
fn only_an_entry_of_this_checkout_is_taken_for_the_push_s_own() {
    use super::{before, made_since, Made};
    let dir = committed(&["a"]);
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
    // Different content in each checkout, so that two entries are two commits.
    let stash = |root: &Path, message: &str| {
        write(root, "a", &format!("edited in {}\n", root.display()));
        git_in(root, &["stash", "push", "-q", "-m", message]);
    };

    let was = before(dir.path()).unwrap();
    stash(&other, "part");
    assert_eq!(
        made_since(dir.path(), &was, Some("part")).unwrap(),
        Made::Nothing
    );
    stash(dir.path(), "  part ");
    let own = super::tip(dir.path()).unwrap().unwrap();
    stash(&other, "part");
    assert_eq!(
        made_since(dir.path(), &was, Some("part")).unwrap(),
        Made::One(own)
    );
    assert_eq!(made_since(dir.path(), &was, None).unwrap(), Made::Nothing);

    // Two detached checkouts at one commit write the same subject.
    git_in(dir.path(), &["checkout", "-q", "--detach"]);
    git_in(&other, &["checkout", "-q", "--detach"]);
    let was = before(dir.path()).unwrap();
    stash(dir.path(), "same");
    stash(&other, "same");
    assert_eq!(
        made_since(dir.path(), &was, Some("same")).unwrap(),
        Made::Unsure
    );
}

#[test]
fn a_push_that_saves_nothing_says_only_what_git_said() {
    let dir = half_staged();
    write(dir.path(), "marked", "new\n");
    git_in(dir.path(), &["add", "-N", "marked"]);
    let error = push(dir.path(), false, &["a"]).unwrap_err();
    assert!(!error.contains("stash entry"), "{error}");
    assert!(super::tip(dir.path()).unwrap().is_none());
}

/// Git exits 0 and prints "No local changes to save" for each of these.
#[test]
fn a_stash_that_finds_nothing_to_save_is_no_success() {
    let nothing = "Nothing was stashed. Git found no local changes to save.";
    let dir = committed(&["a", "b"]);
    let root = dir.path();
    assert_eq!(push(root, false, &[]).unwrap_err(), nothing);

    write(root, "b", "edited\n");
    assert_eq!(push(root, false, &["a"]).unwrap_err(), nothing);
    assert!(super::tip(root).unwrap().is_none());

    // The same words as a message, on an entry that was made.
    let message = Some("No local changes to save");
    GitWriter::stash_save(root.to_str().unwrap(), message).unwrap();
    assert!(super::tip(root).unwrap().is_some());
}

/// A whole-tree push is refused for a marked file. A selection is not, and
/// neither is a skip-worktree mark.
#[test]
fn a_whole_tree_stash_refuses_an_edit_marked_assume_unchanged() {
    let marked = |mark: &str, text: &str| {
        let dir = committed(&["a", "p"]);
        write(dir.path(), "p", text);
        git_in(dir.path(), &["update-index", mark, "p"]);
        write(dir.path(), "a", "edited\n");
        dir
    };
    let read = |root: &Path| std::fs::read_to_string(root.join("p")).unwrap();

    for include_untracked in [false, true] {
        let dir = marked("--assume-unchanged", "local\n");
        let before = disk(dir.path());
        let error = push_with(dir.path(), include_untracked, false, &[]).unwrap_err();
        assert!(
            error.starts_with("Nothing was stashed. p is marked assume-unchanged"),
            "{error}"
        );
        assert!(error.contains("update-index --no-assume-unchanged"));
        assert_eq!(disk(dir.path()), before);
        assert!(super::tip(dir.path()).unwrap().is_none());
    }

    let dir = marked("--assume-unchanged", "local\n");
    push_with(dir.path(), true, false, &["a"]).unwrap();
    assert_eq!(read(dir.path()), "local\n");

    let dir = marked("--skip-worktree", "local\n");
    push_with(dir.path(), true, false, &[]).unwrap();
    assert_eq!(read(dir.path()), "local\n");

    // Marked, and as Git has it: nothing to lose.
    let dir = marked("--assume-unchanged", "base\n");
    push_with(dir.path(), true, false, &[]).unwrap();
}

/// The same refusal for one file.
#[test]
fn discarding_one_file_deletes_nothing_that_took_its_place() {
    let refuses = |change: &dyn Fn(&Path), path: &str, place: &str| {
        let dir = swapped(change);
        let before = disk(dir.path());
        let error = GitWriter::discard_changes(dir.path().to_str().unwrap(), path)
            .unwrap_err()
            .message()
            .to_string();
        assert!(
            error.starts_with(&format!("Nothing was discarded: {place}")),
            "{path}: {error}"
        );
        assert_eq!(disk(dir.path()), before, "{path}");
    };
    let file_for_folder = |root: &Path| {
        std::fs::remove_dir_all(root.join("d")).unwrap();
        write(root, "d", "kept nowhere\n");
    };
    refuses(&file_for_folder, "d/f", "d is now a file");
    refuses(&file_for_folder, "d", "d is now a file");
    let folder_for_file = |root: &Path| {
        std::fs::remove_file(root.join("p")).unwrap();
        write(root, "p/y.ig", "kept nowhere\n");
    };
    refuses(&folder_for_file, "p", "p is now a folder");
}

/// The settings, as `git pull` and `git merge` read them on Git 2.54 and 2.56.
#[test]
fn a_pull_or_merge_is_refused_only_where_it_would_stash_first() {
    const MERGE: Autostash = Autostash::Merge;
    const PULL: Autostash = Autostash::Pull { rebase: None };
    const PULL_REBASE: Autostash = Autostash::Pull { rebase: Some(true) };
    const MERGE_ON: (&str, &str) = ("merge.autostash", "true");
    const REBASE_ON: (&str, &str) = ("rebase.autostash", "true");
    const OPTIONS: &str = "branch.main.mergeoptions";
    let rows: [Setting; 16] = [
        (&[], MERGE, false),
        (&[MERGE_ON], MERGE, true),
        (&[REBASE_ON], MERGE, false),
        (&[(OPTIONS, "--autostash")], MERGE, true),
        (&[MERGE_ON, (OPTIONS, "--no-autostash")], MERGE, false),
        (&[("pull.autostash", "true")], MERGE, false),
        (&[MERGE_ON], PULL, true),
        (&[MERGE_ON], PULL_REBASE, false),
        (&[REBASE_ON], PULL_REBASE, true),
        (&[REBASE_ON], PULL, false),
        (&[REBASE_ON, ("pull.rebase", "merges")], PULL, true),
        (&[REBASE_ON, ("branch.main.rebase", "true")], PULL, true),
        (
            &[
                MERGE_ON,
                ("pull.rebase", "true"),
                ("branch.main.rebase", "false"),
            ],
            PULL,
            true,
        ),
        (&[("pull.autostash", "true")], PULL, true),
        (&[MERGE_ON, ("pull.autostash", "false")], PULL, false),
        (
            &[REBASE_ON, ("pull.autostash", "false")],
            PULL_REBASE,
            false,
        ),
    ];
    for (settings, how, on) in rows {
        let dir = swapped(&|root| {
            std::fs::remove_file(root.join("p")).unwrap();
            write(root, "p/y.ig", "kept nowhere\n");
        });
        for (key, value) in settings {
            git_in(dir.path(), &["config", key, value]);
        }
        let asked = GitWriter::refuse_autostash_loss(dir.path(), how, "Nothing was merged");
        assert_eq!(asked.is_err(), on, "{settings:?} {how:?}");
        if let Err(error) = asked {
            assert!(
                error
                    .message()
                    .starts_with("Nothing was merged. With autostash on, p is now a folder"),
                "{}",
                error.message()
            );
        }
    }
}

#[test]
fn merge_and_pull_refuse_before_git_runs() {
    use crate::engine::git_writer::MergeMode;
    let dir = swapped(&|root| {
        std::fs::remove_file(root.join("p")).unwrap();
        write(root, "p/y.ig", "kept nowhere\n");
    });
    let root = dir.path();
    git_in(root, &["config", "merge.autostash", "true"]);
    git_in(root, &["config", "pull.autostash", "true"]);
    git_in(root, &["branch", "side"]);
    let before = disk(root);
    let path = root.to_str().unwrap();
    for mode in [
        MergeMode::Default,
        MergeMode::FfOnly,
        MergeMode::NoFf,
        MergeMode::Squash,
    ] {
        let error = GitWriter::merge_branch(path, "side", mode, &mut |_| Ok(())).unwrap_err();
        assert!(
            error.message().starts_with("Nothing was merged."),
            "{mode:?}: {}",
            error.message()
        );
    }
    let error = GitWriter::pull_planned(path, &["pull".to_string()]).unwrap_err();
    assert!(
        error.message().starts_with("Nothing was pulled."),
        "{}",
        error.message()
    );
    // Asked for in the command itself, whatever the settings say.
    git_in(root, &["config", "merge.autostash", "false"]);
    git_in(root, &["config", "pull.autostash", "false"]);
    let args = ["pull", "--ff-only", "--autostash"].map(String::from);
    let error = GitWriter::pull_planned(path, &args).unwrap_err();
    assert!(
        error
            .message()
            .starts_with("Nothing was pulled. With autostash on, p is now a folder"),
        "{}",
        error.message()
    );
    assert_eq!(disk(root), before);
}

/// The advice is at the end, and the screen cuts a message after 240
/// characters.
#[test]
fn a_long_path_is_shortened_so_that_the_advice_is_never_cut_off() {
    let long = format!(
        "{}/{}",
        "a-rather-long-folder-name".repeat(3),
        "settings.local.json"
    );
    let other = format!("z-{long}");
    let dir = committed(&[&long, &other]);
    let root = dir.path();
    git_in(root, &["config", "merge.autostash", "true"]);

    for path in [&long, &other] {
        write(root, path, "local\n");
        git_in(root, &["update-index", "--assume-unchanged", path]);
    }
    let marked = push_with(root, true, false, &[]).unwrap_err();
    assert!(marked.ends_with("--no-assume-unchanged <file>"), "{marked}");

    for path in [&long, &other] {
        std::fs::remove_file(root.join(path)).unwrap();
        write(root, &format!("{path}/x"), "new\n");
    }
    let swapped =
        GitWriter::refuse_autostash_loss(root, Autostash::Merge, "The branch was not updated")
            .unwrap_err()
            .message()
            .to_string();
    assert!(
        swapped.ends_with("or stage and commit the change."),
        "{swapped}"
    );

    for error in [marked, swapped] {
        assert!(error.contains('\u{2026}'), "{error}");
        assert!(error.contains("(and 1 more)"), "{error}");
        assert!(error.contains(".local.json"), "{error}");
        assert!(
            error.chars().count() <= 240,
            "{}: {error}",
            error.chars().count()
        );
    }
}

/// Every ref and what `HEAD` is on.
fn branches(root: &Path) -> String {
    let refs = git_text(root, &["for-each-ref", "refs/heads"]).unwrap();
    let head = git_text(root, &["rev-parse", "--symbolic-full-name", "HEAD"]).unwrap();
    format!("{refs}{head}")
}

/// Git writes a stash through a symbolic `refs/stash`: it moves the branch it
/// points at, and deletes it when that is the current one.
#[test]
fn a_stash_list_that_points_at_a_branch_stops_a_stash_and_a_discard() {
    for target in ["refs/heads/keep", "refs/heads/main", "refs/heads/not-there"] {
        let dir = committed(&["a"]);
        let root = dir.path();
        git_in(root, &["branch", "keep"]);
        git_in(root, &["symbolic-ref", "refs/stash", target]);
        write(root, "a", "edited\n");
        let before = (branches(root), status(root), disk(root));

        let error = push(root, false, &[]).unwrap_err();
        assert!(error.starts_with("Nothing was stashed."), "{error}");
        assert!(error.contains(target), "{error}");
        assert_eq!(
            (branches(root), status(root), disk(root)),
            before,
            "{target}"
        );

        let path = root.to_str().unwrap();
        let shown: Vec<_> = crate::engine::discard::plan(path, false)
            .unwrap()
            .files
            .into_iter()
            .map(|file| crate::engine::discard::ShownFile {
                path: file.path,
                token: file.token,
            })
            .collect();
        let error = crate::engine::discard::discard_with(path, &shown, |_, _| Ok(()), |_| Ok(()))
            .unwrap_err();
        assert!(error.message().contains(target), "{error:?}");
        assert_eq!(
            (branches(root), status(root), disk(root)),
            before,
            "{target}"
        );
    }
}

#[test]
fn a_stash_git_would_make_by_itself_is_refused_at_a_pointer() {
    let dir = committed(&["a"]);
    let root = dir.path();
    git_in(root, &["branch", "keep"]);
    git_in(root, &["symbolic-ref", "refs/stash", "refs/heads/keep"]);
    GitWriter::refuse_autostash_loss(root, Autostash::Merge, "Nothing was merged").unwrap();
    git_in(root, &["config", "merge.autostash", "true"]);
    let error =
        GitWriter::refuse_autostash_loss(root, Autostash::Merge, "Nothing was merged").unwrap_err();
    assert!(error.message().contains("refs/heads/keep"), "{error:?}");
}

/// A rebase that stashed by itself puts the changes on the list if they don't
/// apply again.
#[test]
fn going_on_with_an_operation_that_autostashed_is_refused_at_a_pointer() {
    let dir = committed(&["a", "c"]);
    let root = dir.path();
    git_in(root, &["checkout", "-q", "-b", "other"]);
    write(root, "a", "other\n");
    git_in(root, &["commit", "-q", "-a", "-m", "other"]);
    git_in(root, &["checkout", "-q", "main"]);
    write(root, "a", "main\n");
    git_in(root, &["commit", "-q", "-a", "-m", "main"]);
    write(root, "c", "dirty\n");
    assert!(git_text(root, &["rebase", "--autostash", "other"]).is_err());
    assert!(root.join(".git/rebase-merge/autostash").exists());
    git_in(root, &["branch", "keep"]);
    git_in(root, &["symbolic-ref", "refs/stash", "refs/heads/keep"]);
    let before = branches(root);

    let error = crate::engine::repo_op::run_action_with(
        root.to_str().unwrap(),
        crate::engine::repo_op::OperationAction::Abort,
        |_| Ok(()),
    )
    .map(|((), printed)| printed)
    .unwrap_err();
    assert!(error.message().contains("refs/heads/keep"), "{error:?}");
    assert!(root.join(".git/rebase-merge/autostash").exists());
    assert_eq!(branches(root), before);
}

/// With a lock on `HEAD`, Git saves the entry, resets the files and fails. A
/// second try finds nothing to save and says success.
#[test]
fn a_push_that_fails_on_a_lock_is_not_tried_again() {
    let dir = committed(&["a"]);
    let root = dir.path();
    write(root, "a", "edited\n");
    write(root, ".git/HEAD.lock", "");
    let args = ["stash", "push", "-m", "part"];
    let outcome = super::push(root, &args, &[], Some("part"));
    let error = match outcome {
        Err(super::PushError::Saved(error)) => error,
        other => panic!("{other:?}"),
    };
    assert!(error.message().contains("HEAD.lock"), "{error:?}");
    assert_eq!(
        git_text(root, &["stash", "list"]).unwrap().lines().count(),
        1
    );
}

#[test]
fn the_setting_for_whitespace_does_not_reach_a_stash_of_a_selection() {
    for setting in ["fix", "error"] {
        let dir = committed(&["a"]);
        let root = dir.path();
        write(root, "a", "trailing   \n");
        git_in(root, &["commit", "-q", "-a", "-m", "blanks"]);
        git_in(root, &["config", "apply.whitespace", setting]);
        write(root, "a", "changed\n");
        push(root, false, &["a"]).unwrap_or_else(|e| panic!("{setting}: {e}"));
        assert_eq!(
            std::fs::read_to_string(root.join("a")).unwrap(),
            "trailing   \n",
            "{setting}"
        );
    }
}

/// `a`, `b` and `u` have a filter whose clean step drops lines with "secret".
/// `a` and `b` are committed, and `b` is edited.
fn stripping() -> tempfile::TempDir {
    let dir = committed(&["a", "b"]);
    let root = dir.path();
    git_in(root, &["config", "filter.strip.clean", "sed /secret/d"]);
    write(
        root,
        ".git/info/attributes",
        "a filter=strip\nb filter=strip\nu filter=strip\n",
    );
    write(root, "b", "edited\n");
    dir
}

#[test]
fn a_line_a_filter_drops_is_not_stashed_away() {
    type Stripped<'a> = (&'a str, &'a [&'a str]);
    let cases: [Stripped; 4] = [("a", &[]), ("a", &["a"]), ("u", &[]), ("u", &["b", "u"])];
    for (file, chosen) in cases {
        let dir = stripping();
        let root = dir.path();
        write(root, file, "edited\nsecret\n");
        let before = (status(root), disk(root));
        let error = push(root, false, chosen).unwrap_err();
        assert!(
            error.starts_with(&format!("Nothing was stashed. {file} holds something")),
            "{file} {chosen:?}: {error}"
        );
        assert_eq!((status(root), disk(root)), before, "{file} {chosen:?}");
        assert!(super::tip(root).unwrap().is_none());
    }

    // Files the stash leaves alone don't stop it.
    let dir = stripping();
    write(dir.path(), "a", "edited\nsecret\n");
    push(dir.path(), false, &["b"]).unwrap();
    let dir = stripping();
    write(dir.path(), "u", "edited\nsecret\n");
    push_with(dir.path(), false, false, &[]).unwrap();
}

#[test]
fn a_filter_that_brings_the_file_back_does_not_stop_a_stash() {
    let dir = committed(&["a"]);
    let root = dir.path();
    git_in(root, &["config", "filter.case.clean", "tr a-z A-Z"]);
    git_in(root, &["config", "filter.case.smudge", "tr A-Z a-z"]);
    write(root, ".git/info/attributes", "a filter=case\n");
    write(root, "a", "edited\n");
    push(root, false, &[]).unwrap();
}

#[test]
fn a_file_too_large_to_compare_is_refused_for_that_reason() {
    let dir = stripping();
    let root = dir.path();
    write(root, "a", &large());
    let error = push(root, false, &[]).unwrap_err();
    assert!(error.contains("a is too large to check"), "{error}");
    assert!(super::tip(root).unwrap().is_none());
}

#[test]
fn only_files_that_are_compared_count_toward_the_limit() {
    for compared in [false, true] {
        let dir = committed(&["a"]);
        let root = dir.path();
        write(root, ".git/info/attributes", "*.f filter=count\n");
        if compared {
            git_in(root, &["config", "filter.count.clean", "cat"]);
        }
        for n in 0..=super::MAX_FILTERED_FILES {
            write(root, &format!("{n}.f"), "new\n");
        }
        match push(root, false, &[]) {
            Ok(_) => assert!(!compared),
            Err(error) => assert!(compared && error.contains("too many to compare"), "{error}"),
        }
    }
}

/// One byte more than is compared.
fn large() -> String {
    "x".repeat(usize::try_from(super::MAX_FILTERED_BYTES).unwrap() + 1)
}

/// The settings `git lfs install` writes, `--skip-smudge` included.
const LFS_SKIP: [(&str, &str); 4] = [
    ("filter.lfs.clean", "git-lfs clean -- %f"),
    ("filter.lfs.smudge", "git-lfs smudge --skip -- %f"),
    ("filter.lfs.process", "git-lfs filter-process --skip"),
    ("filter.lfs.required", "true"),
];

#[test]
fn a_filter_is_compared_unless_it_is_known_to_drop_nothing() {
    type Filter<'a> = (&'a str, &'a [(&'a str, &'a str)], bool);
    let cases: [Filter; 13] = [
        ("none", &[], false),
        ("only-smudge", &[("smudge", "cat")], false),
        ("empty", &[("clean", "")], false),
        ("lfs", &[("clean", "git-lfs clean -- %f")], false),
        (
            "lfs",
            &[
                ("clean", "git-lfs clean -- %f"),
                ("process", "git-lfs filter-process"),
            ],
            false,
        ),
        (
            "lfs",
            &[
                ("clean", "git-lfs clean -- %f"),
                ("process", "git-lfs filter-process --skip"),
            ],
            false,
        ),
        // Git takes `process` first, so this one decides.
        (
            "lfs",
            &[("clean", "git-lfs clean -- %f"), ("process", "./own")],
            true,
        ),
        ("lfs", &[("clean", "sed /secret/d")], true),
        ("other", &[("clean", "git-lfs clean -- %f")], true),
        ("git-crypt", &[("clean", "\"git-crypt\" clean")], false),
        (
            "git-crypt-ci",
            &[("clean", "git-crypt clean --key-name=ci")],
            false,
        ),
        ("git-crypt", &[("clean", "git-crypt clean; sed d")], true),
        ("strip", &[("process", "./own")], true),
    ];
    for (name, settings, compared) in cases {
        let dir = committed(&["a"]);
        for (key, value) in settings {
            git_in(
                dir.path(),
                &["config", &format!("filter.{name}.{key}"), value],
            );
        }
        assert_eq!(
            super::filter_needs_comparing(dir.path(), name),
            compared,
            "{name} {settings:?}"
        );
    }

    let dir = committed(&["a"]);
    git_in(
        dir.path(),
        &["config", "filter.lfs.clean", "git-lfs clean -- %f"],
    );
    git_in(dir.path(), &["config", "lfs.extension.x.clean", "x %f"]);
    assert!(super::filter_needs_comparing(dir.path(), "lfs"));
}

/// Git LFS as `--skip-smudge` sets it up: what is compared would be a pointer,
/// and never the content. No program runs for the decision.
#[test]
fn a_large_file_of_git_lfs_is_not_compared() {
    let dir = committed(&["a.bin"]);
    let root = dir.path();
    for (key, value) in LFS_SKIP {
        git_in(root, &["config", key, value]);
    }
    write(root, ".git/info/attributes", "*.bin filter=lfs\n");
    write(root, "a.bin", &large());
    super::refuse_filtered_loss(root, &[b"a.bin".to_vec()], super::Kept::Disk).unwrap();

    let mut lfs = std::process::Command::new("git-lfs");
    if lfs
        .arg("version")
        .output_locked()
        .is_ok_and(|run| run.status.success())
    {
        push(root, false, &[]).unwrap();
        assert!(super::tip(root).unwrap().is_some());
    }
}

/// A lock that stopped a command is said, and for `apply` and `pop` without
/// saying that nothing changed: the files can be written by then.
#[test]
fn a_lock_that_stopped_a_stash_command_is_said() {
    const UNCHANGED: &str = "Nothing was changed; try again in a moment.";
    const LOOK: &str = "A lock stopped Git. Look at the changed files before trying again.";
    let dir = committed(&["a"]);
    let root = dir.path();
    write(root, "a", "edited\n");
    write(root, ".git/index.lock", "");
    let error = push(root, false, &[]).unwrap_err();
    assert!(
        error.contains("index.lock") && error.contains(UNCHANGED),
        "{error}"
    );
    std::fs::remove_file(root.join(".git/index.lock")).unwrap();

    push(root, false, &[]).unwrap();
    let path = root.to_str().unwrap();
    let entry = super::tip(root).unwrap().unwrap();
    for (action, lock, said, not_said) in [
        (
            super::StashAction::Apply,
            ".git/index.lock",
            LOOK,
            UNCHANGED,
        ),
        (super::StashAction::Pop, ".git/index.lock", LOOK, UNCHANGED),
        (
            super::StashAction::Drop,
            ".git/refs/stash.lock",
            UNCHANGED,
            LOOK,
        ),
    ] {
        write(root, lock, "");
        let error = super::run_action_with(path, action, 0, &entry, |_| Ok(()))
            .map(|((), printed)| printed)
            .unwrap_err();
        assert!(error.message().contains(said), "{action:?}: {error:?}");
        assert!(!error.message().contains(not_said), "{action:?}: {error:?}");
        std::fs::remove_file(root.join(lock)).unwrap();
        assert_eq!(super::tip(root).unwrap(), Some(entry.clone()));
    }

    // What a fresh worktree is told, with Git's own words for a lock.
    write(root, ".git/index.lock", "");
    let locked = super::stash_once(root, &["stash", "apply", "--index", &entry]).unwrap_err();
    let failure = super::apply_failure(&entry, locked);
    assert!(
        matches!(&failure, super::StashApplyError::Git(e) if e.message().contains("weren't applied")),
        "{failure:?}"
    );
}

/// `HEAD` moved after it was read, so the entry Git saved is not taken for this
/// push's. It is there all the same.
#[test]
fn a_locked_push_does_not_say_nothing_changed_when_the_list_did() {
    let dir = committed(&["a"]);
    let root = dir.path();
    let before = super::before(root).unwrap();
    git_in(root, &["commit", "-q", "--allow-empty", "-m", "moved"]);
    write(root, "a", "edited\n");
    write(root, ".git/HEAD.lock", "");
    let pushed = super::stash_once(root, &["stash", "push", "-m", "part"]);
    let error = match super::against_the_list(root, &before, Some("part"), pushed) {
        Err(super::PushError::Saved(error)) => error,
        other => panic!("{other:?}"),
    };
    assert!(
        error
            .message()
            .contains("couldn't tell whether something was saved"),
        "{error:?}"
    );
    assert!(
        !error.message().contains("Nothing was changed"),
        "{error:?}"
    );
    assert!(super::tip(root).unwrap().is_some());
}

/// A long name is cut in its middle between characters, whatever their width.
#[test]
fn a_long_name_is_shortened_between_characters() {
    let name = "é".repeat(20) + &"🦀".repeat(20);
    let named = super::first_of([name.as_str(), "b"].into_iter()).unwrap();
    let expected = "é".repeat(11) + "\u{2026}" + &"🦀".repeat(12) + " (and 1 more)";
    assert_eq!(named, expected);
}
