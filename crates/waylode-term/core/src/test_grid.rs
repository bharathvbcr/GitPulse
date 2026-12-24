// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A grid small enough to be obviously right, for the tests of the view and the frame.

use std::collections::VecDeque;

use crate::grid::{GridCell, GridCursor, RgbColor, RowBuf, Style, TermGrid, PALETTE_SLOTS};

#[derive(Debug, Clone, PartialEq)]
pub enum Glyph {
    Text(char, Vec<char>),
    Wide(char),
    Tail,
    MarginBlank,
}

#[derive(Debug, Clone)]
pub struct Line {
    pub cells: Vec<(Glyph, Style)>,
    stamp: u64,
}

#[derive(Debug)]
pub struct TestGrid {
    columns: usize,
    cap: usize,
    history: VecDeque<Line>,
    screen: Vec<Line>,
    /// The primary buffer's history and screen while the alternate screen is active.
    primary: Option<(VecDeque<Line>, Vec<Line>, i64)>,
    pub cursor: GridCursor,
    pub palette: Vec<Option<RgbColor>>,
    pub update: Option<u64>,
    pub torn: bool,
    origin: i64,
    epoch: u64,
    switches: u64,
    writes: u64,
}

impl TestGrid {
    pub fn new(rows: usize, columns: usize, cap: usize) -> Self {
        let mut grid = Self {
            columns,
            cap,
            history: VecDeque::new(),
            screen: Vec::new(),
            primary: None,
            cursor: GridCursor {
                visible: true,
                ..GridCursor::default()
            },
            palette: vec![None; PALETTE_SLOTS],
            update: None,
            torn: false,
            origin: 0,
            epoch: 0,
            switches: 0,
            writes: 0,
        };
        grid.screen = (0..rows).map(|_| grid.blank()).collect();
        grid
    }

    /// A grid that has printed "0", "1", ... `lines` in all.
    pub fn numbered(rows: usize, columns: usize, cap: usize, lines: usize) -> Self {
        let mut grid = Self::new(rows, columns, cap);
        for i in 0..lines {
            grid.print(&i.to_string());
        }
        grid
    }

    fn touch(&mut self) -> u64 {
        self.writes += 1;
        self.writes
    }

    fn blank(&mut self) -> Line {
        Line {
            cells: vec![(Glyph::Text(' ', vec![]), Style::default()); self.columns],
            stamp: self.touch(),
        }
    }

    /// Scrolls the screen up by one and writes `text` on its last row.
    pub fn print(&mut self, text: &str) {
        self.scroll_up();
        self.write(self.screen.len() - 1, 0, text, Style::default());
    }

    fn scroll_up(&mut self) {
        let blank = self.blank();
        self.screen.push(blank);
        let top = self.screen.remove(0);
        if self.primary.is_none() {
            self.push_history(top);
        }
    }

    fn push_history(&mut self, line: Line) {
        self.history.push_back(line);
        self.origin += 1;
        if self.history.len() > self.cap {
            self.history.pop_front();
        }
    }

    /// Writes text over a screen row from `col`. CJK characters take two cells, combining
    /// marks join the cell before.
    pub fn write(&mut self, row: usize, mut col: usize, text: &str, style: Style) {
        let stamp = self.touch();
        let columns = self.columns;
        let line = &mut self.screen[row];
        line.stamp = stamp;
        for ch in text.chars() {
            let wide = ('\u{3000}'..'\u{a000}').contains(&ch) || ch >= '\u{1f300}';
            if ('\u{300}'..'\u{370}').contains(&ch) {
                if let Some((Glyph::Text(_, marks), _)) =
                    col.checked_sub(1).map(|c| &mut line.cells[c])
                {
                    marks.push(ch);
                }
            } else if wide && col + 1 == columns {
                line.cells[col] = (Glyph::MarginBlank, style);
                break;
            } else if wide && col + 1 < columns {
                line.cells[col] = (Glyph::Wide(ch), style);
                line.cells[col + 1] = (Glyph::Tail, style);
                col += 2;
            } else if col < columns {
                line.cells[col] = (Glyph::Text(ch, vec![]), style);
                col += 1;
            }
        }
        // Half of an overwritten wide glyph becomes a blank.
        for c in 0..columns {
            let orphan = match line.cells[c].0 {
                Glyph::Wide(_) => line.cells.get(c + 1).map(|n| &n.0) != Some(&Glyph::Tail),
                Glyph::Tail => c == 0 || !matches!(line.cells[c - 1].0, Glyph::Wide(_)),
                _ => false,
            };
            if orphan {
                line.cells[c].0 = Glyph::Text(' ', vec![]);
            }
        }
    }

    pub fn line(&self, line: i32) -> &Line {
        match usize::try_from(line) {
            Ok(row) => &self.screen[row],
            Err(_) => &self.history[(self.history.len() as i32 + line) as usize],
        }
    }

    pub fn set_alt(&mut self, on: bool) {
        self.touch();
        if on == self.primary.is_some() {
            return;
        }
        self.epoch += 1;
        self.switches += 1;
        match self.primary.take() {
            Some((history, screen, origin)) => {
                (self.history, self.screen, self.origin) = (history, screen, origin);
            }
            None => {
                let rows = self.screen.len();
                let alt = (0..rows).map(|_| self.blank()).collect();
                self.primary = Some((
                    std::mem::take(&mut self.history),
                    std::mem::replace(&mut self.screen, alt),
                    self.origin,
                ));
                self.origin = 0;
            }
        }
    }

    pub fn clear_history(&mut self) {
        self.touch();
        self.history.clear();
        self.epoch += 1;
    }

    /// Resizes. A shorter screen pushes rows into history, a taller one pulls them back; a new
    /// width truncates, where a real grid would reflow. The primary buffer comes back first.
    pub fn resize(&mut self, rows: usize, columns: usize) {
        self.set_alt(false);
        while self.screen.len() > rows {
            let top = self.screen.remove(0);
            self.push_history(top);
        }
        while self.screen.len() < rows {
            match self.history.pop_back() {
                Some(line) => {
                    self.screen.insert(0, line);
                    self.origin -= 1;
                }
                None => {
                    let blank = self.blank();
                    self.screen.push(blank);
                }
            }
        }
        if columns != self.columns {
            self.columns = columns;
            self.epoch += 1;
            for i in 0..self.history.len() + rows {
                let stamp = self.touch();
                let line = match i.checked_sub(self.history.len()) {
                    Some(row) => &mut self.screen[row],
                    None => &mut self.history[i],
                };
                line.stamp = stamp;
                line.cells
                    .resize(columns, (Glyph::Text(' ', vec![]), Style::default()));
                let last = &mut line.cells[columns - 1].0;
                if matches!(last, Glyph::Wide(_)) {
                    *last = Glyph::Text(' ', vec![]);
                }
            }
        }
        self.cursor.line = self.cursor.line.min(rows - 1);
        self.cursor.col = self.cursor.col.min(columns - 1);
        self.touch();
    }

    /// Records a change to `cursor`, `palette` or the update state.
    pub fn changed(&mut self) {
        self.touch();
    }
}

impl TermGrid for TestGrid {
    fn columns(&self) -> usize {
        self.columns
    }

    fn screen_rows(&self) -> usize {
        self.screen.len()
    }

    fn history_rows(&self) -> usize {
        self.history.len()
    }

    fn read_row(&self, line: i32, buf: &mut RowBuf) {
        buf.clear();
        for (glyph, style) in &self.line(line).cells {
            let style = buf.style_index(*style);
            let cell = match glyph {
                Glyph::Text(base, marks) => buf.text_cell(*base, marks, style),
                Glyph::Wide(base) => GridCell::new(*base, style).wide(),
                Glyph::Tail => GridCell::wide_tail(style),
                Glyph::MarginBlank => GridCell::margin_blank(style),
            };
            buf.cells.push(cell);
        }
    }

    fn row_stamp(&self, line: i32) -> u64 {
        self.line(line).stamp
    }

    fn revision(&self) -> u64 {
        self.writes
    }

    fn origin(&self) -> i64 {
        self.origin
    }

    fn epoch(&self) -> u64 {
        self.epoch
    }

    fn switches(&self) -> u64 {
        self.switches
    }

    fn alt_screen(&self) -> bool {
        self.primary.is_some()
    }

    fn cursor(&self) -> GridCursor {
        self.cursor
    }

    fn palette_override(&self, slot: usize) -> Option<RgbColor> {
        self.palette[slot]
    }

    fn open_update(&self) -> Option<u64> {
        self.update
    }

    fn end_update(&mut self) {
        self.update = None;
        self.torn = false;
        self.touch();
    }

    fn is_torn(&self) -> bool {
        self.torn
    }
}
