//! Terminal state wrapping `waylode-vt` with scrollback policy, bottom-pin
//! viewport management, text selection, in-pane search, and Unicode 11 grid
//! inspection.

use crate::scroll_feel::{
    should_leave_bottom, terminal_scrollback_for, GestureClassifier, WheelEventInput, WheelSample,
};
use crate::search::{lines_to_clear_overlay, SearchMatch, SearchState};
use crate::selection::{
    normalize_selected_text, GridPoint, SelectToCopyController, SelectionRange,
};
use serde::{Deserialize, Serialize};
use waylode_vt::alacritty_terminal::grid::Dimensions;
use waylode_vt::alacritty_terminal::index::{Column, Line};
use waylode_vt::alacritty_terminal::term::cell::Flags;
use waylode_vt::alacritty_terminal::term::TermMode;
use waylode_vt::alacritty_terminal::vte::ansi::{Color, NamedColor};
use waylode_vt::VtCore;

/// A single rendered cell extracted from the visible viewport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderCell {
    pub c: char,
    pub zerowidth: Vec<char>,
    pub width: u8,
    pub fg: Color,
    pub bg: Color,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub inverse: bool,
}

/// A visible row ready for GPUI shaping and painting.
#[derive(Debug, Clone)]
pub struct VisibleRow {
    /// 0-based absolute row index (`0` = oldest retained history row).
    pub abs_row: usize,
    pub cells: Vec<RenderCell>,
}

/// Unicode 11 cell-width snapshot for parity testing (`unicodeWidth.test.ts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CellWidthSnapshot {
    pub cursor_x: usize,
    pub widths: Vec<u8>,
}

/// Full terminal pane state independent of GPUI windowing so the parity suite
/// and headless benchmark harness exercise the exact same state machine.
pub struct TerminalState {
    core: VtCore,
    scrollback_limit: usize,
    /// Rows scrolled up from the live bottom (`0` = pinned to bottom).
    display_offset: usize,
    /// Tracks previous `history_size` so scrolled-back views stay anchored
    /// while streaming output appends new history rows.
    last_history_size: usize,
    gesture_classifier: GestureClassifier,
    selection: Option<SelectionRange>,
    select_to_copy: SelectToCopyController,
    search: SearchState,
    find_open: bool,
    /// Active IME preedit / marked composition string.
    ime_preedit: Option<String>,
}

impl TerminalState {
    /// Creates a terminal state with explicit geometry and scrollback depth.
    pub fn new(rows: usize, cols: usize, scrollback: usize) -> Self {
        Self {
            core: VtCore::new(rows, cols, scrollback),
            scrollback_limit: scrollback,
            display_offset: 0,
            last_history_size: 0,
            gesture_classifier: GestureClassifier::default(),
            selection: None,
            select_to_copy: SelectToCopyController::new(true),
            search: SearchState::default(),
            find_open: false,
            ime_preedit: None,
        }
    }

    /// Creates a terminal state using Waylode's shell/agent scrollback defaults.
    pub fn for_session(
        rows: usize,
        cols: usize,
        launcher: &str,
        has_task_run_id: bool,
        shell_setting: Option<f64>,
        agent_setting: Option<f64>,
    ) -> Self {
        let scrollback =
            terminal_scrollback_for(launcher, has_task_run_id, shell_setting, agent_setting);
        Self::new(rows, cols, scrollback)
    }

    /// Configured scrollback depth in rows.
    pub fn scrollback_limit(&self) -> usize {
        self.scrollback_limit
    }

    /// Visible screen rows.
    pub fn rows(&self) -> usize {
        self.core.term().screen_lines()
    }

    /// Visible screen columns.
    pub fn cols(&self) -> usize {
        self.core.term().columns()
    }

    /// Number of rows currently held in scrollback history.
    pub fn history_size(&self) -> usize {
        self.core.term().history_size()
    }

    /// Total retained rows (`history_size + rows`).
    pub fn total_rows(&self) -> usize {
        self.history_size() + self.rows()
    }

    /// Equivalent of xterm.js `buffer.active.baseY`.
    pub fn base_y(&self) -> usize {
        self.history_size()
    }

    /// Equivalent of xterm.js `buffer.active.viewportY`.
    pub fn viewport_y(&self) -> usize {
        self.history_size().saturating_sub(self.display_offset)
    }

    /// Rows scrolled up from the live bottom (`0` = pinned).
    pub fn display_offset(&self) -> usize {
        self.display_offset
    }

    /// Whether the viewport is scrolled above the newest output.
    pub fn is_scrolled_back(&self) -> bool {
        self.viewport_y() < self.base_y()
    }

    /// Whether the terminal is currently in the alternate screen buffer.
    pub fn is_alternate_screen(&self) -> bool {
        self.core.term().mode().contains(TermMode::ALT_SCREEN)
    }

    /// Whether the running program requested mouse reporting.
    pub fn has_mouse_tracking(&self) -> bool {
        let mode = *self.core.term().mode();
        mode.intersects(TermMode::MOUSE_MODE)
    }

    /// Feeds raw PTY bytes into `waylode-vt`, preserving scrollback anchor when
    /// scrolled back and keeping the viewport pinned when at the bottom.
    pub fn feed(&mut self, bytes: &[u8]) {
        let history_before = self.history_size();
        self.core.feed(bytes);
        let history_after = self.history_size();
        if self.display_offset > 0 && !self.is_alternate_screen() {
            let added = history_after.saturating_sub(history_before);
            self.display_offset = (self.display_offset + added).min(history_after);
        } else {
            self.display_offset = 0;
        }
        self.last_history_size = history_after;
    }

    /// Resizes the VT grid and clamps `display_offset` to the new history depth.
    pub fn resize(&mut self, rows: usize, cols: usize) {
        self.core.resize(rows, cols);
        let history = self.history_size();
        self.display_offset = self.display_offset.min(history);
        self.last_history_size = history;
    }

    /// Scrolls the viewport by `delta_lines` (negative = up into history, positive = down).
    pub fn scroll_lines(&mut self, delta_lines: isize) {
        if self.is_alternate_screen() {
            self.display_offset = 0;
            return;
        }
        let max_offset = self.history_size();
        if delta_lines < 0 {
            let up = delta_lines.unsigned_abs();
            self.display_offset = (self.display_offset + up).min(max_offset);
        } else {
            let down = delta_lines as usize;
            self.display_offset = self.display_offset.saturating_sub(down);
        }
    }

    /// Snaps the viewport back to the latest output.
    pub fn scroll_to_bottom(&mut self) {
        self.display_offset = 0;
    }

    /// Processes a wheel event through the gesture classifier and bottom-pin guard.
    /// Returns `(sample, guard_fired)`.
    pub fn handle_wheel(
        &mut self,
        event: &WheelEventInput,
        smooth_enabled: bool,
    ) -> (WheelSample, bool) {
        let sample = self.gesture_classifier.classify(event);
        let mut guard_fired = false;
        if sample.notch
            && smooth_enabled
            && should_leave_bottom(
                event.delta_y,
                self.is_alternate_screen(),
                self.has_mouse_tracking(),
                self.history_size(),
                self.display_offset,
            )
        {
            // Deliver one row immediately so streaming output cannot snap the view back.
            self.scroll_lines(-1);
            guard_fired = true;
        }
        let lines = if event.delta_mode == crate::scroll_feel::DOM_DELTA_LINE {
            event.delta_y.round() as isize
        } else {
            (event.delta_y / 20.0).round() as isize
        };
        if lines != 0 {
            let adjusted = if guard_fired && lines < 0 {
                lines + 1
            } else {
                lines
            };
            self.scroll_lines(adjusted);
        }
        (sample, guard_fired)
    }

    /// Current cursor `(row_in_screen, col)` in 0-based coordinates.
    pub fn cursor_pos(&self) -> (usize, usize) {
        let point = self.core.term().grid().cursor.point;
        (point.line.0.max(0) as usize, point.column.0)
    }

    /// Extracts cell widths from `screen_row` up to `cursor_x`, matching
    /// `cellsAfter` in `src/lib/terminal/unicodeWidth.test.ts`.
    pub fn cell_widths_on_row(&self, screen_row: usize) -> CellWidthSnapshot {
        let term = self.core.term();
        let grid = term.grid();
        let cursor_x = grid.cursor.point.column.0;
        let row = &grid[Line(screen_row as i32)];
        let mut widths = Vec::with_capacity(cursor_x);
        for col in 0..cursor_x {
            let cell = &row[Column(col)];
            let w = if cell.flags.contains(Flags::WIDE_CHAR) {
                2
            } else if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                0
            } else {
                1
            };
            widths.push(w);
        }
        CellWidthSnapshot { cursor_x, widths }
    }

    /// Returns all physical rows from oldest retained history (`0`) through the
    /// bottom of the visible screen (`history_size + rows - 1`) as strings.
    pub fn physical_lines(&self) -> Vec<String> {
        let term = self.core.term();
        let grid = term.grid();
        let cols = term.columns();
        let history = term.history_size() as i32;
        let screen = term.screen_lines() as i32;
        let mut out = Vec::with_capacity((history + screen) as usize);
        for line_idx in -history..screen {
            let row = &grid[Line(line_idx)];
            let mut s = String::with_capacity(cols);
            for col in 0..cols {
                let cell = &row[Column(col)];
                if cell.flags.contains(Flags::WIDE_CHAR_SPACER)
                    && col > 0
                    && row[Column(col - 1)].flags.contains(Flags::WIDE_CHAR)
                {
                    continue;
                }
                if cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) && col + 1 == cols {
                    continue;
                }
                s.push(if cell.c == '\t' { ' ' } else { cell.c });
                if let Some(extra) = cell.zerowidth() {
                    s.extend(extra.iter());
                }
            }
            out.push(s);
        }
        out
    }

    /// Logical lines (soft-wrapped rows joined) directly from `waylode-vt`.
    pub fn logical_lines(&self) -> Vec<String> {
        self.core.logical_lines()
    }

    /// Visible viewport rows at the current `display_offset`.
    pub fn visible_rows(&self) -> Vec<VisibleRow> {
        let term = self.core.term();
        let grid = term.grid();
        let cols = term.columns();
        let screen_lines = term.screen_lines();
        let history = term.history_size();
        let top_abs = self.viewport_y();
        let mut rows = Vec::with_capacity(screen_lines);

        for screen_r in 0..screen_lines {
            let abs_row = top_abs + screen_r;
            let grid_line = (abs_row as i32) - (history as i32);
            let row = &grid[Line(grid_line)];
            let mut cells = Vec::with_capacity(cols);
            for col in 0..cols {
                let cell = &row[Column(col)];
                let width = if cell.flags.contains(Flags::WIDE_CHAR) {
                    2
                } else if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                    0
                } else {
                    1
                };
                let zerowidth = cell
                    .zerowidth()
                    .map(|slice| slice.to_vec())
                    .unwrap_or_default();
                cells.push(RenderCell {
                    c: if cell.c == '\t' { ' ' } else { cell.c },
                    zerowidth,
                    width,
                    fg: cell.fg,
                    bg: cell.bg,
                    bold: cell.flags.contains(Flags::BOLD),
                    italic: cell.flags.contains(Flags::ITALIC),
                    underline: cell.flags.contains(Flags::UNDERLINE),
                    inverse: cell.flags.contains(Flags::INVERSE),
                });
            }
            rows.push(VisibleRow { abs_row, cells });
        }
        rows
    }

    /// Sets or updates the active selection.
    pub fn set_selection(&mut self, range: Option<SelectionRange>) {
        self.selection = range;
    }

    /// Active selection range, if any.
    pub fn selection(&self) -> Option<SelectionRange> {
        self.selection
    }

    /// Extracts the raw text covered by the current selection.
    pub fn selected_text_raw(&self) -> Option<String> {
        let sel = self.selection?;
        if sel.is_empty() {
            return None;
        }
        let lines = self.physical_lines();
        let (start, end) = sel.ordered();
        if start.row >= lines.len() {
            return None;
        }
        let end_row = end.row.min(lines.len().saturating_sub(1));
        let mut out = String::new();
        for (idx, line) in lines.iter().enumerate().take(end_row + 1).skip(start.row) {
            let chars: Vec<char> = line.chars().collect();
            let c_start = if idx == start.row {
                start.col.min(chars.len())
            } else {
                0
            };
            let c_end = if idx == end_row {
                end.col.min(chars.len())
            } else {
                chars.len()
            };
            if c_start < c_end {
                out.extend(&chars[c_start..c_end]);
            }
            if idx < end_row {
                out.push('\n');
            }
        }
        Some(out)
    }

    /// Extracts the normalized selected text (trailing spaces/tabs stripped).
    pub fn selected_text(&self) -> Option<String> {
        self.selected_text_raw()
            .map(|raw| normalize_selected_text(&raw))
    }

    /// Access to the drag-coalesced select-to-copy controller.
    pub fn select_to_copy_mut(&mut self) -> &mut SelectToCopyController {
        &mut self.select_to_copy
    }

    /// Begins a mouse selection at `(screen_row, col)`.
    pub fn begin_mouse_selection(&mut self, screen_row: usize, col: usize, button: u8) {
        self.select_to_copy.on_pointer_down(button);
        let point = GridPoint {
            row: self.viewport_y() + screen_row,
            col,
        };
        self.selection = Some(SelectionRange::new(point, point));
    }

    /// Extends the active mouse selection to `(screen_row, col)`.
    pub fn update_mouse_selection(&mut self, screen_row: usize, col: usize) -> Option<String> {
        let head = GridPoint {
            row: self.viewport_y() + screen_row,
            col,
        };
        if let Some(sel) = &mut self.selection {
            sel.head = head;
        }
        let raw = self.selected_text_raw();
        self.select_to_copy.on_selection_change(raw.as_deref())
    }

    /// Finishes a mouse selection drag and returns normalized text if select-to-copy fires.
    pub fn end_mouse_selection(&mut self) -> Option<String> {
        let raw = self.selected_text_raw();
        self.select_to_copy.on_pointer_up(raw.as_deref())
    }

    /// Opens or closes the find bar.
    pub fn set_find_open(&mut self, open: bool) {
        self.find_open = open;
        if !open {
            self.search.clear();
        }
    }

    pub fn is_find_open(&self) -> bool {
        self.find_open
    }

    /// Runs an in-pane search and scrolls the active match into view.
    pub fn run_search(
        &mut self,
        query: &str,
        case_sensitive: bool,
        overlay_rows: usize,
    ) -> &SearchState {
        let lines = self.physical_lines();
        self.search.run(&lines, query, case_sensitive);
        if let Some(m) = self.search.active_match().cloned() {
            self.scroll_match_into_view(&m, overlay_rows);
        }
        &self.search
    }

    /// Moves to the next search match and scrolls it into view.
    pub fn find_next(&mut self, overlay_rows: usize) -> Option<SearchMatch> {
        let m = self.search.find_next().cloned();
        if let Some(ref found) = m {
            self.scroll_match_into_view(found, overlay_rows);
        }
        m
    }

    /// Moves to the previous search match and scrolls it into view.
    pub fn find_previous(&mut self, overlay_rows: usize) -> Option<SearchMatch> {
        let m = self.search.find_previous().cloned();
        if let Some(ref found) = m {
            self.scroll_match_into_view(found, overlay_rows);
        }
        m
    }

    pub fn search_state(&self) -> &SearchState {
        &self.search
    }

    fn scroll_match_into_view(&mut self, m: &SearchMatch, overlay_rows: usize) {
        if self.is_alternate_screen() {
            return;
        }
        let rows = self.rows();
        let top = self.viewport_y();
        let bottom = top + rows;
        if m.row < top || m.row >= bottom {
            let target_top = m
                .row
                .saturating_sub(overlay_rows.min(rows.saturating_sub(1)));
            self.display_offset = self.history_size().saturating_sub(target_top);
        } else if self.find_open && overlay_rows > 0 {
            let rel = (m.row as isize) - (self.viewport_y() as isize);
            let clear = lines_to_clear_overlay(rel, overlay_rows, self.viewport_y());
            if clear > 0 {
                self.scroll_lines(-(clear as isize));
            }
        }
    }

    /// Sets or clears active IME preedit text.
    pub fn set_ime_preedit(&mut self, text: Option<String>) {
        self.ime_preedit = text.filter(|s| !s.is_empty());
    }

    /// Current IME preedit text, if composing.
    pub fn ime_preedit(&self) -> Option<&str> {
        self.ime_preedit.as_deref()
    }

    /// Window title reported by OSC 0/2 via `waylode-vt`.
    pub fn title(&self) -> Option<String> {
        self.core.title()
    }

    /// Resolves an `alacritty_terminal::vte::ansi::Color` to `(r, g, b)` u8 values.
    pub fn resolve_rgb(color: Color, is_fg: bool) -> (u8, u8, u8) {
        match color {
            Color::Spec(rgb) => (rgb.r, rgb.g, rgb.b),
            Color::Named(named) => match named {
                NamedColor::Black => (0x1e, 0x1e, 0x2e),
                NamedColor::Red => (0xf3, 0x8b, 0xa8),
                NamedColor::Green => (0xa6, 0xe3, 0xa1),
                NamedColor::Yellow => (0xf9, 0xe2, 0xaf),
                NamedColor::Blue => (0x89, 0xb4, 0xfa),
                NamedColor::Magenta => (0xcb, 0xa6, 0xf7),
                NamedColor::Cyan => (0x94, 0xe2, 0xd5),
                NamedColor::White => (0xcd, 0xd6, 0xf4),
                NamedColor::BrightBlack => (0x58, 0x5b, 0x70),
                NamedColor::BrightRed => (0xf3, 0x8b, 0xa8),
                NamedColor::BrightGreen => (0xa6, 0xe3, 0xa1),
                NamedColor::BrightYellow => (0xf9, 0xe2, 0xaf),
                NamedColor::BrightBlue => (0x89, 0xb4, 0xfa),
                NamedColor::BrightMagenta => (0xcb, 0xa6, 0xf7),
                NamedColor::BrightCyan => (0x94, 0xe2, 0xd5),
                NamedColor::BrightWhite => (0xff, 0xff, 0xff),
                NamedColor::Foreground | NamedColor::BrightForeground => (0xcd, 0xd6, 0xf4),
                NamedColor::Background => (0x11, 0x11, 0x1b),
                _ => {
                    if is_fg {
                        (0xcd, 0xd6, 0xf4)
                    } else {
                        (0x11, 0x11, 0x1b)
                    }
                }
            },
            Color::Indexed(idx) => indexed_256_rgb(idx),
        }
    }
}

fn indexed_256_rgb(idx: u8) -> (u8, u8, u8) {
    match idx {
        0..=15 => {
            let palette = [
                (0x1e, 0x1e, 0x2e),
                (0xf3, 0x8b, 0xa8),
                (0xa6, 0xe3, 0xa1),
                (0xf9, 0xe2, 0xaf),
                (0x89, 0xb4, 0xfa),
                (0xcb, 0xa6, 0xf7),
                (0x94, 0xe2, 0xd5),
                (0xcd, 0xd6, 0xf4),
                (0x58, 0x5b, 0x70),
                (0xf3, 0x8b, 0xa8),
                (0xa6, 0xe3, 0xa1),
                (0xf9, 0xe2, 0xaf),
                (0x89, 0xb4, 0xfa),
                (0xcb, 0xa6, 0xf7),
                (0x94, 0xe2, 0xd5),
                (0xff, 0xff, 0xff),
            ];
            palette[idx as usize]
        }
        16..=231 => {
            let n = idx - 16;
            let r = (n / 36) % 6;
            let g = (n / 6) % 6;
            let b = n % 6;
            let to_u8 = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            (to_u8(r), to_u8(g), to_u8(b))
        }
        232..=255 => {
            let level = 8 + (idx - 232) * 10;
            (level, level, level)
        }
    }
}
