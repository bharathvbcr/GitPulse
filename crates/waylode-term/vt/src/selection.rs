// SPDX-FileCopyrightText: 2026 Stencil Labs, Inc.
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT

//! The selection: which cells it covers and the text it holds.
//!
//! Its ends are absolute rows, so it stays on its text while output scrolls that into history. What
//! history then drops leaves the selection too.

use crate::api::{CellRange, Unit};
use crate::cell::Line;
use crate::screen::Screen;

/// What ends a word, xterm.js's default.
pub(crate) const SEPARATORS: &str = " ()[]{}',\"`";

/// A place between cells: absolute row and column.
type Point = (u64, usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Selection {
    unit: Unit,
    /// Where it began: one place, or the word or line clicked on.
    anchor: (Point, Point),
    start: Point,
    end: Point,
}

impl Selection {
    /// Its corners as (first row, last row, first column, last column) for a rectangle.
    fn columns(&self) -> (usize, usize) {
        (self.start.1.min(self.end.1), self.start.1.max(self.end.1))
    }

    fn is_empty(&self) -> bool {
        match self.unit {
            Unit::Block => self.start.1 == self.end.1,
            _ => self.start >= self.end,
        }
    }

    /// The columns it covers of absolute row `row`.
    fn span(&self, row: u64, cols: usize) -> Option<(usize, usize)> {
        if !(self.start.0..=self.end.0).contains(&row) {
            return None;
        }
        let (from, to) = match self.unit {
            Unit::Block => self.columns(),
            _ => (
                if row == self.start.0 { self.start.1 } else { 0 },
                if row == self.end.0 { self.end.1 } else { cols },
            ),
        };
        (from < to).then_some((from, to))
    }
}

/// What a cell is to a word.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Space,
    Separator,
    Word,
}

fn class(line: &Line, col: usize) -> Class {
    let cell = line.cell(col);
    if cell.width() == 0 {
        return Class::Word;
    }
    match cell.ch() {
        '\0' | ' ' => Class::Space,
        ch if SEPARATORS.contains(ch) => Class::Separator,
        _ => Class::Word,
    }
}

impl Screen {
    /// The selection as far as its rows are still kept.
    pub(crate) fn selected(&self) -> Option<Selection> {
        let mut selection = self.selection?;
        if selection.start.0 < self.evicted {
            selection.start.0 = self.evicted;
            if selection.unit != Unit::Block {
                selection.start.1 = 0;
            }
        }
        // A smaller screen lost rows at its bottom.
        let last = self.evicted + self.total_rows() as u64 - 1;
        if selection.end.0 > last {
            selection.end.0 = last;
            if selection.unit != Unit::Block {
                selection.end.1 = self.cols;
            }
        }
        (selection.start.0 <= selection.end.0 && !selection.is_empty()).then_some(selection)
    }

    /// The first and last row of the logical line row `index` belongs to.
    pub(crate) fn logical_line(&self, index: usize) -> (usize, usize) {
        let (mut first, mut last) = (index, index);
        while first > 0 && self.is_wrapped(first) {
            first -= 1;
        }
        while last + 1 < self.total_rows() && self.is_wrapped(last + 1) {
            last += 1;
        }
        (first, last)
    }

    /// The word at a cell, across wrapped rows. A run of blanks is one too, and a separator alone.
    fn word(&self, index: usize, col: usize) -> ((usize, usize), (usize, usize)) {
        let (cols, col) = (self.cols, col.min(self.cols - 1));
        let Some(mut line) = self.row(index) else {
            return ((index, col), (index, col));
        };
        let wanted = class(&line, col);
        let (mut start, mut end) = ((index, col), (index, col + 1));
        if wanted == Class::Separator {
            return (start, end);
        }
        loop {
            if start.1 == 0 {
                if start.0 == 0 || !self.is_wrapped(start.0) {
                    break;
                }
                let Some(above) = self.row(start.0 - 1) else {
                    break;
                };
                if class(&above, cols - 1) != wanted {
                    break;
                }
                line = above;
                start = (start.0 - 1, cols - 1);
            } else if class(&line, start.1 - 1) == wanted {
                start.1 -= 1;
            } else {
                break;
            }
        }
        let Some(mut line) = self.row(index) else {
            return (start, end);
        };
        loop {
            if end.1 == cols {
                if end.0 + 1 >= self.total_rows() || !self.is_wrapped(end.0 + 1) {
                    break;
                }
                let Some(below) = self.row(end.0 + 1) else {
                    break;
                };
                if class(&below, 0) != wanted {
                    break;
                }
                line = below;
                end = (end.0 + 1, 1);
            } else if class(&line, end.1) == wanted {
                end.1 += 1;
            } else {
                break;
            }
        }
        (start, end)
    }

    /// What a pointer at a cell takes in.
    fn unit_at(&self, index: usize, col: usize, right_half: bool, unit: Unit) -> (Point, Point) {
        let absolute = |(row, col): (usize, usize)| (self.evicted + row as u64, col);
        match unit {
            Unit::Cell | Unit::Block => {
                let point = absolute((index, (col + usize::from(right_half)).min(self.cols)));
                (point, point)
            }
            Unit::Word => {
                let (start, end) = self.word(index, col);
                (absolute(start), absolute(end))
            }
            Unit::Line => {
                let (first, last) = self.logical_line(index);
                (absolute((first, 0)), absolute((last, self.cols)))
            }
        }
    }

    pub(crate) fn select_begin(&mut self, index: usize, col: usize, right_half: bool, unit: Unit) {
        let anchor = self.unit_at(index, col, right_half, unit);
        self.selection = Some(Selection {
            unit,
            anchor,
            start: anchor.0,
            end: anchor.1,
        });
    }

    pub(crate) fn select_extend(&mut self, index: usize, col: usize, right_half: bool) {
        let Some(mut selection) = self.selection else {
            return;
        };
        let (start, end) = self.unit_at(index, col, right_half, selection.unit);
        let (from, to) = selection.anchor;
        if selection.unit == Unit::Block {
            // Rows in order; the columns may run either way.
            (selection.start, selection.end) = if start.0 < from.0 {
                (start, from)
            } else {
                (from, start)
            };
        } else {
            (selection.start, selection.end) = (start.min(from), end.max(to));
        }
        self.selection = Some(selection);
    }

    /// Selects whole rows, both ends included.
    pub(crate) fn select_rows(&mut self, from: usize, to: usize) {
        let last = self.total_rows() - 1;
        let (from, to) = (from.min(to).min(last), from.max(to).min(last));
        let anchor = (
            (self.evicted + from as u64, 0),
            (self.evicted + to as u64, self.cols),
        );
        self.selection = Some(Selection {
            unit: Unit::Cell,
            anchor,
            start: anchor.0,
            end: anchor.1,
        });
    }

    pub(crate) fn selection_range(&self) -> Option<CellRange> {
        let selection = self.selected()?;
        let (from, to) = match selection.unit {
            Unit::Block => selection.columns(),
            _ => (selection.start.1, selection.end.1),
        };
        let index = |row: u64| (row - self.evicted) as usize;
        Some((index(selection.start.0), from, index(selection.end.0), to))
    }

    /// The columns selected in row `index`.
    pub(crate) fn selected_cols(&self, index: usize) -> Option<(usize, usize)> {
        self.selected()?
            .span(self.evicted + index as u64, self.cols)
    }

    /// The selected text: wrapped rows joined, blanks at the ends of rows dropped, no-break spaces
    /// made plain.
    pub(crate) fn selection_text(&self) -> String {
        let mut text = String::new();
        let Some(selection) = self.selected() else {
            return text;
        };
        let mut first = true;
        for row in selection.start.0..=selection.end.0 {
            let Some(line) = self.row((row - self.evicted) as usize) else {
                break;
            };
            if !first && (selection.unit == Unit::Block || !line.wrapped) {
                text.push('\n');
            }
            first = false;
            if let Some((from, to)) = selection.span(row, self.cols) {
                line.text(from, to, true, &mut text);
            }
        }
        if text.contains('\u{a0}') {
            text.replace('\u{a0}', " ")
        } else {
            text
        }
    }
}
