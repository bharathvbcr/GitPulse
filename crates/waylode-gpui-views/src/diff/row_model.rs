// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The side-by-side row model, row tones, and "next change" stepping.

use super::parse::{opens_file, LineKind, ParsedDiff};

/// One row of the split view, as indices into the parsed lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitRow {
    /// Headers and metadata, which belong to neither side.
    Span(usize),
    /// An old line beside its counterpart. A context row has both sides set
    /// to the same index; at least one side is always set.
    Code {
        left: Option<usize>,
        right: Option<usize>,
    },
}

/// Split rows plus the source line → row mapping.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SplitModel {
    pub rows: Vec<SplitRow>,
    /// Row index of every source line.
    pub line_to_row: Vec<usize>,
}

impl SplitModel {
    /// Pairs `del[k]` with `add[k]` inside each replacement block; the longer
    /// side spills into rows whose other column is empty.
    pub fn build(diff: &ParsedDiff) -> Self {
        let lines = &diff.lines;
        let mut rows = Vec::with_capacity(lines.len());
        let mut line_to_row = vec![0; lines.len()];
        let run = |mut i: usize, kind| {
            while lines.get(i).is_some_and(|l| l.kind == kind) {
                i += 1;
            }
            i
        };
        let mut i = 0;
        while i < lines.len() {
            match lines[i].kind {
                LineKind::Context => {
                    line_to_row[i] = rows.len();
                    rows.push(SplitRow::Code {
                        left: Some(i),
                        right: Some(i),
                    });
                    i += 1;
                }
                LineKind::Del | LineKind::Add => {
                    let add_start = run(i, LineKind::Del);
                    let end = run(add_start, LineKind::Add);
                    for k in 0..(add_start - i).max(end - add_start) {
                        let left = Some(i + k).filter(|l| *l < add_start);
                        let right = Some(add_start + k).filter(|r| *r < end);
                        for side in [left, right].into_iter().flatten() {
                            line_to_row[side] = rows.len();
                        }
                        rows.push(SplitRow::Code { left, right });
                    }
                    i = end;
                }
                LineKind::Header | LineKind::Meta | LineKind::Binary => {
                    line_to_row[i] = rows.len();
                    rows.push(SplitRow::Span(i));
                    i += 1;
                }
            }
        }
        Self { rows, line_to_row }
    }

    /// The source line a split row stands on, for switching back to unified.
    pub fn line_for_row(&self, row: usize) -> usize {
        match self.rows.get(row.min(self.rows.len().saturating_sub(1))) {
            Some(SplitRow::Span(index)) => *index,
            Some(SplitRow::Code { left, right }) => left.or(*right).unwrap_or(0),
            None => 0,
        }
    }
}

/// What a row means at a glance, for its colour, the minimap and stepping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Tone {
    None = 0,
    Context = 1,
    Add = 2,
    Del = 3,
    Hunk = 4,
    File = 5,
    /// A split row that replaces one line with another.
    Mod = 6,
}

impl Tone {
    /// True when the commit changed the row.
    pub fn is_change(self) -> bool {
        matches!(self, Tone::Add | Tone::Del | Tone::Mod)
    }
}

/// The tone of one source line.
pub fn line_tone(diff: &ParsedDiff, index: usize) -> Tone {
    let content = diff.content(index);
    match diff.lines[index].kind {
        LineKind::Add => Tone::Add,
        LineKind::Del => Tone::Del,
        LineKind::Context => Tone::Context,
        LineKind::Header if content.starts_with("@@") => Tone::Hunk,
        LineKind::Header => Tone::File,
        kind if opens_file(kind, content) => Tone::File,
        LineKind::Meta | LineKind::Binary => Tone::None,
    }
}

/// Tones for the unified rows.
pub fn line_tones(diff: &ParsedDiff) -> Vec<Tone> {
    (0..diff.lines.len()).map(|i| line_tone(diff, i)).collect()
}

/// Tones for the split rows.
pub fn split_tones(diff: &ParsedDiff, model: &SplitModel) -> Vec<Tone> {
    model
        .rows
        .iter()
        .map(|row| match *row {
            SplitRow::Code {
                left: Some(l),
                right: Some(r),
            } if l != r => Tone::Mod,
            SplitRow::Code { left, right } => {
                left.or(right).map_or(Tone::None, |i| line_tone(diff, i))
            }
            SplitRow::Span(index) => line_tone(diff, index),
        })
        .collect()
}

/// Which way to step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Forward,
    Back,
}

/// The next row past `from` that starts a run of changes, or `None` at the end.
///
/// `from` is `None` before the first row. Stepping back from inside a run
/// lands on that run's own first row.
pub fn next_change_row(tones: &[Tone], from: Option<usize>, step: Step) -> Option<usize> {
    let starts = |i: &usize| tones[*i].is_change() && (*i == 0 || !tones[*i - 1].is_change());
    match step {
        Step::Forward => (from.map_or(0, |f| f.saturating_add(1))..tones.len()).find(starts),
        Step::Back => (0..from.unwrap_or(0).min(tones.len())).rev().find(starts),
    }
}
