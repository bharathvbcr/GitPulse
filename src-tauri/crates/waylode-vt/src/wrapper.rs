// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The `Handler` wrapper. Every method of `vte::ansi::Handler` is forwarded to
//! the engine (the trait gives each a no-op default, so a method missed here
//! would silently drop behaviour; `tests/forwarding_contract.rs` pins the list
//! against the vte source Cargo.lock resolves). Three methods carry a
//! correction behind a [`Switches`] flag.

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, GridCell};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Term, TermMode};
use alacritty_terminal::vte::ansi::cursor_icon::CursorIcon;
use alacritty_terminal::vte::ansi::{
    Attr, CharsetIndex, ClearMode, CursorShape, CursorStyle, Handler, Hyperlink, KeyboardModes,
    KeyboardModesApplyBehavior, LineClearMode, Mode, ModifyOtherKeys, NamedPrivateMode,
    PrivateMode, Rgb, ScpCharPath, ScpUpdateMode, StandardCharset, TabulationClearMode,
};

use crate::core::Switches;
use crate::grapheme::{classify_join, JoinAction, MODE_GRAPHEME_CLUSTERING};

/// Wrapper-owned engine state kept alongside `Term`:
/// - `region_start` / `region_end`: scrolling region bounds (mirrors DECSTBM, reset and resize);
/// - `total_scrolled_lines`: monotonic count of rows pushed into primary scrollback;
/// - `history_reset_epoch`: incremented whenever scrollback is cleared or reflowed (`ED 3`, `RIS`, resize);
/// - `mode_2027`: live DEC Private Mode 2027 (grapheme clustering) toggle;
/// - `last_cell`: coordinates of the most recently written base cell for cluster continuation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Shadow {
    region_start: usize,
    region_end: usize,
    total_scrolled_lines: u64,
    history_reset_epoch: u64,
    mode_2027: bool,
    last_cell: Option<(Line, Column)>,
}

impl Shadow {
    #[cfg(test)]
    pub(crate) fn new(screen_lines: usize) -> Self {
        Self::with_mode_2027(screen_lines, true)
    }

    pub(crate) fn with_mode_2027(screen_lines: usize, mode_2027: bool) -> Self {
        Self {
            region_start: 0,
            region_end: screen_lines,
            total_scrolled_lines: 0,
            history_reset_epoch: 0,
            mode_2027,
            last_cell: None,
        }
    }

    pub(crate) fn mode_2027(&self) -> bool {
        self.mode_2027
    }

    pub(crate) fn total_scrolled_lines(&self) -> u64 {
        self.total_scrolled_lines
    }

    pub(crate) fn history_reset_epoch(&self) -> u64 {
        self.history_reset_epoch
    }

    pub(crate) fn record_scroll(&mut self, lines: usize) {
        self.total_scrolled_lines = self.total_scrolled_lines.saturating_add(lines as u64);
    }

    pub(crate) fn bump_history_reset_epoch(&mut self) {
        self.history_reset_epoch = self.history_reset_epoch.saturating_add(1);
    }

    /// Region back to the whole screen (reset, DECCOLM, or a resize that changed the size).
    pub(crate) fn reset(&mut self, screen_lines: usize) {
        self.region_start = 0;
        self.region_end = screen_lines;
        self.last_cell = None;
    }

    fn reset_all(&mut self, screen_lines: usize, default_mode_2027: bool) {
        self.region_start = 0;
        self.region_end = screen_lines;
        self.mode_2027 = default_mode_2027;
        self.last_cell = None;
        self.bump_history_reset_epoch();
    }

    fn set_region(&mut self, top: usize, bottom: Option<usize>, screen_lines: usize) {
        let bottom = bottom.unwrap_or(screen_lines);
        if top < bottom {
            self.region_start = top.saturating_sub(1).min(screen_lines);
            self.region_end = bottom.min(screen_lines);
        }
        self.last_cell = None;
    }
}

/// Borrows the engine for one parse call and forwards the parser's actions to it.
pub(crate) struct Guard<'a, L: EventListener> {
    term: &'a mut Term<L>,
    switches: Switches,
    shadow: &'a mut Shadow,
    listener: &'a L,
}

impl<'a, L: EventListener> Guard<'a, L> {
    pub(crate) fn new(
        term: &'a mut Term<L>,
        switches: Switches,
        shadow: &'a mut Shadow,
        listener: &'a L,
    ) -> Self {
        Self {
            term,
            switches,
            shadow,
            listener,
        }
    }
}

/// State captured before `input`, for deciding whether it wrapped and which
/// continuation flags need putting back.
struct Before {
    line: Line,
    column: Column,
    needs_wrap: bool,
    history: usize,
    /// WRAPLINE on the last cell of the cursor row.
    own_flag: bool,
    /// WRAPLINE on the last cell of the row below, the row a wrap lands on
    /// when it does not scroll.
    below_flag: bool,
}

impl<L: EventListener> Guard<'_, L> {
    fn last_cell_flag(&self, line: Line) -> bool {
        let last = Column(self.term.columns() - 1);
        self.term.grid()[line][last].flags.contains(Flags::WRAPLINE)
    }

    /// ED 1 with the cursor on row 1: the engine only clears the rows above the cursor when
    /// `cursor.line > 1` (term/mod.rs:1761), so row 0 survives. Clear it here, then let the
    /// engine do the rest (row 1 up to the cursor column).
    fn clear_row_zero_for_ed1(&mut self, mode: &ClearMode) {
        if self.switches.ed1_first_row
            && matches!(mode, ClearMode::Above)
            && self.term.grid().cursor.point.line == Line(1)
        {
            self.term.grid_mut().reset_region(..Line(1));
        }
    }

    /// A vertical move ends the pending wrap: xterm resets it in its cursor-movement
    /// functions and xterm.js clamps the cursor column (a pending wrap is x == cols there).
    fn end_pending_wrap(&mut self) {
        if self.switches.end_pending_wrap {
            self.term.grid_mut().cursor.input_needs_wrap = false;
        }
    }

    fn follow_column_mode(&mut self, mode: PrivateMode) {
        if mode == PrivateMode::Named(NamedPrivateMode::ColumnMode) {
            self.shadow.reset(self.term.screen_lines());
        }
    }

    fn set_last_cell_flag(&mut self, line: Line) {
        let last = Column(self.term.columns() - 1);
        self.term.grid_mut()[line][last]
            .flags
            .insert(Flags::WRAPLINE);
    }

    /// Returns the coordinates of the immediately preceding base cell if the cursor
    /// is still positioned right after it (no intervening cursor jump or clear).
    fn adjacent_last_cell(&self) -> Option<(Line, Column)> {
        let (line, col) = self.shadow.last_cell?;
        let cols = self.term.columns();
        if line.0 < 0 || (line.0 as usize) >= self.term.screen_lines() || col.0 >= cols {
            return None;
        }
        let cursor = &self.term.grid().cursor;
        if cursor.point.line != line {
            return None;
        }
        let cell = &self.term.grid()[line][col];
        let cell_width = if cell.flags.contains(Flags::WIDE_CHAR) {
            2
        } else {
            1
        };
        let end_col = col.0 + cell_width;
        let adjacent = if end_col < cols {
            !cursor.input_needs_wrap && cursor.point.column == Column(end_col)
        } else {
            cursor.point.column == Column(cols - 1) && cursor.input_needs_wrap
        };
        adjacent.then_some((line, col))
    }

    /// Records the base cell that `Handler::input` just wrote so subsequent
    /// grapheme-cluster continuations (ZWJ, VS16, RI, skin tone) can attach to it.
    fn record_last_written_cell(&mut self) {
        let cols = self.term.columns();
        let cursor = &self.term.grid().cursor;
        let line = cursor.point.line;
        let col = if cursor.input_needs_wrap {
            Column(cols.saturating_sub(1))
        } else if cursor.point.column.0 > 0 {
            Column(cursor.point.column.0 - 1)
        } else {
            self.shadow.last_cell = None;
            return;
        };
        let base_col = if self.term.grid()[line][col]
            .flags
            .contains(Flags::WIDE_CHAR_SPACER)
            && col.0 > 0
        {
            Column(col.0 - 1)
        } else {
            col
        };
        self.shadow.last_cell = Some((line, base_col));
    }

    /// Attempts to join `c` into the immediately preceding cell under Mode 2027.
    /// Returns `true` if `c` was consumed into the preceding cell.
    fn try_join_grapheme_cluster(&mut self, c: char) -> bool {
        let Some((line, col)) = self.adjacent_last_cell() else {
            return false;
        };
        let (prev_base, prev_zw, already_wide) = {
            let cell = &self.term.grid()[line][col];
            (
                cell.c,
                cell.zerowidth().map(|zw| zw.to_vec()).unwrap_or_default(),
                cell.flags.contains(Flags::WIDE_CHAR),
            )
        };
        let action = classify_join(prev_base, &prev_zw, c);
        match action {
            JoinAction::Break => false,
            JoinAction::AttachKeepWidth => {
                self.term.grid_mut()[line][col].push_zerowidth(c);
                true
            }
            JoinAction::AttachAndWidenTo2 => {
                let cols = self.term.columns();
                self.term.grid_mut()[line][col].push_zerowidth(c);
                if !already_wide && col.0 + 1 < cols {
                    let spacer_col = Column(col.0 + 1);
                    let keep_wrap = self.switches.keep_wrap_flag
                        && spacer_col.0 + 1 == cols
                        && self.last_cell_flag(line);
                    let bg = self.term.grid()[line][col].bg;
                    let fg = self.term.grid()[line][col].fg;
                    {
                        let row = &mut self.term.grid_mut()[line];
                        if row[spacer_col].flags.contains(Flags::WIDE_CHAR)
                            && spacer_col.0 + 1 < cols
                        {
                            let orphan = &mut row[Column(spacer_col.0 + 1)];
                            if orphan.flags.contains(Flags::WIDE_CHAR_SPACER) {
                                orphan.flags.remove(Flags::WIDE_CHAR_SPACER);
                                orphan.c = ' ';
                            }
                        }
                        row[col].flags.insert(Flags::WIDE_CHAR);
                        let spacer = &mut row[spacer_col];
                        spacer.reset(&alacritty_terminal::term::cell::Cell::default());
                        spacer.c = ' ';
                        spacer.fg = fg;
                        spacer.bg = bg;
                        spacer.flags.insert(Flags::WIDE_CHAR_SPACER);
                        if keep_wrap {
                            spacer.flags.insert(Flags::WRAPLINE);
                        }
                    }
                    let cursor = &mut self.term.grid_mut().cursor;
                    if col.0 + 2 < cols {
                        cursor.point.column = Column(col.0 + 2);
                        cursor.input_needs_wrap = false;
                    } else {
                        cursor.point.column = Column(cols - 1);
                        cursor.input_needs_wrap = true;
                    }
                }
                true
            }
        }
    }

    fn record_primary_scroll(&mut self, lines: usize) {
        if lines > 0 && !self.term.mode().contains(TermMode::ALT_SCREEN) {
            self.shadow.record_scroll(lines);
        }
    }

    /// Number of rows `Grid::clear_viewport` will push into primary scrollback
    /// when `ED 2` is not intercepted in-place.
    fn clear_viewport_scroll_count(&self) -> usize {
        let rows = self.term.screen_lines();
        let cols = self.term.columns();
        let grid = self.term.grid();
        for row in (0..rows).rev() {
            let line = &grid[Line(row as i32)];
            if (0..cols).any(|c| !line[Column(c)].is_empty()) {
                return row + 1;
            }
        }
        0
    }

    /// Whether `input(c)` moved the cursor to the next row, judged from public
    /// cursor and grid state only (the glyph width is not available here).
    ///
    /// A wrap always lands in column 0 and writes there. Seen from outside that
    /// is a different line, more history, a smaller column or a cleared
    /// pending-wrap flag. The one signature it shares with a plain write is a
    /// wide glyph on a grid of 3 or fewer columns, where the column and the
    /// pending-wrap flag come out the same; there the wide glyph itself in
    /// column 0 tells them apart (a narrow input cannot leave a wide cell).
    /// Without a wrap to tell apart, a pre-existing identical glyph in column
    /// 0 would otherwise pass for one, hence the last-column condition.
    fn input_wrapped(&self, before: &Before, c: char) -> bool {
        if !self.term.mode().contains(TermMode::LINE_WRAP) {
            return false;
        }
        let cursor = &self.term.grid().cursor;
        if cursor.point.line != before.line
            || self.term.history_size() > before.history
            || cursor.point.column < before.column
            || (before.needs_wrap && !cursor.input_needs_wrap)
        {
            return true;
        }
        // A wrap starts from the last column; only there can a plain write look like one.
        before.column.0 + 1 == self.term.columns() && self.term.columns() <= 3 && {
            let first = &self.term.grid()[cursor.point.line][Column(0)];
            first.c == c && first.flags.contains(Flags::WIDE_CHAR)
        }
    }
}

macro_rules! forward {
    ($(fn $name:ident(&mut self $(, $arg:ident: $ty:ty)*);)*) => {
        $(
        fn $name(&mut self $(, $arg: $ty)*) {
                Handler::$name(&mut *self.term $(, $arg)*)
            }
        )*
    };
}

impl<L: EventListener> Handler for Guard<'_, L> {
    /// Writing into a soft-wrapped row's last cell (a cursor-addressed
    /// overwrite, a wide glyph's spacer, or an INSERT-mode shift) replaces the
    /// cell's flags and drops WRAPLINE. Put it back, on whichever row it was
    /// lost from:
    ///
    /// * no wrap: the cursor row;
    /// * the wrap moved down a row: the row below, whose flag an INSERT-mode
    ///   shift can rotate away after the move;
    /// * the wrap had nowhere to go (cursor on the last screen row, below the
    ///   scrolling region): the same row, if it was flagged before;
    /// * the wrap scrolled: nothing, the row the write lands on is fresh.
    fn input(&mut self, c: char) {
        if self.switches.grapheme_clustering
            && self.shadow.mode_2027
            && self.try_join_grapheme_cluster(c)
        {
            return;
        }
        let screen_lines = self.term.screen_lines();
        let cursor = &self.term.grid().cursor;
        let (line, column, needs_wrap) = (
            cursor.point.line,
            cursor.point.column,
            cursor.input_needs_wrap,
        );
        let can_scroll_primary = !self.term.mode().contains(TermMode::ALT_SCREEN)
            && self.shadow.region_start == 0
            && (line.0 as usize) + 1 == self.shadow.region_end
            && self.term.mode().contains(TermMode::LINE_WRAP);

        if !self.switches.keep_wrap_flag {
            let before = can_scroll_primary.then(|| Before {
                line,
                column,
                needs_wrap,
                history: self.term.history_size(),
                own_flag: false,
                below_flag: false,
            });
            Handler::input(&mut *self.term, c);
            if let Some(before) = before {
                if self.input_wrapped(&before, c) {
                    self.shadow.record_scroll(1);
                }
            }
            if self.switches.grapheme_clustering {
                self.record_last_written_cell();
            }
            return;
        }
        let below = Line(line.0 + 1);
        let before = Before {
            line,
            column,
            needs_wrap,
            history: self.term.history_size(),
            own_flag: self.last_cell_flag(line),
            below_flag: (below.0 as usize) < screen_lines && self.last_cell_flag(below),
        };
        if !before.own_flag && !before.below_flag && !can_scroll_primary {
            Handler::input(&mut *self.term, c);
            if self.switches.grapheme_clustering {
                self.record_last_written_cell();
            }
            return;
        }
        Handler::input(&mut *self.term, c);
        if self.switches.grapheme_clustering {
            self.record_last_written_cell();
        }
        if !self.input_wrapped(&before, c) {
            if before.own_flag {
                self.set_last_cell_flag(line);
            }
            return;
        }
        if can_scroll_primary {
            self.shadow.record_scroll(1);
        }
        let now = self.term.grid().cursor.point.line;
        if now == below {
            if before.below_flag {
                self.set_last_cell_flag(below);
            }
        } else if now == line && below.0 as usize != self.shadow.region_end && before.own_flag {
            // Nowhere to move to: the write lands on the row that was flagged.
            self.set_last_cell_flag(line);
        }
    }

    /// ED 2 on the primary screen: clear in place through the same public
    /// path the engine uses on the alternate screen, instead of pushing the
    /// screen into scrollback.
    fn clear_screen(&mut self, mode: ClearMode) {
        self.shadow.last_cell = None;
        if matches!(mode, ClearMode::Saved) {
            self.shadow.bump_history_reset_epoch();
        }
        if self.switches.ed2_in_place
            && matches!(mode, ClearMode::All)
            && !self.term.mode().contains(TermMode::ALT_SCREEN)
        {
            self.term.grid_mut().reset_region(..);
            return;
        }
        if matches!(mode, ClearMode::All) && !self.term.mode().contains(TermMode::ALT_SCREEN) {
            let scrolled = self.clear_viewport_scroll_count();
            self.record_primary_scroll(scrolled);
        }
        self.clear_row_zero_for_ed1(&mode);
        Handler::clear_screen(&mut *self.term, mode)
    }

    fn set_scrolling_region(&mut self, top: usize, bottom: Option<usize>) {
        self.shadow
            .set_region(top, bottom, self.term.screen_lines());
        Handler::set_scrolling_region(&mut *self.term, top, bottom)
    }

    /// DECCOLM clears the region inside the engine, with no DECSTBM in the stream.
    /// DEC Private Mode 2027 toggles Unicode grapheme clustering when enabled.
    fn set_private_mode(&mut self, mode: PrivateMode) {
        if self.switches.grapheme_clustering
            && mode == PrivateMode::Unknown(MODE_GRAPHEME_CLUSTERING)
        {
            self.shadow.mode_2027 = true;
            return;
        }
        Handler::set_private_mode(&mut *self.term, mode);
        self.follow_column_mode(mode);
    }

    fn unset_private_mode(&mut self, mode: PrivateMode) {
        if self.switches.grapheme_clustering
            && mode == PrivateMode::Unknown(MODE_GRAPHEME_CLUSTERING)
        {
            self.shadow.mode_2027 = false;
            return;
        }
        Handler::unset_private_mode(&mut *self.term, mode);
        self.follow_column_mode(mode);
    }

    fn report_private_mode(&mut self, mode: PrivateMode) {
        if self.switches.grapheme_clustering
            && mode == PrivateMode::Unknown(MODE_GRAPHEME_CLUSTERING)
        {
            let state = if self.shadow.mode_2027 { 1 } else { 2 };
            self.listener.send_event(Event::PtyWrite(format!(
                "\x1b[?{MODE_GRAPHEME_CLUSTERING};{state}$y"
            )));
            return;
        }
        Handler::report_private_mode(&mut *self.term, mode);
    }

    fn reset_state(&mut self) {
        self.shadow
            .reset_all(self.term.screen_lines(), self.switches.grapheme_clustering);
        Handler::reset_state(&mut *self.term)
    }

    /// LF, VT, FF, IND and NEL reach the engine here. The engine keeps a pending wrap across
    /// them, so text after a bare LF at the last column would wrap onto a blank continued row.
    /// Its own wrap (`wrapline`, `Term::newline`) calls the engine's linefeed directly and
    /// does not pass through here, which is right: that wrap ends the pending state itself.
    fn linefeed(&mut self) {
        let scrolls_primary = !self.term.mode().contains(TermMode::ALT_SCREEN)
            && self.shadow.region_start == 0
            && (self.term.grid().cursor.point.line.0 as usize) + 1 == self.shadow.region_end;
        Handler::linefeed(&mut *self.term);
        if scrolls_primary {
            self.shadow.record_scroll(1);
        }
        self.end_pending_wrap();
    }

    /// Defensive: vte 0.15.0 never calls `newline` (only the trait default, ansi.rs:565, does),
    /// but a forwarded call would otherwise skip the intercept.
    fn newline(&mut self) {
        let scrolls_primary = !self.term.mode().contains(TermMode::ALT_SCREEN)
            && self.shadow.region_start == 0
            && (self.term.grid().cursor.point.line.0 as usize) + 1 == self.shadow.region_end;
        Handler::newline(&mut *self.term);
        if scrolls_primary {
            self.shadow.record_scroll(1);
        }
        self.end_pending_wrap();
    }

    /// SU (CSI Ps S): counts rows pushed into primary scrollback when the active
    /// scrolling region starts at row 0, then delegates directly to the engine.
    fn scroll_up(&mut self, count: usize) {
        if self.shadow.region_start == 0 {
            let max_lines = self
                .shadow
                .region_end
                .saturating_sub(self.shadow.region_start);
            self.record_primary_scroll(count.min(max_lines));
        }
        Handler::scroll_up(&mut *self.term, count)
    }

    /// RI: xterm.js clamps the cursor column on entry (`reverseIndex`, InputHandler.ts:3404-3417),
    /// which ends a pending wrap, as the engine's does not.
    fn reverse_index(&mut self) {
        Handler::reverse_index(&mut *self.term);
        self.end_pending_wrap();
    }

    /// IL, DL, ICH, DCH and ECH: xterm.js clamps the cursor column first (`_restrictCursor`,
    /// InputHandler.ts insertLines 1348, deleteLines 1381, insertChars 1418, deleteChars 1444,
    /// eraseChars 1616), which ends a pending wrap. The engine ends it only in `wrapline`,
    /// `goto`, CUF, CUB, BS and CR, so an edit at a pending wrap would act on a stale state.
    fn insert_blank(&mut self, count: usize) {
        self.end_pending_wrap();
        Handler::insert_blank(&mut *self.term, count)
    }

    fn insert_blank_lines(&mut self, count: usize) {
        self.end_pending_wrap();
        Handler::insert_blank_lines(&mut *self.term, count)
    }

    fn delete_lines(&mut self, count: usize) {
        self.end_pending_wrap();
        if self.shadow.region_start == 0 && self.term.grid().cursor.point.line == Line(0) {
            let max_lines = self
                .shadow
                .region_end
                .saturating_sub(self.shadow.region_start);
            self.record_primary_scroll(count.min(max_lines));
        }
        Handler::delete_lines(&mut *self.term, count)
    }

    fn erase_chars(&mut self, count: usize) {
        self.end_pending_wrap();
        Handler::erase_chars(&mut *self.term, count)
    }

    /// DCH also needs its count bounded by the columns left of the cursor: the engine bounds it
    /// by the row width (term/mod.rs:1544) and then clears that many cells at the row's end
    /// (:1559-1563), so a count past the margin erases cells to the left of the cursor.
    fn delete_chars(&mut self, count: usize) {
        self.end_pending_wrap();
        let count = if self.switches.dch_clamp_count {
            let left = self.term.columns() - self.term.grid().cursor.point.column.0;
            count.min(left)
        } else {
            count
        };
        Handler::delete_chars(&mut *self.term, count)
    }

    /// SGR 21 is double underline in ECMA-48 and xterm; the engine cancels bold.
    fn terminal_attribute(&mut self, attr: Attr) {
        let attr = match attr {
            Attr::CancelBold if self.switches.sgr21_double_underline => Attr::DoubleUnderline,
            other => other,
        };
        Handler::terminal_attribute(&mut *self.term, attr)
    }

    forward! {
        fn set_title(&mut self, arg0: Option<String>);
        fn set_cursor_style(&mut self, arg0: Option<CursorStyle>);
        fn set_cursor_shape(&mut self, shape: CursorShape);
        fn goto(&mut self, line: i32, col: usize);
        fn goto_line(&mut self, line: i32);
        fn goto_col(&mut self, col: usize);
        fn move_up(&mut self, arg0: usize);
        fn move_down(&mut self, arg0: usize);
        fn identify_terminal(&mut self, intermediate: Option<char>);
        fn device_status(&mut self, arg0: usize);
        fn move_forward(&mut self, col: usize);
        fn move_backward(&mut self, col: usize);
        fn move_down_and_cr(&mut self, row: usize);
        fn move_up_and_cr(&mut self, row: usize);
        fn put_tab(&mut self, count: u16);
        fn backspace(&mut self);
        fn carriage_return(&mut self);
        fn bell(&mut self);
        fn substitute(&mut self);
        fn set_horizontal_tabstop(&mut self);
        fn scroll_down(&mut self, arg0: usize);
        fn move_backward_tabs(&mut self, count: u16);
        fn move_forward_tabs(&mut self, count: u16);
        fn save_cursor_position(&mut self);
        fn restore_cursor_position(&mut self);
        fn clear_line(&mut self, mode: LineClearMode);
        fn clear_tabs(&mut self, mode: TabulationClearMode);
        fn set_tabs(&mut self, interval: u16);
        fn set_mode(&mut self, mode: Mode);
        fn unset_mode(&mut self, mode: Mode);
        fn report_mode(&mut self, mode: Mode);
        fn set_keypad_application_mode(&mut self);
        fn unset_keypad_application_mode(&mut self);
        fn set_active_charset(&mut self, arg0: CharsetIndex);
        fn configure_charset(&mut self, arg0: CharsetIndex, arg1: StandardCharset);
        fn set_color(&mut self, arg0: usize, arg1: Rgb);
        fn dynamic_color_sequence(&mut self, arg0: String, arg1: usize, arg2: &str);
        fn reset_color(&mut self, arg0: usize);
        fn clipboard_store(&mut self, arg0: u8, arg1: &[u8]);
        fn clipboard_load(&mut self, arg0: u8, arg1: &str);
        fn decaln(&mut self);
        fn push_title(&mut self);
        fn pop_title(&mut self);
        fn text_area_size_pixels(&mut self);
        fn text_area_size_chars(&mut self);
        fn set_hyperlink(&mut self, arg0: Option<Hyperlink>);
        fn set_mouse_cursor_icon(&mut self, arg0: CursorIcon);
        fn report_keyboard_mode(&mut self);
        fn push_keyboard_mode(&mut self, mode: KeyboardModes);
        fn pop_keyboard_modes(&mut self, to_pop: u16);
        fn set_keyboard_mode(&mut self, mode: KeyboardModes, behavior: KeyboardModesApplyBehavior);
        fn set_modify_other_keys(&mut self, mode: ModifyOtherKeys);
        fn report_modify_other_keys(&mut self);
        fn set_scp(&mut self, char_path: ScpCharPath, update_mode: ScpUpdateMode);
    }
}

#[cfg(test)]
mod tests {
    //! Property check of the wrap-flag fix against an oracle that does not use
    //! the code under test's detection: after every input call a row's flag must
    //! be what it was before OR what the raw engine newly set, once both are
    //! carried through the scroll the call caused. The oracle knows the seven
    //! glyph widths and tracks the scrolling region itself (production code has
    //! neither). Random walks on 2 to 5 columns and 2 to 4 rows, with scrollback
    //! of 0, 3 (reaches its cap) and 10 000, scrolling regions, cursor addressing
    //! (including below the region), INSERT mode and autowrap on and off.

    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::term::cell::Cell;
    use alacritty_terminal::term::Config;
    use alacritty_terminal::vte::ansi::{NamedMode, NamedPrivateMode};

    use super::*;

    struct Dim(usize, usize);

    impl Dimensions for Dim {
        fn total_lines(&self) -> usize {
            self.0
        }

        fn screen_lines(&self) -> usize {
            self.0
        }

        fn columns(&self) -> usize {
            self.1
        }
    }

    /// Flag of every row, oldest history row first.
    fn flags(term: &Term<VoidListener>) -> Vec<bool> {
        let top = -(term.history_size() as i32);
        (top..term.screen_lines() as i32)
            .map(|l| {
                term.grid()[Line(l)][Column(term.columns() - 1)]
                    .flags
                    .contains(Flags::WRAPLINE)
            })
            .collect()
    }

    fn masked_cells(term: &Term<VoidListener>) -> Vec<Cell> {
        let top = -(term.history_size() as i32);
        let mut out = Vec::new();
        for l in top..term.screen_lines() as i32 {
            for c in 0..term.columns() {
                let mut cell = term.grid()[Line(l)][Column(c)].clone();
                cell.flags.remove(Flags::WRAPLINE);
                out.push(cell);
            }
        }
        out
    }

    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }
    }

    const GLYPHS: [(char, usize); 7] = [
        ('a', 1),
        ('b', 1),
        ('\u{4e16}', 2),
        ('\u{754c}', 2),
        ('\u{301}', 0),
        ('e', 1),
        ('\u{3042}', 2),
    ];

    /// The switch set the reference arm runs: the shipping configuration with only the
    /// continuation-flag correction off, so the two arms differ by that one switch.
    fn reference_switches() -> Switches {
        Switches {
            keep_wrap_flag: false,
            ..Switches::default()
        }
    }

    /// Both arms plus the oracle's own view of the region and the history cap. The arms are
    /// the same wrapper in the same shipping configuration; only `keep_wrap_flag` differs.
    struct Pair {
        raw: Term<VoidListener>,
        fixed: Term<VoidListener>,
        raw_shadow: Shadow,
        shadow: Shadow,
        rows: usize,
        cols: usize,
        cap: usize,
        region: (usize, usize),
        insert: bool,
        autowrap: bool,
        alt: bool,
    }

    impl Pair {
        fn new(rows: usize, cols: usize, cap: usize) -> Self {
            let cfg = || Config {
                scrolling_history: cap,
                ..Config::default()
            };
            Self {
                raw: Term::new(cfg(), &Dim(rows, cols), VoidListener),
                fixed: Term::new(cfg(), &Dim(rows, cols), VoidListener),
                raw_shadow: Shadow::new(rows),
                shadow: Shadow::new(rows),
                rows,
                cols,
                cap,
                region: (0, rows),
                insert: false,
                autowrap: true,
                alt: false,
            }
        }

        /// The alternate screen keeps no history whatever the primary's cap is.
        fn history_cap(&self) -> usize {
            if self.alt {
                0
            } else {
                self.cap
            }
        }

        /// A row's cells without its last one (a wrap can rewrite that) and without WRAPLINE.
        fn row_body(term: &Term<VoidListener>, line: i32) -> Vec<Cell> {
            (0..term.columns() - 1)
                .map(|c| {
                    let mut cell = term.grid()[Line(line)][Column(c)].clone();
                    cell.flags.remove(Flags::WRAPLINE);
                    cell
                })
                .collect()
        }

        fn both(&mut self, f: impl Fn(&mut dyn Handler)) {
            f(&mut Guard::new(
                &mut self.raw,
                reference_switches(),
                &mut self.raw_shadow,
                &VoidListener,
            ));
            f(&mut Guard::new(
                &mut self.fixed,
                Switches::default(),
                &mut self.shadow,
                &VoidListener,
            ));
        }

        /// Carry a flag vector (history then screen) through one scroll-up of the region.
        fn scrolled(&self, v: &[bool], history: usize) -> Vec<bool> {
            let (top, end) = self.region;
            let mut out = v.to_vec();
            if top == 0 && self.history_cap() > 0 {
                out.insert(history + end, false);
                if history + 1 > self.history_cap() {
                    out.remove(0);
                }
            } else {
                out.remove(history + top);
                out.insert(history + end - 1, false);
            }
            out
        }

        fn input(&mut self, c: char, width: usize, seed: u64) {
            let history = self.raw.history_size();
            assert_eq!(history, self.fixed.history_size(), "seed {seed}");
            let (raw_pre, fixed_pre) = (flags(&self.raw), flags(&self.fixed));
            let cur = &self.raw.grid().cursor;
            let (line, col, pending) = (
                cur.point.line.0 as usize,
                cur.point.column.0,
                cur.input_needs_wrap,
            );
            let wraps =
                self.autowrap && width > 0 && (pending || (width == 2 && col + 1 == self.cols));
            let scrolls = wraps && line + 1 == self.region.1;
            let above_pre = (line >= 1).then(|| Self::row_body(&self.raw, line as i32 - 1));
            let own_pre = Self::row_body(&self.raw, line as i32);
            let (raw_base, fixed_base) = if scrolls {
                (
                    self.scrolled(&raw_pre, history),
                    self.scrolled(&fixed_pre, history),
                )
            } else {
                (raw_pre, fixed_pre)
            };
            self.both(|h| h.input(c));
            let (raw_post, fixed_post) = (flags(&self.raw), flags(&self.fixed));
            assert_eq!(
                raw_post.len(),
                raw_base.len(),
                "seed {seed}: oracle lost track of history"
            );
            // The oracle's region model is checked against the engine itself, so a
            // region change the oracle and the wrapper both miss cannot go unseen:
            // the row above must now hold the old cursor row exactly when a scroll was predicted
            // (rows that are identical anyway cannot tell, and are skipped; wide glyphs are not
            // checked because they rewrite neighbouring cells).
            if let Some(above_pre) = above_pre {
                let above_post = Self::row_body(&self.raw, line as i32 - 1);
                // A wide glyph written over a wide glyph's spacer blanks the old row's
                // wide cell before the scroll, so such rows cannot be compared.
                let wide = own_pre.iter().any(|c| {
                    c.flags.intersects(
                        Flags::WIDE_CHAR
                            | Flags::WIDE_CHAR_SPACER
                            | Flags::LEADING_WIDE_CHAR_SPACER,
                    )
                });
                if width == 1 && own_pre != above_pre && !wide {
                    assert_eq!(
                        above_post == own_pre,
                        scrolls,
                        "seed {seed}: oracle region model disagrees with the engine (region {:?}, line {line}, col {col}, pending {pending}, glyph {c:?}, alt {}, autowrap {}, cols {}, rows {}, cap {})",
                        self.region, self.alt, self.autowrap, self.cols, self.rows, self.cap
                    );
                }
            }
            let expect: Vec<bool> = (0..raw_post.len())
                .map(|i| fixed_base[i] || (raw_post[i] && !raw_base[i]))
                .collect();
            assert_eq!(
                fixed_post, expect,
                "seed {seed} {}x{} cap {} region {:?} glyph {c:?} at ({line},{col}) pending {pending} insert {} autowrap {}",
                self.rows, self.cols, self.cap, self.region, self.insert, self.autowrap
            );
            assert_eq!(
                masked_cells(&self.raw),
                masked_cells(&self.fixed),
                "seed {seed}: cells diverged"
            );
        }
    }

    fn walk(seed: u64, steps: usize) -> u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let (cols, rows) = (2 + rng.below(4), 2 + rng.below(3));
        let cap = [0, 3, 10_000][rng.below(3)];
        let mut p = Pair::new(rows, cols, cap);
        let wrap = PrivateMode::Named(NamedPrivateMode::LineWrap);
        let insert = Mode::Named(NamedMode::Insert);
        let mut checked = 0;
        for _ in 0..steps {
            match rng.below(23) {
                0 => {
                    let (l, c) = (rng.below(rows) as i32, rng.below(cols));
                    p.both(|h| h.goto(l, c));
                }
                1 => {
                    p.insert = true;
                    p.both(|h| h.set_mode(insert));
                }
                2 => {
                    p.insert = false;
                    p.both(|h| h.unset_mode(insert));
                }
                3 => {
                    p.autowrap = false;
                    p.both(|h| h.unset_private_mode(wrap));
                }
                4 => {
                    p.autowrap = true;
                    p.both(|h| h.set_private_mode(wrap));
                }
                5 => p.both(|h| h.reverse_index()),
                6 => p.both(|h| h.carriage_return()),
                7 => {
                    let top = 1 + rng.below(rows);
                    let bottom = if rng.below(4) == 0 {
                        None
                    } else {
                        Some(1 + rng.below(rows))
                    };
                    let end = bottom.unwrap_or(rows);
                    if top < end {
                        p.region = (top - 1, end);
                    }
                    p.both(|h| h.set_scrolling_region(top, bottom));
                }
                8 | 9 => {
                    // DECCOLM clears the grid, homes the cursor and resets the region.
                    let mode = PrivateMode::Named(NamedPrivateMode::ColumnMode);
                    p.region = (0, rows);
                    if rng.below(2) == 0 {
                        p.both(|h| h.set_private_mode(mode));
                    } else {
                        p.both(|h| h.unset_private_mode(mode));
                    }
                }
                10 => {
                    // RIS: region, modes and screen back to defaults.
                    p.region = (0, rows);
                    p.insert = false;
                    p.autowrap = true;
                    p.alt = false;
                    p.both(|h| h.reset_state());
                }
                11 => {
                    let alt = PrivateMode::Named(NamedPrivateMode::SwapScreenAndSetRestoreCursor);
                    if p.alt {
                        p.both(|h| h.unset_private_mode(alt));
                    } else {
                        p.both(|h| h.set_private_mode(alt));
                    }
                    p.alt = !p.alt;
                }
                12 => p.both(|h| h.linefeed()),
                13 => {
                    let n = 1 + rng.below(2);
                    p.both(|h| h.scroll_up(n));
                }
                14 => {
                    let n = 1 + rng.below(2);
                    p.both(|h| h.scroll_down(n));
                }
                15 => {
                    let n = 1 + rng.below(2);
                    p.both(|h| h.insert_blank_lines(n));
                }
                16 => {
                    let n = 1 + rng.below(2);
                    p.both(|h| h.delete_lines(n));
                }
                17 => p.both(|h| h.clear_screen(ClearMode::Above)),
                _ => {
                    let (c, w) = GLYPHS[rng.below(GLYPHS.len())];
                    p.input(c, w, seed);
                    checked += 1;
                }
            }
        }
        checked
    }

    #[test]
    fn wrap_flag_is_kept_unless_the_engine_set_it_itself() {
        let checked: u64 = (1..=2500u64).map(|seed| walk(seed, 400)).sum();
        assert!(checked > 200_000, "only {checked} inputs checked");
    }
}
