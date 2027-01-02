// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a screen reader says for a row: everything the graph shows by drawing.
//! Ported from `composeFocusAnnouncement` in `CommitTable.svelte`.

use super::short;
use crate::wire::VisualCommitRow;

/// What is known about a row beyond the row itself.
#[derive(Clone, Copy, Debug, Default)]
pub struct Around<'a> {
    pub mainline: Option<&'a str>,
    pub joins: Option<&'a VisualCommitRow>,
    /// The graph goes on below the loaded page.
    pub has_more: bool,
    pub author_commits: Option<usize>,
    pub pull_request: Option<&'a str>,
}

/// The parents of a row that the loaded history does not have.
pub fn missing_parents(row: &VisualCommitRow) -> Vec<&str> {
    row.connections
        .iter()
        .zip(&row.parent_ids)
        .filter(|(line, id)| line.is_dangling && !id.is_empty())
        .map(|(_, id)| id.as_str())
        .collect()
}

pub fn kind(row: &VisualCommitRow) -> &'static str {
    if row.is_merge {
        "Merge commit"
    } else if row.is_root {
        "Root commit"
    } else {
        "Commit"
    }
}

fn or<'a>(text: &'a str, fallback: &'a str) -> &'a str {
    if text.is_empty() {
        fallback
    } else {
        text
    }
}

pub fn announce(row: &VisualCommitRow, when: &str, around: Around<'_>) -> String {
    let mut said = vec![
        format!(
            "{} {}: {}.",
            kind(row),
            short(&row.id, 7),
            or(&row.summary, "no commit message")
        ),
        format!(
            "By {}, {}.",
            or(&row.author_name, "unknown"),
            or(when, "unknown time")
        ),
    ];
    if row.is_mainline {
        said.push(format!(
            "On {}, the first-parent line.",
            around.mainline.unwrap_or("the mainline")
        ));
    }
    if let Some(target) = around.joins {
        said.push(format!(
            "Merges into {}: {}.",
            short(&target.id, 7),
            or(&target.summary, "no commit message")
        ));
    }
    let missing = missing_parents(row);
    if let Some(first) = missing.first() {
        let rest = match missing.len() {
            1 => "is".to_string(),
            many => format!("and {} more are", many - 1),
        };
        let more = if around.has_more {
            "; load older history to follow it"
        } else {
            ""
        };
        said.push(format!(
            "Parent {} {rest} outside the loaded history{more}.",
            short(first, 7)
        ));
    }
    if let Some(line) = around.pull_request {
        said.push(format!("{line}."));
    }
    if let Some(count) = around.author_commits.filter(|count| *count > 0) {
        let commits = if count == 1 { "commit" } else { "commits" };
        said.push(format!(
            "{count} {commits} by this author in the loaded history."
        ));
    }
    said.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::fixture::{edge, row};

    #[test]
    fn says_what_the_drawing_shows() {
        let mut commit = row("aaaaaaaaaa");
        commit.summary = "Fix it".into();
        commit.author_name = "Ada".into();
        commit.is_mainline = true;
        let mut target = row("bbbbbbbbbb");
        target.summary.clear();
        let said = announce(
            &commit,
            "3d ago",
            Around {
                mainline: Some("main"),
                joins: Some(&target),
                author_commits: Some(2),
                ..Around::default()
            },
        );
        assert_eq!(
            said,
            "Commit aaaaaaa: Fix it. By Ada, 3d ago. On main, the first-parent line. \
             Merges into bbbbbbb: no commit message. 2 commits by this author in the loaded history."
        );
    }

    #[test]
    fn says_what_is_outside_the_page_and_what_is_not_known() {
        let mut commit = row("aaaaaaaaaa");
        commit.summary.clear();
        commit.author_name.clear();
        commit.parent_ids = vec!["ccccccccc".into(), "ddddddddd".into()];
        commit.connections = vec![edge(0, 0, 0), edge(0, 1, 0)];
        for line in &mut commit.connections {
            line.is_dangling = true;
        }
        let around = Around {
            has_more: true,
            ..Around::default()
        };
        assert_eq!(
            announce(&commit, "", around),
            "Commit aaaaaaa: no commit message. By unknown, unknown time. Parent ccccccc and 1 \
             more are outside the loaded history; load older history to follow it."
        );
    }
}
