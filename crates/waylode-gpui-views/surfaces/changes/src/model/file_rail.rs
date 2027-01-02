// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The files beside a diff. Ported from `src/lib/diff/fileRail.ts` and the two
//! rules it uses from `src/lib/files/fileStatus.ts`.

use crate::wire::{CommitFileChange, FileStatus};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RailSource {
    Commit,
    Compare,
    Range,
    Stash,
    Worktree,
    #[default]
    None,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RailEntry {
    pub path: String,
    pub old_path: Option<String>,
    pub status_code: String,
    pub additions: usize,
    pub deletions: usize,
    pub is_staged: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileRail {
    pub source: RailSource,
    pub entries: Vec<RailEntry>,
    pub truncated: bool,
    /// How many files there are when the list was cut and Git said so; else 0.
    pub total_count: usize,
}

/// True when the file differs from the index.
pub fn has_unstaged_changes(status: &FileStatus) -> bool {
    !status.is_staged
        || (status.status_code.len() == 2
            && !matches!(status.status_code.as_bytes()[1], b' ' | b'?'))
}

pub fn is_untracked(status_code: &str) -> bool {
    matches!(status_code.replace(' ', "").as_str(), "?" | "??")
}

fn side(status: &FileStatus, staged: bool) -> RailEntry {
    let (additions, deletions) = if staged {
        (status.staged_additions, status.staged_deletions)
    } else {
        (status.unstaged_additions, status.unstaged_deletions)
    };
    RailEntry {
        path: status.path.clone(),
        old_path: status.old_path.clone(),
        status_code: status.status_code.clone(),
        additions: additions.unwrap_or(status.additions),
        deletions: deletions.unwrap_or(status.deletions),
        is_staged: staged,
    }
}

/// The rail of the working tree: a partly staged file is listed twice.
pub fn worktree_rail(statuses: &[FileStatus]) -> FileRail {
    let entries: Vec<RailEntry> = statuses
        .iter()
        .flat_map(|status| {
            if status.is_staged && has_unstaged_changes(status) {
                vec![side(status, true), side(status, false)]
            } else {
                vec![side(status, status.is_staged)]
            }
        })
        .collect();
    if entries.is_empty() {
        return FileRail::default();
    }
    FileRail {
        source: RailSource::Worktree,
        entries,
        ..FileRail::default()
    }
}

/// The rail of a commit, comparison, range or stash. `None` is a list that has
/// not been read, which is not the same as no files.
pub fn commit_rail(
    source: RailSource,
    files: Option<&[CommitFileChange]>,
    truncated: bool,
    total: usize,
) -> FileRail {
    let files = files.unwrap_or_default();
    if files.is_empty() {
        return FileRail::default();
    }
    FileRail {
        source,
        entries: files
            .iter()
            .map(|file| RailEntry {
                path: file.path.clone(),
                old_path: None,
                status_code: file.status_code.clone(),
                additions: file.additions,
                deletions: file.deletions,
                is_staged: false,
            })
            .collect(),
        truncated,
        total_count: if truncated && total > files.len() {
            total
        } else {
            0
        },
    }
}

/// Tells the staged side of a path from the other one.
pub fn entry_key(path: &str, is_staged: bool) -> String {
    format!("{}\0{path}", if is_staged { "staged" } else { "worktree" })
}

pub fn is_current(
    entry: &RailEntry,
    path: Option<&str>,
    is_staged: bool,
    source: RailSource,
) -> bool {
    path == Some(entry.path.as_str())
        && (source != RailSource::Worktree || entry.is_staged == is_staged)
}

impl FileRail {
    fn find(&self, path: Option<&str>, is_staged: bool) -> Option<usize> {
        self.entries
            .iter()
            .position(|entry| is_current(entry, path, is_staged, self.source))
    }

    /// The file `delta` rows away. It stops at both ends.
    pub fn step(&self, path: Option<&str>, is_staged: bool, delta: isize) -> Option<&RailEntry> {
        if delta == 0 {
            return None;
        }
        match self.find(path, is_staged) {
            Some(at) => self.entries.get(at.checked_add_signed(delta)?),
            None if delta > 0 => self.entries.first(),
            None => self.entries.last(),
        }
    }

    /// The open file's place, counted from 1, and how many there are. 0 when
    /// the open file is not listed.
    pub fn position(&self, path: Option<&str>, is_staged: bool) -> (usize, usize) {
        let at = self.find(path, is_staged).map_or(0, |at| at + 1);
        (at, self.entries.len())
    }

    /// Says that the list is not whole. Empty when it is.
    pub fn truncation_note(&self) -> String {
        match (self.truncated, self.total_count) {
            (false, _) => String::new(),
            (true, 0) => format!("showing the first {} files", self.entries.len()),
            (true, total) => format!("showing {} of {total} files", self.entries.len()),
        }
    }
}

pub fn churn_label(additions: usize, deletions: usize) -> String {
    if additions == 0 && deletions == 0 {
        return String::new();
    }
    format!("+{additions} −{deletions}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str) -> CommitFileChange {
        CommitFileChange {
            path: path.into(),
            status_code: "M".into(),
            additions: 1,
            deletions: 0,
        }
    }

    fn status(path: &str, is_staged: bool) -> FileStatus {
        FileStatus {
            path: path.into(),
            status_code: "M".into(),
            is_staged,
            additions: 1,
            ..FileStatus::default()
        }
    }

    fn commit(paths: &[&str]) -> FileRail {
        let files: Vec<_> = paths.iter().map(|path| file(path)).collect();
        commit_rail(RailSource::Commit, Some(&files), false, 0)
    }

    #[test]
    fn a_commit_range_comparison_and_stash_list_their_own_files() {
        let files = [file("src/a.ts"), file("src/b.ts")];
        for source in [
            RailSource::Commit,
            RailSource::Compare,
            RailSource::Range,
            RailSource::Stash,
        ] {
            let rail = commit_rail(source, Some(&files), true, 0);
            assert_eq!(rail.source, source);
            assert_eq!(rail.entries.len(), 2);
            assert_eq!(rail.truncation_note(), "showing the first 2 files");
            // No staged side: the path alone decides the current row.
            assert!(is_current(&rail.entries[0], Some("src/a.ts"), true, source));
            assert_eq!(commit_rail(source, None, false, 0), FileRail::default());
            assert_eq!(
                commit_rail(source, Some(&[]), false, 0).source,
                RailSource::None
            );
        }
    }

    #[test]
    fn a_cut_list_says_so_and_never_with_a_wrong_total() {
        let files = [file("a"), file("b")];
        let note = |truncated, total| {
            commit_rail(RailSource::Commit, Some(&files), truncated, total).truncation_note()
        };
        assert_eq!(note(true, 312), "showing 2 of 312 files");
        assert_eq!(note(true, 1), "showing the first 2 files");
        assert_eq!(note(false, 0), "");
    }

    #[test]
    fn a_partly_staged_file_has_both_sides_with_their_own_churn() {
        let mixed = FileStatus {
            status_code: "MM".into(),
            additions: 3,
            deletions: 2,
            staged_additions: Some(1),
            staged_deletions: Some(1),
            unstaged_additions: Some(2),
            unstaged_deletions: Some(1),
            ..status("mixed.txt", true)
        };
        let rail = worktree_rail(&[mixed]);
        let sides: Vec<_> = rail
            .entries
            .iter()
            .map(|e| (e.is_staged, e.additions, e.deletions))
            .collect();
        assert_eq!(sides, [(true, 1, 1), (false, 2, 1)]);
        assert_ne!(entry_key("a", true), entry_key("a", false));
        assert!(is_current(
            &rail.entries[1],
            Some("mixed.txt"),
            false,
            rail.source
        ));
        assert!(!is_current(
            &rail.entries[1],
            Some("mixed.txt"),
            true,
            rail.source
        ));
        assert!(!is_current(&rail.entries[1], None, false, rail.source));
        assert!(rail
            .step(Some("mixed.txt"), true, 1)
            .is_some_and(|e| !e.is_staged));
        assert!(rail
            .step(Some("mixed.txt"), false, -1)
            .is_some_and(|e| e.is_staged));
    }

    #[test]
    fn stepping_stops_at_both_ends() {
        let rail = commit(&["a", "b", "c"]);
        let step =
            |from: Option<&str>, delta| rail.step(from, false, delta).map(|e| e.path.clone());
        assert_eq!(step(Some("a"), 1).as_deref(), Some("b"));
        assert_eq!(step(Some("b"), -1).as_deref(), Some("a"));
        assert_eq!(step(Some("c"), 1), None);
        assert_eq!(step(Some("a"), -1), None);
        assert_eq!(step(None, 1).as_deref(), Some("a"));
        assert_eq!(step(None, -1).as_deref(), Some("c"));
        assert_eq!(step(Some("a"), 0), None);
        assert_eq!(FileRail::default().step(Some("a"), false, 1), None);
        assert_eq!(rail.position(Some("b"), false), (2, 3));
        assert_eq!(rail.position(Some("zzz"), false), (0, 3));
    }

    #[test]
    fn churn_is_shown_only_when_there_is_any() {
        assert_eq!(churn_label(12, 3), "+12 −3");
        assert_eq!(churn_label(0, 0), "");
    }
}
