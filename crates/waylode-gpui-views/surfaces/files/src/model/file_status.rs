// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a changed file is called and how changes are counted. Ported from
//! `src/lib/files/fileStatus.ts`.

use std::collections::{HashMap, HashSet};

use waylode_gpui_views::kit::format::plural;

use super::file_query::StatusScope;
use super::file_tree::ancestors_of;
use crate::wire::FileStatus;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChangeKind {
    Clean,
    Staged,
    Partial,
    Unstaged,
    Untracked,
    Conflict,
}

impl ChangeKind {
    pub fn badge(self) -> &'static str {
        match self {
            Self::Conflict => "!C",
            Self::Staged => "S",
            Self::Partial => "S·M",
            Self::Untracked => "U",
            Self::Unstaged => "M",
            Self::Clean => "",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Conflict => "Conflict",
            Self::Staged => "Staged",
            Self::Partial => "Staged, more edits",
            Self::Untracked => "Untracked",
            Self::Unstaged => "Modified",
            Self::Clean => "",
        }
    }
}

pub fn is_untracked_code(code: &str) -> bool {
    matches!(code.replace(' ', "").as_str(), "?" | "??")
}

pub fn has_unstaged_changes(status: &FileStatus) -> bool {
    let code: Vec<char> = status.status_code.chars().collect();
    !status.is_staged || (code.len() == 2 && code[1] != ' ' && code[1] != '?')
}

pub fn classify(status: Option<&FileStatus>) -> ChangeKind {
    match status {
        None => ChangeKind::Clean,
        Some(it) if it.is_conflicted => ChangeKind::Conflict,
        Some(it) if is_untracked_code(&it.status_code) => ChangeKind::Untracked,
        Some(it) if !it.is_staged => ChangeKind::Unstaged,
        Some(it) if has_unstaged_changes(it) => ChangeKind::Partial,
        Some(_) => ChangeKind::Staged,
    }
}

pub fn matches_scope(status: Option<&FileStatus>, scope: StatusScope) -> bool {
    let kind = classify(status);
    match (scope, status) {
        (StatusScope::All, _) => true,
        (_, None) => false,
        (StatusScope::Staged, _) => matches!(kind, ChangeKind::Staged | ChangeKind::Partial),
        (StatusScope::Modified | StatusScope::Unstaged, Some(it)) => {
            !matches!(kind, ChangeKind::Conflict | ChangeKind::Untracked)
                && has_unstaged_changes(it)
        }
        (StatusScope::Untracked, _) => kind == ChangeKind::Untracked,
        (StatusScope::Conflict, _) => kind == ChangeKind::Conflict,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StatusSummary {
    pub staged: usize,
    pub unstaged: usize,
    pub untracked: usize,
    pub conflicted: usize,
    pub additions: usize,
    pub deletions: usize,
    pub dirty: usize,
    /// Files whose lines could not all be counted.
    pub understated: usize,
}

pub fn summarize(statuses: &[FileStatus]) -> StatusSummary {
    let mut out = StatusSummary {
        dirty: statuses.len(),
        ..Default::default()
    };
    for status in statuses {
        match classify(Some(status)) {
            ChangeKind::Conflict => out.conflicted += 1,
            ChangeKind::Untracked => out.untracked += 1,
            _ => {
                out.staged += usize::from(status.is_staged);
                out.unstaged += usize::from(has_unstaged_changes(status));
            }
        }
        out.additions += status.additions;
        out.deletions += status.deletions;
        out.understated += usize::from(!status.warnings.is_empty());
    }
    out
}

pub fn understated_title(status: &FileStatus) -> Option<String> {
    (!status.warnings.is_empty()).then(|| {
        format!(
            "Line counts may understate this file — {}",
            status.warnings.join("; ")
        )
    })
}

pub fn understated_total_title(summary: &StatusSummary) -> Option<String> {
    (summary.understated > 0).then(|| {
        format!(
            "Total added / deleted lines across all changed files — at least this much: {} couldn't be fully counted",
            plural(summary.understated, "file", "files")
        )
    })
}

/// How many changed files each folder holds, at any depth.
pub fn dirty_ancestors<'a>(paths: impl IntoIterator<Item = &'a str>) -> HashMap<String, usize> {
    let mut counts = HashMap::new();
    for path in paths {
        for folder in ancestors_of(path) {
            *counts.entry(folder.to_string()).or_default() += 1;
        }
    }
    counts
}

/// Adds the files only the status knows, such as deleted ones.
pub fn merge_listed(listed: &[String], statuses: &[FileStatus]) -> Vec<String> {
    let mut seen: HashSet<&str> = listed.iter().map(String::as_str).collect();
    let mut out = listed.to_vec();
    for status in statuses {
        if seen.insert(&status.path) {
            out.push(status.path.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(path: &str, code: &str) -> FileStatus {
        FileStatus {
            path: path.into(),
            status_code: code.into(),
            is_staged: !code.starts_with([' ', '?']),
            ..Default::default()
        }
    }

    #[test]
    fn prefers_conflict_then_untracked_and_tells_partly_staged_from_staged() {
        let conflict = FileStatus {
            is_conflicted: true,
            ..status("a", "UU")
        };
        assert_eq!(classify(Some(&conflict)), ChangeKind::Conflict);
        for code in ["??", "?", " ?"] {
            assert!(is_untracked_code(code));
        }
        assert_eq!(classify(Some(&status("n", "??"))), ChangeKind::Untracked);
        assert_eq!(classify(Some(&status("u", " M"))), ChangeKind::Unstaged);
        assert_eq!(classify(None), ChangeKind::Clean);
        for code in ["MM", "AM", "MD", "RM"] {
            assert_eq!(classify(Some(&status("p", code))), ChangeKind::Partial);
        }
        for code in ["M ", "A ", "D ", "R "] {
            assert_eq!(classify(Some(&status("s", code))), ChangeKind::Staged);
        }
    }

    #[test]
    fn scopes_keep_what_they_name() {
        let staged = status("a", "M ");
        assert!(matches_scope(Some(&staged), StatusScope::All));
        assert!(matches_scope(Some(&staged), StatusScope::Staged));
        assert!(!matches_scope(Some(&staged), StatusScope::Modified));
        assert!(!matches_scope(None, StatusScope::Staged));
        assert!(matches_scope(None, StatusScope::All));
        let mixed = status("mixed", "MM");
        for scope in [
            StatusScope::Staged,
            StatusScope::Unstaged,
            StatusScope::Modified,
        ] {
            assert!(matches_scope(Some(&mixed), scope));
        }
    }

    #[test]
    fn counts_each_class_once_and_flags_what_was_not_counted() {
        let list = [
            FileStatus {
                additions: 2,
                deletions: 1,
                ..status("a", "M ")
            },
            FileStatus {
                additions: 3,
                ..status("b", " M")
            },
            status("c", "??"),
            FileStatus {
                is_conflicted: true,
                ..status("d", "UU")
            },
            FileStatus {
                warnings: vec!["a".into(), "b".into()],
                ..status("e", "??")
            },
        ];
        let sum = summarize(&list);
        let counts = (
            sum.staged,
            sum.unstaged,
            sum.untracked,
            sum.conflicted,
            sum.dirty,
        );
        assert_eq!(counts, (1, 1, 2, 1, 5));
        assert_eq!((sum.additions, sum.deletions, sum.understated), (5, 1, 1));
        assert_eq!(
            understated_title(&list[4]).unwrap(),
            "Line counts may understate this file — a; b"
        );
        assert_eq!(understated_title(&list[0]), None);
        assert!(understated_total_title(&sum)
            .unwrap()
            .ends_with("at least this much: 1 file couldn't be fully counted"));
        assert_eq!(understated_total_title(&StatusSummary::default()), None);
    }

    #[test]
    fn lists_files_only_the_status_knows_and_counts_folders() {
        let listed = ["a.ts".to_string(), "b.ts".to_string()];
        let merged = merge_listed(&listed, &[status("b.ts", " M"), status("gone.ts", " D")]);
        assert_eq!(merged, ["a.ts", "b.ts", "gone.ts"]);
        let counts = dirty_ancestors(["src/lib/a", "src/lib/b", "src/lib/deep/c", "docs/r", "R"]);
        assert_eq!(
            (counts["src"], counts["src/lib"], counts["src/lib/deep"]),
            (3, 3, 1)
        );
        assert_eq!((counts["docs"], counts.len()), (1, 4));
    }
}
