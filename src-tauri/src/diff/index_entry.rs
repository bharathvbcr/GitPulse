// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Whether a file's index entry is still the one a diff was read from.
//!
//! Git applies a hunk wherever its lines match, so a patch built from an older
//! diff can change another copy of a repeated block and still succeed.

use super::patch_builder::FilePatch;

/// Git never shortens an object id below this.
const SHORTEST_ID: usize = 4;

/// The empty file's id, with SHA-1 and with SHA-256. `git add -N` stores it.
const EMPTY_BLOB: [&str; 2] = [
    "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391",
    "473a0f4c3be8a93681a267e3b1e9a7dcda1185436fe141f7749120a303721813",
];

/// Whether `id`, as a diff's `index` line gives it and so usually shortened,
/// names the blob `full`. One that is too short to say so does not.
pub fn names_blob(id: &str, full: &str) -> bool {
    id.len() >= SHORTEST_ID
        && id.bytes().all(|b| b.is_ascii_hexdigit())
        && full.starts_with(&id.to_ascii_lowercase())
}

/// The index entry a diff showed: its path, and the id on the diff's `index`
/// line, usually shortened, all zeros when there was no entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexEntry {
    path: String,
    id: String,
}

impl IndexEntry {
    /// The entry is the diff's old side when staging, its new side when
    /// unstaging. `/dev/null` is no path, so the other side names the file.
    pub fn shown_by(file_patch: &FilePatch, is_staging: bool, id: &str) -> Self {
        let (side, other) = if is_staging {
            (&file_patch.old_path, &file_patch.new_path)
        } else {
            (&file_patch.new_path, &file_patch.old_path)
        };
        let path = if side == "/dev/null" { other } else { side };
        Self {
            path: path.clone(),
            id: id.to_string(),
        }
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    /// Compares with `git ls-files --stage -z` for this path. Anything that is
    /// not clearly the same entry is refused, a missing id included.
    pub fn check(&self, ls_files: &str) -> Result<(), String> {
        let id = self.id.as_str();
        let entries: Vec<(&str, &str)> = ls_files
            .split('\0')
            .filter_map(|record| record.split_once('\t'))
            .filter(|(_, path)| *path == self.path)
            .filter_map(|(meta, _)| {
                let mut fields = meta.split(' ').skip(1);
                Some((fields.next()?, fields.next()?))
            })
            .collect();
        let usable = id.len() >= SHORTEST_ID && id.bytes().all(|b| b.is_ascii_hexdigit());
        let none_shown = id.bytes().all(|b| b == b'0');
        let same = usable
            && match entries.as_slice() {
                [] => none_shown,
                [(now, "0")] if none_shown => EMPTY_BLOB.contains(now),
                [(now, "0")] => now.starts_with(&id.to_ascii_lowercase()),
                _ => false,
            };
        if same {
            return Ok(());
        }
        Err(format!(
            "Nothing was changed: the staged version of '{}' is no longer the one this diff \
             shows. Open the diff again, then retry.",
            self.path
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::process::{Command, Stdio};

    fn git(dir: &Path, args: &[&str]) -> String {
        use crate::procguard::LockedSpawn;
        let mut command = Command::new("git");
        crate::test_support::pin_git(&mut command);
        let out = command
            .current_dir(dir)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn_locked()
            .expect("git spawns")
            .wait_with_output()
            .expect("git finishes");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn repo_with(content: &str) -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().unwrap();
        git(dir.path(), &["init", "-q", "-b", "main"]);
        std::fs::write(dir.path().join("f.txt"), content).unwrap();
        git(dir.path(), &["add", "f.txt"]);
        dir
    }

    /// The entry as the page would send it: from the `index` line of git's own diff.
    fn shown(dir: &Path, is_staging: bool) -> IndexEntry {
        let diff = git(
            dir,
            if is_staging {
                &["diff", "--", "f.txt"]
            } else {
                &["diff", "--cached", "--", "f.txt"]
            },
        );
        let line = diff.lines().find_map(|l| l.strip_prefix("index ")).unwrap();
        let (old, new) = line.split(' ').next().unwrap().split_once("..").unwrap();
        entry(if is_staging { old } else { new }, is_staging)
    }

    fn entry(id: &str, is_staging: bool) -> IndexEntry {
        let patch = FilePatch {
            old_path: "f.txt".into(),
            new_path: "f.txt".into(),
            hunks: vec![],
        };
        IndexEntry::shown_by(&patch, is_staging, id)
    }

    fn now(dir: &Path) -> String {
        git(dir, &["ls-files", "--stage", "-z", "--", "f.txt"])
    }

    #[test]
    fn an_index_changed_after_the_diff_is_refused_in_both_directions() {
        for is_staging in [true, false] {
            let dir = repo_with("a\nb\n");
            let p = dir.path();
            if is_staging {
                std::fs::write(p.join("f.txt"), "a\nB\n").unwrap();
            }
            let seen = shown(p, is_staging);
            seen.check(&now(p)).expect("nothing has changed yet");

            std::fs::write(p.join("f.txt"), "new\na\nb\n").unwrap();
            seen.check(&now(p)).expect("only the working tree changed");
            git(p, &["add", "f.txt"]);
            let refused = seen.check(&now(p)).unwrap_err();
            assert!(refused.contains("f.txt"), "{refused}");
        }
    }

    #[test]
    fn a_file_without_an_entry_must_still_have_none() {
        let dir = repo_with("a\n");
        let p = dir.path();
        git(p, &["rm", "-q", "--cached", "f.txt"]);
        let untracked = entry("0000000", true);
        untracked.check(&now(p)).expect("still untracked");
        git(p, &["add", "-N", "f.txt"]);
        shown(p, true).check(&now(p)).expect("intent to add");
        git(p, &["add", "f.txt"]);
        assert!(untracked.check(&now(p)).is_err());
    }

    #[test]
    fn a_conflicted_file_is_refused() {
        let blob = "422c2b7ab3b3c668038da977e4e93a5fc623169c";
        let stages: String = (1..=3)
            .map(|stage| format!("100644 {blob} {stage}\tf.txt\0"))
            .collect();
        assert!(entry(blob, true).check(&stages).is_err());
        let one = format!("100644 {blob} 2\tf.txt\0");
        assert!(entry(blob, true).check(&one).is_err());
    }

    #[test]
    fn an_id_that_says_nothing_is_refused() {
        let blob = "422c2b7ab3b3c668038da977e4e93a5fc623169c";
        let ls = format!("100644 {blob} 0\tf.txt\0100644 {blob} 0\tf.txt/other\0");
        for id in ["", "422", "422c2b8", "422c2b7 ", "000", "0000000"] {
            assert!(entry(id, true).check(&ls).is_err(), "{id:?}");
        }
        assert!(entry("", true).check("").is_err());
        for id in ["422c", "422c2b7", "422C2B7", blob] {
            entry(id, true).check(&ls).unwrap();
        }
    }

    #[test]
    fn the_entry_is_the_side_the_patch_changes() {
        let patch = |old: &str, new: &str| FilePatch {
            old_path: old.into(),
            new_path: new.into(),
            hunks: vec![],
        };
        let path = |p: &FilePatch, staging| IndexEntry::shown_by(p, staging, "").path().to_string();
        assert_eq!(path(&patch("old", "new"), true), "old");
        assert_eq!(path(&patch("old", "new"), false), "new");
        assert_eq!(path(&patch("/dev/null", "new"), true), "new");
        assert_eq!(path(&patch("old", "/dev/null"), false), "old");
    }
}
