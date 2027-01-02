// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a diff is of, and where the lines around it are read. Ported from
//! `PopoutDiffSelection`, `src/lib/diff/contextSource.ts` and the title rules
//! of `DiffViewer.svelte`.

use serde::{Deserialize, Serialize};

use waylode_gpui_views::diff::parse::{LineKind, ParsedDiff};

use super::history_rail::compare_label;

/// The thing on screen, named exactly enough to read it again.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Selection {
    #[default]
    Nothing,
    /// One side of a file in the working tree.
    File { path: String, staged: bool },
    Commit {
        oid: String,
        path: Option<String>,
        /// Which parent of a merge to compare with, counted from 1.
        parent: Option<usize>,
    },
    /// Two commits picked in the history.
    Compare {
        base: String,
        target: String,
        path: Option<String>,
    },
    /// What a branch adds since it left another.
    Range {
        from: String,
        to: String,
        path: Option<String>,
    },
    Stash {
        oid: String,
        name: String,
        path: Option<String>,
    },
}

/// A revision to read a file at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileAt {
    Disk,
    Index,
    Commit(String),
}

impl Selection {
    pub fn path(&self) -> Option<&str> {
        match self {
            Self::Nothing => None,
            Self::File { path, .. } => Some(path),
            Self::Commit { path, .. }
            | Self::Compare { path, .. }
            | Self::Range { path, .. }
            | Self::Stash { path, .. } => path.as_deref(),
        }
    }

    /// The same commit, pair or stash with another file open.
    pub fn with_path(&self, to: Option<String>) -> Self {
        let mut next = self.clone();
        match &mut next {
            Self::Nothing | Self::File { .. } => {}
            Self::Commit { path, .. }
            | Self::Compare { path, .. }
            | Self::Range { path, .. }
            | Self::Stash { path, .. } => *path = to,
        }
        next
    }

    pub fn is_staged(&self) -> bool {
        matches!(self, Self::File { staged: true, .. })
    }

    /// Where the new side of this diff can be read whole.
    pub fn new_side(&self) -> Option<FileAt> {
        let at = match self {
            Self::Nothing => return None,
            Self::File { staged: true, .. } => return Some(FileAt::Index),
            Self::File { .. } => return Some(FileAt::Disk),
            Self::Commit { oid, .. } | Self::Stash { oid, .. } => oid,
            Self::Compare { target, .. } => target,
            Self::Range { to, .. } => to,
        };
        (!at.is_empty()).then(|| FileAt::Commit(at.clone()))
    }

    /// The name to show when the diff does not name one file itself.
    pub fn fallback_title(&self) -> String {
        if let Some(path) = self.path() {
            return path.to_string();
        }
        match self {
            Self::Commit { oid, .. } => format!("commit {}", oid.get(..8).unwrap_or(oid)),
            Self::Compare { base, target, .. } => {
                format!("compare {}", compare_label(base, target))
            }
            Self::Range { from, to, .. } => format!("{from}...{to}"),
            Self::Stash { name, .. } => format!("stash {name}"),
            Self::Nothing | Self::File { .. } => "Diff".to_string(),
        }
    }

    /// Scope of the viewed marks: the same pair keeps its marks.
    pub fn scope(&self, repo: &str) -> String {
        let (commit, pair) = match self {
            Self::Nothing | Self::File { .. } => ("", String::new()),
            Self::Commit { oid, parent, .. } => (
                oid.as_str(),
                parent.map(|n| format!("parent {n}")).unwrap_or_default(),
            ),
            Self::Compare { base, target, .. } => (target.as_str(), format!("{base}..{target}")),
            Self::Range { from, to, .. } => ("", format!("{from}...{to}")),
            Self::Stash { oid, .. } => (oid.as_str(), "stash".to_string()),
        };
        format!("{repo}\0{commit}\0{pair}")
    }

    pub fn viewed_scope(&self, repo: &str) -> String {
        format!("{}\0{}", self.scope(repo), u8::from(self.is_staged()))
    }

    pub fn comment_scope(&self, repo: &str) -> String {
        format!("diff:{}", self.scope(repo))
    }
}

/// The lines of a file as this diff would print them. A checked out file may
/// have `\r\n` that Git does not store, and a hunk with them would not apply.
pub fn context_lines(text: &str, at: &FileAt, diff: &ParsedDiff) -> Vec<String> {
    let new_side = |kind| matches!(kind, LineKind::Add | LineKind::Context);
    let keeps_cr = *at != FileAt::Disk
        || (0..diff.lines.len())
            .any(|line| new_side(diff.lines[line].kind) && diff.content(line).ends_with('\r'));
    let mut lines: Vec<String> = text
        .split('\n')
        .map(|line| match line.strip_suffix('\r') {
            Some(line) if !keeps_cr => line.to_string(),
            _ => line.to_string(),
        })
        .collect();
    if lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines
}

pub fn is_image_path(path: &str) -> bool {
    let extension = path
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase());
    extension.is_some_and(|ext| {
        ["png", "jpg", "jpeg", "gif", "webp", "bmp", "svg"].contains(&ext.as_str())
    })
}

pub fn is_svg_path(path: &str) -> bool {
    path.to_ascii_lowercase().ends_with(".svg")
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn commit(oid: &str) -> Selection {
        Selection::Commit {
            oid: oid.into(),
            path: None,
            parent: None,
        }
    }

    fn range(from: &str, to: &str) -> Selection {
        Selection::Range {
            from: from.into(),
            to: to.into(),
            path: None,
        }
    }

    #[test]
    fn the_lines_around_a_hunk_come_from_the_version_on_screen() {
        let file = |staged| Selection::File {
            path: "a".into(),
            staged,
        };
        assert_eq!(file(true).new_side(), Some(FileAt::Index));
        assert_eq!(file(false).new_side(), Some(FileAt::Disk));
        let at = |id: &str| Some(FileAt::Commit(id.into()));
        assert_eq!(range("main", "feature/x").new_side(), at("feature/x"));
        assert_eq!(range("main", "").new_side(), None);
        assert_eq!(commit("abc").new_side(), at("abc"));
        let compare = Selection::Compare {
            base: "abc".into(),
            target: "def".into(),
            path: None,
        };
        assert_eq!(compare.new_side(), at("def"));
        assert_eq!(Selection::Nothing.new_side(), None);
    }

    #[test]
    fn a_checked_out_line_ending_is_kept_only_when_the_diff_has_it() {
        let crlf = ParsedDiff::parse(Arc::from("@@ -2 +2 @@\n-old\r\n+new\r\n"));
        let lf = ParsedDiff::parse(Arc::from("@@ -2 +2 @@\n-old\n+new\n"));
        let removed = ParsedDiff::parse(Arc::from("@@ -2 +2 @@\n-old\r\n+new\n"));
        let text = "one\r\nnew\r\n";
        assert_eq!(
            context_lines(text, &FileAt::Disk, &crlf),
            ["one\r", "new\r"]
        );
        assert_eq!(context_lines(text, &FileAt::Disk, &lf), ["one", "new"]);
        assert_eq!(context_lines(text, &FileAt::Disk, &removed), ["one", "new"]);
        assert_eq!(
            context_lines("one\r\ntwo\n", &FileAt::Index, &lf),
            ["one\r", "two"]
        );
        let at = FileAt::Commit("abc".into());
        assert_eq!(context_lines("one\r\n\n", &at, &lf), ["one\r", ""]);
        assert!(context_lines("", &FileAt::Disk, &lf).is_empty());
    }

    #[test]
    fn a_title_names_what_is_compared() {
        assert_eq!(commit("0123456789ab").fallback_title(), "commit 01234567");
        assert_eq!(range("main", "x").fallback_title(), "main...x");
        assert_eq!(
            commit("0123")
                .with_path(Some("a.rs".into()))
                .fallback_title(),
            "a.rs"
        );
        assert_eq!(Selection::Nothing.fallback_title(), "Diff");
    }

    #[test]
    fn marks_and_comments_belong_to_one_pair_of_versions() {
        let one = commit("a").viewed_scope("/r");
        assert_ne!(one, commit("b").viewed_scope("/r"));
        assert_ne!(one, commit("a").viewed_scope("/s"));
        assert_eq!(
            one,
            commit("a").with_path(Some("x".into())).viewed_scope("/r")
        );
        assert_ne!(
            range("a", "b").comment_scope("/r"),
            range("a", "c").comment_scope("/r")
        );
    }

    #[test]
    fn images_are_known_by_their_names() {
        assert!(is_image_path("a/b.PNG") && is_image_path("x.jpeg") && is_svg_path("x.SVG"));
        assert!(!is_image_path("png") && !is_image_path("a.pdf"));
    }
}
