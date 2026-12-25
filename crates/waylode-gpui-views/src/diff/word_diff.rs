// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Bounded intra-line word diff, computed only around the rows on screen.

use std::collections::HashMap;
use std::ops::Range;

use super::parse::{LineKind, ParsedDiff};

const MAX_TOKENS: usize = 500;
const MAX_LINE_UNITS: usize = 50_000;

/// Pairs annotated on each side of the requested row.
pub const PAIR_HALO: usize = 24;

/// Table cells one [`WordDiffs::annotate_around`] call may spend on
/// neighbours. The requested row's own pair is always computed.
pub const CELL_BUDGET: usize = 1_000_000;

/// Whether a run of text survived the edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegmentKind {
    Equal,
    Changed,
}

/// A run of one line's body, as a byte range into that body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub kind: SegmentKind,
    pub range: Range<usize>,
}

/// Length in UTF-16 units, the unit the TypeScript limits are written in.
fn utf16_len(s: &str) -> usize {
    if s.is_ascii() {
        s.len()
    } else {
        s.encode_utf16().count()
    }
}

/// Splits a line into alternating runs of word and non-word characters.
///
/// Word characters are ASCII only, so working on bytes never splits a
/// character. Past the cap, the remainder is one last token.
fn tokenize(line: &str) -> Vec<&str> {
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let bytes = line.as_bytes();
    let mut tokens = Vec::new();
    let mut start = 0;
    while start < bytes.len() {
        if tokens.len() >= MAX_TOKENS {
            tokens.push(&line[start..]);
            break;
        }
        let word = is_word(bytes[start]);
        let len = bytes[start..]
            .iter()
            .take_while(|b| is_word(**b) == word)
            .count();
        tokens.push(&line[start..start + len]);
        start += len;
    }
    tokens
}

/// Turns per-token "kept" flags into merged byte ranges.
fn merge(tokens: &[&str], kept: &[bool]) -> Vec<Segment> {
    let mut out: Vec<Segment> = Vec::new();
    let mut at = 0;
    for (token, kept) in tokens.iter().zip(kept) {
        let kind = if *kept {
            SegmentKind::Equal
        } else {
            SegmentKind::Changed
        };
        let end = at + token.len();
        match out.last_mut() {
            Some(last) if last.kind == kind => last.range.end = end,
            _ => out.push(Segment {
                kind,
                range: at..end,
            }),
        }
        at = end;
    }
    out
}

/// Diffs two line bodies word by word, returning segments for each side.
pub fn compute_word_diff(old: &str, new: &str) -> (Vec<Segment>, Vec<Segment>) {
    let whole = |s: &str, kind| {
        vec![Segment {
            kind,
            range: 0..s.len(),
        }]
    };
    if old == new {
        return (
            whole(old, SegmentKind::Equal),
            whole(new, SegmentKind::Equal),
        );
    }
    if utf16_len(old) > MAX_LINE_UNITS || utf16_len(new) > MAX_LINE_UNITS {
        return (
            whole(old, SegmentKind::Changed),
            whole(new, SegmentKind::Changed),
        );
    }

    let a = tokenize(old);
    let b = tokenize(new);
    let mut keep_a = vec![false; a.len()];
    let mut keep_b = vec![false; b.len()];

    // The backtrack below starts at the end and always takes a match, so a
    // common suffix never needs a table. A common prefix does: trimming it
    // can change which of several equally long alignments is chosen.
    let (mut i, mut j) = (a.len(), b.len());
    while i > 0 && j > 0 && a[i - 1] == b[j - 1] {
        i -= 1;
        j -= 1;
        keep_a[i] = true;
        keep_b[j] = true;
    }

    if i > 0 && j > 0 {
        // Comparing small ids is cheaper than comparing strings per cell.
        let mut ids: HashMap<&str, u16> = HashMap::with_capacity(i + j);
        let mut id_of = |token| {
            let next = ids.len() as u16; // at most 2 * (MAX_TOKENS + 1)
            *ids.entry(token).or_insert(next)
        };
        let ids_a: Vec<u16> = a[..i].iter().map(|t| id_of(*t)).collect();
        let ids_b: Vec<u16> = b[..j].iter().map(|t| id_of(*t)).collect();

        // Lengths are at most MAX_TOKENS + 1, so u16 is enough.
        let width = j + 1;
        let mut table = vec![0u16; (i + 1) * width];
        for (row, id_a) in ids_a.iter().enumerate() {
            let (above, below) = table[row * width..(row + 2) * width].split_at_mut(width);
            for (col, id_b) in ids_b.iter().enumerate() {
                below[col + 1] = if id_a == id_b {
                    above[col] + 1
                } else {
                    above[col + 1].max(below[col])
                };
            }
        }
        while i > 0 && j > 0 {
            if ids_a[i - 1] == ids_b[j - 1] {
                i -= 1;
                j -= 1;
                keep_a[i] = true;
                keep_b[j] = true;
            } else if table[i * width + j - 1] >= table[(i - 1) * width + j] {
                j -= 1;
            } else {
                i -= 1;
            }
        }
    }
    (merge(&a, &keep_a), merge(&b, &keep_b))
}

/// Deletions in `start..add_start` replaced by additions in `add_start..end`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplacementBlock {
    pub start: usize,
    pub add_start: usize,
    pub end: usize,
}

/// The whole replacement block holding `index`, whichever row is asked about.
pub fn replacement_block(diff: &ParsedDiff, index: usize) -> Option<ReplacementBlock> {
    let kind = |i: usize| diff.lines.get(i).map(|l| l.kind);
    let back = |mut i: usize, want| {
        while i > 0 && kind(i - 1) == Some(want) {
            i -= 1;
        }
        i
    };
    let forward = |mut i: usize, want| {
        while kind(i) == Some(want) {
            i += 1;
        }
        i
    };
    let start = match kind(index)? {
        LineKind::Del => back(index, LineKind::Del),
        // An add run before a del run ends the previous block, so only an add
        // row looks back through adds.
        LineKind::Add => back(back(index, LineKind::Add), LineKind::Del),
        _ => return None,
    };
    let add_start = forward(start, LineKind::Del);
    Some(ReplacementBlock {
        start,
        add_start,
        end: forward(add_start, LineKind::Add),
    })
}

/// Upper bound on the table [`compute_word_diff`] fills for two bodies.
fn pair_cost(old: &str, new: &str) -> usize {
    let side = |s: &str| utf16_len(s).min(MAX_TOKENS + 1) + 1;
    side(old) * side(new)
}

/// Word-diff segments for one parsed diff, filled in as rows are drawn.
#[derive(Debug, Default)]
pub struct WordDiffs {
    segments: HashMap<usize, Vec<Segment>>,
    /// The block last asked about: neighbouring rows share it, and scanning a
    /// block of thousands of lines once per row is quadratic.
    block: Option<ReplacementBlock>,
}

impl WordDiffs {
    /// Segments for line `index`, when its pair has been diffed.
    pub fn get(&self, index: usize) -> Option<&[Segment]> {
        self.segments.get(&index).map(Vec::as_slice)
    }

    /// Diffs the pair holding `index`, then its nearest neighbours in budget.
    ///
    /// Pairs left over stay plain until their own row is drawn.
    pub fn annotate_around(&mut self, diff: &ParsedDiff, index: usize) {
        if self.segments.contains_key(&index) {
            return;
        }
        let block = match self.block {
            Some(block) if (block.start..block.end).contains(&index) => block,
            _ => match replacement_block(diff, index) {
                Some(block) => block,
                None => return,
            },
        };
        self.block = Some(block);
        let pairs = (block.add_start - block.start).min(block.end - block.add_start);
        let k = if index < block.add_start {
            index - block.start
        } else {
            index - block.add_start
        };
        if k >= pairs {
            return;
        }
        let mut spent = 0;
        self.annotate_pair(diff, block, k, &mut spent, true);
        for d in 1..=PAIR_HALO {
            if let Some(before) = k.checked_sub(d) {
                self.annotate_pair(diff, block, before, &mut spent, false);
            }
            if k + d < pairs {
                self.annotate_pair(diff, block, k + d, &mut spent, false);
            }
        }
    }

    fn annotate_pair(
        &mut self,
        diff: &ParsedDiff,
        block: ReplacementBlock,
        k: usize,
        spent: &mut usize,
        force: bool,
    ) {
        let (del, add) = (block.start + k, block.add_start + k);
        if self.segments.contains_key(&del) {
            return;
        }
        let (old, new) = (diff.body(del), diff.body(add));
        let cost = pair_cost(old, new);
        if !force && *spent + cost > CELL_BUDGET {
            return;
        }
        *spent += cost;
        let (old, new) = compute_word_diff(old, new);
        self.segments.insert(del, old);
        self.segments.insert(add, new);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn block_of(pairs: usize, line: &str) -> ParsedDiff {
        let mut raw = format!("@@ -1,{pairs} +1,{pairs} @@\n");
        for i in 0..pairs {
            raw.push_str(&format!("-old{i} {line}\n"));
        }
        for i in 0..pairs {
            raw.push_str(&format!("+new{i} {line}\n"));
        }
        ParsedDiff::parse(Arc::from(raw))
    }

    #[test]
    fn a_block_entered_from_its_last_addition_still_finds_its_pairs() {
        let diff = block_of(PAIR_HALO * 3, "same");
        let last = diff.lines.len() - 1;
        let mut words = WordDiffs::default();
        words.annotate_around(&diff, last);
        assert!(words.get(last).is_some());
    }

    #[test]
    fn the_line_limit_counts_utf16_units_like_the_typescript() {
        let is_whole = |s: &[Segment]| s.len() == 1 && s[0].kind == SegmentKind::Changed;
        // Each of these is two bytes but one UTF-16 unit.
        let at_limit = format!("{} a", "é".repeat(MAX_LINE_UNITS - 2));
        let (_, new) = compute_word_diff("a", &at_limit);
        assert!(!is_whole(&new));
        let (_, new) = compute_word_diff("a", &format!("{at_limit}a"));
        assert!(is_whole(&new));
    }

    #[test]
    fn annotation_stops_at_the_halo() {
        let diff = block_of(100, "x");
        let mut words = WordDiffs::default();
        words.annotate_around(&diff, 1 + 50);
        let done: Vec<usize> = (0..100).filter(|k| words.get(1 + k).is_some()).collect();
        assert_eq!(done, (50 - PAIR_HALO..=50 + PAIR_HALO).collect::<Vec<_>>());
        assert!(words.get(101 + 50).is_some());
    }

    #[test]
    fn annotation_stops_at_the_cell_budget_but_always_does_its_own_row() {
        // 502 * 502 cells a pair, so three pairs fit in all: the row itself,
        // which always runs and still counts, and two neighbours.
        let diff = block_of(100, &"a ".repeat(600));
        let mut words = WordDiffs::default();
        words.annotate_around(&diff, 1 + 50);
        let done = (0..100).filter(|k| words.get(1 + k).is_some()).count();
        assert_eq!(done, CELL_BUDGET / (502 * 502));
        assert!(words.get(1 + 50).is_some());
    }

    #[test]
    fn an_unpaired_row_has_no_segments() {
        let diff = ParsedDiff::parse(Arc::from("@@ -1,2 +1 @@\n-a\n-b\n+c\n"));
        let mut words = WordDiffs::default();
        words.annotate_around(&diff, 2);
        assert!(words.get(2).is_none());
        words.annotate_around(&diff, 0);
        words.annotate_around(&diff, 99);
        assert!(words.get(0).is_none());
    }
}
