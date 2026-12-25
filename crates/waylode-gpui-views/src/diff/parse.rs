// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Unified diff parsing: one light row per line, no intra-line work.
//!
//! Rows are byte ranges into the one shared input, so parsing copies no text.

use std::ops::Range;
use std::sync::Arc;

use super::is_js_space;

/// What one raw diff line is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    Add,
    Del,
    Context,
    /// Hunk headers, `---`/`+++` headers, and the no-newline marker.
    Header,
    /// Commit-level metadata that belongs to no file's line stream.
    Meta,
    Binary,
}

/// One parsed row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: LineKind,
    range: Range<usize>,
    /// Line number in the old file, when the hunk header gave one.
    pub old_no: Option<u64>,
    /// Line number in the new file, when the hunk header gave one.
    pub new_no: Option<u64>,
    /// Git's `\ No newline at end of file` marker followed this row.
    pub no_newline: bool,
}

/// A parsed diff: the original text plus its rows.
#[derive(Debug, Clone)]
pub struct ParsedDiff {
    text: Arc<str>,
    pub lines: Vec<DiffLine>,
}

impl Default for ParsedDiff {
    fn default() -> Self {
        Self::parse(Arc::from(""))
    }
}

/// The line git opens every file's patch with.
pub(crate) const FILE_HEADER: &str = "diff --git ";

/// Classifies commit metadata and binary notices; `None` is patch content.
///
/// A patch body line always starts with one of `+ - space \ @`, so any other
/// text between patches is never file content.
fn classify_meta_line(line: &str) -> Option<LineKind> {
    let first = *line.as_bytes().first()?;
    if line.starts_with("Binary files ") || line.starts_with("GIT binary patch") {
        return Some(LineKind::Binary);
    }
    if matches!(first, b'-' | b'+' | b' ' | b'\\' | b'@') {
        return None;
    }
    Some(LineKind::Meta)
}

/// `@@ -a[,b] +c[,d] @@`, split into its numbers and what follows.
pub(crate) struct HunkHeader<'a> {
    pub old_start: u64,
    pub new_start: u64,
    /// The header up to and including the closing `@@`.
    pub header: &'a str,
    pub rest: &'a str,
}

/// Parses a hunk header, tolerating git's padded form (`@@  -5 +5 @@`).
pub(crate) fn parse_hunk_header(line: &str) -> Option<HunkHeader<'_>> {
    fn spaces(s: &str) -> Option<&str> {
        let rest = s.trim_start_matches(is_js_space);
        (rest.len() < s.len()).then_some(rest)
    }
    fn digits(s: &str) -> Option<(u64, &str)> {
        let end = s.bytes().take_while(u8::is_ascii_digit).count();
        if end == 0 {
            return None;
        }
        let value = s[..end].bytes().fold(0u64, |acc, b| {
            acc.saturating_mul(10).saturating_add(u64::from(b - b'0'))
        });
        Some((value, &s[end..]))
    }
    fn start_and_count(s: &str) -> Option<(u64, &str)> {
        let (start, rest) = digits(s)?;
        match rest.strip_prefix(',') {
            Some(count) => Some((start, digits(count)?.1)),
            None => Some((start, rest)),
        }
    }
    let rest = spaces(line.strip_prefix("@@")?)?.strip_prefix('-')?;
    let (old_start, rest) = start_and_count(rest)?;
    let rest = spaces(rest)?.strip_prefix('+')?;
    let (new_start, rest) = start_and_count(rest)?;
    let rest = spaces(rest)?.strip_prefix("@@")?;
    Some(HunkHeader {
        old_start,
        new_start,
        header: &line[..line.len() - rest.len()],
        rest,
    })
}

/// A running line number, where 0 means "not known".
fn take_number(next: &mut u64) -> Option<u64> {
    if *next == 0 {
        return None;
    }
    let current = *next;
    *next = next.saturating_add(1);
    Some(current)
}

impl ParsedDiff {
    /// Parses a unified diff, tracking line numbers from its hunk headers.
    pub fn parse(text: Arc<str>) -> Self {
        let mut lines: Vec<DiffLine> = Vec::new();
        let (mut old_no, mut new_no) = (0u64, 0u64);
        let mut in_hunk = false;
        // Set by `GIT binary patch`, cleared by the next `diff --git`: base85
        // payload lines may begin with `+` or `-`.
        let mut in_binary_payload = false;

        // The last newline is a terminator, not the start of an empty line.
        let body = text.strip_suffix('\n').unwrap_or(&text);
        let mut start = 0;
        let rows = (!text.is_empty()).then(|| body.split('\n'));
        for line in rows.into_iter().flatten() {
            let range = start..start + line.len();
            start = range.end + 1;
            let mut push = |kind, old_no, new_no| {
                lines.push(DiffLine {
                    kind,
                    range: range.clone(),
                    old_no,
                    new_no,
                    no_newline: false,
                });
            };

            if in_binary_payload {
                if line.starts_with(FILE_HEADER) {
                    in_binary_payload = false;
                } else {
                    push(LineKind::Binary, None, None);
                    continue;
                }
            }
            if line.starts_with("@@") {
                // An unreadable header must not inherit the previous hunk's
                // numbering, so it resets both counters.
                (old_no, new_no) =
                    parse_hunk_header(line).map_or((0, 0), |h| (h.old_start, h.new_start));
                push(LineKind::Header, None, None);
                in_hunk = true;
                continue;
            }
            if let Some(kind) = classify_meta_line(line) {
                if line.starts_with(FILE_HEADER) {
                    in_hunk = false;
                }
                push(kind, None, None);
                in_binary_payload |= line == "GIT binary patch";
                continue;
            }
            // File headers only appear before the first `@@`. Inside a hunk
            // the same prefixes are changed lines that begin with dashes or
            // plus signs themselves.
            if !in_hunk && (line.starts_with("+++") || line.starts_with("---")) {
                push(LineKind::Header, None, None);
                continue;
            }
            match line.as_bytes().first() {
                Some(b'+') => push(LineKind::Add, None, take_number(&mut new_no)),
                Some(b'-') => push(LineKind::Del, take_number(&mut old_no), None),
                Some(b'\\') => {
                    push(LineKind::Header, None, None);
                    // The marker annotates the row above it.
                    if let (true, Some(at)) = (in_hunk, lines.len().checked_sub(2)) {
                        let previous = &mut lines[at];
                        previous.no_newline |= matches!(
                            previous.kind,
                            LineKind::Add | LineKind::Del | LineKind::Context
                        );
                    }
                }
                _ if in_hunk => push(
                    LineKind::Context,
                    take_number(&mut old_no),
                    take_number(&mut new_no),
                ),
                _ => push(LineKind::Meta, None, None),
            }
        }
        Self { text, lines }
    }

    /// The shared input this diff was parsed from.
    pub fn text(&self) -> &Arc<str> {
        &self.text
    }

    /// Line `index` exactly as git wrote it, marker included.
    pub fn content(&self, index: usize) -> &str {
        &self.text[self.lines[index].range.clone()]
    }

    /// Line `index` without its `+`, `-` or space marker.
    ///
    /// Rows that carry no marker come back whole.
    pub fn body(&self, index: usize) -> &str {
        let content = self.content(index);
        match self.lines[index].kind {
            LineKind::Add | LineKind::Del | LineKind::Context => {
                content.get(1..).unwrap_or_default()
            }
            LineKind::Header | LineKind::Meta | LineKind::Binary => content,
        }
    }

    /// Keeps the first `max` rows; returns whether any were dropped.
    pub fn truncate(&mut self, max: usize) -> bool {
        let cut = self.lines.len() > max;
        self.lines.truncate(max);
        cut
    }
}

/// True for a line that opens a file's patch.
pub(crate) fn opens_file(kind: LineKind, content: &str) -> bool {
    kind == LineKind::Meta && content.starts_with(FILE_HEADER)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_number_too_large_for_the_type_saturates() {
        let raw = "@@ -99999999999999999999999 +1 @@\n-a\n-b\n";
        let diff = ParsedDiff::parse(Arc::from(raw));
        assert_eq!(diff.lines[2].old_no, Some(u64::MAX));
    }

    #[test]
    fn truncating_reports_only_a_real_cut() {
        let mut diff = ParsedDiff::parse(Arc::from("@@ -1 +1 @@\n a\n"));
        assert!(!diff.truncate(2));
        assert!(diff.truncate(1));
        assert_eq!(diff.lines.len(), 1);
    }
}
