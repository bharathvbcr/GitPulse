// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The changed files of a commit. Ported from `src/lib/diff/commitFilesNotice.ts`.

use waylode_gpui_views::kit::format::grouped;

use super::failure::capitalized;
use crate::wire::CommitDetails;

/// How many files are drawn at first, and added by "Show more".
pub const STEP: usize = 200;
/// How many lines of a diff the pane shows before it points at the full one.
pub const PREVIEW_LINES: usize = 2_000;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FilesSummary {
    pub count: String,
    /// The line totals leave something out.
    pub partial: bool,
    pub note: Option<String>,
}

pub fn summarize(details: &CommitDetails) -> FilesSummary {
    let listed = grouped(details.changed_files.len() as u64);
    if let Some(reason) = details
        .numstat_truncation_reason
        .as_deref()
        .filter(|reason| !reason.is_empty())
    {
        return FilesSummary {
            count: format!("{listed}+"),
            partial: true,
            note: Some(format!(
                "{}. Only the first {listed} files are listed and the +/- totals are partial.",
                capitalized(reason)
            )),
        };
    }
    if details.files_list_truncated {
        let total = details
            .files_total_count
            .map_or_else(|| listed.clone(), |total| grouped(total as u64));
        return FilesSummary {
            note: Some(format!(
                "Only the first {listed} of {total} files are listed."
            )),
            count: total,
            partial: false,
        };
    }
    FilesSummary {
        count: details.changed_files.len().to_string(),
        ..Default::default()
    }
}

/// The start of a diff that is short enough to draw, and whether it was cut.
pub fn preview(text: &str) -> (Vec<&str>, bool) {
    let mut lines = text.lines();
    let shown: Vec<&str> = lines.by_ref().take(PREVIEW_LINES).collect();
    let cut = lines.next().is_some();
    (shown, cut)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    Added,
    Removed,
    Hunk,
    Header,
    Context,
}

pub fn line_kinds(lines: &[&str]) -> Vec<LineKind> {
    // "---" and "+++" are names only above the first hunk of a file.
    let mut inside = false;
    lines
        .iter()
        .map(|line| {
            if line.starts_with("diff ") {
                inside = false;
            }
            if line.starts_with("@@") {
                inside = true;
                return LineKind::Hunk;
            }
            match line.as_bytes().first() {
                _ if !inside => LineKind::Header,
                Some(b'+') => LineKind::Added,
                Some(b'-') => LineKind::Removed,
                _ => LineKind::Context,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::CommitFileChange;

    fn details(files: usize) -> CommitDetails {
        CommitDetails {
            changed_files: vec![CommitFileChange::default(); files],
            ..Default::default()
        }
    }

    #[test]
    fn a_commit_read_whole_has_no_note() {
        let summary = summarize(&details(3));
        assert_eq!(
            (summary.count.as_str(), summary.partial, summary.note),
            ("3", false, None)
        );
    }

    #[test]
    fn a_cut_list_gives_the_true_count() {
        let summary = summarize(&CommitDetails {
            files_list_truncated: true,
            files_total_count: Some(12_000),
            ..details(5)
        });
        assert_eq!(summary.count, "12,000");
        assert!(!summary.partial);
        assert_eq!(
            summary.note.as_deref(),
            Some("Only the first 5 of 12,000 files are listed.")
        );
    }

    #[test]
    fn a_cut_stream_is_never_an_exact_count() {
        let summary = summarize(&CommitDetails {
            files_list_truncated: true,
            numstat_truncation_reason: Some("git output exceeded 4 MB".into()),
            ..details(5_000)
        });
        assert_eq!(summary.count, "5,000+");
        assert!(summary.partial);
        let note = summary.note.unwrap();
        assert!(note.contains("Git output exceeded 4 MB") && note.contains("totals are partial"));
    }

    #[test]
    fn a_long_diff_is_cut_and_says_so() {
        assert_eq!(preview("a\nb"), (vec!["a", "b"], false));
        assert!(!preview(&"x\n".repeat(PREVIEW_LINES)).1);
        let (lines, cut) = {
            let text = "x\n".repeat(PREVIEW_LINES + 1);
            let (lines, cut) = preview(&text);
            (lines.len(), cut)
        };
        assert_eq!((lines, cut), (PREVIEW_LINES, true));
    }

    #[test]
    fn a_removed_line_of_dashes_is_not_a_file_name() {
        use LineKind::*;
        let lines = [
            "diff --git a/x b/x",
            "--- a/x",
            "+++ b/x",
            "@@ -1 +1 @@",
            "--- old",
            "+new",
            " same",
            "diff --git a/y b/y",
            "--- a/y",
        ];
        assert_eq!(
            line_kinds(&lines),
            [Header, Header, Header, Hunk, Removed, Added, Context, Header, Header]
        );
    }
}
