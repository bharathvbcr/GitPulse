// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A unified git diff as paired side-by-side rows.
//!
//! Classification, pairing and word diffs follow `src/lib/diff/wordDiff.ts` and
//! `rowModel.ts` line for line, so the native explorer and the web view show
//! the same rows for the same diff. In a replacement block `del[k]` faces
//! `add[k]`, and the longer side spills into rows with one empty column.

use std::ops::Range;

use serde::Serialize;

/// Tokens word-diffed per side; the rest of the line is one last token.
const MAX_TOKENS: usize = 500;
/// UTF-16 length past which a pair is marked changed as a whole.
const MAX_LINE_UNITS: usize = 50_000;
/// Table cells one [`SplitDiff::word_diffs`] call may spend.
pub const WORD_DIFF_CELL_BUDGET: usize = 1_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum LineKind {
    Added,
    Removed,
    Context,
    /// `@@ ... @@`
    Hunk,
    /// `---` / `+++` file headers and the no-newline marker.
    Header,
    /// `diff --git`, modes, renames, `git show` prose.
    Meta,
    Binary,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: LineKind,
    /// Absent when the hunk header could not be read.
    pub old_no: Option<u64>,
    pub new_no: Option<u64>,
    /// The file side(s) this line is on end without a newline here.
    pub no_newline: bool,
    raw: Range<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SplitRowKind {
    Context,
    Added,
    Removed,
    /// A removed line facing the added line that replaced it.
    Modified,
    /// Full-width rows; the line is in both `left` and `right`.
    HunkHeader,
    Header,
    Meta,
    Binary,
}

impl SplitRowKind {
    pub fn is_change(self) -> bool {
        matches!(self, Self::Added | Self::Removed | Self::Modified)
    }

    /// Drawn across both columns.
    pub fn is_span(self) -> bool {
        matches!(
            self,
            Self::HunkHeader | Self::Header | Self::Meta | Self::Binary
        )
    }
}

/// Indices into [`SplitDiff::lines`], so a split row can be selected, staged
/// or searched like the unified line it shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct SplitRow {
    pub kind: SplitRowKind,
    pub left: Option<usize>,
    pub right: Option<usize>,
}

/// One file section of the diff.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffFile {
    /// `None` for a created file.
    pub old_path: Option<String>,
    /// `None` for a deleted file.
    pub new_path: Option<String>,
    pub renamed: bool,
    pub copied: bool,
    pub binary: bool,
    pub similarity: Option<u8>,
    pub added: usize,
    pub removed: usize,
    /// Row of the file's first line.
    pub first_row: usize,
}

/// Changed byte ranges within each side's text.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct WordDiff {
    pub left: Vec<Range<usize>>,
    pub right: Vec<Range<usize>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WordDiffs {
    /// `(row, ranges)` for the modified rows covered.
    pub rows: Vec<(usize, WordDiff)>,
    /// Modified rows left plain because the budget ran out.
    pub skipped: usize,
}

#[derive(Clone, Debug, Default)]
pub struct SplitDiff {
    source: String,
    lines: Vec<DiffLine>,
    rows: Vec<SplitRow>,
    line_to_row: Vec<usize>,
    files: Vec<DiffFile>,
}

impl SplitDiff {
    pub fn parse(source: impl Into<String>) -> Self {
        let source = source.into();
        let (lines, sections) = parse_lines(&source);
        let mut diff = Self {
            source,
            lines,
            ..Self::default()
        };
        diff.pair_rows();
        diff.files = sections
            .into_iter()
            .map(|(line, mut file)| {
                file.first_row = diff.line_to_row[line];
                file
            })
            .collect();
        diff
    }

    pub fn lines(&self) -> &[DiffLine] {
        &self.lines
    }

    pub fn rows(&self) -> &[SplitRow] {
        &self.rows
    }

    pub fn files(&self) -> &[DiffFile] {
        &self.files
    }

    /// The line as git printed it, prefix included.
    pub fn raw(&self, line: usize) -> &str {
        self.lines
            .get(line)
            .map_or("", |line| &self.source[line.raw.clone()])
    }

    /// The line's file content, without the `+`, `-` or space.
    pub fn text(&self, line: usize) -> &str {
        let raw = self.raw(line);
        match self.lines.get(line).map(|line| line.kind) {
            // A context line may be wholly empty when a tool stripped its space.
            Some(LineKind::Added | LineKind::Removed) => &raw[1..],
            Some(LineKind::Context) => raw.strip_prefix(' ').unwrap_or(raw),
            _ => raw,
        }
    }

    /// The row showing a line, clamped to the last one.
    pub fn row_for_line(&self, line: usize) -> usize {
        self.line_to_row
            .get(line)
            .or(self.line_to_row.last())
            .copied()
            .unwrap_or(0)
    }

    fn pair_rows(&mut self) {
        let lines = &self.lines;
        let mut line_to_row = vec![0; lines.len()];
        let mut rows = Vec::with_capacity(lines.len());
        let run_end = |mut at: usize, kind: LineKind| {
            while lines.get(at).is_some_and(|line| line.kind == kind) {
                at += 1;
            }
            at
        };
        let mut i = 0;
        while i < lines.len() {
            let span = match lines[i].kind {
                LineKind::Added | LineKind::Removed => {
                    let added = run_end(i, LineKind::Removed);
                    let end = run_end(added, LineKind::Added);
                    for k in 0..(added - i).max(end - added) {
                        let left = Some(i + k).filter(|&at| at < added);
                        let right = Some(added + k).filter(|&at| at < end);
                        for at in left.into_iter().chain(right) {
                            line_to_row[at] = rows.len();
                        }
                        rows.push(SplitRow {
                            kind: match (left, right) {
                                (Some(_), Some(_)) => SplitRowKind::Modified,
                                (Some(_), None) => SplitRowKind::Removed,
                                _ => SplitRowKind::Added,
                            },
                            left,
                            right,
                        });
                    }
                    i = end;
                    continue;
                }
                LineKind::Context => SplitRowKind::Context,
                LineKind::Hunk => SplitRowKind::HunkHeader,
                LineKind::Header => SplitRowKind::Header,
                LineKind::Meta => SplitRowKind::Meta,
                LineKind::Binary => SplitRowKind::Binary,
            };
            line_to_row[i] = rows.len();
            rows.push(SplitRow {
                kind: span,
                left: Some(i),
                right: Some(i),
            });
            i += 1;
        }
        self.rows = rows;
        self.line_to_row = line_to_row;
    }

    /// The first row of the next block of changes after `from`, or before it.
    /// `None` at either end, so a control can disable instead of wrapping.
    pub fn next_change(&self, from: usize, forward: bool) -> Option<usize> {
        let starts = |&row: &usize| {
            self.rows[row].kind.is_change() && (row == 0 || !self.rows[row - 1].kind.is_change())
        };
        let len = self.rows.len();
        if forward {
            (from.saturating_add(1)..len).find(starts)
        } else {
            (0..from.min(len)).rev().find(starts)
        }
    }

    /// Word-level changes of one modified row; `None` for any other row. Costs
    /// at most one 501 by 501 table.
    pub fn word_diff(&self, row: usize) -> Option<WordDiff> {
        let row = self.rows.get(row)?;
        if row.kind != SplitRowKind::Modified {
            return None;
        }
        Some(word_diff(self.text(row.left?), self.text(row.right?)))
    }

    /// Word diffs for the rows on screen. Work per call is bounded; rows past
    /// the bound are counted in `skipped` and can be asked for singly.
    pub fn word_diffs(&self, rows: Range<usize>) -> WordDiffs {
        let mut out = WordDiffs::default();
        let mut spent = 0;
        for index in rows.start..rows.end.min(self.rows.len()) {
            let row = self.rows[index];
            let (SplitRowKind::Modified, Some(left), Some(right)) = (row.kind, row.left, row.right)
            else {
                continue;
            };
            let side = |line: usize| self.text(line).len().min(MAX_TOKENS + 1) + 1;
            let cost = side(left) * side(right);
            if !out.rows.is_empty() && spent + cost > WORD_DIFF_CELL_BUDGET {
                out.skipped += 1;
                continue;
            }
            spent += cost;
            out.rows
                .push((index, word_diff(self.text(left), self.text(right))));
        }
        out
    }
}

/// Reads `@@ -a[,b] +c[,d] @@`, allowing git's occasional extra padding.
fn parse_hunk(line: &str) -> Option<(u64, u64)> {
    fn side(rest: &str, sign: char) -> Option<(u64, &str)> {
        let body = rest.trim_start();
        if body.len() == rest.len() {
            return None;
        }
        let body = body.strip_prefix(sign)?;
        let digits = |text: &str| text.bytes().take_while(u8::is_ascii_digit).count();
        let end = digits(body);
        let start = body[..end].parse().ok()?;
        let mut rest = &body[end..];
        if let Some(count) = rest.strip_prefix(',') {
            let end = digits(count);
            if end == 0 {
                return None;
            }
            rest = &count[end..];
        }
        Some((start, rest))
    }
    let (old, rest) = side(line.strip_prefix("@@")?, '-')?;
    let (new, rest) = side(rest, '+')?;
    let tail = rest.trim_start();
    (tail.len() < rest.len() && tail.starts_with("@@")).then_some((old, new))
}

/// Undoes git's C-style quoting of unusual paths.
fn unquote(path: &str) -> String {
    let Some(body) = path
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
    else {
        return path.to_string();
    };
    let bytes = body.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        i += 1;
        if byte != b'\\' || i == bytes.len() {
            out.push(byte);
            continue;
        }
        let escape = bytes[i];
        i += 1;
        out.push(match escape {
            b'n' => b'\n',
            b't' => b'\t',
            b'r' => b'\r',
            b'a' => 7,
            b'b' => 8,
            b'v' => 11,
            b'f' => 12,
            b'0'..=b'7' => {
                let mut value = u32::from(escape - b'0');
                for _ in 0..2 {
                    match bytes.get(i) {
                        Some(digit @ b'0'..=b'7') => {
                            value = value * 8 + u32::from(digit - b'0');
                            i += 1;
                        }
                        _ => break,
                    }
                }
                value as u8
            }
            other => other,
        });
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A `---`/`+++` path: `None` for `/dev/null`.
fn header_path(rest: &str, prefix: &str) -> Option<String> {
    // Git ends the path with a tab when it contains a space.
    let path = unquote(rest.strip_suffix('\t').unwrap_or(rest));
    if path == "/dev/null" {
        return None;
    }
    Some(match path.strip_prefix(prefix) {
        Some(stripped) => stripped.to_string(),
        None => path,
    })
}

/// The shared path of `a/X b/X`. Only a rename has two, and that names both on
/// lines of its own; this covers binary and mode-only files, which have none.
fn same_path_header(rest: &str) -> Option<String> {
    let middle = rest.len() / 2;
    let left = rest.get(..middle)?;
    let right = rest.get(middle..)?.strip_prefix(' ')?;
    let (left, right) = (unquote(left), unquote(right));
    let path = left.strip_prefix("a/")?;
    (right.strip_prefix("b/")? == path).then(|| path.to_string())
}

fn parse_lines(source: &str) -> (Vec<DiffLine>, Vec<(usize, DiffFile)>) {
    let mut lines: Vec<DiffLine> = Vec::new();
    let mut files: Vec<(usize, DiffFile)> = Vec::new();
    let (mut old_no, mut new_no) = (0u64, 0u64);
    let mut in_hunk = false;
    let mut in_binary = false;
    // The last file came from `diff --git` and has seen no `---` header yet.
    let mut fresh_section = false;
    let mut start = 0;
    // `split_terminator` drops the newline that ends the diff, not blank lines.
    for line in source.split_terminator('\n') {
        let raw = start..start + line.len();
        start = raw.end + 1;
        let new_section = line.starts_with("diff --git ");
        if in_binary && !new_section {
            // Base85 payload may start with `+` or `-`; it is never content.
            lines.push(DiffLine {
                kind: LineKind::Binary,
                old_no: None,
                new_no: None,
                no_newline: false,
                raw,
            });
            continue;
        }
        in_binary = false;
        let number = |value: u64| Some(value).filter(|&value| value > 0);
        let step = |value: &mut u64| {
            if *value > 0 {
                *value = value.saturating_add(1);
            }
        };
        let (mut left_no, mut right_no) = (None, None);
        let kind = if line.starts_with("@@") {
            // An unreadable header must not inherit the last hunk's numbers.
            (old_no, new_no) = parse_hunk(line).unwrap_or((0, 0));
            in_hunk = true;
            LineKind::Hunk
        } else if line.starts_with("Binary files ") || line.starts_with("GIT binary patch") {
            in_binary = line == "GIT binary patch";
            if let Some((_, file)) = files.last_mut() {
                file.binary = true;
            }
            LineKind::Binary
        } else if !line.is_empty() && !line.starts_with(['-', '+', ' ', '\\', '@']) {
            if new_section {
                in_hunk = false;
                fresh_section = true;
                let path = same_path_header(&line["diff --git ".len()..]);
                files.push((
                    lines.len(),
                    DiffFile {
                        old_path: path.clone(),
                        new_path: path,
                        ..DiffFile::default()
                    },
                ));
            } else if let (false, Some((_, file))) = (in_hunk, files.last_mut()) {
                read_meta(line, file);
            }
            LineKind::Meta
        } else if !in_hunk && (line.starts_with("---") || line.starts_with("+++")) {
            if line.starts_with("--- ") && !fresh_section {
                // A plain `diff -u` patch has no `diff --git` line.
                files.push((lines.len(), DiffFile::default()));
            }
            if let Some((_, file)) = files.last_mut() {
                if let Some(rest) = line.strip_prefix("--- ") {
                    file.old_path = header_path(rest, "a/");
                    fresh_section = false;
                } else if let Some(rest) = line.strip_prefix("+++ ") {
                    file.new_path = header_path(rest, "b/");
                }
            }
            LineKind::Header
        } else if line.starts_with('+') {
            right_no = number(new_no);
            step(&mut new_no);
            if let Some((_, file)) = files.last_mut() {
                file.added += 1;
            }
            LineKind::Added
        } else if line.starts_with('-') {
            left_no = number(old_no);
            step(&mut old_no);
            if let Some((_, file)) = files.last_mut() {
                file.removed += 1;
            }
            LineKind::Removed
        } else if line.starts_with('\\') {
            if let (true, Some(previous)) = (in_hunk, lines.last_mut()) {
                if matches!(
                    previous.kind,
                    LineKind::Added | LineKind::Removed | LineKind::Context
                ) {
                    previous.no_newline = true;
                }
            }
            LineKind::Header
        } else if in_hunk {
            left_no = number(old_no);
            right_no = number(new_no);
            step(&mut old_no);
            step(&mut new_no);
            LineKind::Context
        } else {
            LineKind::Meta
        };
        lines.push(DiffLine {
            kind,
            old_no: left_no,
            new_no: right_no,
            no_newline: false,
            raw,
        });
    }
    (lines, files)
}

fn read_meta(line: &str, file: &mut DiffFile) {
    if let Some(path) = line.strip_prefix("rename from ") {
        file.old_path = Some(unquote(path));
        file.renamed = true;
    } else if let Some(path) = line.strip_prefix("rename to ") {
        file.new_path = Some(unquote(path));
        file.renamed = true;
    } else if let Some(path) = line.strip_prefix("copy from ") {
        file.old_path = Some(unquote(path));
        file.copied = true;
    } else if let Some(path) = line.strip_prefix("copy to ") {
        file.new_path = Some(unquote(path));
        file.copied = true;
    } else if line.starts_with("new file mode ") {
        file.old_path = None;
    } else if line.starts_with("deleted file mode ") {
        file.new_path = None;
    } else if let Some(percent) = line.strip_prefix("similarity index ") {
        file.similarity = percent.trim_end().trim_end_matches('%').parse().ok();
    }
}

/// Runs of word characters and runs of everything else.
fn tokenize(line: &str) -> Vec<Range<usize>> {
    let bytes = line.as_bytes();
    let is_word = |at: usize| bytes[at].is_ascii_alphanumeric() || bytes[at] == b'_';
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let start = i;
        if tokens.len() == MAX_TOKENS {
            tokens.push(start..bytes.len());
            break;
        }
        let word = is_word(i);
        // Bytes past ASCII are all non-word, so runs end on char boundaries.
        while i < bytes.len() && is_word(i) == word {
            i += 1;
        }
        tokens.push(start..i);
    }
    tokens
}

fn is_too_long(line: &str) -> bool {
    line.len() > MAX_LINE_UNITS && line.encode_utf16().count() > MAX_LINE_UNITS
}

/// Changed byte ranges between two lines.
#[allow(clippy::single_range_in_vec_init)] // A list holding one range is meant.
pub fn word_diff(old: &str, new: &str) -> WordDiff {
    if old == new {
        return WordDiff::default();
    }
    if is_too_long(old) || is_too_long(new) {
        return WordDiff {
            left: vec![0..old.len()],
            right: vec![0..new.len()],
        };
    }
    let (a, b) = (tokenize(old), tokenize(new));
    let same = |i: usize, j: usize| old[a[i].clone()] == new[b[j].clone()];
    let width = b.len() + 1;
    // Lengths reach 501, so 16 bits hold them.
    let mut table = vec![0u16; (a.len() + 1) * width];
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            table[i * width + j] = if same(i - 1, j - 1) {
                table[(i - 1) * width + j - 1] + 1
            } else {
                table[(i - 1) * width + j].max(table[i * width + j - 1])
            };
        }
    }
    let mut diff = WordDiff::default();
    let (mut i, mut j) = (a.len(), b.len());
    while i > 0 || j > 0 {
        if i > 0 && j > 0 && same(i - 1, j - 1) {
            i -= 1;
            j -= 1;
        } else if j > 0 && (i == 0 || table[i * width + j - 1] >= table[(i - 1) * width + j]) {
            j -= 1;
            prepend(&mut diff.right, b[j].clone());
        } else {
            i -= 1;
            prepend(&mut diff.left, a[i].clone());
        }
    }
    diff.left.reverse();
    diff.right.reverse();
    diff
}

/// Collects ranges back to front, joining those that touch.
fn prepend(ranges: &mut Vec<Range<usize>>, next: Range<usize>) {
    match ranges.last_mut() {
        Some(last) if last.start == next.end => last.start = next.start,
        _ => ranges.push(next),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hunk(body: &str) -> SplitDiff {
        SplitDiff::parse(format!(
            "diff --git a/x.ts b/x.ts\n--- a/x.ts\n+++ b/x.ts\n@@ -1,4 +1,4 @@\n{body}\n"
        ))
    }

    /// `left|right` for the code rows.
    fn code(diff: &SplitDiff) -> Vec<String> {
        diff.rows()
            .iter()
            .filter(|row| !row.kind.is_span())
            .map(|row| {
                let side = |line: Option<usize>| line.map_or("", |line| diff.raw(line));
                format!("{}|{}", side(row.left), side(row.right))
            })
            .collect()
    }

    #[test]
    fn a_replacement_faces_what_it_replaced_and_spills() {
        assert_eq!(code(&hunk("-a\n-b\n-c\n+A")), ["-a|+A", "-b|", "-c|"]);
        assert_eq!(code(&hunk("-a\n+A\n+B")), ["-a|+A", "|+B"]);
        assert_eq!(code(&hunk("+A\n-b\n+B")), ["|+A", "-b|+B"]);
        assert_eq!(code(&hunk(" same")), [" same| same"]);
    }

    #[test]
    fn chrome_spans_both_columns() {
        let diff = hunk(" ctx");
        let kinds: Vec<_> = diff.rows().iter().map(|row| row.kind).collect();
        assert_eq!(
            kinds,
            [
                SplitRowKind::Meta,
                SplitRowKind::Header,
                SplitRowKind::Header,
                SplitRowKind::HunkHeader,
                SplitRowKind::Context
            ]
        );
        assert_eq!(diff.row_for_line(4), 4);
        assert_eq!(diff.row_for_line(999), 4);
        assert_eq!(SplitDiff::parse("").row_for_line(3), 0);
    }

    #[test]
    fn numbers_come_from_the_hunk_header() {
        let diff = SplitDiff::parse("@@  -5,2 +7 @@ fn x()\n a\n-b\n+c\n\n@@ nonsense\n+z\n");
        let numbers: Vec<_> = diff
            .lines()
            .iter()
            .map(|line| (line.old_no, line.new_no))
            .collect();
        assert_eq!(
            numbers,
            [
                (None, None),
                (Some(5), Some(7)),
                (Some(6), None),
                (None, Some(8)),
                // A stripped blank context line still counts on both sides.
                (Some(7), Some(9)),
                (None, None),
                (None, None)
            ]
        );
        assert_eq!(diff.text(4), "");
        assert!(parse_hunk("@@ -99999999999999999999999 +1 @@").is_none());
        assert!(parse_hunk("@@ -1, +1 @@").is_none());
        assert!(parse_hunk("@@ -1 +1").is_none());
        assert!(parse_hunk("@@@ -1 -1 +1 @@@").is_none());
    }

    #[test]
    fn dashes_inside_a_hunk_are_content() {
        let diff = hunk("---- rule\n+++ plus\n+diff");
        assert_eq!(code(&diff), ["---- rule|+++ plus", "|+diff"]);
        assert_eq!(diff.files().len(), 1);
        assert_eq!((diff.files()[0].added, diff.files()[0].removed), (2, 1));
    }

    #[test]
    fn a_missing_final_newline_flags_the_line_it_follows() {
        let diff = hunk("-a\n\\ No newline at end of file\n+a");
        assert!(diff.lines()[4].no_newline);
        assert!(!diff.lines()[6].no_newline);
        // As in the web view, the marker is a row of its own between the two.
        assert_eq!(code(&diff), ["-a|", "|+a"]);
        assert!(hunk(" a\n\\ No newline at end of file").lines()[4].no_newline);
    }

    #[test]
    fn file_sections_name_renames_binaries_and_dev_null() {
        let diff = SplitDiff::parse(concat!(
            "commit abc\nAuthor: x\n\n    feat: y\n\n",
            "diff --git a/old name.txt b/new.txt\nsimilarity index 92%\n",
            "rename from old name.txt\nrename to new.txt\n",
            "diff --git a/an img.png b/an img.png\nindex 1..2\n",
            "Binary files a/an img.png and b/an img.png differ\n",
            "diff --git a/gone b/gone\ndeleted file mode 100644\n--- a/gone\n+++ /dev/null\n",
            "@@ -1 +0,0 @@\n-x\n",
            "diff --git \"a/\\303\\251\\t.txt\" \"b/\\303\\251\\t.txt\"\nnew file mode 100644\n",
            "--- /dev/null\n+++ \"b/\\303\\251\\t.txt\"\n@@ -0,0 +1 @@\n+x\n",
        ));
        let paths: Vec<_> = diff
            .files()
            .iter()
            .map(|file| (file.old_path.as_deref(), file.new_path.as_deref()))
            .collect();
        assert_eq!(
            paths,
            [
                (Some("old name.txt"), Some("new.txt")),
                (Some("an img.png"), Some("an img.png")),
                (Some("gone"), None),
                (None, Some("é\t.txt"))
            ]
        );
        assert!(diff.files()[0].renamed);
        assert_eq!(diff.files()[0].similarity, Some(92));
        assert!(diff.files()[1].binary);
        assert!(diff.raw(0).starts_with("commit") && diff.lines()[0].kind == LineKind::Meta);
        assert!(diff
            .lines()
            .iter()
            .all(|line| line.kind != LineKind::Context));
        let row = diff.files()[1].first_row;
        assert!(diff
            .raw(diff.rows()[row].left.unwrap())
            .starts_with("diff --git a/an"));
    }

    #[test]
    fn plain_patches_without_git_headers_have_files_too() {
        let diff = SplitDiff::parse("--- old.c\n+++ new.c\n@@ -1 +1 @@\n-a\n+b\n");
        assert_eq!(diff.files().len(), 1);
        assert_eq!(diff.files()[0].new_path.as_deref(), Some("new.c"));
    }

    #[test]
    fn binary_payload_is_never_content() {
        let diff = SplitDiff::parse(
            "diff --git a/a b/a\nGIT binary patch\nliteral 10\n+zc\n-zd\n\ndiff --git a/b b/b\n",
        );
        assert_eq!(diff.files().len(), 2);
        assert!(diff.rows().iter().all(|row| !row.kind.is_change()));
    }

    fn marked(old: &str, new: &str) -> (Vec<String>, Vec<String>) {
        let diff = word_diff(old, new);
        let cut = |text: &str, ranges: &[Range<usize>]| {
            ranges
                .iter()
                .map(|range| text[range.clone()].to_string())
                .collect()
        };
        (cut(old, &diff.left), cut(new, &diff.right))
    }

    #[test]
    fn word_diffs_mark_only_what_changed() {
        assert_eq!(
            marked("let foo = bar(1);", "let foo = baz(1, 2);"),
            (vec!["bar".into()], vec!["baz".into(), ", 2".into()])
        );
        assert_eq!(marked("same", "same"), (vec![], vec![]));
        assert_eq!(marked("", "é"), (vec![], vec!["é".into()]));
        assert_eq!(marked("aé1", "aè1"), (vec!["é".into()], vec!["è".into()]));
    }

    #[test]
    fn word_diffs_are_bounded_and_report_what_they_skip() {
        let huge = "x ".repeat(30_000);
        let whole = word_diff(&huge, "y").left;
        assert_eq!((whole.len(), whole[0].clone()), (1, 0..huge.len()));
        let long = "a b ".repeat(400);
        let body: String = (0..20).map(|n| format!("-{long}{n}\n")).collect::<String>()
            + &(0..20)
                .map(|n| format!("+{long}x{n}\n"))
                .collect::<String>();
        let diff = hunk(body.trim_end());
        let found = diff.word_diffs(0..usize::MAX);
        assert!(!found.rows.is_empty() && found.skipped > 0);
        assert_eq!(found.rows.len() + found.skipped, 20);
        let last = diff.rows().len() - 1;
        assert!(diff.word_diff(last).is_some());
        assert!(diff.word_diff(0).is_none());
    }

    #[test]
    fn stepping_goes_block_to_block() {
        let diff = SplitDiff::parse("@@ -1 +1 @@\n+a\n+b\n x\n-c\n x\n");
        assert_eq!(diff.next_change(0, true), Some(1));
        assert_eq!(diff.next_change(1, true), Some(4));
        assert_eq!(diff.next_change(4, true), None);
        assert_eq!(diff.next_change(4, false), Some(1));
        assert_eq!(diff.next_change(2, false), Some(1));
        assert_eq!(diff.next_change(1, false), None);
        assert_eq!(diff.next_change(usize::MAX, true), None);
    }
}
