// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a diff is about, read from the same bytes the body renders.

use super::git_paths::{git_header_sides, is_dev_null, parse_header_path, strip_side_prefix};
use super::is_js_space;
use super::parse::{opens_file, parse_hunk_header, LineKind, ParsedDiff};

/// One `@@` hunk.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiffHunk {
    /// Index of the `@@` row in the source lines.
    pub index: usize,
    /// The header text, minus the trailing section heading.
    pub header: String,
    /// The `fn main()`-style heading after the closing `@@`.
    pub heading: String,
    pub additions: u64,
    pub deletions: u64,
}

/// The rows belonging to one file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiffFileSection {
    /// Index of the first row.
    pub index: usize,
    /// Exclusive end.
    pub end: usize,
    /// Path of the new side, or of the old side for a deletion.
    pub path: String,
    /// Set only when the file moved.
    pub old_path: Option<String>,
    pub additions: u64,
    pub deletions: u64,
    pub binary: bool,
    pub created: bool,
    pub deleted: bool,
    pub hunks: Vec<DiffHunk>,
}

/// Every file section in a diff, with totals.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiffOutline {
    pub files: Vec<DiffFileSection>,
    pub additions: u64,
    pub deletions: u64,
    /// Rows came before any file header, so callers must not claim to know
    /// which file they belong to.
    pub headerless: bool,
}

fn build_hunk(index: usize, content: &str) -> DiffHunk {
    // A heading holding a line terminator is not split off, as in outline.ts.
    let parsed =
        parse_hunk_header(content).filter(|h| !h.rest.contains(['\r', '\u{2028}', '\u{2029}']));
    let (header, heading) = match &parsed {
        Some(h) => (h.header, h.rest.trim_matches(is_js_space)),
        None => (content, ""),
    };
    DiffHunk {
        index,
        header: header.to_string(),
        heading: heading.to_string(),
        ..DiffHunk::default()
    }
}

impl DiffOutline {
    /// Builds the outline; a section opens on each `diff --git` row.
    pub fn build(diff: &ParsedDiff) -> Self {
        let mut outline = Self::default();
        for (i, line) in diff.lines.iter().enumerate() {
            let content = diff.content(i);
            let opens = opens_file(line.kind, content);
            if opens || outline.files.is_empty() {
                outline.headerless |= !opens;
                outline.files.push(DiffFileSection {
                    index: i,
                    ..DiffFileSection::default()
                });
            }
            let Some(section) = outline.files.last_mut() else {
                continue;
            };
            section.end = i + 1;
            if opens {
                if let Some((old, new)) = git_header_sides(content) {
                    let moved = old != new && !is_dev_null(&old) && !is_dev_null(&new);
                    section.path = if is_dev_null(&new) { old.clone() } else { new };
                    section.old_path = moved.then_some(old);
                }
                continue;
            }
            match line.kind {
                LineKind::Binary => section.binary = true,
                LineKind::Header if content.starts_with("@@") => {
                    section.hunks.push(build_hunk(i, content));
                }
                // These refine a section whose `diff --git` row was missing
                // or unreadable.
                LineKind::Header if content.starts_with("--- ") => {
                    let path = parse_header_path(content);
                    if is_dev_null(&path) {
                        section.created = true;
                    } else if section.path.is_empty() {
                        section.path = strip_side_prefix(&path).to_string();
                    }
                }
                LineKind::Header if content.starts_with("+++ ") => {
                    let path = parse_header_path(content);
                    if is_dev_null(&path) {
                        section.deleted = true;
                    } else {
                        section.path = strip_side_prefix(&path).to_string();
                    }
                }
                LineKind::Add => {
                    section.additions += 1;
                    if let Some(hunk) = section.hunks.last_mut() {
                        hunk.additions += 1;
                    }
                }
                LineKind::Del => {
                    section.deletions += 1;
                    if let Some(hunk) = section.hunks.last_mut() {
                        hunk.deletions += 1;
                    }
                }
                LineKind::Header | LineKind::Meta | LineKind::Context => {}
            }
        }
        outline.additions = outline.files.iter().map(|f| f.additions).sum();
        outline.deletions = outline.files.iter().map(|f| f.deletions).sum();
        outline
    }

    /// Position of the section holding `line`, for the sticky header.
    pub fn section_at(&self, line: usize) -> Option<usize> {
        if self.files.is_empty() {
            return None;
        }
        let after = self.files.partition_point(|f| f.index <= line);
        Some(after.saturating_sub(1))
    }

    /// Files whose path the diff names.
    pub fn named(&self) -> impl Iterator<Item = &DiffFileSection> {
        self.files.iter().filter(|f| !f.path.is_empty())
    }
}
