// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use std::path::Path;

use super::RestoreLoss;
use crate::engine::git_cli::git_text;
use crate::engine::git_writer::GitWriter;
use crate::test_support::git_in;

/// A repository whose first commit holds `path` with "old"; returns that
/// commit. The second commit no longer has it.
fn once_committed(path: &str) -> (tempfile::TempDir, String) {
    let dir = crate::test_support::git_repo();
    let root = dir.path();
    let file = root.join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "old\n").unwrap();
    git_in(root, &["add", "-f", path]);
    git_in(root, &["commit", "-q", "-m", "with"]);
    let commit = git_text(root, &["rev-parse", "HEAD"]).unwrap();
    git_in(root, &["rm", "-q", path]);
    git_in(root, &["commit", "-q", "--allow-empty", "-m", "without"]);
    (dir, commit.trim().to_string())
}

fn restore(
    root: &Path,
    commit: &str,
    path: &str,
    confirmed: Option<&str>,
) -> Result<Option<RestoreLoss>, String> {
    GitWriter::restore_file_from_commit(root.to_str().unwrap(), commit, path, false, confirmed)
        .map_err(|e| e.message().to_string())
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

#[test]
fn an_ignored_file_is_shown_first_and_a_changed_one_is_shown_again() {
    let (dir, commit) = once_committed(".env");
    let root = dir.path();
    let env = root.join(".env");
    std::fs::write(root.join(".gitignore"), ".env\n").unwrap();
    std::fs::write(&env, "SECRET=1\n").unwrap();

    let first = restore(root, &commit, ".env", None)
        .unwrap()
        .expect("asked");
    assert!(first.ignored && !first.tracked && !first.saved, "{first:?}");
    assert_eq!(first.path, ".env");
    assert_eq!(read(&env), "SECRET=1\n");

    // Changed while the question was open: the old yes does not cover it.
    std::fs::write(&env, "SECRET=2\n").unwrap();
    let second = restore(root, &commit, ".env", Some(&first.token));
    let second = second.unwrap().expect("asked again");
    assert_ne!(second.token, first.token);
    assert_eq!(read(&env), "SECRET=2\n");

    assert_eq!(
        restore(root, &commit, ".env", Some(&second.token)).unwrap(),
        None
    );
    assert_eq!(read(&env), "old\n");
}

#[test]
fn a_path_with_nothing_to_lose_is_restored_at_once() {
    let (dir, commit) = once_committed("src/a.txt");
    let root = dir.path();
    // Not even the folder is there.
    assert_eq!(restore(root, &commit, "src/a.txt", None).unwrap(), None);
    assert_eq!(read(&root.join("src/a.txt")), "old\n");

    // Content the index has, then content only HEAD has.
    std::fs::write(root.join("src/a.txt"), "new\n").unwrap();
    git_in(root, &["add", "src/a.txt"]);
    assert_eq!(restore(root, &commit, "src/a.txt", None).unwrap(), None);
    git_in(root, &["commit", "-q", "-m", "new"]);
    git_in(root, &["rm", "-q", "--cached", "src/a.txt"]);
    std::fs::write(root.join("src/a.txt"), "new\n").unwrap();
    assert!(super::check(root, "src/a.txt").unwrap().is_none());
}

#[test]
fn a_folder_or_a_file_in_the_way_of_one_is_never_replaced() {
    let (dir, commit) = once_committed("thing");
    let root = dir.path();
    std::fs::create_dir(root.join("thing")).unwrap();
    std::fs::write(root.join("thing/work.txt"), "work\n").unwrap();
    for confirmed in [None, Some("file x thing")] {
        let why = restore(root, &commit, "thing", confirmed).unwrap_err();
        assert!(why.contains("there is a folder at thing"), "{why}");
    }
    assert_eq!(read(&root.join("thing/work.txt")), "work\n");

    let (dir, commit) = once_committed("sub/a.txt");
    let root = dir.path();
    std::fs::write(root.join("sub"), "a file now\n").unwrap();
    let why = restore(root, &commit, "sub/a.txt", None).unwrap_err();
    assert!(why.contains("sub is not a folder"), "{why}");
    assert_eq!(read(&root.join("sub")), "a file now\n");
}

/// Neither shows up in a status listing.
#[test]
fn an_edit_hidden_from_the_status_is_shown_first() {
    for flag in ["--assume-unchanged", "--skip-worktree"] {
        let (dir, commit) = once_committed("a.txt");
        let root = dir.path();
        std::fs::write(root.join("a.txt"), "new\n").unwrap();
        git_in(root, &["add", "a.txt"]);
        git_in(root, &["commit", "-q", "-m", "new"]);
        git_in(root, &["update-index", flag, "a.txt"]);
        std::fs::write(root.join("a.txt"), "mine\n").unwrap();
        assert_eq!(git_text(root, &["status", "--porcelain"]).unwrap(), "");

        let loss = restore(root, &commit, "a.txt", None).unwrap();
        let loss = loss.unwrap_or_else(|| panic!("{flag}: not asked"));
        assert!(loss.tracked && !loss.saved, "{flag}: {loss:?}");
        assert_eq!(read(&root.join("a.txt")), "mine\n");
    }
}

#[test]
fn a_file_that_differs_only_in_case_is_named_as_it_is_on_disk() {
    let (dir, commit) = once_committed("readme.md");
    let root = dir.path();
    std::fs::write(root.join("README.md"), "mine\n").unwrap();
    if !root.join("readme.md").exists() {
        // Two files here: nothing is in the way.
        assert_eq!(restore(root, &commit, "readme.md", None).unwrap(), None);
        assert_eq!(read(&root.join("README.md")), "mine\n");
        return;
    }
    let loss = restore(root, &commit, "readme.md", None).unwrap();
    assert_eq!(loss.expect("asked").path, "README.md");
    // Even when Git has the content: it is another file that would change.
    git_in(root, &["add", "README.md"]);
    let loss = restore(root, &commit, "readme.md", None).unwrap();
    assert!(loss.expect("asked").saved);
    assert_eq!(read(&root.join("README.md")), "mine\n");
}

#[cfg(unix)]
#[test]
fn a_link_is_compared_as_a_link_and_a_pipe_is_refused_at_once() {
    let (dir, commit) = once_committed("a.txt");
    let root = dir.path();
    let path = root.join("a.txt");
    // A link to a file with content Git has is not that content.
    std::fs::write(root.join("target"), "old\n").unwrap();
    std::os::unix::fs::symlink("target", &path).unwrap();
    let loss = restore(root, &commit, "a.txt", None).unwrap();
    let loss = loss.expect("asked");
    assert!(loss.token.starts_with("link "), "{loss:?}");
    assert!(path.symlink_metadata().unwrap().file_type().is_symlink());
    git_in(root, &["add", "a.txt"]);
    assert!(super::check(root, "a.txt").unwrap().is_none());

    std::fs::remove_file(&path).unwrap();
    let name = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
    // SAFETY: `name` is a NUL-terminated path that outlives the call.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let why = restore(root, &commit, "a.txt", None).unwrap_err();
    assert!(why.contains("not an ordinary file"), "{why}");
}

/// A file Git cannot read is one nobody can compare.
#[cfg(unix)]
#[test]
fn a_check_that_cannot_run_restores_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, commit) = once_committed("a.txt");
    let root = dir.path();
    let path = root.join("a.txt");
    std::fs::write(&path, "mine\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::File::open(&path).is_ok() {
        return; // Root reads everything.
    }
    let why = restore(root, &commit, "a.txt", None).unwrap_err();
    assert!(why.starts_with("Nothing was restored"), "{why}");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(read(&path), "mine\n");
}

/// Git takes "the version before the commit that added it" for a deletion.
#[test]
fn a_file_without_an_earlier_version_is_left_alone() {
    // What the file holds, and whether that is staged.
    for (now, staged) in [("added\n", false), ("edit\n", true), ("edit\n", false)] {
        let (dir, _) = once_committed("other.txt");
        let root = dir.path();
        let file = root.join("new.txt");
        std::fs::write(&file, "added\n").unwrap();
        git_in(root, &["add", "new.txt"]);
        git_in(root, &["commit", "-q", "-m", "add"]);
        let added = git_text(root, &["rev-parse", "HEAD"]).unwrap();
        std::fs::write(&file, now).unwrap();
        if staged {
            git_in(root, &["add", "new.txt"]);
        }
        let before = git_text(root, &["status", "--porcelain"]).unwrap();

        let root_str = root.to_str().unwrap();
        let why =
            GitWriter::restore_file_from_commit(root_str, added.trim(), "new.txt", true, None)
                .expect_err("there is no earlier version");
        assert!(why.message().contains("no earlier version"), "{why:?}");
        assert_eq!(read(&file), now);
        assert_eq!(git_text(root, &["status", "--porcelain"]).unwrap(), before);
    }
}
