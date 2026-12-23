// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! [`TermGrid`] for [`Terminal`]: rows converted for the frame builder.

use waylode_term_core::grid::{
    CursorShape, GridCell, GridCursor, PALETTE_SLOTS, RgbColor, RowBuf, Style, TermColor, TermGrid,
    attr,
};

use crate::Terminal;
use crate::cell::{Cell, Line, Style as Pen, attrs};

/// Marks the stamps of history rows, which never meet those of rows on screen.
const HISTORY_STAMP: u64 = 1 << 63;

fn style(pen: Pen, linked: bool) -> Style {
    const PAIRS: [(u32, u16); 7] = [
        (attrs::BOLD, attr::BOLD),
        (attrs::DIM, attr::DIM),
        (attrs::ITALIC, attr::ITALIC),
        (attrs::INVERSE, attr::INVERSE),
        (attrs::HIDDEN, attr::HIDDEN),
        (attrs::STRIKE, attr::STRIKEOUT),
        (attrs::OVERLINE, attr::OVERLINE),
    ];
    let bits = pen.attrs();
    let underline = match pen.underline() {
        // xterm draws links with dashes, whatever underline the text has.
        _ if linked => attr::DASHED_UNDERLINE,
        0 => 0,
        1 => attr::UNDERLINE,
        2 => attr::DOUBLE_UNDERLINE,
        3 => attr::UNDERCURL,
        4 => attr::DOTTED_UNDERLINE,
        _ => attr::DASHED_UNDERLINE,
    };
    Style {
        fg: pen.fg(),
        bg: pen.bg(),
        underline: Some(pen.underline_color()).filter(|color| *color != TermColor::Default),
        attrs: PAIRS
            .iter()
            .filter(|(bit, _)| bits & bit != 0)
            .fold(underline, |all, (_, bit)| all | bit),
    }
}

fn convert(line: &Line, cols: usize, buf: &mut RowBuf) {
    buf.clear();
    let mut pen = None;
    let mut index = 0;
    let mut marks = Vec::new();
    let mut after_wide = false;
    let cells = line.stored();
    for &cell in &cells[..cells.len().min(cols)] {
        if pen != Some(cell.pen()) {
            pen = Some(cell.pen());
            let (look, link) = line.pen(cell.pen());
            index = buf.style_index(style(look, link != 0));
        }
        let cell = line.spell_out(cell);
        let out = if cell.width() == 0 && !cell.has_content() && after_wide {
            GridCell::wide_tail(index)
        } else {
            marks.clear();
            marks.extend(line.marks(cell).chars());
            let text = buf.text_cell(cell.ch(), &marks, index);
            if cell.width() == 2 { text.wide() } else { text }
        };
        after_wide = cell.width() == 2;
        buf.cells.push(out);
    }
    if buf.cells.len() < cols {
        let index = buf.style_index(style(Cell::BLANK.style, false));
        buf.cells.resize(cols, GridCell::new('\0', index));
    }
}

impl TermGrid for Terminal {
    fn columns(&self) -> usize {
        self.screen.cols
    }

    fn screen_rows(&self) -> usize {
        self.screen.rows
    }

    fn history_rows(&self) -> usize {
        self.screen.history_rows()
    }

    fn read_row(&self, line: i32, buf: &mut RowBuf) {
        let index = self.index(line).expect("a line of the grid");
        let row = self.screen.row(index).expect("a line of the grid");
        convert(&row, self.screen.cols, buf);
    }

    fn row_stamp(&self, line: i32) -> u64 {
        match usize::try_from(line) {
            Ok(y) => self.screen.buf.rows[y].stamp(&self.screen.stamps),
            // History does not change; only a row that went back to the screen may have.
            Err(_) => HISTORY_STAMP | self.screen.reopened,
        }
    }

    fn revision(&self) -> u64 {
        self.screen.revision
    }

    fn origin(&self) -> i64 {
        self.screen.origin() as i64
    }

    fn epoch(&self) -> u64 {
        self.screen.epoch
    }

    fn switches(&self) -> u64 {
        self.screen.switches
    }

    fn alt_screen(&self) -> bool {
        self.screen.alt
    }

    fn cursor(&self) -> GridCursor {
        let screen = &self.screen;
        let (shape, blinking) = screen.flags.cursor.unwrap_or((CursorShape::Block, true));
        GridCursor {
            line: screen.buf.y,
            col: screen.buf.x.min(screen.cols - 1),
            shape,
            blinking,
            visible: !screen.cursor_hidden,
        }
    }

    fn palette_override(&self, slot: usize) -> Option<RgbColor> {
        debug_assert!(slot < PALETTE_SLOTS);
        self.screen.palette.get(slot).copied().flatten()
    }

    fn open_update(&self) -> Option<u64> {
        self.screen.update
    }

    fn end_update(&mut self) {
        self.screen.end_update();
    }

    fn is_torn(&self) -> bool {
        self.screen.update.is_some() && !self.screen.update_untouched
    }
}
