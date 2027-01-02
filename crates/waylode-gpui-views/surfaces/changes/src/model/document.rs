// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A diff made ready to draw, and the words of its header. Ported from the
//! derived values of `DiffViewer.svelte` and `src/lib/diff/outline.ts`.

use std::collections::HashMap;
use std::sync::Arc;

use waylode_gpui_views::diff::minimap::{build_ticks, Tick, MAX_TICKS};
use waylode_gpui_views::diff::outline::{DiffFileSection, DiffHunk, DiffOutline};
use waylode_gpui_views::diff::parse::{LineKind, ParsedDiff};
use waylode_gpui_views::diff::row_model::{line_tones, split_tones, SplitModel, SplitRow, Tone};
use waylode_gpui_views::explorer::text::{MAX_DRAWN_LINE_BYTES, TAB_WIDTH};
use waylode_gpui_views::kit::format::grouped;

use super::context::{expand_context, Asked, HunkKey, HunkMeta};
use super::lfs_pointer::{detect_pointer_diff, LfsPointerDiff};
use super::patch_builder::{discardable_worktree_id, shown_index_id};
use super::review_comments::Side;
use super::viewed_files::shown_content_ids;
use crate::wire::DiffPayload;

pub const MAX_RENDER_LINES: usize = 300_000;
pub const SYNTAX_MAX_LINES: usize = 60_000;

/// One way of laying out the rows.
#[derive(Clone, Debug, Default)]
pub struct Rows {
    pub tones: Vec<Tone>,
    pub ticks: Vec<Tick>,
    /// Where files begin, in per cent from the top.
    pub marks: Vec<f64>,
}

impl Rows {
    fn new(tones: Vec<Tone>, files: impl Iterator<Item = usize>) -> Self {
        let total = tones.len();
        let last = total.saturating_sub(1);
        let marks = files.map(|row| row.min(last) as f64 / total.max(1) as f64 * 100.0);
        Self {
            marks: marks.filter(|mark| *mark > 0.0).collect(),
            ticks: build_ticks(&tones, MAX_TICKS),
            tones,
        }
    }
}

/// The diff as Git wrote it, before more of the file is shown around it.
struct Source {
    diff: ParsedDiff,
    outline: DiffOutline,
    /// The whole text, for copying.
    text: Arc<str>,
    /// Why the backend cut it, when it did.
    cut: Option<String>,
    /// The viewer shows only its first [`MAX_RENDER_LINES`].
    cut_here: bool,
    /// What each file's change is, to see later that it is another one.
    content_ids: HashMap<String, String>,
}

pub struct Document {
    source: Arc<Source>,
    pub diff: ParsedDiff,
    pub outline: DiffOutline,
    pub split: SplitModel,
    pub unified_rows: Rows,
    pub split_rows: Rows,
    /// Rows a hunk header stands on, and what is hidden around them.
    pub hunks: HashMap<usize, HunkMeta>,
    /// Digits of the largest line number, at least 3.
    pub digits: usize,
    /// Columns of the longest line.
    pub columns: usize,
    /// Added, removed and context lines.
    pub code_lines: usize,
    pub pointers: Option<LfsPointerDiff>,
}

impl Document {
    pub fn build(payload: DiffPayload) -> Self {
        let text: Arc<str> = Arc::from(payload.text);
        let mut diff = ParsedDiff::parse(text.clone());
        let cut_here = diff.truncate(MAX_RENDER_LINES);
        let cut = payload.truncated.then(|| {
            payload
                .truncation_reason
                .unwrap_or_else(|| "is incomplete".into())
        });
        let outline = DiffOutline::build(&diff);
        let source = Source {
            content_ids: shown_content_ids(&diff, &outline),
            diff,
            outline,
            text,
            cut,
            cut_here,
        };
        Self::derive(Arc::new(source), None, &HashMap::new(), &HashMap::new())
    }

    /// The same diff with more of each file around its hunks.
    pub fn expanded(
        &self,
        path: Option<&str>,
        files: &HashMap<String, Vec<String>>,
        asked: &HashMap<HunkKey, Asked>,
    ) -> Self {
        Self::derive(self.source.clone(), path, files, asked)
    }

    fn derive(
        source: Arc<Source>,
        path: Option<&str>,
        files: &HashMap<String, Vec<String>>,
        asked: &HashMap<HunkKey, Asked>,
    ) -> Self {
        let expanded = expand_context(&source.diff, &source.outline, path, files, asked);
        let diff = expanded.diff;
        let outline = DiffOutline::build(&diff);
        let split = SplitModel::build(&diff);
        let starts = || outline.files.iter().map(|file| file.index);
        let row = |line: usize| split.line_to_row.get(line).copied().unwrap_or(0);
        let unified_rows = Rows::new(line_tones(&diff), starts());
        let split_rows = Rows::new(split_tones(&diff, &split), starts().map(row));
        let largest = diff
            .lines
            .iter()
            .filter_map(|l| l.old_no.max(l.new_no))
            .max();
        let columns = (0..diff.lines.len()).map(|line| columns(diff.content(line)));
        let columns = columns.max().unwrap_or(0);
        let code_lines = diff.lines.iter().filter(|line| is_code(line.kind)).count();
        let pointers = detect_pointer_diff(&diff);
        Self {
            hunks: expanded.hunks,
            digits: largest.unwrap_or(0).to_string().len().max(3),
            columns,
            code_lines,
            pointers,
            unified_rows,
            split_rows,
            split,
            outline,
            diff,
            source,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.diff.lines.is_empty()
    }

    /// The diff as Git wrote it, as far as it was read.
    pub fn text(&self) -> &str {
        &self.source.text
    }

    pub fn same_source(&self, other: &Self) -> bool {
        self.source.text == other.source.text && self.source.cut == other.source.cut
    }

    pub fn content_ids(&self) -> &HashMap<String, String> {
        &self.source.content_ids
    }

    /// The diff before more lines were added around it.
    pub fn original(&self) -> &ParsedDiff {
        &self.source.diff
    }

    pub fn cut(&self) -> Option<&str> {
        self.source.cut.as_deref()
    }

    /// Not every row of the change is here.
    pub fn is_partial(&self) -> bool {
        self.source.cut.is_some() || self.source.cut_here
    }

    /// What to say above a diff that is not all here.
    pub fn cut_notice(&self) -> Option<String> {
        if let Some(why) = &self.source.cut {
            return Some(format!(
                "This diff {why} — showing the first {} lines. Open individual files from the rail to see the rest. Staging is disabled here because a partial diff would stage less than these rows show.",
                grouped(self.code_lines as u64)
            ));
        }
        let max = grouped(MAX_RENDER_LINES as u64);
        self.source.cut_here.then(|| {
            format!("Diff exceeds {max} lines — showing the first {max}. Use the filter bar or open specific files instead of one massive commit.")
        })
    }

    pub fn section_at(&self, line: usize) -> Option<&DiffFileSection> {
        self.outline
            .section_at(line)
            .map(|at| &self.outline.files[at])
    }

    pub fn hunk_at(&self, line: usize) -> Option<&DiffHunk> {
        let hunks = &self.section_at(line)?.hunks;
        hunks[..hunks.partition_point(|hunk| hunk.index <= line)].last()
    }

    /// The only file of the diff, when it names one.
    pub fn single(&self) -> Option<&DiffFileSection> {
        match &self.outline.files[..] {
            [only] if !self.outline.headerless => Some(only),
            _ => None,
        }
    }

    pub fn title(&self, fallback: &str) -> String {
        let mut named = self.outline.named();
        match (self.outline.headerless, named.next(), named.count()) {
            (true, ..) | (_, None, _) => fallback.to_string(),
            (_, Some(only), 0) => only.path.clone(),
            (_, Some(_), more) => format!("{} files", more + 1),
        }
    }

    /// The path, number and side a comment on this row is anchored to.
    pub fn anchor(&self, line: usize, fallback: Option<&str>) -> Option<Anchor> {
        let row = self.diff.lines.get(line)?;
        let (side, number) = match row.kind {
            LineKind::Del => (Side::Old, row.old_no.or(row.new_no)),
            LineKind::Add => (Side::New, row.new_no.or(row.old_no)),
            LineKind::Context => (Side::Ctx, row.new_no.or(row.old_no)),
            _ => return None,
        };
        let path = self.section_at(line).map(|section| section.path.as_str());
        let path = path.filter(|path| !path.is_empty()).or(fallback)?;
        Some(Anchor {
            path: path.to_string(),
            line: u32::try_from(number?).ok().filter(|line| *line > 0)?,
            side,
        })
    }

    /// The row a comment or finding is on.
    pub fn row_of(&self, path: &str, number: u32, side: Side) -> Option<usize> {
        (0..self.diff.lines.len()).find(|line| {
            self.anchor(*line, None)
                .is_some_and(|at| at.line == number && at.path == path && at.side.is_with(side))
        })
    }

    pub fn can_select(&self, line: usize) -> bool {
        let line = self.diff.lines.get(line);
        line.is_some_and(|line| matches!(line.kind, LineKind::Add | LineKind::Del))
    }

    pub fn index_id(&self, staging: bool) -> String {
        shown_index_id(&self.diff, staging)
    }

    pub fn worktree_id(&self) -> Option<String> {
        discardable_worktree_id(&self.diff)
    }

    /// The code of one file on one side with the row of each line, for the
    /// highlighter to read as a whole.
    pub fn code_of(&self, section: &DiffFileSection, old: bool) -> (String, Vec<usize>) {
        let mut code = String::new();
        let mut rows = Vec::new();
        for line in section.index..section.end.min(self.diff.lines.len()) {
            let wanted = match self.diff.lines[line].kind {
                LineKind::Del => old,
                LineKind::Add | LineKind::Context => !old,
                _ => continue,
            };
            // Removed lines are read among the context they stood in.
            let context = old && self.diff.lines[line].kind == LineKind::Context;
            if wanted || context {
                let body = self.diff.body(line);
                code.push_str(body.strip_suffix('\r').unwrap_or(body));
                code.push('\n');
                rows.push(if wanted { line } else { usize::MAX });
            }
        }
        (code, rows)
    }

    /// The line a row of a layout stands on.
    pub fn line_of(&self, row: usize, split: bool) -> usize {
        if split {
            self.split.line_for_row(row)
        } else {
            row.min(self.diff.lines.len().saturating_sub(1))
        }
    }

    pub fn row_for(&self, line: usize, split: bool) -> usize {
        if split {
            self.split.line_to_row.get(line).copied().unwrap_or(0)
        } else {
            line
        }
    }

    pub fn rows(&self, split: bool) -> &Rows {
        if split {
            &self.split_rows
        } else {
            &self.unified_rows
        }
    }

    /// The lines a row draws, old side first.
    pub fn lines_of(&self, row: usize, split: bool) -> [Option<usize>; 2] {
        match self.split.rows.get(row).filter(|_| split) {
            Some(SplitRow::Code { left, right }) => [*left, *right],
            Some(SplitRow::Span(line)) => [Some(*line), None],
            None => [Some(row), None],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Anchor {
    pub path: String,
    pub line: u32,
    pub side: Side,
}

/// About how many monospace columns a line is drawn in.
fn columns(line: &str) -> usize {
    if line.len() > MAX_DRAWN_LINE_BYTES {
        return MAX_DRAWN_LINE_BYTES;
    }
    line.chars().fold(0, |at, c| match c {
        '\t' => at + TAB_WIDTH - at % TAB_WIDTH,
        // From Hangul Jamo on, scripts and emoji drawn two columns wide.
        '\u{1100}'.. => at + 2,
        _ => at + 1,
    })
}

pub fn is_code(kind: LineKind) -> bool {
    matches!(kind, LineKind::Add | LineKind::Del | LineKind::Context)
}

/// Git's letter for a file, as the file list shows it.
pub fn section_status(section: &DiffFileSection) -> &'static str {
    match section {
        section if section.created => "A",
        section if section.deleted => "D",
        section if section.old_path.is_some() => "R",
        _ => "M",
    }
}

pub fn churn_summary(additions: usize, deletions: usize) -> String {
    if additions + deletions == 0 {
        return String::new();
    }
    let (additions, deletions) = (grouped(additions as u64), grouped(deletions as u64));
    format!("+{additions} −{deletions}")
}

pub fn empty_copy(is_merge: bool) -> (&'static str, &'static str) {
    if is_merge {
        (
            "Merge commit — no textual diff",
            "Git omits the combined diff for merges that resolved cleanly. Open one of its parents or pick a changed file from the commit details.",
        )
    } else {
        (
            "No diff selected",
            "Select a changed file from the sidebar or a commit from the graph to view diffs.",
        )
    }
}

/// How the highlighter names the language of a file: its extension, else its
/// whole name.
pub fn language_key(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.')
        .map_or(name, |(_, extension)| extension)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TWO: &str = "diff --git a/one.rs b/one.rs\nindex 1111111..2222222 100644\n--- a/one.rs\n+++ b/one.rs\n@@ -1,3 +1,3 @@ fn a()\n a\n-b\n+c\n d\ndiff --git a/old.rs b/new.rs\nsimilarity index 90%\nrename from old.rs\nrename to new.rs\n--- a/old.rs\n+++ b/new.rs\n@@ -5 +5 @@\n-x\n+y\n";

    fn document(text: &str) -> Document {
        Document::build(DiffPayload {
            text: text.into(),
            ..DiffPayload::default()
        })
    }

    #[test]
    fn a_header_names_one_file_or_counts_them() {
        let doc = document(TWO);
        assert_eq!(doc.title("x"), "2 files");
        assert_eq!(
            doc.outline
                .files
                .iter()
                .map(section_status)
                .collect::<Vec<_>>(),
            ["M", "R"]
        );
        assert_eq!(doc.code_lines, 6);
        assert!(doc.single().is_none());
        let one = document(&TWO[..TWO.find("diff --git a/old").expect("second")]);
        assert_eq!(one.title("x"), "one.rs");
        assert_eq!(one.single().map(|file| file.path.as_str()), Some("one.rs"));
        assert_eq!(document("").title("commit abc"), "commit abc");
        assert_eq!(churn_summary(1234, 7), "+1,234 −7");
        assert_eq!(churn_summary(0, 0), "");
    }

    #[test]
    fn a_row_knows_its_hunk_and_its_place_in_the_file() {
        let doc = document(TWO);
        assert_eq!(
            doc.hunk_at(7).map(|hunk| hunk.heading.as_str()),
            Some("fn a()")
        );
        assert!(doc.hunk_at(1).is_none());
        let at = |line| doc.anchor(line, None).map(|at| (at.path, at.line, at.side));
        assert_eq!(at(6), Some(("one.rs".into(), 2, Side::Old)));
        assert_eq!(at(7), Some(("one.rs".into(), 2, Side::New)));
        assert_eq!(at(8), Some(("one.rs".into(), 3, Side::Ctx)));
        assert_eq!(at(4), None);
        assert_eq!(doc.row_of("one.rs", 2, Side::Old), Some(6));
        assert_eq!(doc.row_of("one.rs", 3, Side::New), Some(8));
        assert_eq!(doc.row_of("new.rs", 99, Side::New), None);
    }

    #[test]
    fn a_partial_diff_says_why() {
        let doc = Document::build(DiffPayload {
            text: TWO.into(),
            truncated: true,
            truncation_reason: Some("is larger than 8 MiB".into()),
        });
        assert!(doc.is_partial());
        let notice = doc.cut_notice().expect("a notice");
        assert!(notice.starts_with("This diff is larger than 8 MiB — showing the first 6 lines."));
        assert_eq!(document(TWO).cut_notice(), None);
        let long = format!(
            "@@ -0,0 +1,400000 @@\n{}",
            "+x\n".repeat(MAX_RENDER_LINES + 5)
        );
        let long = document(&long);
        assert_eq!(long.diff.lines.len(), MAX_RENDER_LINES);
        assert!(long
            .cut_notice()
            .is_some_and(|n| n.starts_with("Diff exceeds 300,000 lines")));
    }

    #[test]
    fn both_sides_are_read_whole_for_their_colours() {
        let doc = document(TWO);
        let (code, rows) = doc.code_of(&doc.outline.files[0], true);
        assert_eq!(code, "a\nb\nd\n");
        assert_eq!(rows, [usize::MAX, 6, usize::MAX]);
        let (code, rows) = doc.code_of(&doc.outline.files[0], false);
        assert_eq!((code.as_str(), &rows[..]), ("a\nc\nd\n", &[5, 7, 8][..]));
        assert_eq!(language_key("a/b.test.ts"), "ts");
        assert_eq!(language_key("docker/Dockerfile"), "Dockerfile");
    }
}
