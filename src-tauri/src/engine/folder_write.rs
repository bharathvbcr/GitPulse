// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Saving a file the person edited in a plain (non-Git) folder.
//!
//! A folder open for browsing is read-only (see [`crate::engine::folder_browse`]).
//! It becomes writable only when the person answers a second OS dialog for it, and
//! only for this file editor:
//!
//! - The grant is in memory and gone when Waylode quits. It is for the exact folder
//!   it was asked about, pinned by identity, so another directory moved to that path
//!   has none. A browse answer, a trusted-folder record or a repository approval is
//!   never read as one.
//! - Nothing in a Git repository is written here, whether the folder is in one or one
//!   is in the folder. A repository has its own trust, policy gate and save path, and
//!   this must not be a way around them.
//! - The home folder, temporary folders and the other places
//!   [`folder::refusal`] names, and a folder another account owns or can write in, are
//!   refused before the question.
//! - Only a file that exists is replaced: this creates, renames and deletes nothing.
//!   The write is the one the repository editor uses, with the same comparison
//!   against what is on disk.
//!
//! Every save checks the grant, the folder's identity and ownership, and the repository
//! rule again.

use crate::engine::folder_browse::require_registered_folder;
use crate::engine::git_cli::{
    find_git_root, is_git_metadata_component, is_git_repository, sandbox_join_canonical,
    save_edited_text_at, FileWriteError, SavedFile,
};
use crate::ipc_error::CommandError;
use crate::repository_trust::folder::{self, PinnedFolder, Places};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

/// Most folders with editing allowed at once; the oldest answer is dropped first.
const MAX_WRITABLE_FOLDERS: usize = 64;

const IN_A_REPOSITORY: &str =
    "This folder is in a Git repository. Open that repository to edit its files.";

fn grants() -> MutexGuard<'static, VecDeque<PinnedFolder>> {
    static GRANTS: OnceLock<Mutex<VecDeque<PinnedFolder>>> = OnceLock::new();
    GRANTS
        .get_or_init(|| Mutex::new(VecDeque::new()))
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Asks the person whether Waylode may save files in `folder_path` until it quits.
/// `Ok(false)` is their no. A folder already allowed is not asked about again.
pub fn allow_folder_edits(
    folder_path: &str,
    confirm: &dyn Fn(&str, &str) -> bool,
) -> Result<bool, CommandError> {
    allow_folder_edits_with(folder_path, &Places::here()?, confirm)
}

fn allow_folder_edits_with(
    folder_path: &str,
    places: &Places,
    confirm: &dyn Fn(&str, &str) -> bool,
) -> Result<bool, CommandError> {
    let pinned = editable_folder(folder_path, places)?;
    if grants().contains(&pinned) {
        return Ok(true);
    }
    // Escaped, so a name with line breaks or direction marks cannot redraw the
    // question.
    let shown =
        crate::tool_config::format_launcher_arg_for_prompt(&pinned.path().to_string_lossy());
    let message = format!(
        "Let Waylode save files in this folder until it quits?\n\n{shown}\n\n\
         This includes every subfolder. Only files you save in the editor are changed."
    );
    if !confirm("Allow editing in this folder?", &message) {
        return Ok(false);
    }
    if editable_folder(folder_path, places)? != pinned {
        return Err("The folder changed while access was being confirmed. Try again.".into());
    }
    let mut held = grants();
    // An earlier directory at this path is not this one, and holds nothing now.
    held.retain(|other| other.path() != pinned.path());
    held.push_front(pinned);
    held.truncate(MAX_WRITABLE_FOLDERS);
    Ok(true)
}

/// The folder, pinned, when the person could be asked to allow edits in it.
fn editable_folder(folder_path: &str, places: &Places) -> Result<PinnedFolder, CommandError> {
    let root = require_registered_folder(folder_path)?;
    if find_git_root(&root).is_some() {
        return Err(IN_A_REPOSITORY.into());
    }
    if let Some(reason) = folder::write_refusal(&root, places) {
        return Err(format!(
            "Couldn't allow editing. Waylode edits only in folders it could trust, and {reason}."
        )
        .into());
    }
    let pinned = PinnedFolder::read(&root)?;
    if pinned.path() != root {
        return Err("The folder changed while it was being checked. Try again.".into());
    }
    Ok(pinned)
}

/// Saves edited text over an existing file of a folder [`allow_folder_edits`]
/// allowed. `expected_base` and `overwrite` are the repository editor's (see
/// [`crate::engine::git_cli::sandbox_save_edited_text`]). Any refusal leaves the
/// file as it was; none falls back to the repository save.
pub fn save_folder_file(
    folder_path: &str,
    file_path: &str,
    content: &str,
    expected_base: Option<&str>,
    overwrite: bool,
) -> Result<SavedFile, FileWriteError> {
    let root = require_registered_folder(folder_path)?;
    let pinned = PinnedFolder::read(&root)?;
    if !grants().contains(&pinned) {
        return Err(refused(
            "Editing isn't allowed in this folder. Close it, open it again and choose Allow editing.",
        ));
    }
    if find_git_root(&root).is_some() {
        return Err(refused(IN_A_REPOSITORY));
    }
    if let Some(reason) = folder::ownership_refusal_here(&root) {
        return Err(refused(&format!(
            "Couldn't save '{file_path}': {reason}. Nothing was written."
        )));
    }
    let dest = folder_target(&root, file_path)?;
    save_edited_text_at(&dest, file_path, content, expected_base, overwrite)
}

fn refused(message: &str) -> FileWriteError {
    FileWriteError::from(message.to_owned())
}

/// The existing file `file_path` names inside `root` (canonical), through no
/// symlink that leaves it, and in no repository below it. The repository editor's
/// `sandbox_join_write` can't be used: it reads the Git directories of its root,
/// and this root has none.
fn folder_target(root: &Path, file_path: &str) -> Result<PathBuf, FileWriteError> {
    let resolved = sandbox_join_canonical(root, file_path)?;
    let inside = resolved
        .strip_prefix(root)
        .map_err(|_| refused(&format!("'{file_path}' is outside the folder.")))?;
    // The name was checked as written; a link may still lead into a `.git`.
    if inside
        .components()
        .any(|part| is_git_metadata_component(part.as_os_str()))
    {
        return Err(refused(&format!(
            "Git metadata can't be edited as a file: {file_path}"
        )));
    }
    if resolved
        .ancestors()
        .skip(1)
        .take_while(|dir| *dir != root && dir.starts_with(root))
        .any(is_git_repository)
    {
        return Err(refused(
            "This file is in a Git repository. Open that repository to edit it.",
        ));
    }
    if !resolved.is_file() {
        return Err(refused(&format!(
            "'{file_path}' is no longer a file in this folder. Nothing was written."
        )));
    }
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::folder_browse::{get_folder_file_blob, list_folder_files};
    use std::cell::RefCell;
    use std::fs;

    /// A folder of the test's own, open for browsing. `Places::here` would refuse
    /// it, being temporary, so the tests state the places.
    fn browsed() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("notes");
        fs::create_dir(&root).unwrap();
        private(&root);
        fs::write(root.join("n.md"), "one\n").unwrap();
        list_folder_files(root.to_str().unwrap(), &|_, _| true).unwrap();
        (dir, root)
    }

    /// Whatever the umask is, only this user can write in it.
    fn private(dir: &Path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
        }
        #[cfg(not(unix))]
        let _ = dir;
    }

    fn allow(root: &Path) -> Result<bool, CommandError> {
        allow_folder_edits_with(root.to_str().unwrap(), &Places::default(), &|_, _| true)
    }

    fn save(root: &Path, file: &str, text: &str) -> Result<SavedFile, FileWriteError> {
        save_folder_file(root.to_str().unwrap(), file, text, None, false)
    }

    fn read(root: &Path, file: &str) -> String {
        fs::read_to_string(root.join(file)).unwrap()
    }

    #[test]
    fn a_browsed_folder_is_not_writable_until_the_person_says_so() {
        let (_dir, root) = browsed();
        assert!(save(&root, "n.md", "two\n").is_err());
        assert_eq!(read(&root, "n.md"), "one\n");

        let asked = RefCell::new(String::new());
        let declined =
            allow_folder_edits_with(root.to_str().unwrap(), &Places::default(), &|_, body| {
                *asked.borrow_mut() = body.to_owned();
                false
            });
        assert!(!declined.unwrap());
        assert!(asked.borrow().contains("notes"), "{}", asked.borrow());
        assert!(asked.borrow().contains("until it quits"));
        assert!(save(&root, "n.md", "two\n").is_err());
        assert_eq!(read(&root, "n.md"), "one\n");
    }

    #[test]
    fn an_allowed_folder_saves_and_a_stale_base_is_refused() {
        let (_dir, root) = browsed();
        let folder = root.to_str().unwrap();
        assert!(allow(&root).unwrap());
        // Not asked twice.
        let never = |_: &str, _: &str| -> bool { panic!("already allowed") };
        assert!(allow_folder_edits_with(folder, &Places::default(), &never).unwrap());

        let base = get_folder_file_blob(folder, "n.md", true)
            .unwrap()
            .disk_base
            .unwrap();
        let saved = save_folder_file(folder, "n.md", "two\n", Some(&base), false).unwrap();
        assert_eq!(read(&root, "n.md"), "two\n");
        assert_ne!(saved.disk_base, base);

        let stale = save_folder_file(folder, "n.md", "three\n", Some(&base), false);
        assert!(matches!(stale, Err(FileWriteError::ChangedOnDisk { .. })));
        assert_eq!(read(&root, "n.md"), "two\n");
        save_folder_file(folder, "n.md", "three\n", Some(&saved.disk_base), false).unwrap();
        assert_eq!(read(&root, "n.md"), "three\n");
    }

    #[test]
    fn a_folder_never_opened_for_browsing_cannot_be_allowed() {
        let dir = tempfile::tempdir().unwrap();
        assert!(allow(dir.path()).is_err());
    }

    #[test]
    fn the_grant_is_for_that_folder_and_not_its_subfolders_own() {
        let (_dir, root) = browsed();
        fs::create_dir(root.join("sub")).unwrap();
        private(&root.join("sub"));
        fs::write(root.join("sub/a.md"), "a\n").unwrap();
        assert!(allow(&root.join("sub")).unwrap());
        assert!(save(&root, "n.md", "two\n").is_err());
        assert!(save(&root, "sub/a.md", "b\n").is_err());
        assert_eq!(read(&root, "sub/a.md"), "a\n");
        save(&root.join("sub"), "a.md", "b\n").unwrap();
        assert_eq!(read(&root, "sub/a.md"), "b\n");
    }

    #[test]
    fn places_that_cannot_be_trusted_are_refused_before_the_question() {
        let (_dir, root) = browsed();
        let never = |_: &str, _: &str| -> bool { panic!("must not ask") };
        let folder = root.to_str().unwrap();
        let home = Places {
            home: Some(root.clone()),
            ..Places::default()
        };
        assert!(allow_folder_edits_with(folder, &home, &never).is_err());
        let temporary = Places {
            temporary: vec![root.parent().unwrap().to_path_buf()],
            ..Places::default()
        };
        assert!(allow_folder_edits_with(folder, &temporary, &never).is_err());
        assert!(save(&root, "n.md", "two\n").is_err());
        assert_eq!(read(&root, "n.md"), "one\n");
    }

    #[test]
    fn a_folder_in_a_repository_is_refused_when_asked_and_when_saving() {
        let (_dir, root) = browsed();
        let git = root.parent().unwrap().join(".git");
        fs::create_dir(&git).unwrap();
        let never = |_: &str, _: &str| -> bool { panic!("must not ask") };
        let folder = root.to_str().unwrap();
        assert!(allow_folder_edits_with(folder, &Places::default(), &never).is_err());

        fs::remove_dir(&git).unwrap();
        assert!(allow(&root).unwrap());
        // It became one after the answer.
        fs::create_dir(root.join(".git")).unwrap();
        assert!(save(&root, "n.md", "two\n").is_err());
        assert_eq!(read(&root, "n.md"), "one\n");
    }

    #[test]
    fn files_of_a_repository_below_the_folder_are_refused() {
        let (_dir, root) = browsed();
        let files = ["repo/a.md", "repo/deep/b.md", "bare/objects/c", "tree/d.md"];
        for dir in ["repo/.git", "repo/deep", "bare/objects", "tree"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        fs::write(root.join("bare/HEAD"), "ref: refs/heads/main\n").unwrap();
        // A linked worktree or a submodule names its Git directory in a file.
        fs::write(root.join("tree/.git"), "gitdir: ../repo/.git\n").unwrap();
        for file in files {
            fs::write(root.join(file), "kept\n").unwrap();
        }
        fs::write(root.join("repo/.git/config"), "kept\n").unwrap();
        assert!(allow(&root).unwrap());
        for file in files.into_iter().chain(["repo/.git/config"]) {
            assert!(save(&root, file, "changed\n").is_err(), "{file}");
            assert_eq!(read(&root, file), "kept\n", "{file}");
        }
        save(&root, "n.md", "two\n").unwrap();
    }

    #[test]
    fn a_save_creates_nothing_and_leaves_the_folder_by_no_path() {
        let (_dir, root) = browsed();
        let outside = root.parent().unwrap().join("outside.md");
        fs::write(&outside, "kept\n").unwrap();
        assert!(allow(&root).unwrap());
        assert!(save(&root, "new.md", "x\n").is_err());
        assert!(!root.join("new.md").exists());
        assert!(save(&root, "../outside.md", "x\n").is_err());
        assert!(save(&root, outside.to_str().unwrap(), "x\n").is_err());
        assert!(save(&root, ".", "x\n").is_err());
        assert_eq!(fs::read_to_string(&outside).unwrap(), "kept\n");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_folder_is_refused_and_one_inside_is_followed() {
        use std::os::unix::fs::symlink;
        let (_dir, root) = browsed();
        let outside = root.parent().unwrap().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("a.md"), "kept\n").unwrap();
        symlink(outside.join("a.md"), root.join("file.md")).unwrap();
        symlink(&outside, root.join("dir")).unwrap();
        symlink("n.md", root.join("alias.md")).unwrap();
        assert!(allow(&root).unwrap());
        assert!(save(&root, "file.md", "x\n").is_err());
        assert!(save(&root, "dir/a.md", "x\n").is_err());
        assert_eq!(fs::read_to_string(outside.join("a.md")).unwrap(), "kept\n");
        save(&root, "alias.md", "two\n").unwrap();
        assert_eq!(read(&root, "n.md"), "two\n");
    }

    #[test]
    fn another_folder_at_the_same_path_has_no_grant() {
        let (_dir, root) = browsed();
        assert!(allow(&root).unwrap());
        // Kept, so its inode cannot be handed to the replacement.
        fs::rename(&root, root.with_file_name("moved")).unwrap();
        fs::create_dir(&root).unwrap();
        private(&root);
        fs::write(root.join("n.md"), "other\n").unwrap();
        assert!(save(&root, "n.md", "two\n").is_err());
        assert_eq!(read(&root, "n.md"), "other\n");
    }

    #[test]
    fn a_folder_replaced_while_the_question_is_open_is_not_allowed() {
        let (_dir, root) = browsed();
        let swap = |_: &str, _: &str| {
            fs::rename(&root, root.with_file_name("moved")).unwrap();
            fs::create_dir(&root).unwrap();
            private(&root);
            fs::write(root.join("n.md"), "other\n").unwrap();
            true
        };
        assert!(
            allow_folder_edits_with(root.to_str().unwrap(), &Places::default(), &swap).is_err()
        );
        assert!(save(&root, "n.md", "two\n").is_err());
        assert_eq!(read(&root, "n.md"), "other\n");
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_others_can_write_in_is_refused_even_after_the_answer() {
        use std::os::unix::fs::PermissionsExt;
        let (_dir, root) = browsed();
        assert!(allow(&root).unwrap());
        fs::set_permissions(&root, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(save(&root, "n.md", "two\n").is_err());
        assert_eq!(read(&root, "n.md"), "one\n");
        assert!(allow(&root).is_err());
    }

    /// The repository commands still have no plain-folder route.
    #[test]
    fn an_allowed_folder_is_still_not_a_repository() {
        let (_dir, root) = browsed();
        assert!(allow(&root).unwrap());
        let folder = root.to_str().unwrap();
        assert!(crate::engine::git_cli::validate_repo(folder).is_err());
        assert!(crate::engine::git_cli::sandbox_create(folder, "new.md").is_err());
        assert!(
            crate::engine::git_cli::sandbox_save_edited_text(folder, "n.md", "x\n", None).is_err()
        );
        assert_eq!(read(&root, "n.md"), "one\n");
    }
}
