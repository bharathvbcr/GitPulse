//! Core terminal pane state wrapping `waylode_vt::VtCore` with Stage 1 parity:
//! - Scrollback defaults (10,000 shell / 4,000 agent), 100..50,000 bounds, bottom-pin guard
//! - Selection & normalized copy (trailing-whitespace strip, interior spacing, drag-coalesced copy)
//! - In-pane find bar (256-char query cap, 1,000-match highlight cap, case toggle, soft-wrap search)
//! - Unicode 11 wide/combining cell inspection
//! - Manual IME composition state & baseline AccessKit accessibility metadata

use std::ops::Range;

use unicode_width::UnicodeWidthChar;
use waylode_vt::alacritty_terminal::grid::Dimensions;
use waylode_vt::alacritty_terminal::index::{Column, Line};
use waylode_vt::alacritty_terminal::term::cell::Flags;
use waylode_vt::alacritty_terminal::term::TermMode;
use waylode_vt::VtCore;

use crate::replies::{FrameProbe, QueryContext, ReplyScanner};

/// Minimum allowed scrollback history in rows (`src/lib/terminal/viewControls.ts`).
pub const TERMINAL_SCROLLBACK_MIN: usize = 100;
/// Maximum allowed scrollback history in rows (`src/lib/terminal/viewControls.ts`).
pub const TERMINAL_SCROLLBACK_MAX: usize = 50_000;
/// Default scrollback for interactive shells (`src/lib/terminal/viewControls.ts`).
pub const TERMINAL_SCROLLBACK_DEFAULT: usize = 10_000;
/// Default scrollback for agent CLIs and task runs (`src/lib/terminal/viewControls.ts`).
pub const TERMINAL_AGENT_SCROLLBACK_DEFAULT: usize = 4_000;

/// Maximum find-bar query length in Unicode scalar values (`SEARCH_QUERY_LIMIT`).
pub const SEARCH_QUERY_LIMIT: usize = 256;
/// Maximum highlighted search matches (`SEARCH_HIGHLIGHT_LIMIT`).
pub const SEARCH_HIGHLIGHT_LIMIT: usize = 1_000;

/// Clamps a scrollback setting to `100..=50_000`, falling back when `None`.
pub fn clamp_scrollback(value: Option<usize>, fallback: usize) -> usize {
    match value {
        Some(v) => v.clamp(TERMINAL_SCROLLBACK_MIN, TERMINAL_SCROLLBACK_MAX),
        None => fallback.clamp(TERMINAL_SCROLLBACK_MIN, TERMINAL_SCROLLBACK_MAX),
    }
}

/// Computes the effective scrollback for a shell vs. agent session.
pub fn scrollback_for_session(is_agent: bool, configured: Option<usize>) -> usize {
    let fallback = if is_agent {
        TERMINAL_AGENT_SCROLLBACK_DEFAULT
    } else {
        TERMINAL_SCROLLBACK_DEFAULT
    };
    clamp_scrollback(configured, fallback)
}

/// Strips trailing spaces/tabs before line breaks and at the end of a terminal
/// selection while preserving leading indentation and interior spacing.
/// Matches `normalizeSelectedText` in `src/lib/terminal/copyActions.ts`.
pub fn normalize_selected_text(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(raw.len());
    let mut line_start = 0usize;
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            let has_cr = i > line_start && bytes[i - 1] == b'\r';
            let content_end = if has_cr { i - 1 } else { i };
            let trimmed = raw[line_start..content_end].trim_end_matches([' ', '\t']);
            out.push_str(trimmed);
            if has_cr {
                out.push('\r');
            }
            out.push('\n');
            line_start = i + 1;
        }
        i += 1;
    }
    let tail = raw[line_start..].trim_end_matches([' ', '\t']);
    out.push_str(tail);
    out
}

/// Drag-coalesced select-to-copy controller matching `createSelectToCopyController`
/// in `src/lib/terminal/copyActions.ts`.
#[derive(Debug, Default)]
pub struct SelectToCopyController {
    enabled: bool,
    pointer_selecting: bool,
    pending: bool,
    last_copied: Option<String>,
    copied_history: Vec<String>,
}

impl SelectToCopyController {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            ..Self::default()
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    pub fn on_pointer_down(&mut self, button: u8) {
        if button == 0 {
            self.pointer_selecting = true;
        }
    }

    /// Returns the normalized text to copy if a pending drag selection flushed.
    pub fn on_pointer_up(&mut self, current_selection: Option<&str>) -> Option<String> {
        if !self.pointer_selecting {
            return None;
        }
        self.pointer_selecting = false;
        if self.pending {
            self.flush(current_selection)
        } else {
            None
        }
    }

    /// Called whenever the selection changes. During a left-button drag, coalesces
    /// until `on_pointer_up`; outside a drag, flushes immediately.
    pub fn on_selection_change(&mut self, current_selection: Option<&str>) -> Option<String> {
        let Some(sel) = current_selection else {
            self.last_copied = None;
            self.pending = false;
            return None;
        };
        if !self.enabled {
            return None;
        }
        if self.pointer_selecting {
            self.pending = true;
            return None;
        }
        self.flush(Some(sel))
    }

    pub fn reset(&mut self) {
        self.pointer_selecting = false;
        self.pending = false;
        self.last_copied = None;
    }

    pub fn copied_history(&self) -> &[String] {
        &self.copied_history
    }

    fn flush(&mut self, current_selection: Option<&str>) -> Option<String> {
        self.pending = false;
        if !self.enabled {
            return None;
        }
        let Some(raw) = current_selection else {
            self.last_copied = None;
            return None;
        };
        let normalized = normalize_selected_text(raw);
        if normalized.trim().is_empty() {
            return None;
        }
        if self.last_copied.as_deref() == Some(normalized.as_str()) {
            return None;
        }
        self.last_copied = Some(normalized.clone());
        self.copied_history.push(normalized.clone());
        Some(normalized)
    }
}

/// A coordinate in the terminal grid (`line` is negative in scrollback, `0..rows` on screen).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct GridPoint {
    pub line: i32,
    pub col: usize,
}

/// Ordered cell selection range (inclusive start, inclusive end).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelectionRange {
    pub start: GridPoint,
    pub end: GridPoint,
}

impl SelectionRange {
    pub fn ordered(a: GridPoint, b: GridPoint) -> Self {
        if a <= b {
            Self { start: a, end: b }
        } else {
            Self { start: b, end: a }
        }
    }

    pub fn contains(&self, point: GridPoint) -> bool {
        point >= self.start && point <= self.end
    }
}

/// One search match mapped back to grid coordinates (supporting soft-wrapped lines).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchMatch {
    /// Grid coordinate of the first character of the match.
    pub start: GridPoint,
    /// Grid coordinate of the last character of the match (inclusive).
    pub end: GridPoint,
    /// Matched substring from the logical line.
    pub matched_text: String,
    /// Logical line index (0 = oldest line in scrollback).
    pub logical_line: usize,
}

/// In-pane find bar state with 256-char query cap, 1,000-match highlight cap,
/// case-sensitivity toggle, and wrap-around navigation.
#[derive(Debug, Clone, Default)]
pub struct FindBarState {
    pub open: bool,
    pub query: String,
    pub case_sensitive: bool,
    pub matches: Vec<SearchMatch>,
    pub active_index: Option<usize>,
    pub truncated: bool,
}

impl FindBarState {
    pub fn open(&mut self) {
        self.open = true;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.matches.clear();
        self.active_index = None;
        self.truncated = false;
    }

    /// Sets the search query, capping it at [`SEARCH_QUERY_LIMIT`] characters.
    pub fn set_query(&mut self, query: &str) {
        self.query = query.chars().take(SEARCH_QUERY_LIMIT).collect();
    }

    pub fn set_case_sensitive(&mut self, case_sensitive: bool) {
        self.case_sensitive = case_sensitive;
    }

    pub fn active_match(&self) -> Option<&SearchMatch> {
        self.active_index.and_then(|idx| self.matches.get(idx))
    }

    pub fn find_next(&mut self) -> Option<&SearchMatch> {
        if self.matches.is_empty() {
            self.active_index = None;
            return None;
        }
        let next = match self.active_index {
            Some(idx) => (idx + 1) % self.matches.len(),
            None => 0,
        };
        self.active_index = Some(next);
        self.matches.get(next)
    }

    pub fn find_previous(&mut self) -> Option<&SearchMatch> {
        if self.matches.is_empty() {
            self.active_index = None;
            return None;
        }
        let prev = match self.active_index {
            Some(0) | None => self.matches.len() - 1,
            Some(idx) => idx - 1,
        };
        self.active_index = Some(prev);
        self.matches.get(prev)
    }
}

/// Manual IME composition state wired to GPUI's `EntityInputHandler`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImeCompositionState {
    /// Active preedit text being composed by the OS IME.
    pub preedit: String,
    /// UTF-16 range of the marked composition within `preedit`.
    pub marked_range_utf16: Option<Range<usize>>,
    /// UTF-16 selection range within `preedit`.
    pub selected_range_utf16: Range<usize>,
}

impl ImeCompositionState {
    pub fn set_marked(&mut self, new_text: &str, new_selected_range: Option<Range<usize>>) {
        self.preedit = new_text.to_owned();
        let utf16_len = self.preedit.encode_utf16().count();
        if utf16_len == 0 {
            self.marked_range_utf16 = None;
            self.selected_range_utf16 = 0..0;
        } else {
            self.marked_range_utf16 = Some(0..utf16_len);
            self.selected_range_utf16 = new_selected_range
                .map(|r| r.start.min(utf16_len)..r.end.min(utf16_len))
                .unwrap_or(utf16_len..utf16_len);
        }
    }

    pub fn unmark(&mut self) {
        self.marked_range_utf16 = None;
    }

    /// Commits text and clears any active preedit composition.
    pub fn commit(&mut self, text: &str) -> String {
        self.preedit.clear();
        self.marked_range_utf16 = None;
        self.selected_range_utf16 = 0..0;
        text.to_owned()
    }
}

/// Baseline accessibility metadata exported to AccessKit via GPUI's `Element::write_a11y_info`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct A11yTerminalSnapshot {
    pub label: String,
    pub rows: usize,
    pub cols: usize,
    pub cursor_row_1based: usize,
    pub cursor_col_1based: usize,
    pub scrolled_back: bool,
    pub visible_text: String,
    pub find_bar_open: bool,
    pub find_match_count: usize,
}

/// Unicode 11 display width for a single scalar value aligned with `@xterm/addon-unicode11`.
pub fn unicode11_char_width(ch: char) -> u8 {
    if ch == '\u{FE0F}' || ch == '\u{FE0E}' || ch == '\u{200D}' {
        return 0;
    }
    match ch.width() {
        Some(2) => 2,
        Some(1) => 1,
        _ => 0,
    }
}

/// Full Stage 1 terminal pane state wrapping `waylode_vt::VtCore`.
pub struct TerminalPaneState {
    core: VtCore,
    scrollback_limit: usize,
    display_offset: usize,
    selection: Option<SelectionRange>,
    pub select_to_copy: SelectToCopyController,
    pub find_bar: FindBarState,
    pub ime: ImeCompositionState,
    scanner: ReplyScanner,
    pub frame_probe: FrameProbe,
    pub cell_width_px: u32,
    pub cell_height_px: u32,
    /// Optional status banner (e.g. attach output-loss or session-ended notice).
    pub session_status: Option<String>,
    /// True once the attached daemon session has ended or disconnected.
    pub session_ended: bool,
}

impl TerminalPaneState {
    /// Creates a new terminal pane state with Stage 1 scrollback clamping.
    pub fn new(
        rows: usize,
        cols: usize,
        is_agent: bool,
        configured_scrollback: Option<usize>,
    ) -> Self {
        let scrollback_limit = scrollback_for_session(is_agent, configured_scrollback);
        Self {
            core: VtCore::new(rows, cols, scrollback_limit),
            scrollback_limit,
            display_offset: 0,
            selection: None,
            select_to_copy: SelectToCopyController::new(false),
            find_bar: FindBarState::default(),
            ime: ImeCompositionState::default(),
            scanner: ReplyScanner::default(),
            frame_probe: FrameProbe::default(),
            cell_width_px: 8,
            cell_height_px: 16,
            session_status: None,
            session_ended: false,
        }
    }

    pub fn core(&self) -> &VtCore {
        &self.core
    }

    pub fn scrollback_limit(&self) -> usize {
        self.scrollback_limit
    }

    pub fn rows(&self) -> usize {
        self.core.term().screen_lines()
    }

    pub fn cols(&self) -> usize {
        self.core.term().columns()
    }

    pub fn history_size(&self) -> usize {
        self.core.term().history_size()
    }

    pub fn display_offset(&self) -> usize {
        self.display_offset
    }

    pub fn is_scrolled_back(&self) -> bool {
        self.display_offset > 0
    }

    pub fn is_alt_screen(&self) -> bool {
        self.core.term().mode().contains(TermMode::ALT_SCREEN)
    }

    pub fn cursor_point(&self) -> (usize, usize) {
        let pt = self.core.term().grid().cursor.point;
        (pt.line.0.max(0) as usize, pt.column.0)
    }

    /// Feeds raw PTY output bytes into `VtCore`, enforces the bottom-pin guard
    /// during streaming, and returns any PTY replies (DSR, DA, color, size, OSC 7700)
    /// that must be written back to the PTY.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        let history_before = self.history_size();
        let queries = self.scanner.scan(bytes);
        let mut replies = Vec::new();
        let mut cursor = 0usize;

        for scanned in queries {
            if scanned.end_offset > cursor {
                self.core.feed(&bytes[cursor..scanned.end_offset]);
                cursor = scanned.end_offset;
            }
            let ctx = self.query_context();
            if let Some(reply) = scanned.query.format_reply(&ctx, &mut self.frame_probe) {
                replies.push(reply);
            }
        }
        if cursor < bytes.len() {
            self.core.feed(&bytes[cursor..]);
        }

        // Bottom-pin guard: if the user is scrolled back (display_offset > 0) and
        // new lines entered history while streaming, advance display_offset by the
        // growth delta so the viewport stays anchored on the same historical lines.
        let history_after = self.history_size();
        if self.display_offset > 0 {
            if self.is_alt_screen() {
                self.display_offset = 0;
            } else {
                let delta = history_after.saturating_sub(history_before);
                self.display_offset = self.display_offset.saturating_add(delta).min(history_after);
            }
        }

        replies
    }

    /// Feeds historical attach-replay bytes into `VtCore` without running the
    /// live query reply scanner.
    ///
    /// Historical replay may still contain terminal queries (such as `CSI 16 t`)
    /// that were not stripped by `waylode-ptyd`; suppressing replies here ensures
    /// retained display output can never inject unsolicited input into the
    /// currently attached PTY.
    pub fn feed_replay(&mut self, bytes: &[u8]) {
        let history_before = self.history_size();
        self.core.feed(bytes);
        self.scanner = ReplyScanner::default();

        let history_after = self.history_size();
        if self.display_offset > 0 {
            if self.is_alt_screen() {
                self.display_offset = 0;
            } else {
                let delta = history_after.saturating_sub(history_before);
                self.display_offset = self.display_offset.saturating_add(delta).min(history_after);
            }
        }
    }

    /// Scrolls the viewport by `delta_lines` (positive = scroll up into history,
    /// negative = scroll down toward live output).
    pub fn scroll_lines(&mut self, delta_lines: isize) {
        if self.is_alt_screen() {
            self.display_offset = 0;
            return;
        }
        let max_offset = self.history_size();
        if delta_lines >= 0 {
            self.display_offset = self
                .display_offset
                .saturating_add(delta_lines as usize)
                .min(max_offset);
        } else {
            self.display_offset = self
                .display_offset
                .saturating_sub(delta_lines.unsigned_abs());
        }
    }

    /// Snaps the viewport back to the bottom (live output).
    pub fn scroll_to_bottom(&mut self) {
        self.display_offset = 0;
    }

    /// Resizes the terminal grid and clamps `display_offset` to the new history size.
    pub fn resize(&mut self, rows: usize, cols: usize) {
        self.core.resize(rows, cols);
        self.display_offset = self.display_offset.min(self.history_size());
    }

    /// Returns the 1-based cursor, dimensions, and theme colors for PTY query replies.
    pub fn query_context(&self) -> QueryContext {
        let (row, col) = self.cursor_point();
        QueryContext {
            cursor_row_1based: row + 1,
            cursor_col_1based: col + 1,
            rows: self.rows(),
            cols: self.cols(),
            cell_width_px: self.cell_width_px,
            cell_height_px: self.cell_height_px,
            ..QueryContext::default()
        }
    }

    pub fn set_selection(&mut self, range: Option<SelectionRange>) {
        self.selection = range;
    }

    pub fn selection(&self) -> Option<SelectionRange> {
        self.selection
    }

    /// Extracts text for `range` across soft-wrapped (`WRAPLINE`) and hard-broken rows
    /// and normalizes trailing whitespace while preserving leading/interior spacing.
    pub fn extract_selection(&self, range: SelectionRange) -> String {
        let term = self.core.term();
        let cols = term.columns();
        let top = -(term.history_size() as i32);
        let bottom = (term.screen_lines() as i32) - 1;
        let start_line = range.start.line.clamp(top, bottom);
        let end_line = range.end.line.clamp(top, bottom);

        let mut raw = String::new();
        for line_idx in start_line..=end_line {
            let row = &term.grid()[Line(line_idx)];
            let col_start = if line_idx == start_line {
                range.start.col.min(cols.saturating_sub(1))
            } else {
                0
            };
            let col_end = if line_idx == end_line {
                range.end.col.min(cols.saturating_sub(1))
            } else {
                cols.saturating_sub(1)
            };

            let mut row_text = String::new();
            for col in col_start..=col_end {
                let cell = &row[Column(col)];
                let second_half = cell.flags.contains(Flags::WIDE_CHAR_SPACER)
                    && col > 0
                    && row[Column(col - 1)].flags.contains(Flags::WIDE_CHAR);
                let margin_blank =
                    cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) && col + 1 == cols;
                if second_half || margin_blank {
                    continue;
                }
                row_text.push(if cell.c == '\t' { ' ' } else { cell.c });
                if let Some(extra) = cell.zerowidth() {
                    row_text.extend(extra.iter());
                }
            }

            let wrapped = row[Column(cols - 1)].flags.contains(Flags::WRAPLINE);
            raw.push_str(&row_text);
            if line_idx < end_line && !wrapped {
                raw.push('\n');
            }
        }
        normalize_selected_text(&raw)
    }

    /// Returns normalized text for the active selection, if any.
    pub fn selected_text(&self) -> Option<String> {
        self.selection.map(|r| self.extract_selection(r))
    }

    /// Runs an in-pane search across scrollback + screen, joining soft-wrapped
    /// lines (`WRAPLINE`) so matches spanning wrapped rows are found and mapped
    /// back to exact grid coordinates. Caps matches at [`SEARCH_HIGHLIGHT_LIMIT`].
    pub fn run_search(&mut self) -> usize {
        self.find_bar.matches.clear();
        self.find_bar.active_index = None;
        self.find_bar.truncated = false;

        if self.find_bar.query.is_empty() {
            return 0;
        }

        let term = self.core.term();
        let cols = term.columns();
        let top = -(term.history_size() as i32);
        let bottom = term.screen_lines() as i32;

        // Build logical lines along with per-char GridPoint mapping.
        let mut logical_lines: Vec<(String, Vec<GridPoint>)> = Vec::new();
        let mut cur_text = String::new();
        let mut cur_points: Vec<GridPoint> = Vec::new();

        for line_idx in top..bottom {
            let row = &term.grid()[Line(line_idx)];
            let continues = row[Column(cols - 1)].flags.contains(Flags::WRAPLINE);
            let row_char_start = cur_points.len();

            for col in 0..cols {
                let cell = &row[Column(col)];
                let second_half = cell.flags.contains(Flags::WIDE_CHAR_SPACER)
                    && col > 0
                    && row[Column(col - 1)].flags.contains(Flags::WIDE_CHAR);
                let margin_blank =
                    cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) && col + 1 == cols;
                if second_half || margin_blank {
                    continue;
                }
                let pt = GridPoint {
                    line: line_idx,
                    col,
                };
                cur_text.push(if cell.c == '\t' { ' ' } else { cell.c });
                cur_points.push(pt);
                if let Some(extra) = cell.zerowidth() {
                    for &zw in extra {
                        cur_text.push(zw);
                        cur_points.push(pt);
                    }
                }
            }

            if !continues {
                // Trim trailing spaces on a terminating row (matching waylode_vt::logical_lines).
                while cur_points.len() > row_char_start && cur_text.ends_with(' ') {
                    cur_text.pop();
                    cur_points.pop();
                }
                logical_lines.push((
                    std::mem::take(&mut cur_text),
                    std::mem::take(&mut cur_points),
                ));
            }
        }
        if !cur_text.is_empty() {
            logical_lines.push((cur_text, cur_points));
        }

        let needle_chars: Vec<char> = if self.find_bar.case_sensitive {
            self.find_bar.query.chars().collect()
        } else {
            self.find_bar.query.to_lowercase().chars().collect()
        };
        if needle_chars.is_empty() {
            return 0;
        }

        'outer: for (logical_idx, (line_str, points)) in logical_lines.iter().enumerate() {
            let orig_chars: Vec<char> = line_str.chars().collect();
            let mut hay_chars: Vec<char> = Vec::with_capacity(orig_chars.len());
            let mut hay_orig_indices: Vec<usize> = Vec::with_capacity(orig_chars.len());
            if self.find_bar.case_sensitive {
                for (orig_idx, &ch) in orig_chars.iter().enumerate() {
                    hay_chars.push(ch);
                    hay_orig_indices.push(orig_idx);
                }
            } else {
                for (orig_idx, &ch) in orig_chars.iter().enumerate() {
                    for folded in ch.to_lowercase() {
                        hay_chars.push(folded);
                        hay_orig_indices.push(orig_idx);
                    }
                }
            }

            if hay_chars.len() < needle_chars.len() {
                continue;
            }
            let mut pos = 0usize;
            while pos + needle_chars.len() <= hay_chars.len() {
                if hay_chars[pos..pos + needle_chars.len()] == needle_chars[..] {
                    if self.find_bar.matches.len() >= SEARCH_HIGHLIGHT_LIMIT {
                        self.find_bar.truncated = true;
                        break 'outer;
                    }
                    let start_idx = hay_orig_indices[pos];
                    let end_idx = hay_orig_indices[pos + needle_chars.len() - 1];
                    let matched_text: String = orig_chars[start_idx..=end_idx].iter().collect();
                    self.find_bar.matches.push(SearchMatch {
                        start: points[start_idx],
                        end: points[end_idx],
                        matched_text,
                        logical_line: logical_idx,
                    });
                    pos += needle_chars.len();
                } else {
                    pos += 1;
                }
            }
        }

        if !self.find_bar.matches.is_empty() {
            self.find_bar.active_index = Some(0);
        }
        self.find_bar.matches.len()
    }

    /// Returns cell widths (`0`, `1`, or `2`) on `screen_row` from column `0..cursor_x`
    /// (for Unicode 11 parity verification against `@xterm/xterm` + `Unicode11Addon`).
    pub fn row_widths_up_to_cursor(&self, screen_row: usize) -> (usize, Vec<u8>) {
        let term = self.core.term();
        let cursor_x = term.grid().cursor.point.column.0;
        let row = &term.grid()[Line(screen_row as i32)];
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
        (cursor_x, widths)
    }

    /// Returns the visible viewport rows as strings (respecting `display_offset`).
    pub fn visible_lines(&self) -> Vec<String> {
        let term = self.core.term();
        let rows = term.screen_lines();
        let cols = term.columns();
        let offset = self.display_offset.min(term.history_size()) as i32;
        let mut out = Vec::with_capacity(rows);
        for r in 0..rows {
            let grid_line = (r as i32) - offset;
            let row = &term.grid()[Line(grid_line)];
            let mut text = String::new();
            for col in 0..cols {
                let cell = &row[Column(col)];
                let second_half = cell.flags.contains(Flags::WIDE_CHAR_SPACER)
                    && col > 0
                    && row[Column(col - 1)].flags.contains(Flags::WIDE_CHAR);
                let margin_blank =
                    cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) && col + 1 == cols;
                if second_half || margin_blank {
                    continue;
                }
                text.push(if cell.c == '\t' { ' ' } else { cell.c });
                if let Some(extra) = cell.zerowidth() {
                    text.extend(extra.iter());
                }
            }
            out.push(text.trim_end_matches(' ').to_owned());
        }
        out
    }

    /// Builds a baseline AccessKit accessibility snapshot for the pane.
    pub fn a11y_snapshot(&self) -> A11yTerminalSnapshot {
        let (row, col) = self.cursor_point();
        let visible_text = self.visible_lines().join("\n");
        A11yTerminalSnapshot {
            label: format!("Waylode GPUI Terminal ({}x{})", self.cols(), self.rows()),
            rows: self.rows(),
            cols: self.cols(),
            cursor_row_1based: row + 1,
            cursor_col_1based: col + 1,
            scrolled_back: self.is_scrolled_back(),
            visible_text,
            find_bar_open: self.find_bar.open,
            find_match_count: self.find_bar.matches.len(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrollback_defaults_and_bounds_match_waylode_policy() {
        assert_eq!(scrollback_for_session(false, None), 10_000);
        assert_eq!(scrollback_for_session(true, None), 4_000);
        assert_eq!(scrollback_for_session(false, Some(10)), 100);
        assert_eq!(scrollback_for_session(true, Some(999_999)), 50_000);
    }

    #[test]
    fn bottom_pin_guard_anchors_viewport_while_streaming() {
        let mut pane = TerminalPaneState::new(5, 40, false, Some(200));
        for i in 0..20 {
            pane.feed(format!("line-{i:02}\r\n").as_bytes());
        }
        assert_eq!(pane.display_offset(), 0);

        // User scrolls up 5 rows into history.
        pane.scroll_lines(5);
        assert_eq!(pane.display_offset(), 5);
        let anchored_first = pane.visible_lines()[0].clone();

        // New output streams in while scrolled back.
        for i in 20..25 {
            pane.feed(format!("line-{i:02}\r\n").as_bytes());
        }
        assert_eq!(pane.display_offset(), 10);
        assert_eq!(pane.visible_lines()[0], anchored_first);

        // Snapping back to bottom returns to latest output.
        pane.scroll_to_bottom();
        assert_eq!(pane.display_offset(), 0);
        assert!(!pane.is_scrolled_back());
    }

    #[test]
    fn drag_coalesced_select_to_copy_writes_once_on_pointer_up() {
        let mut ctrl = SelectToCopyController::new(true);
        ctrl.on_pointer_down(0);
        assert!(ctrl.on_selection_change(Some("he")).is_none());
        assert!(ctrl.on_selection_change(Some("hello   ")).is_none());
        let copied = ctrl.on_pointer_up(Some("  hello   \n  world\t\t"));
        assert_eq!(copied.as_deref(), Some("  hello\n  world"));
        assert_eq!(ctrl.copied_history().len(), 1);
    }

    #[test]
    fn find_bar_caps_query_and_matches_across_soft_wraps() {
        let mut pane = TerminalPaneState::new(6, 10, false, Some(500));
        // Soft-wrap "foobarbaz12345" across two 10-column rows.
        pane.feed(b"12345678foobarbaz\r\n");

        let long_query = "a".repeat(300);
        pane.find_bar.set_query(&long_query);
        assert_eq!(pane.find_bar.query.chars().count(), SEARCH_QUERY_LIMIT);

        pane.find_bar.set_query("FOOBAR");
        pane.find_bar.set_case_sensitive(false);
        assert_eq!(pane.run_search(), 1);
        let m = pane.find_bar.active_match().unwrap();
        assert_eq!(m.matched_text, "foobar");
        // Starts on row 0 col 8 and wraps to row 1 col 3.
        assert_eq!(m.start, GridPoint { line: 0, col: 8 });
        assert_eq!(m.end, GridPoint { line: 1, col: 3 });

        pane.find_bar.set_case_sensitive(true);
        assert_eq!(pane.run_search(), 0);
    }

    #[test]
    fn unicode11_widths_match_xterm_unicode11_addon() {
        let mut pane = TerminalPaneState::new(4, 40, false, Some(200));
        pane.feed("a🚀b".as_bytes());
        assert_eq!(pane.row_widths_up_to_cursor(0), (4, vec![1, 2, 0, 1]));

        let mut pane2 = TerminalPaneState::new(4, 40, false, Some(200));
        pane2.feed("世界".as_bytes());
        assert_eq!(pane2.row_widths_up_to_cursor(0), (4, vec![2, 0, 2, 0]));

        let mut pane3 = TerminalPaneState::new(4, 40, false, Some(200));
        pane3.feed("𠀀".as_bytes());
        assert_eq!(pane3.row_widths_up_to_cursor(0).0, 2);

        let mut pane4 = TerminalPaneState::new(4, 40, false, Some(200));
        pane4.feed("café".as_bytes());
        assert_eq!(pane4.row_widths_up_to_cursor(0).0, 4);
    }

    #[test]
    fn case_insensitive_search_maps_expanding_unicode_folds_to_original_cells() {
        let mut pane = TerminalPaneState::new(4, 20, false, Some(200));
        // 'İ' (U+0130) expands to "i\u{307}" when lowercased.
        pane.feed("İab\r\n".as_bytes());

        pane.find_bar.set_case_sensitive(false);
        pane.find_bar.set_query("a");
        assert_eq!(pane.run_search(), 1);
        let m = pane.find_bar.active_match().unwrap();
        assert_eq!(m.start, GridPoint { line: 0, col: 1 });
        assert_eq!(m.end, GridPoint { line: 0, col: 1 });
        assert_eq!(m.matched_text, "a");

        pane.find_bar.set_query("İa");
        assert_eq!(pane.run_search(), 1);
        let m2 = pane.find_bar.active_match().unwrap();
        assert_eq!(m2.start, GridPoint { line: 0, col: 0 });
        assert_eq!(m2.end, GridPoint { line: 0, col: 1 });
        assert_eq!(m2.matched_text, "İa");
    }

    #[test]
    fn feed_replay_suppresses_query_replies() {
        let mut pane = TerminalPaneState::new(4, 20, false, Some(200));
        pane.feed_replay(b"replay \x1b[6n\x1b[16t\x1b[c");
        assert_eq!(pane.visible_lines()[0], "replay");
        // Live feed afterward still answers fresh queries normally.
        let replies = pane.feed(b"\x1b[6n");
        assert_eq!(replies, vec![b"\x1b[1;8R".to_vec()]);
    }
}
