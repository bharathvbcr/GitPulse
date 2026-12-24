// SPDX-FileCopyrightText: 2026 Stencil Labs, Inc.
// SPDX-FileCopyrightText: 2012-2019 The xterm.js authors, SourceLair and Christopher Jeffrey
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT

//! Cursor motion, scrolling, erasing and moving rows, with xterm.js's rules (`InputHandler.ts`).

use crate::cell::Cell;
use crate::screen::{Buffer, Saved, Screen};

impl Screen {
    /// Brings the cursor back inside the screen, or in origin mode the region. `most` is the last
    /// column it may keep.
    pub(crate) fn restrict(&mut self, most: usize) {
        let (from, to) = match self.flags.origin {
            true => (self.buf.top, self.buf.bottom),
            false => (0, self.rows - 1),
        };
        self.buf.x = self.buf.x.min(most);
        self.buf.y = self.buf.y.clamp(from, to);
    }

    pub(crate) fn set_cursor(&mut self, x: usize, y: usize) {
        self.buf.x = x;
        self.buf.y = if self.flags.origin {
            y.saturating_add(self.buf.top)
        } else {
            y
        };
        self.restrict(self.cols - 1);
    }

    /// Moves from where the cursor is. In origin mode xterm adds the top margin here as well, so the
    /// cursor also goes down by it; programs see that, so it stays.
    fn move_cursor(&mut self, dx: isize, dy: isize) {
        self.restrict(self.cols - 1);
        self.set_cursor(
            self.buf.x.saturating_add_signed(dx),
            self.buf.y.saturating_add_signed(dy),
        );
    }

    /// CUU, and CUD with a negative `count`: stops at the margin it comes to first.
    pub(crate) fn move_rows(&mut self, count: usize, up: bool) {
        let (y, top, bottom) = (self.buf.y, self.buf.top, self.buf.bottom);
        let room = if up {
            y.checked_sub(top)
        } else {
            bottom.checked_sub(y)
        };
        let count = room.map_or(count, |room| count.min(room)) as isize;
        self.move_cursor(0, if up { -count } else { count });
    }

    /// VPR: down without regard to the margins.
    pub(crate) fn move_down(&mut self, count: usize) {
        self.move_cursor(0, count as isize);
    }

    pub(crate) fn move_cols(&mut self, count: usize, left: bool) {
        self.move_cursor(
            if left {
                -(count as isize)
            } else {
                count as isize
            },
            0,
        );
    }

    /// Scrolls the region up a row for the cursor to go on. Rows leaving the top of the normal
    /// screen go to history, even when the region ends above the last row.
    pub(crate) fn scroll(&mut self, wrapped: bool) {
        let (top, bottom, cols, blank) = (self.buf.top, self.buf.bottom, self.cols, self.blank());
        let keeps = top == 0 && !self.alt;
        if keeps {
            if bottom + 1 < self.rows {
                // The rows below the region get new absolute numbers.
                let below = self.origin() + bottom as u64;
                self.anchors
                    .map(|row| Some(if row > below { row + 1 } else { row }));
            }
            let dropped = self.history.push(&self.buf.rows[0]);
            self.dropped(dropped);
        } else if !self.alt {
            let origin = self.origin();
            self.anchors
                .move_up(origin + top as u64..origin + bottom as u64 + 1, 1);
        }
        self.rotate_up(top, bottom, 1);
        let line = &mut self.buf.rows[bottom];
        line.reset(cols, blank);
        line.wrapped = wrapped;
    }

    fn rotate_up(&mut self, top: usize, bottom: usize, count: usize) {
        if top == 0 && bottom + 1 == self.rows {
            self.buf.rows.rotate_left(count);
        } else {
            self.buf.rows.make_contiguous()[top..=bottom].rotate_left(count);
        }
    }

    /// Deletes `count` rows at `top`; blank ones come in at `bottom`.
    pub(crate) fn shift_up(&mut self, top: usize, bottom: usize, count: usize, blank: Cell) {
        let (count, cols) = (count.min(bottom + 1 - top), self.cols);
        if !self.alt {
            let origin = self.origin();
            self.anchors.move_up(
                origin + top as u64..origin + bottom as u64 + 1,
                count as u64,
            );
        }
        self.rotate_up(top, bottom, count);
        for line in self.buf.rows.range_mut(bottom + 1 - count..=bottom) {
            line.reset(cols, blank);
        }
    }

    /// Inserts `count` blank rows at `top`; those at `bottom` go.
    pub(crate) fn shift_down(&mut self, top: usize, bottom: usize, count: usize, blank: Cell) {
        let (count, cols) = (count.min(bottom + 1 - top), self.cols);
        if !self.alt {
            let origin = self.origin();
            self.anchors.move_down(
                origin + top as u64..origin + bottom as u64 + 1,
                count as u64,
            );
        }
        self.buf.rows.make_contiguous()[top..=bottom].rotate_right(count);
        for line in self.buf.rows.range_mut(top..top + count) {
            line.reset(cols, blank);
        }
    }

    /// LF, VT and FF.
    pub(crate) fn line_feed(&mut self) {
        if self.newline {
            self.buf.x = 0;
        }
        if self.buf.y == self.buf.bottom {
            self.scroll(false);
        } else if self.buf.y + 1 < self.rows {
            self.buf.y += 1;
            self.line().wrapped = false;
        }
        if self.buf.x >= self.cols {
            self.buf.x -= 1;
        }
    }

    /// IND.
    pub(crate) fn index_down(&mut self) {
        self.restrict(self.cols - 1);
        if self.buf.y == self.buf.bottom {
            self.scroll(false);
        } else {
            self.buf.y = (self.buf.y + 1).min(self.rows - 1);
        }
        self.restrict(self.cols - 1);
    }

    /// RI.
    pub(crate) fn index_up(&mut self) {
        self.restrict(self.cols - 1);
        if self.buf.y == self.buf.top {
            self.shift_down(self.buf.top, self.buf.bottom, 1, self.blank());
        } else {
            self.buf.y = self.buf.y.saturating_sub(1);
            self.restrict(self.cols - 1);
        }
    }

    pub(crate) fn backspace(&mut self) {
        if !self.flags.reverse_wrap {
            self.restrict(self.cols - 1);
            self.buf.x = self.buf.x.saturating_sub(1);
            return;
        }
        self.restrict(self.cols);
        if self.buf.x > 0 {
            self.buf.x -= 1;
        } else if self.buf.top < self.buf.y && self.buf.y <= self.buf.bottom && self.line().wrapped
        {
            self.line().wrapped = false;
            self.buf.y -= 1;
            self.buf.x = self.cols - 1;
            // A wide character that did not fit left this column empty.
            let last = self.buf.x;
            let cell = self.line().cell(last);
            if cell.width() != 0 && !cell.has_content() {
                self.buf.x -= 1;
            }
        }
        self.restrict(self.cols - 1);
    }

    pub(crate) fn tab(&mut self, count: usize) {
        if self.buf.x >= self.cols {
            return;
        }
        for _ in 0..count.min(self.cols) {
            let next = (self.buf.x + 1..self.cols).find(|col| self.buf.is_tab(*col));
            self.buf.x = next.unwrap_or(self.cols - 1);
        }
    }

    pub(crate) fn back_tab(&mut self, count: usize) {
        if self.buf.x >= self.cols {
            return;
        }
        for _ in 0..count.min(self.cols) {
            self.buf.x = (0..self.buf.x)
                .rev()
                .find(|col| self.buf.is_tab(*col))
                .unwrap_or(0);
        }
    }

    /// Erases columns `from..to` of row `y`. A selective erase passes over protected cells.
    pub(crate) fn erase_cells(&mut self, y: usize, from: usize, to: usize, selective: bool) {
        let (blank, cols) = (self.blank(), self.cols);
        let line = &mut self.buf.rows[y];
        let spared = |cell: Cell| selective && cell.is_protected();
        if from > 0 && line.cell(from - 1).width() == 2 && !spared(line.cell(from - 1)) {
            line.set(from - 1, blank);
        }
        if (1..cols).contains(&to) && line.cell(to - 1).width() == 2 && !spared(line.cell(to)) {
            line.set(to, blank);
        }
        let to = to.min(cols);
        if !selective {
            line.fill(from, to, blank);
            return;
        }
        for col in from..to {
            if !line.cell(col).is_protected() {
                line.set(col, blank);
            }
        }
    }

    /// Erases whole rows; they continue nothing any more and lose their anchors.
    fn erase_rows(&mut self, from: usize, to: usize, selective: bool) {
        for y in from..to {
            if selective {
                self.erase_cells(y, 0, self.cols, true);
                self.buf.rows[y].wrapped = false;
            } else {
                let (cols, blank) = (self.cols, self.blank());
                self.buf.rows[y].reset(cols, blank);
            }
        }
        if !self.alt {
            let origin = self.origin();
            let prompt = self.anchors.prompt;
            self.anchors.erase(origin + from as u64..origin + to as u64);
            // Cleared for the shell to draw it here.
            self.anchors.prompt = prompt
                .filter(|row| *row == origin + self.buf.y as u64)
                .or(self.anchors.prompt);
        }
    }

    /// ED and DECSED.
    pub(crate) fn erase_display(&mut self, how: i32, selective: bool) {
        self.restrict(self.cols);
        let (x, y, rows) = (self.buf.x, self.buf.y, self.rows);
        if how == 2 || how == 0 && x == 0 {
            self.prompt_drawn();
        }
        match how {
            0 => {
                self.erase_line(0, selective);
                self.erase_rows(y + 1, rows, selective);
            }
            1 => {
                self.erase_cells(y, 0, x + 1, selective);
                self.line().wrapped = false;
                if x + 1 >= self.cols && y + 1 < rows {
                    self.buf.rows[y + 1].wrapped = false;
                }
                self.erase_rows(0, y, selective);
            }
            2 => self.erase_rows(0, rows, selective),
            3 if !self.alt && self.history.len() > 0 => self.clear_history(),
            _ => {}
        }
    }

    /// EL and DECSEL.
    pub(crate) fn erase_line(&mut self, how: i32, selective: bool) {
        self.restrict(self.cols);
        let (x, y) = (self.buf.x, self.buf.y);
        let (from, to, unwraps) = match how {
            0 => (x, self.cols, x == 0),
            1 => (0, x + 1, false),
            2 => (0, self.cols, true),
            _ => return,
        };
        self.erase_cells(y, from, to, selective);
        if unwraps {
            self.line().wrapped = false;
        }
    }

    /// ECH.
    pub(crate) fn erase_chars(&mut self, count: usize) {
        self.restrict(self.cols - 1);
        let (x, y) = (self.buf.x, self.buf.y);
        self.erase_cells(y, x, x.saturating_add(count), false);
    }

    fn in_region(&self) -> bool {
        (self.buf.top..=self.buf.bottom).contains(&self.buf.y)
    }

    /// IL and DL.
    pub(crate) fn move_lines(&mut self, count: usize, insert: bool) {
        self.restrict(self.cols - 1);
        if !self.in_region() {
            return;
        }
        let (y, bottom, blank) = (self.buf.y, self.buf.bottom, self.blank());
        if insert {
            self.shift_down(y, bottom, count, blank);
        } else {
            self.shift_up(y, bottom, count, blank);
        }
        self.buf.x = 0;
    }

    /// ICH and DCH.
    pub(crate) fn move_chars(&mut self, count: usize, insert: bool) {
        self.restrict(self.cols - 1);
        let (x, cols, blank) = (self.buf.x, self.cols, self.blank());
        let line = self.line();
        if insert {
            line.insert(cols, x, count, blank);
        } else {
            line.delete(cols, x, count, blank);
        }
    }

    /// SL, SR, DECIC and DECDC: moves cells from column `at` on in every row of the region.
    pub(crate) fn move_columns(&mut self, at: usize, count: usize, insert: bool) {
        if !self.in_region() {
            return;
        }
        let (cols, blank) = (self.cols, self.blank());
        for line in self.buf.rows.range_mut(self.buf.top..=self.buf.bottom) {
            if insert {
                line.insert(cols, at % cols, count, blank);
            } else {
                line.delete(cols, at % cols, count, blank);
            }
            line.wrapped = false;
        }
    }

    /// DECSTBM. A region of less than two rows is refused.
    pub(crate) fn set_region(&mut self, top: i32, bottom: i32) {
        let top = top.max(1) as usize;
        let bottom = match bottom {
            1.. => (bottom as usize).min(self.rows),
            _ => self.rows,
        };
        if bottom > top {
            (self.buf.top, self.buf.bottom) = (top - 1, bottom - 1);
            self.set_cursor(0, 0);
        }
    }

    /// DECALN.
    pub(crate) fn alignment_test(&mut self) {
        self.work += self.cols * self.rows;
        self.set_cursor(0, 0);
        let mut pen = self.pen;
        pen.set_underline(pen.underline().min(1));
        pen.set_underline_color(Default::default());
        let (from, cols) = (self.buf.y, self.cols);
        for line in self.buf.rows.range_mut(from..) {
            line.reset(cols, Cell::new(u32::from(b'E'), 1, pen, 0));
        }
        self.set_cursor(0, 0);
    }

    pub(crate) fn save_cursor(&mut self) {
        self.buf.saved = Saved {
            x: self.buf.x,
            index: self.history_rows() + self.buf.y,
            pen: self.pen,
            charsets: self.charsets,
            shift: self.shift,
            origin: self.flags.origin,
            autowrap: self.flags.autowrap,
        };
    }

    pub(crate) fn restore_cursor(&mut self) {
        let saved = self.buf.saved;
        self.buf.x = saved.x;
        self.buf.y = saved.index.saturating_sub(self.history_rows());
        self.pen = saved.pen;
        let designated = saved
            .charsets
            .iter()
            .rposition(Option::is_some)
            .map_or(0, |last| last + 1);
        self.charsets[..designated].copy_from_slice(&saved.charsets[..designated]);
        self.shift = saved.shift;
        self.flags.origin = saved.origin;
        self.flags.autowrap = saved.autowrap;
        self.restrict(self.cols - 1);
    }

    /// Shows the other buffer. The cursor stays where it is; the alternate buffer is empty each
    /// time it comes up.
    pub(crate) fn show_alternate(&mut self, on: bool) {
        if self.alt == on {
            return;
        }
        let (x, y) = (self.buf.x, self.buf.y);
        std::mem::swap(&mut self.buf, &mut self.other);
        self.alt = on;
        let alternate: &mut Buffer = if on { &mut self.buf } else { &mut self.other };
        alternate.blank(self.cols, self.rows, Cell::null(self.pen.erased(), 0));
        if !on {
            alternate.tabs.clear();
            alternate.add_tabs(0, self.cols);
        }
        (self.buf.x, self.buf.y) = (x, y);
        self.renumbered();
        self.switches += 1;
    }

    /// DECSTR.
    pub(crate) fn soft_reset(&mut self) {
        self.cursor_hidden = false;
        (self.buf.top, self.buf.bottom) = (0, self.rows - 1);
        self.pen = Default::default();
        self.link = 0;
        self.end_update();
        self.flags = Default::default();
        self.charsets = Default::default();
        self.shift = 0;
        self.buf.saved = Saved {
            x: 0,
            index: self.history_rows(),
            pen: self.pen,
            ..self.buf.saved
        };
    }

    pub(crate) fn end_update(&mut self) {
        self.update = None;
    }

    /// Keeps the cursor's row and drops everything above and below it, as xterm's `clear`.
    pub(crate) fn clear(&mut self) {
        let y = self.buf.y;
        let cols = self.cols;
        if !self.alt {
            self.evicted += (self.history.len() + y) as u64;
            self.history.clear();
            self.anchors.clear();
        }
        self.buf.rows.rotate_left(y);
        self.buf
            .rows
            .iter_mut()
            .skip(1)
            .for_each(|line| line.reset(cols, Cell::BLANK));
        self.buf.y = 0;
        self.renumbered();
    }
}
