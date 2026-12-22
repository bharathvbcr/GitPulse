// SPDX-FileCopyrightText: 2026 Stencil Labs, Inc.
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT

//! Rows that scrolled off the top, packed ([`crate::pack`]) into pages of [`PAGE`] rows.
//!
//! A row is packed as it leaves the screen, so its cells go straight back to the row that
//! scrolls in and the screen stays in the processor's cache. Any row can be read alone. Old rows
//! are dropped from the front one at a time and their storage a page at a time.

use std::collections::VecDeque;

use crate::cell::Line;
use crate::pack;

const PAGE: usize = 128;
/// Bytes a row may take on average before old rows go early: a bound on what coloured output can
/// hold on to, about 200 columns that each change both colours.
const ROW_BYTES: usize = 4096;

#[derive(Debug, Default)]
struct Page {
    bytes: Vec<u8>,
    /// Where each row ends in `bytes`.
    ends: Vec<u32>,
}

impl Page {
    fn row(&self, at: usize) -> &[u8] {
        let from = if at == 0 {
            0
        } else {
            self.ends[at - 1] as usize
        };
        &self.bytes[from..self.ends[at] as usize]
    }

    fn heap_bytes(&self) -> usize {
        self.bytes.capacity() + self.ends.capacity() * size_of::<u32>()
    }
}

#[derive(Debug, Default)]
pub(crate) struct History {
    pages: VecDeque<Page>,
    /// Rows of the first page already dropped.
    skip: usize,
    len: usize,
    limit: usize,
    /// Packed bytes held, dropped rows of the first page included.
    bytes: usize,
}

impl History {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            limit,
            ..Self::default()
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn limit(&self) -> usize {
        self.limit
    }

    /// Packed row `index`, 0 being the oldest.
    pub(crate) fn packed(&self, index: usize) -> &[u8] {
        assert!(index < self.len, "history row {index} of {}", self.len);
        let at = index + self.skip;
        self.pages[at / PAGE].row(at % PAGE)
    }

    pub(crate) fn read(&self, index: usize) -> Line {
        let row = self.packed(index);
        let mut line = Line::with_room(pack::cells(row));
        pack::unpack(row, &mut line);
        line
    }

    fn page_for_row(&mut self) -> &mut Page {
        if self.pages.back().is_none_or(|page| page.ends.len() == PAGE) {
            // The next page is likely as large as the last one; that one is done growing.
            let size = self.pages.back_mut().map_or(0, |page| {
                if page.bytes.capacity() > page.bytes.len() / 8 * 9 {
                    page.bytes.shrink_to_fit();
                }
                page.bytes.len()
            });
            self.pages.push_back(Page {
                bytes: Vec::with_capacity(size + size / 16),
                ends: Vec::with_capacity(PAGE),
            });
        }
        self.pages.back_mut().expect("pushed above")
    }

    fn pushed(&mut self, bytes: usize) -> usize {
        self.len += 1;
        self.bytes += bytes;
        self.trim()
    }

    /// Adds the newest row and returns how many old ones that dropped.
    pub(crate) fn push(&mut self, line: &Line) -> usize {
        if self.limit == 0 {
            return 1;
        }
        let page = self.page_for_row();
        let before = page.bytes.len();
        pack::pack(line, &mut page.bytes);
        page.ends.push(page.bytes.len() as u32);
        let added = page.bytes.len() - before;
        self.pushed(added)
    }

    /// [`push`](Self::push) of a row packed already.
    pub(crate) fn push_packed(&mut self, row: &[u8]) -> usize {
        if self.limit == 0 {
            return 1;
        }
        let page = self.page_for_row();
        page.bytes.extend_from_slice(row);
        page.ends.push(page.bytes.len() as u32);
        self.pushed(row.len())
    }

    /// Takes back the newest row.
    pub(crate) fn pop(&mut self) -> Option<Line> {
        let line = self.read(self.len.checked_sub(1)?);
        let page = self.pages.back_mut()?;
        page.ends.pop();
        let end = page.ends.last().map_or(0, |&end| end as usize);
        self.bytes -= page.bytes.len() - end;
        page.bytes.truncate(end);
        if page.ends.is_empty() {
            self.pages.pop_back();
        }
        self.len -= 1;
        if self.len == 0 {
            self.clear();
        }
        Some(line)
    }

    /// Drops rows over the limits; returns how many.
    fn trim(&mut self) -> usize {
        let most = self.limit.saturating_mul(ROW_BYTES);
        let mut dropped = 0;
        while self.len > self.limit || self.bytes > most && self.len > 1 {
            self.skip += 1;
            self.len -= 1;
            dropped += 1;
            if self.skip == PAGE {
                self.skip = 0;
                self.bytes -= self.pages.pop_front().map_or(0, |page| page.bytes.len());
            }
        }
        dropped
    }

    /// Changes how many rows are kept; returns how many old ones that dropped.
    pub(crate) fn set_limit(&mut self, limit: usize) -> usize {
        self.limit = limit;
        let dropped = self.trim();
        if self.len == 0 {
            self.clear();
        }
        self.pages.shrink_to_fit();
        dropped
    }

    pub(crate) fn clear(&mut self) {
        *self = Self::new(self.limit);
    }

    /// Memory held, about.
    pub(crate) fn heap_bytes(&self) -> usize {
        let pages = self.pages.capacity() * size_of::<Page>();
        pages + self.pages.iter().map(Page::heap_bytes).sum::<usize>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cell::{Cell, Style, attrs};
    use waylode_term_core::grid::{RgbColor, TermColor};

    /// Rows that need every kind of entry, chosen by `n`.
    fn row(n: usize) -> Line {
        let mut line = Line::with_room(20);
        line.wrapped = n.is_multiple_of(3);
        let mut pen = Style::DEFAULT;
        for col in 0..n % 19 {
            if (n + col).is_multiple_of(5) {
                pen.set_fg(TermColor::Indexed(col as u8));
                pen.set_attrs(attrs::BOLD | attrs::PROTECTED, col % 2 == 0);
            }
            if (n + col).is_multiple_of(7) {
                pen.set_bg(TermColor::Rgb(RgbColor::new(n as u8, 0, 255)));
                pen.set_underline((n % 6) as u32);
            }
            let link = u32::from(n.is_multiple_of(4)) * 300;
            match (n + col) % 6 {
                0 => line.push_marked(Cell::new('é' as u32, 1, pen, link), ""),
                1 => {
                    line.push_marked(Cell::new('漢' as u32, 2, pen, link), "");
                    line.push_marked(Cell::spacer(pen, link), "");
                }
                2 => line.push_marked(Cell::new('e' as u32, 1, pen, link), "\u{301}\u{20dd}"),
                3 => line.push_marked(Cell::new(0x301, 0, pen, 0), ""),
                4 if n.is_multiple_of(2) => line.push_marked(Cell::new(0x301, 1, pen, 0), ""),
                4 => line.push_marked(Cell::null(pen, 0), ""),
                _ => line.push_marked(Cell::new('x' as u32, 1, pen, link), ""),
            }
        }
        line
    }

    fn same(a: &Line, b: &Line) {
        assert_eq!(a.wrapped, b.wrapped);
        let cells = |line: &Line| -> Vec<_> {
            let one = |c: Cell| {
                (
                    c.code(),
                    c.width(),
                    c.style,
                    c.link,
                    line.marks(c).to_owned(),
                )
            };
            (0..line.used()).map(|col| one(line.cell(col))).collect()
        };
        assert_eq!(cells(a), cells(b));
    }

    #[test]
    fn rows_survive_packing() {
        let mut history = History::new(1000);
        for n in 0..500 {
            assert_eq!(history.push(&row(n)), 0);
            assert_eq!(pack::cells(history.packed(n)), row(n).used());
            assert_eq!(pack::is_wrapped(history.packed(n)), n % 3 == 0);
        }
        for n in 0..500 {
            same(&history.read(n), &row(n));
        }
        for n in (0..500).rev() {
            same(&history.pop().unwrap(), &row(n));
        }
        assert!(history.pop().is_none());
        assert_eq!((history.len(), history.bytes), (0, 0));
    }

    #[test]
    fn the_oldest_rows_go_first() {
        let mut history = History::new(300);
        let dropped: usize = (0..1000).map(|n| history.push(&row(n))).sum();
        assert_eq!((dropped, history.len()), (700, 300));
        same(&history.read(0), &row(700));
        same(&history.read(299), &row(999));
        assert_eq!(history.set_limit(10), 290);
        same(&history.read(0), &row(990));
        assert!(history.pages.len() <= 2);
        assert_eq!(history.set_limit(0), 10);
        assert_eq!(history.push(&row(1)), 1);
        assert_eq!(history.len(), 0);
    }

    #[test]
    fn full_plain_rows_cost_about_a_byte_a_cell() {
        let mut history = History::new(10_000);
        let mut line = Line::with_room(120);
        line.write_ascii(0, &[b'x'; 120], Style::DEFAULT, 0);
        for _ in 0..10_000 {
            history.push(&line);
        }
        assert!(
            history.heap_bytes() / 10_000 < 140,
            "{}",
            history.heap_bytes() / 10_000
        );
    }
}
