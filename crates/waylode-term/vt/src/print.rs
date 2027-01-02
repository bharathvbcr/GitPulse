// SPDX-FileCopyrightText: 2026 Stencil Labs, Inc.
// SPDX-FileCopyrightText: 2012-2019 The xterm.js authors, SourceLair and Christopher Jeffrey
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT

//! Printing: character sets, combining marks, wide characters, autowrap and insert mode.
//!
//! The rules are those of xterm.js's `InputHandler.print`, as they come out when it is fed one
//! character at a time. Runs of ASCII and of characters in the current pen are written in one
//! go, which is Tern's way and gives the same cells.

use crate::cell::{Cell, Small};
use crate::charset::Charset;
use crate::grapheme::{JoinAction, classify_join, may_join_without_zwj};
use crate::parser::decode;
use crate::screen::Screen;
use crate::width::{width, width_for};

const SOFT_HYPHEN: u32 = 0xad;
/// Most repetitions one REP prints, unless the screen has more cells: a few bytes must not keep the
/// terminal busy.
const MAX_REPEAT: usize = 1024;
/// Printing a character on its own costs as much as this many ASCII ones in a run.
const SLOW_PRINT: usize = 24;

impl Screen {
    fn charset(&self) -> Charset {
        self.charsets[self.shift].unwrap_or_default()
    }

    /// Characters print as they are and overwrite what is there.
    fn prints_directly(&self) -> bool {
        self.charset() == Charset::Ascii && !self.flags.insert
    }

    /// Both ends of what is being printed: see [`Line::cut_before`] and [`Line::cut_after`].
    fn cut_wide_before(&mut self) {
        let (x, pen, link) = (self.buf.x, self.pen, self.link);
        self.line().cut_before(x, pen, link);
    }

    fn cut_wide_after(&mut self) {
        let (x, pen, link) = (self.buf.x, self.pen, self.link);
        self.line().cut_after(x, pen, link);
    }

    pub(crate) fn print_ascii(&mut self, text: &[u8]) {
        if !self.prints_directly() {
            text.iter()
                .for_each(|&byte| self.print_char(u32::from(byte)));
            return;
        }
        self.join = 1;
        let (x, pen, link) = (self.buf.x, self.pen, self.link);
        let line = &mut self.buf.rows[self.buf.y];
        line.cut_before(x, pen, link);
        if x + text.len() <= self.cols {
            line.write_ascii(x, text, pen, link);
            self.buf.x = x + text.len();
            line.cut_after(self.buf.x, pen, link);
        } else {
            self.print_long_ascii(text);
        }
    }

    /// ASCII that goes past the end of the row.
    fn print_long_ascii(&mut self, mut text: &[u8]) {
        while !text.is_empty() {
            if self.buf.x >= self.cols {
                if self.flags.autowrap {
                    self.wrap();
                } else {
                    // Each character replaces the one in the last column.
                    self.buf.x = self.cols - 1;
                    text = &text[text.len() - 1..];
                }
            }
            let (x, pen, link) = (self.buf.x, self.pen, self.link);
            let (now, later) = text.split_at(text.len().min(self.cols - x));
            self.line().write_ascii(x, now, pen, link);
            self.buf.x += now.len();
            text = later;
        }
        self.cut_wide_after();
    }

    /// Prints the characters leading `text`; returns the bytes they took.
    pub(crate) fn print_text(&mut self, text: &[u8]) -> usize {
        if self.prints_directly() && self.flags.autowrap && self.buf.x <= self.cols {
            return self.print_run(text);
        }
        let mut at = 0;
        while let Some(&byte) = text.get(at) {
            let (code, len) = match byte {
                0x20..=0x7e => (u32::from(byte), 1),
                0x80.. => match decode(&text[at..]) {
                    Some(decoded) => decoded,
                    None => break,
                },
                _ => break,
            };
            self.print_char(code);
            at += len;
        }
        at
    }

    /// [`print_text`](Self::print_text) where each character goes to the next free cells. A character
    /// that follows another finds its own cells overwritten or overwrites them, so what was there before
    /// matters only at both ends of the run.
    fn print_run(&mut self, text: &[u8]) -> usize {
        if text[0] >= 0x80 && decode(text).is_none() {
            return 0;
        }
        self.cut_wide_before();
        let (cols, pen, link, mode_2027) = (
            self.cols,
            self.pen,
            self.link,
            self.flags.grapheme_clustering,
        );
        let (mut x, mut join, mut at) = (self.buf.x, self.join, 0);
        loop {
            let line = &mut self.buf.rows[self.buf.y];
            let len = line.open(cols);
            let number = line.pen_number(pen, link);
            let (first, start) = (x, at);
            // The text is what history will hold, but for characters dropped or alone.
            let mut same = true;
            // Some((cell, marks)) when a 1-cell base at the right margin widens and must wrap.
            let mut wrap_widened: Option<(Cell, String)> = None;
            let full = loop {
                let Some(&byte) = text.get(at) else {
                    break false;
                };
                let (code, bytes) = match byte {
                    0x20..=0x7e => (u32::from(byte), 1),
                    0x80.. => match decode(&text[at..]) {
                        Some(decoded) => decoded,
                        None => break false,
                    },
                    _ => break false,
                };
                if mode_2027 && code >= 0x80 && join != 0 && x > 0 {
                    if let Some(base_col) = x.checked_sub(usize::from(join))
                        && (may_join_without_zwj(code) || line.has_marks(base_col))
                        && let Some(ch) = char::from_u32(code)
                    {
                        let prev_cell = line.cell(base_col);
                        if prev_cell.has_content() {
                            match classify_join(prev_cell.ch(), line.marks(prev_cell), ch) {
                                JoinAction::AttachKeepWidth => {
                                    at += bytes;
                                    if width(code) == 0 {
                                        same &= line.mark_noted(x, ch);
                                    } else {
                                        same = false;
                                        line.add_mark(base_col, ch);
                                    }
                                    continue;
                                }
                                JoinAction::AttachAndWidenTo2 => {
                                    at += bytes;
                                    same = false;
                                    if prev_cell.width() == 2 {
                                        line.add_mark(base_col, ch);
                                        continue;
                                    }
                                    if x < cols {
                                        line.add_mark(base_col, ch);
                                        line.widen(base_col);
                                        let spacer_pen =
                                            line.pen_number(prev_cell.style, prev_cell.link);
                                        line.put(x, Small::new(0, 0, spacer_pen));
                                        x += 1;
                                        join = 2;
                                        continue;
                                    }
                                    // Right-margin widening under autowrap: move the widened cluster to the next row.
                                    let mut marks = line.marks(prev_cell).to_owned();
                                    marks.push(ch);
                                    let blank_pen =
                                        line.pen_number(prev_cell.style, prev_cell.link);
                                    line.put(base_col, Small::new(0, 1, blank_pen));
                                    wrap_widened = Some((
                                        Cell::new(
                                            prev_cell.code(),
                                            2,
                                            prev_cell.style,
                                            prev_cell.link,
                                        ),
                                        marks,
                                    ));
                                    break true;
                                }
                                JoinAction::Break => {}
                            }
                        }
                    }
                }
                let cells = width_for(code, mode_2027);
                if x + usize::from(cells) > cols && code != SOFT_HYPHEN {
                    break true;
                }
                at += bytes;
                if code == SOFT_HYPHEN {
                    // Nothing to see, and it leaves no trace.
                    same = false;
                } else if cells == 1 {
                    if mode_2027 && code >= 0x10000 && width(code) != 1 {
                        same = false;
                    }
                    line.put(x, Small::new(code, 1, number));
                    x += 1;
                    join = 1;
                } else if cells == 2 {
                    if mode_2027 && code >= 0x10000 && width(code) != 2 {
                        same = false;
                    }
                    line.put(x, Small::new(code, 2, number));
                    line.put(x + 1, Small::new(0, 0, number));
                    x += 2;
                    join = 2;
                } else if join != 0 && x > 0 {
                    same &= line.mark_noted(x, char::from_u32(code).unwrap_or_default());
                } else {
                    // Alone it takes a cell without width, or after a full row none.
                    same = false;
                    if x < cols {
                        line.put(x, Small::new(code, 0, number));
                    }
                    x += 1;
                    join = 0;
                }
            };
            line.close(len.max(x));
            if same {
                line.note(first, &text[start..at], x - first, number);
            } else {
                line.touch();
            }
            if !full {
                break;
            }
            if let Some((widened, marks)) = wrap_widened {
                self.wrap();
                let next_line = &mut self.buf.rows[self.buf.y];
                next_line.set(0, widened);
                for ch in marks.chars() {
                    next_line.add_mark(0, ch);
                }
                next_line.set(1, Cell::spacer(widened.style, widened.link));
                x = 2;
                join = 2;
            } else {
                line.fill(x, cols, Cell::null(pen, link));
                self.wrap();
                x = 0;
                join = 0;
            }
        }
        (self.buf.x, self.join) = (x, join);
        self.cut_wide_after();
        at
    }

    fn print_char(&mut self, code: u32) {
        self.cut_wide_before();
        self.put_char(code);
        self.cut_wide_after();
    }

    fn put_char(&mut self, code: u32) {
        if code == SOFT_HYPHEN {
            return;
        }
        let code = match char::from_u32(code) {
            Some(ch) if ch.is_ascii() => self.charset().map(ch) as u32,
            _ => code,
        };
        let mode_2027 = self.flags.grapheme_clustering;
        if mode_2027 && code >= 0x80 && self.join != 0 && self.buf.x > 0 {
            if let (Some(base_col), Some(ch)) = (
                self.buf.x.checked_sub(usize::from(self.join)),
                char::from_u32(code),
            ) {
                let prev_cell = self.buf.rows[self.buf.y].cell(base_col);
                if prev_cell.has_content() {
                    let action = classify_join(
                        prev_cell.ch(),
                        self.buf.rows[self.buf.y].marks(prev_cell),
                        ch,
                    );
                    match action {
                        JoinAction::AttachKeepWidth => {
                            self.line().add_mark(base_col, ch);
                            return;
                        }
                        JoinAction::AttachAndWidenTo2 => {
                            if prev_cell.width() == 2 {
                                self.line().add_mark(base_col, ch);
                                return;
                            }
                            let (x, cols) = (self.buf.x, self.cols);
                            if x < cols {
                                if self.flags.insert {
                                    let blank = Cell::null(self.pen, self.link);
                                    let line = &mut self.buf.rows[self.buf.y];
                                    line.insert(cols, x, 1, blank);
                                }
                                let line = self.line();
                                line.add_mark(base_col, ch);
                                line.widen(base_col);
                                line.set(x, Cell::spacer(prev_cell.style, prev_cell.link));
                                self.buf.x += 1;
                                self.join = 2;
                                return;
                            }
                            if self.flags.autowrap {
                                let mut marks =
                                    self.buf.rows[self.buf.y].marks(prev_cell).to_owned();
                                marks.push(ch);
                                self.line()
                                    .set(base_col, Cell::null(prev_cell.style, prev_cell.link));
                                self.wrap();
                                let widened =
                                    Cell::new(prev_cell.code(), 2, prev_cell.style, prev_cell.link);
                                let line = self.line();
                                line.set(0, widened);
                                for mark in marks.chars() {
                                    line.add_mark(0, mark);
                                }
                                line.set(1, Cell::spacer(prev_cell.style, prev_cell.link));
                                self.buf.x = 2;
                                self.join = 2;
                            } else {
                                // No-autowrap at right margin: keep mark attached without overflowing row bounds.
                                self.line().add_mark(base_col, ch);
                            }
                            return;
                        }
                        JoinAction::Break => {}
                    }
                }
            }
        }
        let cells = width_for(code, mode_2027);
        if cells == 0 && self.join != 0 && self.buf.x > 0 {
            let x = self.buf.x;
            let line = self.line();
            let back = if line.cell(x - 1).width() == 0 { 2 } else { 1 };
            if let (Some(col), Some(mark)) = (x.checked_sub(back), char::from_u32(code)) {
                line.add_mark(col, mark);
            }
            return;
        }
        self.join = cells;
        if self.buf.x + usize::from(cells) > self.cols {
            if self.flags.autowrap {
                // A wide character that does not fit leaves the last column empty.
                let (x, cols) = (self.buf.x, self.cols);
                let cell = Cell::null(self.pen, self.link);
                self.line().fill(x, cols, cell);
                self.wrap();
            } else {
                self.buf.x = self.cols - 1;
                if cells == 2 {
                    return;
                }
            }
        }
        let (x, cols) = (self.buf.x, self.cols);
        if x >= cols {
            // A mark with nothing to join, after a full row: no cell takes it, but it counts.
            self.buf.x += 1;
            return;
        }
        let (pen, link) = (self.pen, self.link);
        if self.flags.insert {
            let blank = Cell::null(pen, link);
            let line = &mut self.buf.rows[self.buf.y];
            line.insert(cols, x, usize::from(cells), blank);
        }
        let line = self.line();
        line.set(x, Cell::new(code, cells, pen, link));
        self.buf.x += 1;
        if cells == 2 {
            self.line().set(x + 1, Cell::spacer(pen, link));
            self.buf.x += 1;
        }
    }

    /// Goes on in the next row, which continues this one.
    fn wrap(&mut self) {
        self.buf.x = 0;
        if self.buf.y == self.buf.bottom {
            self.scroll(true);
        } else {
            self.buf.y = (self.buf.y + 1).min(self.rows - 1);
            self.line().wrapped = true;
        }
    }

    /// REP: prints the last character again, marks included.
    pub(crate) fn repeat(&mut self, count: usize, last: u8) {
        let Some(x) = self.buf.x.checked_sub(usize::from(last)) else {
            return;
        };
        if last == 0 {
            return;
        }
        let line = &self.buf.rows[self.buf.y];
        let cell = line.cell(x);
        if !cell.has_content() {
            return;
        }
        let marks: Vec<u32> = line.marks(cell).chars().map(u32::from).collect();
        // A mark is as much work as a character.
        let each = 1 + marks.len();
        let count = count.min((MAX_REPEAT.max(self.cols * self.rows) / each).max(1));
        if marks.is_empty() && cell.code() < 0x80 {
            self.work += count;
            self.print_ascii(&vec![cell.code() as u8; count]);
            return;
        }
        self.work += count * each * SLOW_PRINT;
        self.cut_wide_before();
        self.join = last;
        for _ in 0..count {
            self.put_char(cell.code());
            marks.iter().for_each(|mark| self.put_char(*mark));
        }
        self.cut_wide_after();
    }
}
