// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The file editor's save, for every window that has one.
//!
//! The app's save command and the native window both come through
//! [`save_file`], so no editor can reach the writer without the write gate.

use crate::engine::git_cli::{
    sandbox_overwrite_edited_text, sandbox_save_edited_text, FileWriteError, SavedFile,
};
use crate::harness::{guard_file, PolicyVerdict};

/// A save that happened, with the gate's decision it ran under.
#[derive(Debug, Clone)]
pub struct GuardedSave {
    /// `policy.checked` is false when no gate was available to ask. The save
    /// then went ahead ungated, which a caller must not show as approved.
    pub policy: PolicyVerdict,
    pub saved: SavedFile,
}

/// Saves the text of an editor over `file_path`, once the write gate has
/// judged the path.
///
/// `expected_base` is the `disk_base` of the blob the draft was made from: the
/// save is [`FileWriteError::ChangedOnDisk`] when the file no longer has those
/// bytes, and `None` accepts whatever is there. `overwrite` replaces a file the
/// editor could not round-trip (invalid UTF-8, mixed line endings) instead of
/// refusing it; the base is still checked. A refusal by the gate is
/// [`FileWriteError::Refused`] and nothing is written.
///
/// Blocks on the gate and the disk: call it off the UI thread.
pub fn save_file(
    repo_path: &str,
    file_path: &str,
    content: &str,
    expected_base: Option<&str>,
    overwrite: bool,
) -> Result<GuardedSave, FileWriteError> {
    let policy = guard_file(repo_path, file_path, "modify")?;
    let save = if overwrite {
        sandbox_overwrite_edited_text
    } else {
        sandbox_save_edited_text
    };
    let saved = save(repo_path, file_path, content, expected_base)?;
    Ok(GuardedSave { policy, saved })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::git_reader::GitReader;

    fn repo(content: &[u8]) -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        crate::test_support::git_in(dir.path(), &["init", "-q"]);
        // Windows cannot prove who owns a repository, so there an unapproved one is refused.
        crate::test_support::trust_repo(dir.path());
        std::fs::write(dir.path().join("a.txt"), content).unwrap();
        let path = dir.path().to_str().unwrap().to_string();
        (dir, path)
    }

    #[test]
    fn a_save_answers_with_the_base_the_next_one_needs() {
        let (dir, repo) = repo(b"one\r\ntwo\r\n");
        let opened = GitReader::get_file_blob(&repo, "a.txt", None).unwrap();
        let first = save_file(
            &repo,
            "a.txt",
            "one\n2\n",
            opened.disk_base.as_deref(),
            false,
        )
        .unwrap();
        assert_eq!(first.policy.target, "a.txt", "the gate judged this path");
        assert_eq!(
            std::fs::read(dir.path().join("a.txt")).unwrap(),
            b"one\r\n2\r\n"
        );
        let base = first.saved.disk_base;
        let again = GitReader::get_file_blob(&repo, "a.txt", None).unwrap();
        assert_eq!(again.disk_base.as_deref(), Some(base.as_str()));
        save_file(&repo, "a.txt", "3\n", Some(&base), false).unwrap();
    }

    #[test]
    fn a_file_that_changed_since_is_left_alone_in_both_modes() {
        let (dir, repo) = repo(b"one\n");
        let base = GitReader::get_file_blob(&repo, "a.txt", None)
            .unwrap()
            .disk_base;
        std::fs::write(dir.path().join("a.txt"), "theirs\n").unwrap();
        let now = GitReader::get_file_blob(&repo, "a.txt", None)
            .unwrap()
            .disk_base;
        for overwrite in [false, true] {
            let error = save_file(&repo, "a.txt", "mine\n", base.as_deref(), overwrite)
                .expect_err("the base is old");
            let FileWriteError::ChangedOnDisk { actual, .. } = error else {
                panic!("{error:?}");
            };
            assert_eq!(Some(actual), now);
        }
        assert_eq!(
            std::fs::read(dir.path().join("a.txt")).unwrap(),
            b"theirs\n"
        );
    }

    #[test]
    fn only_an_overwrite_replaces_bytes_the_editor_could_not_show() {
        let (dir, repo) = repo(b"a\r\nb\n");
        assert!(matches!(
            save_file(&repo, "a.txt", "x\n", None, false),
            Err(FileWriteError::Refused { .. })
        ));
        save_file(&repo, "a.txt", "x\n", None, true).unwrap();
        assert_eq!(std::fs::read(dir.path().join("a.txt")).unwrap(), b"x\n");
    }

    #[test]
    fn a_path_outside_the_repository_is_refused() {
        let (dir, repo) = repo(b"");
        for path in ["../escape.txt", ".git/config", "/etc/hostname"] {
            assert!(
                matches!(
                    save_file(&repo, path, "x", None, true),
                    Err(FileWriteError::Refused { .. })
                ),
                "{path}"
            );
        }
        assert!(!dir.path().parent().unwrap().join("escape.txt").exists());
    }
}
