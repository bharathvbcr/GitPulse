// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The terminal's state: what program output does to the screen and its history.
//!
//! [`Terminal`] takes output bytes and implements
//! [`TermGrid`](waylode_term_core::grid::TermGrid) for drawing. It has no clock, no threads and no
//! I/O; what the host must do comes out of [`Terminal::drain_events`]. Storage and parsing speed
//! come from Tern (see `PROVENANCE.md`), behaviour from xterm.js, which it replaces.

#![forbid(unsafe_code)]

mod anchors;
mod api;
mod cell;
mod charset;
mod colors;
mod dispatch;
mod edit;
mod grapheme;
mod grid;
mod history;
mod input;
mod links;
mod pack;
mod parser;
mod print;
mod prompt;
mod resize;
mod screen;
mod search;
mod selection;
mod serialize;
mod sgr;
mod width;

use waylode_term_core::grid::{PALETTE_SLOTS, RgbColor};

pub use api::*;
use cell::Small;
use parser::Parser;
use screen::Screen;

/// The least xterm has: a wide character must fit.
const MIN_COLS: usize = 2;
const MIN_ROWS: usize = 1;
/// More than any window shows; a size from a broken layout must not take all memory.
const MAX_SIDE: usize = 4096;

/// A terminal without a window.
pub struct Terminal {
    parser: Parser,
    screen: Screen,
}

impl Terminal {
    /// `history` is how many rows are kept above the screen. Sizes are brought within 2 to 4096
    /// columns and 1 to 4096 rows, here and in [`resize`](Self::resize).
    pub fn new(cols: usize, rows: usize, history: usize) -> Self {
        let screen = Screen::new(
            cols.clamp(MIN_COLS, MAX_SIDE),
            rows.clamp(MIN_ROWS, MAX_SIDE),
            history,
        );
        Self {
            parser: Parser::default(),
            screen,
        }
    }

    /// Takes program output. It may be cut anywhere, inside a character or a sequence too.
    pub fn feed(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            self.rest();
            bytes = &bytes[self.feed_to_update(bytes)..];
        }
    }

    /// Takes output up to the sequence that opens a synchronized update, if one does, and returns
    /// the bytes used. The rows are then the finished picture from before the update, and
    /// [`is_torn`](waylode_term_core::grid::TermGrid::is_torn) says so until more is fed.
    ///
    /// It also stops after a sequence once those since [`rest`](Self::rest) asked for much work, a few
    /// milliseconds of it: a few bytes can fill a screen, and other terminals wait. Then
    /// [`is_tired`](Self::is_tired).
    pub fn feed_to_update(&mut self, bytes: &[u8]) -> usize {
        if bytes.is_empty() {
            return 0;
        }
        self.screen.update_untouched = false;
        let used = self.parser.feed(&mut self.screen, bytes);
        self.screen.revision += 1;
        used
    }

    /// Begins a step: the work so far no longer counts.
    pub fn rest(&mut self) {
        self.screen.work = 0;
    }

    /// Whether [`feed_to_update`](Self::feed_to_update) stops for the work done since [`rest`](Self::rest).
    pub fn is_tired(&self) -> bool {
        self.screen.is_tired()
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        self.screen.resize(
            cols.clamp(MIN_COLS, MAX_SIDE),
            rows.clamp(MIN_ROWS, MAX_SIDE),
        );
        self.screen.revision += 1;
    }

    /// Resizes, and says which line has the text now that `line` of the main screen had, both numbered as
    /// [`TermGrid`](waylode_term_core::grid::TermGrid) does. `None` if it is gone, or was not on show.
    /// Also tells how many cells of the text of the line that wraps over it stand in front of what was
    /// read. Given back as `read` with the next resize, a drag does not round to a row at every step.
    pub fn resize_from(
        &mut self,
        cols: usize,
        rows: usize,
        line: i32,
        read: Option<usize>,
    ) -> Option<(i32, usize)> {
        let row = usize::try_from(self.screen.history_rows() as i64 + i64::from(line)).ok();
        let Some(row) = row.filter(|row| !self.screen.alt && *row < self.screen.total_rows())
        else {
            self.resize(cols, rows);
            return None;
        };
        let (start, before) = self.screen.place_of(row);
        let cells = read
            .filter(|cells| self.screen.row_at(start, *cells) == row)
            .unwrap_or(before);
        let anchor = self.screen.anchors.hold(self.screen.evicted + start as u64);
        self.resize(cols, rows);
        let screen = &mut self.screen;
        let start = screen.anchors.row(anchor);
        screen.anchors.drop(anchor);
        let start = start?.checked_sub(screen.evicted)? as usize;
        let row = screen.row_at(start, cells);
        let line = i32::try_from(row as i64 - screen.history_rows() as i64).ok()?;
        Some((line, cells))
    }

    /// Changes how many rows history keeps; the oldest go at once.
    pub fn set_history(&mut self, rows: usize) {
        let dropped = self.screen.history.set_limit(rows);
        self.screen.dropped(dropped);
        self.screen.revision += 1;
    }

    /// Keeps the cursor's row, as the first, and drops everything else.
    pub fn clear(&mut self) {
        self.screen.clear();
        self.screen.revision += 1;
    }

    /// RIS: back to the state of a new terminal, except for the size, the history limit and colours.
    pub fn reset(&mut self) {
        self.parser = Parser::default();
        self.screen.reset();
    }

    /// The colours the theme gives each slot, for programs that ask. Until this is called colour
    /// queries stay unanswered.
    pub fn set_base_colors(&mut self, colors: &[RgbColor; PALETTE_SLOTS]) {
        self.screen.set_base_colors(colors);
    }

    /// Hands over what happened since the last call.
    pub fn drain_events(&mut self, each: impl FnMut(Event<'_>)) {
        self.screen.drain_events(each);
    }

    /// Rows history dropped since the start: an absolute row less this is its index from the oldest.
    pub fn evicted(&self) -> u64 {
        self.screen.evicted
    }

    /// Changes when a row index may name another row than before.
    pub fn numbering(&self) -> u32 {
        self.screen.numbering
    }

    pub fn modes(&self) -> Modes {
        let flags = &self.screen.flags;
        Modes {
            bracketed_paste: flags.bracketed_paste,
            app_cursor: flags.app_cursor,
            app_keypad: flags.app_keypad,
            focus_reports: flags.focus_reports,
            // xterm.js has no mode 1007; its host turns the wheel into arrow keys on the
            // alternate screen by itself.
            alternate_scroll: self.screen.alt,
            mouse: self.screen.mouse,
            kitty_keyboard: self.screen.kitty_flags(),
            modify_other_keys: flags.modify_other_keys,
        }
    }

    pub fn cursor_blinks(&self) -> bool {
        self.screen.flags.cursor.is_none_or(|(_, blinks)| blinks)
    }

    /// Memory history holds, about.
    pub fn history_bytes(&self) -> usize {
        self.screen.history.heap_bytes()
    }

    /// Memory the rows on screen hold, about.
    pub fn screen_bytes(&self) -> usize {
        let rows = self.screen.buf.rows.iter().chain(&self.screen.other.rows);
        rows.map(|line| line.heap_bytes()).sum()
    }

    /// Puts an anchor on a row of the normal buffer, given by its absolute number. It follows the row
    /// until that is dropped, erased or deleted; [`Event::Anchor`] tells.
    pub fn anchor_at(&mut self, row: u64) -> u32 {
        self.screen.anchors.add(row)
    }

    pub fn anchor_row(&self, id: u32) -> Option<u64> {
        self.screen
            .anchors
            .row(id)
            .filter(|row| *row >= self.screen.evicted)
    }

    pub fn drop_anchor(&mut self, id: u32) {
        self.screen.anchors.drop(id);
    }

    /// The index of a line of the grid.
    fn index(&self, line: i32) -> Option<usize> {
        let index = self
            .screen
            .history_rows()
            .checked_add_signed(line as isize)?;
        (index < self.screen.total_rows()).then_some(index)
    }

    /// Reads row `index`, from the normal buffer if `normal` is set and else from the one on screen.
    /// Appends its text without trailing blanks to `text`, and the cells each character takes to
    /// `cells` unless that is one for all. Tells whether the row continues the one above it.
    pub fn row_text(
        &self,
        index: usize,
        normal: bool,
        text: &mut String,
        cells: &mut Vec<u8>,
    ) -> Option<bool> {
        let row = self.screen.row_of(index, self.screen.alt && !normal)?;
        let from = cells.len();
        for (_, cell) in row.characters(0, row.trimmed().min(self.screen.cols)) {
            text.push(cell.text());
            // A mark that stands alone has a cell too.
            cells.push(cell.width().max(1));
            for mark in row.marks(cell).chars() {
                text.push(mark);
                cells.push(0);
            }
        }
        if cells[from..].iter().all(|cells| *cells == 1) {
            cells.truncate(from);
        }
        Some(row.wrapped)
    }

    /// Output that brings the screen, its history, the cursor and the modes back when it is fed to a
    /// new terminal of the same size and history limit.
    pub fn serialize(&self) -> Vec<u8> {
        self.screen.serialize()
    }

    /// Writes what the key sends the program; false when it sends nothing. `key` and `code` are a
    /// `KeyboardEvent`'s. `meta_is_alt` says that Alt prefixes ESC rather than picking a character.
    pub fn key(
        &self,
        key: &str,
        code: &str,
        mods: Mods,
        meta_is_alt: bool,
        out: &mut Vec<u8>,
    ) -> bool {
        self.key_event(KeyEvent::press(key, code, mods), meta_is_alt, out)
    }

    /// Writes what a structured key event (press, repeat, or release, with optional shifted/base
    /// codepoints and associated text) sends the program; false when it sends nothing.
    pub fn key_event(&self, event: KeyEvent<'_>, meta_is_alt: bool, out: &mut Vec<u8>) -> bool {
        self.screen.key_event(event, meta_is_alt, out)
    }

    /// Writes a mouse event for the program; false when it did not ask for this one.
    pub fn mouse(&self, event: MouseEvent, out: &mut Vec<u8>) -> bool {
        self.screen.mouse(event, out)
    }

    pub fn paste(&self, text: &str, out: &mut Vec<u8>) {
        self.screen.paste(text, out);
    }

    /// Writes a focus report if the program wants them. Call it on every change, wanted or not: a
    /// program that asks later is told the state at once.
    pub fn focus(&self, focused: bool, out: &mut Vec<u8>) {
        self.screen.focus(focused, out);
    }

    /// Starts a selection at a cell. A `Cell` or `Block` selection covers nothing before it is
    /// extended.
    pub fn select_begin(&mut self, line: i32, col: usize, right_half: bool, unit: Unit) {
        let Some(index) = self.index(line) else {
            return;
        };
        self.screen.select_begin(index, col, right_half, unit);
        self.screen.revision += 1;
    }

    pub fn select_extend(&mut self, line: i32, col: usize, right_half: bool) {
        let Some(index) = self.index(line) else {
            return;
        };
        self.screen.select_extend(index, col, right_half);
        self.screen.revision += 1;
    }

    /// Selects whole rows by index, both ends included.
    pub fn select_rows(&mut self, from: usize, to: usize) {
        self.screen.select_rows(from, to);
        self.screen.revision += 1;
    }

    pub fn select_all(&mut self) {
        self.select_rows(0, usize::MAX);
    }

    pub fn select_none(&mut self) {
        self.screen.selection = None;
        self.screen.revision += 1;
    }

    pub fn has_selection(&self) -> bool {
        self.screen.selected().is_some()
    }

    pub fn selection_text(&self) -> String {
        self.screen.selection_text()
    }

    pub fn selection_range(&self) -> Option<CellRange> {
        self.screen.selection_range()
    }

    /// The columns selected in a line, the end excluded.
    pub fn selected_cols(&self, line: i32) -> Option<(usize, usize)> {
        self.screen.selected_cols(self.index(line)?)
    }

    /// Searches history and the screen, and goes to the next match after the active one.
    pub fn find(
        &mut self,
        query: &str,
        case_sensitive: bool,
        backwards: bool,
        incremental: bool,
        regex: bool,
        whole_word: bool,
    ) -> Found {
        self.screen.revision += 1;
        self.screen.find(
            query,
            case_sensitive,
            backwards,
            incremental,
            regex,
            whole_word,
        )
    }

    /// Calls `each` with start, end and whether it is the active one, for every match in a line.
    pub fn matches_on(&self, line: i32, each: impl FnMut(usize, usize, bool)) {
        if let Some(index) = self.index(line) {
            self.screen.matches_on(index, each);
        }
    }

    /// Calls `each` with start, end, number and URI of every hyperlink in row `index`. One number is
    /// one URI, wherever it stands.
    pub fn link_spans(&self, index: usize, mut each: impl FnMut(usize, usize, u32, &str)) {
        let Some(row) = self.screen.row(index) else {
            return;
        };
        let mut from = 0;
        let link = |cell: &Small| row.pen(cell.pen()).1;
        for cells in row.stored().chunk_by(|a, b| link(a) == link(b)) {
            let to = (from + cells.len()).min(self.screen.cols);
            let id = link(&cells[0]);
            if let Some(uri) = self.screen.links.uri(id).filter(|_| from < to) {
                each(from, to, id, uri);
            }
            from += cells.len();
        }
    }
}
