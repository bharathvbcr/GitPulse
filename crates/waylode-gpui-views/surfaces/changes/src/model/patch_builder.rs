// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The patch sent to stage, unstage or discard part of a file. Ported from
//! `src/lib/diff/patchBuilder.ts`.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use waylode_gpui_views::diff::git_paths::{is_dev_null, parse_header_path, strip_side_prefix};
use waylode_gpui_views::diff::parse::{LineKind, ParsedDiff};

use crate::wire::{DiffLineType, FilePatch, UnifiedDiffHunk, UnifiedDiffLine};

const DEV_NULL: &str = "/dev/null";
const NO_NEWLINE_MARKER: &str = "\\ No newline at end of file";

/// The four numbers of `@@ -a,b +c,d @@`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HunkNumbers {
    pub old_start: u32,
    pub old_lines: u32,
    pub new_start: u32,
    pub new_lines: u32,
}

/// Reads a hunk header; a left out count is 1. `None` for anything else.
pub fn read_hunk_header(header: &str) -> Option<HunkNumbers> {
    fn side(part: &str, sign: char) -> Option<(u32, u32)> {
        let part = part.strip_prefix(sign)?;
        let (start, count) = part.split_once(',').unwrap_or((part, "1"));
        Some((start.parse().ok()?, count.parse().ok()?))
    }
    let mut words = header.strip_prefix("@@")?.split_whitespace();
    let (old_start, old_lines) = side(words.next()?, '-')?;
    let (new_start, new_lines) = side(words.next()?, '+')?;
    words.next()?.starts_with("@@").then_some(HunkNumbers {
        old_start,
        old_lines,
        new_start,
        new_lines,
    })
}

/// As [`read_hunk_header`], with the numbers of an empty hunk for a header
/// that cannot be read.
pub fn parse_hunk_header_numbers(header: &str) -> HunkNumbers {
    read_hunk_header(header).unwrap_or(HunkNumbers {
        old_start: 1,
        old_lines: 0,
        new_start: 1,
        new_lines: 0,
    })
}

pub fn is_hunk_header(diff: &ParsedDiff, line: usize) -> bool {
    diff.lines[line].kind == LineKind::Header && diff.content(line).starts_with("@@")
}

fn is_change(kind: LineKind) -> bool {
    matches!(kind, LineKind::Add | LineKind::Del)
}

fn source_headers(diff: &ParsedDiff, from: usize, to: usize) -> (Option<String>, Option<String>) {
    let (mut old, mut new) = (None, None);
    for line in from..to {
        if is_hunk_header(diff, line) {
            break;
        }
        if diff.lines[line].kind != LineKind::Header {
            continue;
        }
        let content = diff.content(line);
        if content.starts_with("--- ") {
            old = Some(parse_header_path(content));
        } else if content.starts_with("+++ ") {
            new = Some(parse_header_path(content));
        }
    }
    (old, new)
}

/// `index <old>..<new>`, both plain hexadecimal.
fn index_ids(line: &str) -> Option<(&str, &str)> {
    let rest = line.strip_prefix("index ")?;
    let (old, rest) = rest.split_once("..")?;
    let new = rest.split(' ').next()?;
    let hex =
        |id: &str| !id.is_empty() && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    (hex(old) && hex(new)).then_some((old, new))
}

/// The id the index had for this file when the diff was read, so the backend
/// can refuse a patch made from an older index. Empty when the diff does not
/// say; `0000000` for a file the index does not hold.
pub fn shown_index_id(diff: &ParsedDiff, staging: bool) -> String {
    shown_index_id_in(diff, 0, diff.lines.len(), staging)
}

pub(crate) fn shown_index_id_in(
    diff: &ParsedDiff,
    from: usize,
    to: usize,
    staging: bool,
) -> String {
    for line in from..to {
        if is_hunk_header(diff, line) {
            break;
        }
        if let Some((old, new)) = index_ids(diff.content(line)) {
            return if staging { old } else { new }.to_string();
        }
    }
    let created = source_headers(diff, from, to)
        .0
        .is_some_and(|p| is_dev_null(&p));
    if staging && created { "0000000" } else { "" }.to_string()
}

/// The id of the file on disk this diff shows, when part of it can be
/// discarded: not for a new, deleted or conflicted file.
pub fn discardable_worktree_id(diff: &ParsedDiff) -> Option<String> {
    let real = |id: &String| id.bytes().any(|b| b != b'0');
    let id = Some(shown_index_id(diff, false)).filter(real)?;
    real(&shown_index_id(diff, true)).then_some(id)
}

/// The patch for the selected rows, or `None` when no changed row is selected.
pub fn build_file_patch_from_lines(
    diff: &ParsedDiff,
    file_path: &str,
    selected: &BTreeSet<usize>,
) -> Option<FilePatch> {
    let mut hunks: Vec<UnifiedDiffHunk> = Vec::new();
    let number = |n: Option<u64>| n.and_then(|n| u32::try_from(n).ok());
    for (at, line) in diff.lines.iter().enumerate() {
        if is_hunk_header(diff, at) {
            let n = parse_hunk_header_numbers(diff.content(at));
            hunks.push(UnifiedDiffHunk {
                old_start: n.old_start,
                old_lines: n.old_lines,
                new_start: n.new_start,
                new_lines: n.new_lines,
                header: diff.content(at).to_string(),
                lines: Vec::new(),
            });
            continue;
        }
        let Some(hunk) = hunks.last_mut() else {
            continue;
        };
        let line_type = match line.kind {
            LineKind::Add => DiffLineType::Addition,
            LineKind::Del => DiffLineType::Deletion,
            LineKind::Context => DiffLineType::Context,
            _ => continue,
        };
        hunk.lines.push(UnifiedDiffLine {
            line_type,
            old_line_no: number(line.old_no),
            new_line_no: number(line.new_no),
            content: diff.body(at).to_string(),
            is_selected: selected.contains(&at),
            no_newline: line.no_newline,
        });
    }
    hunks.retain(|hunk| !hunk.lines.is_empty());
    let mut rows = hunks.iter().flat_map(|hunk| &hunk.lines);
    if !rows.any(|l| l.is_selected && l.line_type != DiffLineType::Context) {
        return None;
    }

    let (old, new) = source_headers(diff, 0, diff.lines.len());
    let lacks = |kind| {
        hunks
            .iter()
            .all(|hunk| hunk.lines.iter().all(|line| line.line_type != kind))
    };
    let deletes = new.as_deref().is_some_and(is_dev_null)
        || (hunks.iter().all(|h| h.new_start == 0 && h.new_lines == 0)
            && lacks(DiffLineType::Addition));
    let creates = old.as_deref().is_some_and(is_dev_null)
        || (hunks.iter().all(|h| h.old_start == 0 && h.old_lines == 0)
            && lacks(DiffLineType::Deletion));
    let side = |gone: bool, header: Option<String>| match header {
        _ if gone => DEV_NULL.to_string(),
        Some(path) => strip_side_prefix(&path).to_string(),
        None => file_path.to_string(),
    };
    Some(FilePatch {
        old_path: side(creates, old),
        new_path: side(deletes, new),
        hunks,
    })
}

/// The changed rows of the hunk whose header is at `header`.
pub fn hunk_changes(diff: &ParsedDiff, header: usize) -> BTreeSet<usize> {
    (header + 1..diff.lines.len())
        .take_while(|line| !is_hunk_header(diff, *line))
        .filter(|line| is_change(diff.lines[*line].kind))
        .collect()
}

pub fn build_file_patch_for_hunk(
    diff: &ParsedDiff,
    file_path: &str,
    header: usize,
) -> Option<FilePatch> {
    build_file_patch_from_lines(diff, file_path, &hunk_changes(diff, header))
}

/// The text `git apply` gets for a patch. The backend builds its own; this is
/// its twin, so the rules can be tried here against real Git.
pub fn serialize_selective_patch(patch: &FilePatch, staging: bool) -> String {
    let mut out = path_header("---", "a", &patch.old_path);
    out += &path_header("+++", "b", &patch.new_path);
    // How many lines the hunks already written add. A start copied from the
    // whole diff would send a later hunk to another copy of its lines.
    let mut shift = 0i64;
    for hunk in &patch.hunks {
        let mut rows: Vec<(char, &UnifiedDiffLine)> = Vec::new();
        for line in &hunk.lines {
            let sign = match (line.line_type, line.is_selected, staging) {
                (DiffLineType::Context, _, _) => ' ',
                (DiffLineType::Addition, true, true) | (DiffLineType::Deletion, true, false) => '+',
                (DiffLineType::Addition, true, false) | (DiffLineType::Deletion, true, true) => '-',
                (DiffLineType::Addition, false, false) | (DiffLineType::Deletion, false, true) => {
                    ' '
                }
                (DiffLineType::Addition, false, true) | (DiffLineType::Deletion, false, false) => {
                    continue
                }
            };
            rows.push((sign, line));
        }
        if rows.is_empty() {
            continue;
        }
        let count = |gone: char| rows.iter().filter(|(sign, _)| *sign != gone).count() as i64;
        let (old_count, new_count) = (count('+'), count('-'));
        let start = i64::from(if staging {
            hunk.old_start
        } else {
            hunk.new_start
        });
        let before = if old_count > 0 {
            (start - 1).max(0)
        } else {
            start
        };
        let start_of = |before: i64, count: i64| if count > 0 { before + 1 } else { before };
        let _ = writeln!(
            out,
            "@@ -{},{old_count} +{},{new_count} @@",
            start_of(before, old_count),
            start_of(before + shift, new_count),
        );
        shift += new_count - old_count;
        write_rows(&mut out, &rows);
    }
    out
}

/// Only the last line of a side can lack its newline, so a marker that the
/// selection leaves in the middle goes.
fn write_rows(out: &mut String, rows: &[(char, &UnifiedDiffLine)]) {
    let last_new = rows.iter().rposition(|(sign, _)| *sign != '-');
    let mut push = |sign: char, line: &UnifiedDiffLine, marker: bool| {
        let _ = writeln!(out, "{sign}{}", line.content);
        if marker {
            let _ = writeln!(out, "{NO_NEWLINE_MARKER}");
        }
    };
    for (at, (sign, line)) in rows.iter().enumerate() {
        let is_last_new = last_new == Some(at);
        match sign {
            ' ' if line.no_newline && !is_last_new => {
                push('-', line, true);
                push('+', line, false);
            }
            '-' => push('-', line, line.no_newline),
            sign => push(*sign, line, line.no_newline && is_last_new),
        }
    }
}

fn path_header(marker: &str, prefix: &str, path: &str) -> String {
    if path == DEV_NULL {
        format!("{marker} {DEV_NULL}\n")
    } else {
        format!("{marker} {prefix}/{path}\n")
    }
}

#[cfg(test)]
#[path = "patch_builder_tests.rs"]
mod tests;
