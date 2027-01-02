// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Core terminal pane state wrapping `waylode_vt::VtCore` with Stage 1 parity:
//! - Scrollback defaults (10,000 shell / 4,000 agent), 100..50,000 bounds, bottom-pin guard
//! - Selection & normalized copy (trailing-whitespace strip, interior spacing, drag-coalesced copy)
//! - In-pane find bar (256-char query cap, 1,000-match highlight cap, case toggle, soft-wrap search)
//! - Unicode 11 wide/combining cell inspection
//! - Manual IME composition state & baseline AccessKit accessibility metadata

use std::ops::Range;
use std::sync::Arc;

use unicode_width::UnicodeWidthChar;
use waylode_vt::alacritty_terminal::grid::{Dimensions, Row};
use waylode_vt::alacritty_terminal::index::{Column, Line};
use waylode_vt::alacritty_terminal::term::cell::{Cell, Flags};
use waylode_vt::alacritty_terminal::term::TermMode;
use waylode_vt::alacritty_terminal::vte::ansi::{Color, NamedColor};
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

/// 8-bit sRGB color tuple used for resolved terminal cell styling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RgbColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl RgbColor {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// Returns a dimmed (2/3 intensity) variant used for SGR `DIM` and `NamedColor::Dim*`.
    pub const fn dimmed(self) -> Self {
        Self {
            r: ((self.r as u16 * 2) / 3) as u8,
            g: ((self.g as u16 * 2) / 3) as u8,
            b: ((self.b as u16 * 2) / 3) as u8,
        }
    }
}

/// Default GitHub Dark foreground matching [`QueryContext::default`].
pub const DEFAULT_FG: RgbColor = RgbColor::new(0xe6, 0xed, 0xf3);
/// Default GitHub Dark background matching [`QueryContext::default`].
pub const DEFAULT_BG: RgbColor = RgbColor::new(0x0d, 0x11, 0x17);
/// Default cursor accent matching [`QueryContext::default`].
pub const DEFAULT_CURSOR: RgbColor = RgbColor::new(0x58, 0xa6, 0xff);

/// Standard 16-color ANSI palette (GitHub Dark dark-theme values).
pub const ANSI_16_PALETTE: [RgbColor; 16] = [
    RgbColor::new(0x48, 0x4f, 0x58), // 0: Black
    RgbColor::new(0xff, 0x7b, 0x72), // 1: Red
    RgbColor::new(0x3f, 0xb9, 0x50), // 2: Green
    RgbColor::new(0xd2, 0x99, 0x22), // 3: Yellow
    RgbColor::new(0x58, 0xa6, 0xff), // 4: Blue
    RgbColor::new(0xbc, 0x8c, 0xff), // 5: Magenta
    RgbColor::new(0x39, 0xc5, 0xcf), // 6: Cyan
    RgbColor::new(0xb1, 0xba, 0xc4), // 7: White
    RgbColor::new(0x6e, 0x76, 0x81), // 8: Bright Black
    RgbColor::new(0xff, 0xa1, 0x98), // 9: Bright Red
    RgbColor::new(0x56, 0xd3, 0x64), // 10: Bright Green
    RgbColor::new(0xe3, 0xb3, 0x41), // 11: Bright Yellow
    RgbColor::new(0x79, 0xc0, 0xff), // 12: Bright Blue
    RgbColor::new(0xd2, 0xa8, 0xff), // 13: Bright Magenta
    RgbColor::new(0x56, 0xd4, 0xdd), // 14: Bright Cyan
    RgbColor::new(0xf0, 0xf6, 0xfc), // 15: Bright White
];

const fn cube_channel(v: u8) -> u8 {
    if v == 0 {
        0
    } else {
        55 + v * 40
    }
}

/// Resolves an xterm 256-color palette index (0..=255) to sRGB.
pub const fn resolve_indexed_color(idx: u8) -> RgbColor {
    if idx < 16 {
        ANSI_16_PALETTE[idx as usize]
    } else if idx < 232 {
        let cube = idx - 16;
        let r = cube / 36;
        let g = (cube % 36) / 6;
        let b = cube % 6;
        RgbColor::new(cube_channel(r), cube_channel(g), cube_channel(b))
    } else {
        let gray = 8 + (idx - 232) * 10;
        RgbColor::new(gray, gray, gray)
    }
}

/// Resolves an `alacritty_terminal` [`Color`] (`Named`, `Indexed`, or `Spec`) to sRGB.
pub fn resolve_ansi_color(color: Color) -> RgbColor {
    match color {
        Color::Spec(rgb) => RgbColor::new(rgb.r, rgb.g, rgb.b),
        Color::Indexed(idx) => resolve_indexed_color(idx),
        Color::Named(named) => match named {
            NamedColor::Black => ANSI_16_PALETTE[0],
            NamedColor::Red => ANSI_16_PALETTE[1],
            NamedColor::Green => ANSI_16_PALETTE[2],
            NamedColor::Yellow => ANSI_16_PALETTE[3],
            NamedColor::Blue => ANSI_16_PALETTE[4],
            NamedColor::Magenta => ANSI_16_PALETTE[5],
            NamedColor::Cyan => ANSI_16_PALETTE[6],
            NamedColor::White => ANSI_16_PALETTE[7],
            NamedColor::BrightBlack => ANSI_16_PALETTE[8],
            NamedColor::BrightRed => ANSI_16_PALETTE[9],
            NamedColor::BrightGreen => ANSI_16_PALETTE[10],
            NamedColor::BrightYellow => ANSI_16_PALETTE[11],
            NamedColor::BrightBlue => ANSI_16_PALETTE[12],
            NamedColor::BrightMagenta => ANSI_16_PALETTE[13],
            NamedColor::BrightCyan => ANSI_16_PALETTE[14],
            NamedColor::BrightWhite => ANSI_16_PALETTE[15],
            NamedColor::Foreground => DEFAULT_FG,
            NamedColor::BrightForeground => ANSI_16_PALETTE[15],
            NamedColor::Background => DEFAULT_BG,
            NamedColor::Cursor => DEFAULT_CURSOR,
            NamedColor::DimBlack => ANSI_16_PALETTE[0].dimmed(),
            NamedColor::DimRed => ANSI_16_PALETTE[1].dimmed(),
            NamedColor::DimGreen => ANSI_16_PALETTE[2].dimmed(),
            NamedColor::DimYellow => ANSI_16_PALETTE[3].dimmed(),
            NamedColor::DimBlue => ANSI_16_PALETTE[4].dimmed(),
            NamedColor::DimMagenta => ANSI_16_PALETTE[5].dimmed(),
            NamedColor::DimCyan => ANSI_16_PALETTE[6].dimmed(),
            NamedColor::DimWhite => ANSI_16_PALETTE[7].dimmed(),
            NamedColor::DimForeground => DEFAULT_FG.dimmed(),
        },
    }
}

fn is_already_dim_named(color: Color) -> bool {
    matches!(
        color,
        Color::Named(
            NamedColor::DimBlack
                | NamedColor::DimRed
                | NamedColor::DimGreen
                | NamedColor::DimYellow
                | NamedColor::DimBlue
                | NamedColor::DimMagenta
                | NamedColor::DimCyan
                | NamedColor::DimWhite
                | NamedColor::DimForeground
        )
    )
}

/// Resolved text-shaping style for a contiguous run of cells in a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CellStyle {
    pub fg: RgbColor,
    pub bold: bool,
    pub italic: bool,
    pub dim: bool,
    pub underline: bool,
    pub undercurl: bool,
    pub strikeout: bool,
}

/// Resolves a terminal cell's effective foreground style and background color,
/// applying `DIM`, `INVERSE`, and `HIDDEN` in xterm/alacritty order.
pub fn resolve_cell_colors_and_style(cell: &Cell) -> (CellStyle, RgbColor) {
    let flags = cell.flags;
    let mut fg = resolve_ansi_color(cell.fg);
    let mut bg = resolve_ansi_color(cell.bg);

    let dim = flags.contains(Flags::DIM);
    if dim && !is_already_dim_named(cell.fg) {
        fg = fg.dimmed();
    }
    if flags.contains(Flags::INVERSE) {
        std::mem::swap(&mut fg, &mut bg);
    }
    if flags.contains(Flags::HIDDEN) {
        fg = bg;
    }

    let style = CellStyle {
        fg,
        bold: flags.contains(Flags::BOLD),
        italic: flags.contains(Flags::ITALIC),
        dim,
        underline: flags.intersects(Flags::ALL_UNDERLINES),
        undercurl: flags.contains(Flags::UNDERCURL),
        strikeout: flags.contains(Flags::STRIKEOUT),
    };
    (style, bg)
}

/// Fallback monospace cell width in pixels before GPUI font metrics are measured.
pub const DEFAULT_CELL_WIDTH_PX: f32 = 8.0;
/// Fallback monospace cell height in pixels before GPUI font metrics are measured.
pub const DEFAULT_CELL_HEIGHT_PX: f32 = 16.0;

/// A single occupied terminal cell ready for per-cell glyph shaping and placement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StyledCell {
    /// 0-based grid column of this cell's leading origin.
    pub col: usize,
    /// True when this cell occupies two terminal columns (`Flags::WIDE_CHAR`).
    pub is_wide: bool,
    /// Full UTF-8 grapheme text (`cell.c` plus any zero-width combining/ZWJ scalars).
    pub text: String,
    /// Resolved foreground color and text decorations/weight/style.
    pub style: CellStyle,
}

/// A contiguous horizontal background quad for cells whose effective background
/// differs from [`DEFAULT_BG`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackgroundRun {
    pub start_col: usize,
    pub col_len: usize,
    pub color: RgbColor,
}

/// One visible viewport row in a unified styled snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StyledRow {
    pub cells: Vec<StyledCell>,
    pub bg_runs: Vec<BackgroundRun>,
    /// Deterministic 64-bit hash of the row's occupied cells, columns, wide flags,
    /// UTF-8 grapheme text, and foreground/decoration styles.
    pub content_hash: u64,
}

/// Semantic kind of a highlight overlay rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HighlightKind {
    SearchMatch,
    ActiveSearchMatch,
    Selection,
}

/// A visible highlight rectangle clamped to viewport rows and wide-glyph boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HighlightRect {
    /// Visible viewport row (`0..screen_rows`).
    pub row: usize,
    /// Starting grid column (inclusive, `0..screen_cols`).
    pub start_col: usize,
    /// Ending grid column (exclusive, `start_col < end_col <= screen_cols`).
    pub end_col: usize,
    pub kind: HighlightKind,
}

/// Unified single-pass viewport snapshot read from `VtCore::term().grid()`.
///
/// AccessKit text is intentionally omitted here to avoid per-frame string allocations;
/// accessibility queries use [`TerminalPaneState::a11y_snapshot`] on demand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StyledViewportSnapshot {
    pub rows: Vec<StyledRow>,
    pub highlights: Vec<HighlightRect>,
    pub cursor: (usize, usize),
    pub cursor_visible: bool,
    pub screen_rows: usize,
    pub screen_cols: usize,
    pub display_offset: usize,
}

/// Dirty-tracked viewport snapshot sharing immutable [`Arc<StyledRow>`] buffers for
/// unchanged rows so incremental frames incur zero per-cell string allocations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedViewportSnapshot {
    pub rows: Vec<Arc<StyledRow>>,
    /// Per-visible-row monotonic revision counter (bumped only when that row's content changes).
    pub row_revisions: Vec<u64>,
    /// Per-visible-row flag indicating whether the row changed since the previous sync.
    pub dirty_rows: Vec<bool>,
    /// Total number of visible rows that changed since the previous sync.
    pub dirty_row_count: usize,
    pub highlights: Vec<HighlightRect>,
    pub cursor: (usize, usize),
    pub cursor_visible: bool,
    pub screen_rows: usize,
    pub screen_cols: usize,
    pub display_offset: usize,
}

const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

#[inline]
fn fnv_mix_u64(mut hash: u64, value: u64) -> u64 {
    hash ^= value;
    hash.wrapping_mul(FNV_PRIME)
}

#[inline]
fn fnv_mix_style(hash: u64, style: CellStyle) -> u64 {
    let packed: u64 = ((style.fg.r as u64) << 24)
        | ((style.fg.g as u64) << 16)
        | ((style.fg.b as u64) << 8)
        | (u64::from(style.bold) << 6)
        | (u64::from(style.italic) << 5)
        | (u64::from(style.dim) << 4)
        | (u64::from(style.underline) << 3)
        | (u64::from(style.undercurl) << 2)
        | (u64::from(style.strikeout) << 1);
    fnv_mix_u64(hash, packed)
}

/// Computes allocation-free `(content_hash, bg_hash)` for a single grid row.
fn hash_grid_row_content_and_bg(row: &Row<Cell>, screen_cols: usize) -> (u64, u64) {
    let mut content_hash = FNV_OFFSET_BASIS;
    let mut bg_hash = FNV_OFFSET_BASIS;
    let mut prev_wide_bg: Option<RgbColor> = None;

    for col in 0..screen_cols {
        let cell = &row[Column(col)];
        let second_half = cell.flags.contains(Flags::WIDE_CHAR_SPACER)
            && col > 0
            && row[Column(col - 1)].flags.contains(Flags::WIDE_CHAR);
        let margin_blank =
            cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) && col + 1 == screen_cols;

        let (style, effective_bg) = if second_half {
            let bg = prev_wide_bg.unwrap_or_else(|| resolve_cell_colors_and_style(cell).1);
            (
                CellStyle {
                    fg: DEFAULT_FG,
                    bold: false,
                    italic: false,
                    dim: false,
                    underline: false,
                    undercurl: false,
                    strikeout: false,
                },
                bg,
            )
        } else {
            let resolved = resolve_cell_colors_and_style(cell);
            prev_wide_bg = if cell.flags.contains(Flags::WIDE_CHAR) {
                Some(resolved.1)
            } else {
                None
            };
            resolved
        };

        if effective_bg != DEFAULT_BG {
            let bg_packed = ((col as u64) << 24)
                | ((effective_bg.r as u64) << 16)
                | ((effective_bg.g as u64) << 8)
                | (effective_bg.b as u64);
            bg_hash = fnv_mix_u64(bg_hash, bg_packed);
        }

        if !second_half && !margin_blank {
            let base_ch = if cell.c == '\t' || cell.c == '\0' {
                ' '
            } else {
                cell.c
            };
            let has_glyph = base_ch != ' ';
            let has_zw = cell.zerowidth().is_some();
            let has_decor = style.underline || style.strikeout;
            if has_glyph || has_zw || has_decor {
                let is_wide = cell.flags.contains(Flags::WIDE_CHAR);
                content_hash = fnv_mix_u64(content_hash, ((col as u64) << 1) | u64::from(is_wide));
                content_hash = fnv_mix_u64(content_hash, base_ch as u64);
                if let Some(extra) = cell.zerowidth() {
                    content_hash = fnv_mix_u64(content_hash, extra.len() as u64);
                    for &zw in extra {
                        content_hash = fnv_mix_u64(content_hash, zw as u64);
                    }
                }
                content_hash = fnv_mix_style(content_hash, style);
            }
        }
    }

    (content_hash, bg_hash)
}

/// Builds a [`StyledRow`] (cells, coalesced non-default backgrounds, and content hash)
/// from a single `alacritty_terminal` grid row.
fn build_styled_row(row: &Row<Cell>, screen_cols: usize) -> StyledRow {
    let mut bg_runs: Vec<BackgroundRun> = Vec::new();
    let mut cells: Vec<StyledCell> = Vec::new();
    let mut prev_wide_bg: Option<RgbColor> = None;
    let mut content_hash = FNV_OFFSET_BASIS;

    for col in 0..screen_cols {
        let cell = &row[Column(col)];
        let second_half = cell.flags.contains(Flags::WIDE_CHAR_SPACER)
            && col > 0
            && row[Column(col - 1)].flags.contains(Flags::WIDE_CHAR);
        let margin_blank =
            cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) && col + 1 == screen_cols;

        let (style, effective_bg) = if second_half {
            let bg = prev_wide_bg.unwrap_or_else(|| resolve_cell_colors_and_style(cell).1);
            (
                CellStyle {
                    fg: DEFAULT_FG,
                    bold: false,
                    italic: false,
                    dim: false,
                    underline: false,
                    undercurl: false,
                    strikeout: false,
                },
                bg,
            )
        } else {
            let resolved = resolve_cell_colors_and_style(cell);
            prev_wide_bg = if cell.flags.contains(Flags::WIDE_CHAR) {
                Some(resolved.1)
            } else {
                None
            };
            resolved
        };

        if effective_bg != DEFAULT_BG {
            if let Some(last) = bg_runs.last_mut() {
                if last.start_col + last.col_len == col && last.color == effective_bg {
                    last.col_len += 1;
                } else {
                    bg_runs.push(BackgroundRun {
                        start_col: col,
                        col_len: 1,
                        color: effective_bg,
                    });
                }
            } else {
                bg_runs.push(BackgroundRun {
                    start_col: col,
                    col_len: 1,
                    color: effective_bg,
                });
            }
        }

        if !second_half && !margin_blank {
            let base_ch = if cell.c == '\t' || cell.c == '\0' {
                ' '
            } else {
                cell.c
            };

            let has_glyph = base_ch != ' ';
            let has_zw = cell.zerowidth().is_some();
            let has_decor = style.underline || style.strikeout;
            if has_glyph || has_zw || has_decor {
                let is_wide = cell.flags.contains(Flags::WIDE_CHAR);
                content_hash = fnv_mix_u64(content_hash, ((col as u64) << 1) | u64::from(is_wide));
                content_hash = fnv_mix_u64(content_hash, base_ch as u64);
                let mut text = String::new();
                text.push(base_ch);
                if let Some(extra) = cell.zerowidth() {
                    content_hash = fnv_mix_u64(content_hash, extra.len() as u64);
                    for &zw in extra {
                        content_hash = fnv_mix_u64(content_hash, zw as u64);
                        text.push(zw);
                    }
                }
                content_hash = fnv_mix_style(content_hash, style);
                cells.push(StyledCell {
                    col,
                    is_wide,
                    text,
                    style,
                });
            }
        }
    }

    StyledRow {
        cells,
        bg_runs,
        content_hash,
    }
}

/// Per-visible-row dirty tracker and immutable row cache for [`TerminalPaneState`].
struct RowDirtyTracker {
    viewport_dirty: bool,
    synced_rows: usize,
    synced_cols: usize,
    synced_display_offset: usize,
    synced_alt_screen: bool,
    row_content_hashes: Vec<u64>,
    row_bg_hashes: Vec<u64>,
    row_revisions: Vec<u64>,
    cached_rows: Vec<Arc<StyledRow>>,
    last_dirty_rows: Vec<bool>,
    next_revision: u64,
}

impl RowDirtyTracker {
    fn new() -> Self {
        Self {
            viewport_dirty: true,
            synced_rows: 0,
            synced_cols: 0,
            synced_display_offset: 0,
            synced_alt_screen: false,
            row_content_hashes: Vec::new(),
            row_bg_hashes: Vec::new(),
            row_revisions: Vec::new(),
            cached_rows: Vec::new(),
            last_dirty_rows: Vec::new(),
            next_revision: 1,
        }
    }

    #[inline]
    fn mark_dirty(&mut self) {
        self.viewport_dirty = true;
    }

    fn bump_revision(&mut self) -> u64 {
        let rev = self.next_revision;
        self.next_revision = self.next_revision.wrapping_add(1).max(1);
        rev
    }
}

/// Single-scalar Unicode 11 display width fallback aligned with `@xterm/addon-unicode11`
/// (used when DEC Private Mode 2027 is unset).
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

/// Computes the terminal display width (`0`, `1`, or `2`) for a grapheme cluster.
///
/// When `mode_2027` is `true`, delegates to `waylode_vt::grapheme_width` for full
/// Unicode 15+ grapheme clustering (ZWJ, VS16, regional indicators, Fitzpatrick
/// skin-tone modifiers). When `mode_2027` is `false`, falls back to single-scalar
/// Unicode 11 width.
pub fn grapheme_cluster_width(cluster: &str, mode_2027: bool) -> u8 {
    if !mode_2027 {
        return cluster.chars().next().map_or(0, unicode11_char_width);
    }
    waylode_vt::grapheme_width(cluster, true)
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
    pub cell_width_px: f32,
    pub cell_height_px: f32,
    /// Optional status banner (e.g. attach output-loss or session-ended notice).
    pub session_status: Option<String>,
    /// True once the attached daemon session has ended or disconnected.
    pub session_ended: bool,
    row_tracker: RowDirtyTracker,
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
            cell_width_px: DEFAULT_CELL_WIDTH_PX,
            cell_height_px: DEFAULT_CELL_HEIGHT_PX,
            session_status: None,
            session_ended: false,
            row_tracker: RowDirtyTracker::new(),
        }
    }

    pub fn core(&self) -> &VtCore {
        &self.core
    }

    /// Updates the measured floating-point monospace cell dimensions.
    ///
    /// Ignores non-finite or non-positive measurements and returns `true` when
    /// either dimension changed.
    pub fn set_cell_metrics(&mut self, cell_width_px: f32, cell_height_px: f32) -> bool {
        if !cell_width_px.is_finite()
            || !cell_height_px.is_finite()
            || cell_width_px <= 0.0
            || cell_height_px <= 0.0
        {
            return false;
        }
        let width = cell_width_px.max(1.0);
        let height = cell_height_px.max(1.0);
        let changed = self.cell_width_px.to_bits() != width.to_bits()
            || self.cell_height_px.to_bits() != height.to_bits();
        self.cell_width_px = width;
        self.cell_height_px = height;
        changed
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

    /// Returns true when DEC private mode 2004 (`BRACKETED_PASTE`) is enabled.
    pub fn bracketed_paste_mode(&self) -> bool {
        self.core.term().mode().contains(TermMode::BRACKETED_PASTE)
    }

    /// Returns true when DEC private mode 1 (`DECCKM` / `APP_CURSOR`) is enabled.
    pub fn app_cursor_mode(&self) -> bool {
        self.core.term().mode().contains(TermMode::APP_CURSOR)
    }

    /// Returns true when DEC private mode 25 (`DECTCEM` / `SHOW_CURSOR`) is enabled.
    pub fn cursor_visible(&self) -> bool {
        self.core.term().mode().contains(TermMode::SHOW_CURSOR)
    }

    /// Returns true when X10/normal mouse button tracking (mode 1000) is enabled.
    pub fn mouse_report_click(&self) -> bool {
        self.core
            .term()
            .mode()
            .contains(TermMode::MOUSE_REPORT_CLICK)
    }

    /// Returns true when button-event drag mouse tracking (mode 1002) is enabled.
    pub fn mouse_drag(&self) -> bool {
        self.core.term().mode().contains(TermMode::MOUSE_DRAG)
    }

    /// Returns true when any-event motion mouse tracking (mode 1003) is enabled.
    pub fn mouse_motion(&self) -> bool {
        self.core.term().mode().contains(TermMode::MOUSE_MOTION)
    }

    /// Returns true when SGR 1006 extended mouse coordinates (mode 1006) are enabled.
    pub fn sgr_mouse(&self) -> bool {
        self.core.term().mode().contains(TermMode::SGR_MOUSE)
    }

    /// Returns true when any mouse tracking mode (`1000`, `1002`, or `1003`) is active.
    pub fn mouse_reporting_active(&self) -> bool {
        self.core.term().mode().intersects(TermMode::MOUSE_MODE)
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

        if !bytes.is_empty() {
            self.row_tracker.mark_dirty();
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
        if !bytes.is_empty() {
            self.row_tracker.mark_dirty();
        }
    }

    /// Scrolls the viewport by `delta_lines` (positive = scroll up into history,
    /// negative = scroll down toward live output).
    pub fn scroll_lines(&mut self, delta_lines: isize) {
        let prev = self.display_offset;
        if self.is_alt_screen() {
            self.display_offset = 0;
        } else {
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
        if self.display_offset != prev {
            self.row_tracker.mark_dirty();
        }
    }

    /// Scrolls the viewport by `delta_pages` full screen pages (positive = up into history,
    /// negative = down toward live output). Leaves the alternate screen untouched.
    pub fn scroll_page(&mut self, delta_pages: isize) {
        if self.is_alt_screen() {
            if self.display_offset != 0 {
                self.display_offset = 0;
                self.row_tracker.mark_dirty();
            }
            return;
        }
        let page = self.rows().max(1) as isize;
        self.scroll_lines(delta_pages.saturating_mul(page));
    }

    /// Snaps the viewport back to the bottom (live output).
    pub fn scroll_to_bottom(&mut self) {
        if self.display_offset != 0 {
            self.display_offset = 0;
            self.row_tracker.mark_dirty();
        }
    }

    /// Adjusts `display_offset` so `grid_line` (negative in scrollback, `0..rows` on screen)
    /// is visible inside the viewport. Leaves `display_offset` unchanged if already visible.
    pub fn scroll_to_grid_line(&mut self, grid_line: i32) {
        let prev = self.display_offset;
        if self.is_alt_screen() {
            self.display_offset = 0;
        } else {
            let rows = self.rows() as i32;
            if rows <= 0 {
                return;
            }
            let history = self.history_size();
            let offset = self.display_offset.min(history) as i32;
            let vis_top = -offset;
            let vis_bottom = rows - 1 - offset;
            if grid_line >= vis_top && grid_line <= vis_bottom {
                return;
            }
            let target_offset = (rows / 2) - grid_line;
            self.display_offset = target_offset.clamp(0, history as i32) as usize;
        }
        if self.display_offset != prev {
            self.row_tracker.mark_dirty();
        }
    }

    /// Scrolls the viewport if needed so the active find-bar match is visible.
    pub fn scroll_to_active_match(&mut self) {
        if let Some(m) = self.find_bar.active_match() {
            let line = m.start.line;
            self.scroll_to_grid_line(line);
        }
    }

    /// Advances to the next find-bar match and scrolls it into view if off-screen.
    pub fn find_next_match(&mut self) -> Option<SearchMatch> {
        let matched = self.find_bar.find_next().cloned();
        if let Some(ref m) = matched {
            self.scroll_to_grid_line(m.start.line);
        }
        matched
    }

    /// Moves to the previous find-bar match and scrolls it into view if off-screen.
    pub fn find_previous_match(&mut self) -> Option<SearchMatch> {
        let matched = self.find_bar.find_previous().cloned();
        if let Some(ref m) = matched {
            self.scroll_to_grid_line(m.start.line);
        }
        matched
    }

    /// Resizes the terminal grid and clamps `display_offset` to the new history size.
    pub fn resize(&mut self, rows: usize, cols: usize) {
        self.core.resize(rows, cols);
        self.display_offset = self.display_offset.min(self.history_size());
        self.row_tracker.mark_dirty();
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
            mode_2027: self.core.grapheme_clustering(),
            ..QueryContext::default()
        }
    }

    /// Returns whether DEC Private Mode 2027 (Unicode grapheme clustering) is currently active.
    pub fn mode_2027_enabled(&self) -> bool {
        self.core.grapheme_clustering()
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

    /// Returns the `[start_line, end_line]` grid row bounds of the logical line
    /// containing `grid_line`, expanding across soft-wrapped (`WRAPLINE`) rows.
    fn logical_line_bounds(&self, grid_line: i32) -> (i32, i32) {
        let term = self.core.term();
        let cols = term.columns();
        let top = -(term.history_size() as i32);
        let bottom = (term.screen_lines() as i32) - 1;
        let clamped = grid_line.clamp(top, bottom);
        if cols == 0 {
            return (clamped, clamped);
        }

        let grid = term.grid();
        let mut start_line = clamped;
        while start_line > top
            && grid[Line(start_line - 1)][Column(cols - 1)]
                .flags
                .contains(Flags::WRAPLINE)
        {
            start_line -= 1;
        }

        let mut end_line = clamped;
        while end_line < bottom
            && grid[Line(end_line)][Column(cols - 1)]
                .flags
                .contains(Flags::WRAPLINE)
        {
            end_line += 1;
        }

        (start_line, end_line)
    }

    /// Returns a selection range covering the full logical line at `pt`,
    /// expanding across soft-wrapped (`WRAPLINE`) rows.
    pub fn logical_line_selection_at(&self, pt: GridPoint) -> SelectionRange {
        let cols = self.cols();
        if cols == 0 || self.rows() == 0 {
            return SelectionRange::ordered(pt, pt);
        }
        let (start_line, end_line) = self.logical_line_bounds(pt.line);
        SelectionRange {
            start: GridPoint {
                line: start_line,
                col: 0,
            },
            end: GridPoint {
                line: end_line,
                col: cols - 1,
            },
        }
    }

    /// Returns a selection range covering the word (or contiguous whitespace/delimiter
    /// token) under `pt`, supporting soft-wrapped logical lines and wide glyphs.
    pub fn word_selection_at(&self, pt: GridPoint) -> SelectionRange {
        let cols = self.cols();
        if cols == 0 || self.rows() == 0 {
            return SelectionRange::ordered(pt, pt);
        }

        let term = self.core.term();
        let grid = term.grid();
        let (start_line, end_line) = self.logical_line_bounds(pt.line);
        let target_line = pt.line.clamp(start_line, end_line);
        let target_col = pt.col.min(cols - 1);

        let mut cells: Vec<(char, GridPoint)> = Vec::new();
        let mut target_idx: Option<usize> = None;

        for line_idx in start_line..=end_line {
            let row = &grid[Line(line_idx)];
            for col in 0..cols {
                let cell = &row[Column(col)];
                let second_half = cell.flags.contains(Flags::WIDE_CHAR_SPACER)
                    && col > 0
                    && row[Column(col - 1)].flags.contains(Flags::WIDE_CHAR);
                let margin_blank =
                    cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) && col + 1 == cols;
                if second_half {
                    if line_idx == target_line && col == target_col && !cells.is_empty() {
                        target_idx = Some(cells.len() - 1);
                    }
                    continue;
                }
                if margin_blank {
                    continue;
                }
                let idx = cells.len();
                let ch = if cell.c == '\t' { ' ' } else { cell.c };
                cells.push((
                    ch,
                    GridPoint {
                        line: line_idx,
                        col,
                    },
                ));
                if line_idx == target_line && col == target_col {
                    target_idx = Some(idx);
                }
            }
        }

        let Some(idx) = target_idx else {
            return SelectionRange::ordered(pt, pt);
        };

        #[derive(Clone, Copy, PartialEq, Eq)]
        enum CharClass {
            Whitespace,
            Word,
            Delimiter,
        }

        fn classify(ch: char) -> CharClass {
            if ch.is_whitespace() {
                CharClass::Whitespace
            } else if matches!(
                ch,
                ',' | '│'
                    | '`'
                    | '|'
                    | ':'
                    | '"'
                    | '\''
                    | '('
                    | ')'
                    | '['
                    | ']'
                    | '{'
                    | '}'
                    | '<'
                    | '>'
                    | ';'
            ) {
                CharClass::Delimiter
            } else {
                CharClass::Word
            }
        }

        let target_class = classify(cells[idx].0);
        let mut left = idx;
        while left > 0 && classify(cells[left - 1].0) == target_class {
            left -= 1;
        }
        let mut right = idx;
        while right + 1 < cells.len() && classify(cells[right + 1].0) == target_class {
            right += 1;
        }

        SelectionRange::ordered(cells[left].1, cells[right].1)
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
            self.scroll_to_active_match();
        }
        self.find_bar.matches.len()
    }

    /// Returns cell widths (`0`, `1`, or `2`) on `screen_row` from column `0..cursor_x`
    /// using the shared grapheme-cluster width helper and grid flags (for Unicode 15+ /
    /// Mode 2027 parity verification against `@xterm/xterm` + `UnicodeGraphemesAddon`).
    pub fn row_widths_up_to_cursor(&self, screen_row: usize) -> (usize, Vec<u8>) {
        let term = self.core.term();
        let mode_2027 = self.core.grapheme_clustering();
        let cursor_x = term.grid().cursor.point.column.0;
        let row = &term.grid()[Line(screen_row as i32)];
        let mut widths = Vec::with_capacity(cursor_x);
        let mut cluster = String::new();
        for col in 0..cursor_x {
            let cell = &row[Column(col)];
            let w = if cell.flags.contains(Flags::WIDE_CHAR) {
                2
            } else if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                0
            } else {
                cluster.clear();
                cluster.push(cell.c);
                if let Some(extra) = cell.zerowidth() {
                    cluster.extend(extra.iter());
                }
                grapheme_cluster_width(&cluster, mode_2027).max(1)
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

    /// Collects visible selection and find-bar highlight rectangles clamped to viewport
    /// rows and wide-glyph boundaries.
    fn collect_visible_highlights(
        &self,
        screen_rows: usize,
        screen_cols: usize,
        offset_i32: i32,
    ) -> Vec<HighlightRect> {
        let grid = self.core.term().grid();
        let vis_top = -offset_i32;
        let vis_bottom = (screen_rows as i32) - 1 - offset_i32;
        let mut highlights = Vec::new();
        let push_range_highlights = |highlights: &mut Vec<HighlightRect>,
                                     start: GridPoint,
                                     end: GridPoint,
                                     kind: HighlightKind| {
            if screen_rows == 0 || screen_cols == 0 || end.line < vis_top || start.line > vis_bottom
            {
                return;
            }
            let line_start = start.line.max(vis_top);
            let line_end = end.line.min(vis_bottom);
            for grid_line in line_start..=line_end {
                let vis_row = (grid_line + offset_i32) as usize;
                let mut col_start = if grid_line == start.line {
                    start.col.min(screen_cols - 1)
                } else {
                    0
                };
                let mut col_end_inc = if grid_line == end.line {
                    end.col.min(screen_cols - 1)
                } else {
                    screen_cols - 1
                };
                if col_start > col_end_inc {
                    continue;
                }

                let row = &grid[Line(grid_line)];
                if col_start > 0
                    && row[Column(col_start)]
                        .flags
                        .contains(Flags::WIDE_CHAR_SPACER)
                    && row[Column(col_start - 1)].flags.contains(Flags::WIDE_CHAR)
                {
                    col_start -= 1;
                }
                if col_end_inc + 1 < screen_cols
                    && row[Column(col_end_inc)].flags.contains(Flags::WIDE_CHAR)
                    && row[Column(col_end_inc + 1)]
                        .flags
                        .contains(Flags::WIDE_CHAR_SPACER)
                {
                    col_end_inc += 1;
                }

                highlights.push(HighlightRect {
                    row: vis_row,
                    start_col: col_start,
                    end_col: col_end_inc + 1,
                    kind,
                });
            }
        };

        if self.find_bar.open {
            for (idx, m) in self.find_bar.matches.iter().enumerate() {
                let kind = if self.find_bar.active_index == Some(idx) {
                    HighlightKind::ActiveSearchMatch
                } else {
                    HighlightKind::SearchMatch
                };
                push_range_highlights(&mut highlights, m.start, m.end, kind);
            }
        }

        if let Some(sel) = self.selection {
            push_range_highlights(
                &mut highlights,
                sel.start,
                sel.end,
                HighlightKind::Selection,
            );
        }

        highlights
    }

    /// Synchronizes per-row content/background hashes and cached [`Arc<StyledRow>`]
    /// entries for all visible rows, rebuilding only rows whose content or background
    /// changed since the previous sync.
    ///
    /// Returns the number of visible rows that changed.
    pub fn sync_dirty_rows(&mut self) -> usize {
        let term = self.core.term();
        let grid = term.grid();
        let screen_rows = term.screen_lines();
        let screen_cols = term.columns();
        let offset = self.display_offset.min(term.history_size());
        let offset_i32 = offset as i32;
        let alt_screen = term.mode().contains(TermMode::ALT_SCREEN);

        let geometry_changed = screen_rows != self.row_tracker.synced_rows
            || screen_cols != self.row_tracker.synced_cols
            || self.row_tracker.cached_rows.len() != screen_rows;
        let viewport_shifted = offset != self.row_tracker.synced_display_offset
            || alt_screen != self.row_tracker.synced_alt_screen;

        if !self.row_tracker.viewport_dirty && !geometry_changed && !viewport_shifted {
            self.row_tracker.last_dirty_rows.fill(false);
            return 0;
        }

        if geometry_changed {
            self.row_tracker.row_content_hashes.clear();
            self.row_tracker.row_bg_hashes.clear();
            self.row_tracker.row_revisions.clear();
            self.row_tracker.cached_rows.clear();
            self.row_tracker.last_dirty_rows.clear();
            self.row_tracker.row_content_hashes.reserve(screen_rows);
            self.row_tracker.row_bg_hashes.reserve(screen_rows);
            self.row_tracker.row_revisions.reserve(screen_rows);
            self.row_tracker.cached_rows.reserve(screen_rows);
            self.row_tracker.last_dirty_rows.reserve(screen_rows);

            for r in 0..screen_rows {
                let grid_line = (r as i32) - offset_i32;
                let row = &grid[Line(grid_line)];
                let (content_hash, bg_hash) = hash_grid_row_content_and_bg(row, screen_cols);
                let styled = Arc::new(build_styled_row(row, screen_cols));
                debug_assert_eq!(styled.content_hash, content_hash);
                let rev = self.row_tracker.bump_revision();
                self.row_tracker.row_content_hashes.push(content_hash);
                self.row_tracker.row_bg_hashes.push(bg_hash);
                self.row_tracker.row_revisions.push(rev);
                self.row_tracker.cached_rows.push(styled);
                self.row_tracker.last_dirty_rows.push(true);
            }

            self.row_tracker.synced_rows = screen_rows;
            self.row_tracker.synced_cols = screen_cols;
            self.row_tracker.synced_display_offset = offset;
            self.row_tracker.synced_alt_screen = alt_screen;
            self.row_tracker.viewport_dirty = false;
            return screen_rows;
        }

        let mut dirty_count = 0usize;
        for r in 0..screen_rows {
            let grid_line = (r as i32) - offset_i32;
            let row = &grid[Line(grid_line)];
            let (content_hash, bg_hash) = hash_grid_row_content_and_bg(row, screen_cols);
            let changed = content_hash != self.row_tracker.row_content_hashes[r]
                || bg_hash != self.row_tracker.row_bg_hashes[r];
            self.row_tracker.last_dirty_rows[r] = changed;
            if changed {
                let styled = Arc::new(build_styled_row(row, screen_cols));
                debug_assert_eq!(styled.content_hash, content_hash);
                let rev = self.row_tracker.bump_revision();
                self.row_tracker.row_content_hashes[r] = content_hash;
                self.row_tracker.row_bg_hashes[r] = bg_hash;
                self.row_tracker.row_revisions[r] = rev;
                self.row_tracker.cached_rows[r] = styled;
                dirty_count += 1;
            }
        }

        self.row_tracker.synced_display_offset = offset;
        self.row_tracker.synced_alt_screen = alt_screen;
        self.row_tracker.viewport_dirty = false;
        dirty_count
    }

    /// Returns the current per-visible-row revision numbers after syncing dirty rows.
    pub fn row_revisions(&mut self) -> &[u64] {
        let _ = self.sync_dirty_rows();
        &self.row_tracker.row_revisions
    }

    /// Builds a dirty-tracked viewport snapshot that reuses immutable [`Arc<StyledRow>`]
    /// buffers for unchanged rows (zero per-cell string allocations on static rows) and
    /// omits eager AccessKit text construction.
    pub fn cached_viewport_snapshot(&mut self) -> CachedViewportSnapshot {
        let dirty_row_count = self.sync_dirty_rows();
        let term = self.core.term();
        let grid = term.grid();
        let screen_rows = term.screen_lines();
        let screen_cols = term.columns();
        let offset = self.display_offset.min(term.history_size());
        let highlights = self.collect_visible_highlights(screen_rows, screen_cols, offset as i32);
        let cursor_pt = grid.cursor.point;
        let cursor = (cursor_pt.line.0.max(0) as usize, cursor_pt.column.0);
        let cursor_visible = term.mode().contains(TermMode::SHOW_CURSOR);

        CachedViewportSnapshot {
            rows: self.row_tracker.cached_rows.clone(),
            row_revisions: self.row_tracker.row_revisions.clone(),
            dirty_rows: self.row_tracker.last_dirty_rows.clone(),
            dirty_row_count,
            highlights,
            cursor,
            cursor_visible,
            screen_rows,
            screen_cols,
            display_offset: offset,
        }
    }

    /// Builds a unified styled snapshot of the visible viewport in a single pass
    /// over `VtCore::term().grid()`, including occupied cells, non-default background
    /// quads, selection & search-match highlight rectangles, and cursor coordinates.
    pub fn styled_viewport_snapshot(&self) -> StyledViewportSnapshot {
        let term = self.core.term();
        let grid = term.grid();
        let screen_rows = term.screen_lines();
        let screen_cols = term.columns();
        let offset = self.display_offset.min(term.history_size());
        let offset_i32 = offset as i32;

        let mut styled_rows = Vec::with_capacity(screen_rows);
        for r in 0..screen_rows {
            let grid_line = (r as i32) - offset_i32;
            let row = &grid[Line(grid_line)];
            styled_rows.push(build_styled_row(row, screen_cols));
        }

        let highlights = self.collect_visible_highlights(screen_rows, screen_cols, offset_i32);
        let cursor_pt = grid.cursor.point;
        let cursor = (cursor_pt.line.0.max(0) as usize, cursor_pt.column.0);
        let cursor_visible = term.mode().contains(TermMode::SHOW_CURSOR);

        StyledViewportSnapshot {
            rows: styled_rows,
            highlights,
            cursor,
            cursor_visible,
            screen_rows,
            screen_cols,
            display_offset: offset,
        }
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

    #[test]
    fn styled_snapshot_resolves_ansi16_256_truecolor_and_per_cell_entries() {
        let mut pane = TerminalPaneState::new(6, 60, false, Some(200));
        // Row 0: ANSI 16 Red fg + Green bg, then 256-color index 196 (cube red) + grayscale 240,
        // then 24-bit RGB truecolor fg (12, 34, 56) & bg (78, 90, 123).
        pane.feed(
            b"\x1b[31;42mRED\x1b[38;5;196;48;5;240mC256\x1b[38;2;12;34;56;48;2;78;90;123mRGB\x1b[0m\r\n",
        );
        // Row 1: BOLD, ITALIC, DIM, UNDERLINE, STRIKEOUT, INVERSE.
        pane.feed(b"\x1b[1mBO\x1b[0;3mIT\x1b[0;2mDM\x1b[0;4mUL\x1b[0;9mST\x1b[0;7mIV\x1b[0m\r\n");
        // Row 2: Wide glyph + combining mark with style switch after wide glyph.
        pane.feed("a🚀\x1b[32mé\u{0301}z\x1b[0m".as_bytes());

        let snap = pane.styled_viewport_snapshot();

        // Row 0 checks: 10 per-cell entries with exact columns and resolved colors, plus 3 background runs.
        let r0 = &snap.rows[0];
        let r0_text: String = r0.cells.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(r0_text, "REDC256RGB");
        assert_eq!(r0.cells.len(), 10);
        for (idx, cell) in r0.cells.iter().enumerate() {
            assert_eq!(cell.col, idx);
            assert!(!cell.is_wide);
        }
        assert_eq!(r0.cells[0].style.fg, ANSI_16_PALETTE[1]);
        assert_eq!(r0.cells[3].style.fg, resolve_indexed_color(196));
        assert_eq!(r0.cells[7].style.fg, RgbColor::new(12, 34, 56));

        assert_eq!(r0.bg_runs.len(), 3);
        assert_eq!(
            r0.bg_runs[0],
            BackgroundRun {
                start_col: 0,
                col_len: 3,
                color: ANSI_16_PALETTE[2],
            }
        );
        assert_eq!(
            r0.bg_runs[1],
            BackgroundRun {
                start_col: 3,
                col_len: 4,
                color: resolve_indexed_color(240),
            }
        );
        assert_eq!(
            r0.bg_runs[2],
            BackgroundRun {
                start_col: 7,
                col_len: 3,
                color: RgbColor::new(78, 90, 123),
            }
        );

        // Row 1 checks: SGR flags per cell.
        let r1 = &snap.rows[1];
        let r1_text: String = r1.cells.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(r1_text, "BOITDMULSTIV");
        assert_eq!(r1.cells.len(), 12);
        assert!(r1.cells[0].style.bold);
        assert!(r1.cells[2].style.italic);
        assert!(r1.cells[4].style.dim);
        assert_eq!(r1.cells[4].style.fg, DEFAULT_FG.dimmed());
        assert!(r1.cells[6].style.underline);
        assert!(r1.cells[8].style.strikeout);
        // INVERSE swaps DEFAULT_FG and DEFAULT_BG.
        assert_eq!(r1.cells[10].style.fg, DEFAULT_BG);
        assert_eq!(
            r1.bg_runs,
            vec![BackgroundRun {
                start_col: 10,
                col_len: 2,
                color: DEFAULT_FG,
            }]
        );

        // Row 2 checks: Wide glyph occupies col 1 (is_wide = true), skipping spacer col 2,
        // so the combining mark grapheme starts at exact col 3 and 'z' at col 4.
        let r2 = &snap.rows[2];
        assert_eq!(r2.cells.len(), 4);
        assert_eq!(r2.cells[0].col, 0);
        assert_eq!(r2.cells[0].text, "a");
        assert!(!r2.cells[0].is_wide);
        assert_eq!(r2.cells[1].col, 1);
        assert_eq!(r2.cells[1].text, "🚀");
        assert!(r2.cells[1].is_wide);
        assert_eq!(r2.cells[2].col, 3);
        assert_eq!(r2.cells[2].text, "é\u{0301}");
        assert!(!r2.cells[2].is_wide);
        assert_eq!(r2.cells[2].style.fg, ANSI_16_PALETTE[2]);
        assert_eq!(r2.cells[3].col, 4);
        assert_eq!(r2.cells[3].text, "z");
        assert_eq!(r2.cells[3].style.fg, ANSI_16_PALETTE[2]);

        // Clean AccessKit visible text is served on demand via a11y_snapshot().
        let a11y = pane.a11y_snapshot();
        let a11y_rows: Vec<&str> = a11y.visible_text.lines().collect();
        assert_eq!(a11y_rows[0], "REDC256RGB");
        assert_eq!(a11y_rows[1], "BOITDMULSTIV");
        assert_eq!(a11y_rows[2], "a🚀é\u{0301}z");
    }

    #[test]
    fn styled_snapshot_preserves_exact_columns_for_spaces_cjk_zwj_and_decorated_spaces() {
        let mut pane = TerminalPaneState::new(4, 30, false, Some(200));
        // Row 0: spaces between glyphs are omitted from StyledCell list while column indices stay exact.
        pane.feed("A  世界  e\u{0301} \x1b[4m \x1b[0m Z".as_bytes());

        let snap = pane.styled_viewport_snapshot();
        let r0 = &snap.rows[0];
        let cols_and_text: Vec<(usize, bool, &str)> = r0
            .cells
            .iter()
            .map(|c| (c.col, c.is_wide, c.text.as_str()))
            .collect();
        assert_eq!(
            cols_and_text,
            vec![
                (0, false, "A"),
                (3, true, "世"),
                (5, true, "界"),
                (9, false, "e\u{0301}"),
                (11, false, " "), // underlined space is preserved
                (13, false, "Z"),
            ]
        );
        assert!(r0.cells[4].style.underline);
        // Clean AccessKit visible text retains interior spaces.
        assert_eq!(
            pane.a11y_snapshot().visible_text.lines().next(),
            Some("A  世界  e\u{0301}   Z")
        );
    }

    #[test]
    fn set_cell_metrics_updates_floating_point_metrics_and_xtwinops_context() {
        let mut pane = TerminalPaneState::new(24, 80, false, Some(200));
        assert_eq!(pane.cell_width_px, DEFAULT_CELL_WIDTH_PX);
        assert_eq!(pane.cell_height_px, DEFAULT_CELL_HEIGHT_PX);

        assert!(!pane.set_cell_metrics(f32::NAN, 16.0));
        assert!(!pane.set_cell_metrics(8.0, 0.0));
        assert!(!pane.set_cell_metrics(-4.0, 16.0));

        assert!(pane.set_cell_metrics(7.8, 15.6));
        assert!(!pane.set_cell_metrics(7.8, 15.6));
        assert_eq!(pane.cell_width_px, 7.8);
        assert_eq!(pane.cell_height_px, 15.6);

        let ctx = pane.query_context();
        assert_eq!(ctx.cell_width_px, 7.8);
        assert_eq!(ctx.cell_height_px, 15.6);

        let replies = pane.feed(b"\x1b[14t\x1b[16t");
        assert_eq!(
            replies,
            vec![b"\x1b[4;374;624t".to_vec(), b"\x1b[6;16;8t".to_vec()]
        );
    }

    #[test]
    fn find_next_and_previous_scroll_offscreen_scrollback_matches_into_view() {
        let mut pane = TerminalPaneState::new(4, 30, false, Some(200));
        // Push 20 lines so early lines sit deep in scrollback.
        pane.feed(b"needle-first\r\n");
        for i in 0..16 {
            pane.feed(format!("filler-{i:02}\r\n").as_bytes());
        }
        pane.feed(b"needle-last\r\n");
        assert_eq!(pane.display_offset(), 0);

        pane.find_bar.open();
        pane.find_bar.set_query("needle");
        assert_eq!(pane.run_search(), 2);

        // run_search activates match 0 ("needle-first" in scrollback) and scrolls it into view.
        let m0 = pane.find_bar.active_match().unwrap().clone();
        assert!(m0.start.line < 0);
        assert!(pane.display_offset() > 0);
        let vis_top = -(pane.display_offset() as i32);
        let vis_bottom = (pane.rows() as i32) - 1 - (pane.display_offset() as i32);
        assert!(m0.start.line >= vis_top && m0.start.line <= vis_bottom);

        // find_next_match jumps to match 1 ("needle-last" near live screen) and scrolls back down.
        let m1 = pane.find_next_match().unwrap();
        let vis_top = -(pane.display_offset() as i32);
        let vis_bottom = (pane.rows() as i32) - 1 - (pane.display_offset() as i32);
        assert!(m1.start.line >= vis_top && m1.start.line <= vis_bottom);

        // find_previous_match jumps back to match 0 in scrollback and updates display_offset.
        let m0_again = pane.find_previous_match().unwrap();
        assert_eq!(m0_again.start, m0.start);
        assert!(pane.display_offset() > 0);
        let vis_top = -(pane.display_offset() as i32);
        let vis_bottom = (pane.rows() as i32) - 1 - (pane.display_offset() as i32);
        assert!(m0_again.start.line >= vis_top && m0_again.start.line <= vis_bottom);
    }

    #[test]
    fn highlight_geometry_clamps_to_visible_rows_and_wide_glyph_boundaries() {
        let mut pane = TerminalPaneState::new(3, 12, false, Some(200));
        // Push 4 lines into scrollback + 3 on screen.
        for i in 0..4 {
            pane.feed(format!("old-{i}\r\n").as_bytes());
        }
        // Visible row 0: "a🚀b" -> 'a' at col 0, '🚀' at col 1 (wide) + col 2 (spacer), 'b' at col 3.
        pane.feed("a🚀b\r\n".as_bytes());
        pane.feed(b"second-row\r\n");

        // Selection starting in off-screen scrollback (-3, 0) and ending on col 1 ('🚀' leading cell).
        pane.set_selection(Some(SelectionRange::ordered(
            GridPoint { line: -3, col: 0 },
            GridPoint { line: 0, col: 1 },
        )));
        // Also open find bar searching for "🚀" so we verify search-match wide expansion.
        pane.find_bar.open();
        pane.find_bar.set_query("🚀");
        assert_eq!(pane.run_search(), 1);
        pane.scroll_to_bottom();

        let snap = pane.styled_viewport_snapshot();
        // Active search match for "🚀" must expand to cover both cols 1..3.
        assert!(snap.highlights.contains(&HighlightRect {
            row: 0,
            start_col: 1,
            end_col: 3,
            kind: HighlightKind::ActiveSearchMatch,
        }));
        // Selection clamped to visible row 0 must start at col 0 and expand end_col to 3 (covering 🚀).
        assert!(snap.highlights.contains(&HighlightRect {
            row: 0,
            start_col: 0,
            end_col: 3,
            kind: HighlightKind::Selection,
        }));

        // Selection starting on the trailing spacer (col 2) must expand start_col left to col 1.
        pane.set_selection(Some(SelectionRange::ordered(
            GridPoint { line: 0, col: 2 },
            GridPoint { line: 0, col: 3 },
        )));
        let snap2 = pane.styled_viewport_snapshot();
        assert!(snap2.highlights.contains(&HighlightRect {
            row: 0,
            start_col: 1,
            end_col: 4,
            kind: HighlightKind::Selection,
        }));
    }

    #[test]
    fn term_mode_queries_and_cursor_visibility_track_dec_private_modes() {
        let mut pane = TerminalPaneState::new(6, 40, false, Some(200));

        // Defaults: cursor visible, bracketed paste/app cursor/mouse reporting off.
        assert!(pane.cursor_visible());
        assert!(pane.styled_viewport_snapshot().cursor_visible);
        assert!(!pane.bracketed_paste_mode());
        assert!(!pane.app_cursor_mode());
        assert!(!pane.mouse_report_click());
        assert!(!pane.mouse_drag());
        assert!(!pane.mouse_motion());
        assert!(!pane.sgr_mouse());
        assert!(!pane.mouse_reporting_active());

        // Hide cursor (CSI ?25l) -> cursor_visible becomes false in state & snapshot.
        pane.feed(b"\x1b[?25l");
        assert!(!pane.cursor_visible());
        assert!(!pane.styled_viewport_snapshot().cursor_visible);

        // Show cursor (CSI ?25h).
        pane.feed(b"\x1b[?25h");
        assert!(pane.cursor_visible());
        assert!(pane.styled_viewport_snapshot().cursor_visible);

        // Bracketed paste (CSI ?2004h / l) and DECCKM (CSI ?1h / l).
        pane.feed(b"\x1b[?2004h\x1b[?1h");
        assert!(pane.bracketed_paste_mode());
        assert!(pane.app_cursor_mode());
        pane.feed(b"\x1b[?2004l\x1b[?1l");
        assert!(!pane.bracketed_paste_mode());
        assert!(!pane.app_cursor_mode());

        // Mouse modes: click (1000), drag (1002), motion (1003), SGR (1006).
        pane.feed(b"\x1b[?1000h\x1b[?1006h");
        assert!(pane.mouse_report_click());
        assert!(pane.sgr_mouse());
        assert!(pane.mouse_reporting_active());

        pane.feed(b"\x1b[?1002h");
        assert!(pane.mouse_drag());
        assert!(pane.mouse_reporting_active());

        pane.feed(b"\x1b[?1003h");
        assert!(pane.mouse_motion());
        assert!(pane.mouse_reporting_active());

        pane.feed(b"\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l");
        assert!(!pane.mouse_report_click());
        assert!(!pane.mouse_drag());
        assert!(!pane.mouse_motion());
        assert!(!pane.sgr_mouse());
        assert!(!pane.mouse_reporting_active());
    }

    #[test]
    fn scroll_page_scrolls_primary_screen_and_leaves_alt_screen_untouched() {
        let mut pane = TerminalPaneState::new(5, 30, false, Some(200));
        for i in 0..20 {
            pane.feed(format!("line-{i:02}\r\n").as_bytes());
        }
        assert_eq!(pane.display_offset(), 0);

        // Page up scrolls by one viewport page (5 rows).
        pane.scroll_page(1);
        assert_eq!(pane.display_offset(), 5);
        pane.scroll_page(1);
        assert_eq!(pane.display_offset(), 10);

        // Page down scrolls back down by 5 rows.
        pane.scroll_page(-1);
        assert_eq!(pane.display_offset(), 5);
        pane.scroll_page(-1);
        assert_eq!(pane.display_offset(), 0);

        // Enter alternate screen (CSI ?1049h) -> scroll_page leaves display_offset at 0.
        pane.feed(b"\x1b[?1049hAlt screen content");
        assert!(pane.is_alt_screen());
        pane.scroll_page(1);
        assert_eq!(pane.display_offset(), 0);
        pane.scroll_page(-1);
        assert_eq!(pane.display_offset(), 0);
    }

    #[test]
    fn word_and_logical_line_selection_handle_paths_and_soft_wraps() {
        // 12 columns wide so long lines soft-wrap with WRAPLINE.
        let mut pane = TerminalPaneState::new(6, 12, false, Some(200));
        // Row 0..1 soft-wrapped: "open src/main.rs now" (20 chars -> 12 + 8).
        pane.feed(b"open src/main.rs now\r\n");
        // Row 2: standalone line.
        pane.feed(b"plain line\r\n");

        // Double-click inside "src/main.rs" (which wraps across row 0 col 5..11 and row 1 col 0..3).
        let word_range = pane.word_selection_at(GridPoint { line: 0, col: 7 });
        assert_eq!(pane.extract_selection(word_range), "src/main.rs");

        // Double-click on the wrapped tail of "src/main.rs" on row 1 selects the exact same word.
        let word_range_tail = pane.word_selection_at(GridPoint { line: 1, col: 1 });
        assert_eq!(word_range_tail, word_range);
        assert_eq!(pane.extract_selection(word_range_tail), "src/main.rs");

        // Double-click on "open" selects only "open".
        let open_range = pane.word_selection_at(GridPoint { line: 0, col: 1 });
        assert_eq!(pane.extract_selection(open_range), "open");

        // Triple-click on row 1 selects the entire soft-wrapped logical line (rows 0..=1).
        let line_range = pane.logical_line_selection_at(GridPoint { line: 1, col: 2 });
        assert_eq!(line_range.start, GridPoint { line: 0, col: 0 });
        assert_eq!(line_range.end, GridPoint { line: 1, col: 11 });
        assert_eq!(pane.extract_selection(line_range), "open src/main.rs now");

        // Triple-click on non-wrapped row 2 selects only row 2.
        let plain_range = pane.logical_line_selection_at(GridPoint { line: 2, col: 3 });
        assert_eq!(plain_range.start, GridPoint { line: 2, col: 0 });
        assert_eq!(plain_range.end, GridPoint { line: 2, col: 11 });
        assert_eq!(pane.extract_selection(plain_range), "plain line");
    }

    #[test]
    fn search_selection_and_a11y_align_on_mixed_ligatures_cjk_and_zwj_emoji() {
        let mut pane = TerminalPaneState::new(4, 40, false, Some(200));
        pane.feed("a => 👨‍👩‍👧‍👦 != 世 -> ❤️ === 🇺🇸".as_bytes());

        // Verify Mode 2027 grapheme clustering widths and exact columns.
        assert!(pane.mode_2027_enabled());
        assert_eq!(grapheme_cluster_width("👨‍👩‍👧‍👦", true), 2);
        assert_eq!(grapheme_cluster_width("❤️", true), 2);
        assert_eq!(grapheme_cluster_width("🇺🇸", true), 2);
        assert_eq!(grapheme_cluster_width("❤️", false), 1);

        // Search finds operators and emoji after wide ZWJ/CJK/VS16 clusters at exact grid columns.
        pane.find_bar.open();
        pane.find_bar.set_query("===");
        assert_eq!(pane.run_search(), 1);
        let m = pane.find_bar.active_match().unwrap();
        assert_eq!(m.matched_text, "===");
        // "a => " (5) + "👨‍👩‍👧‍👦" (2) + " != " (4) + "世" (2) + " -> " (4) + "❤️" (2) + " " (1) = col 20
        assert_eq!(m.start, GridPoint { line: 0, col: 20 });
        assert_eq!(m.end, GridPoint { line: 0, col: 22 });

        // Selection across the full line extracts exact UTF-8 text without broken clusters.
        let line_sel = pane.logical_line_selection_at(GridPoint { line: 0, col: 5 });
        assert_eq!(
            pane.extract_selection(line_sel),
            "a => 👨‍👩‍👧‍👦 != 世 -> ❤️ === 🇺🇸"
        );

        // AccessKit snapshot carries the exact UTF-8 text.
        let a11y = pane.a11y_snapshot();
        assert_eq!(
            a11y.visible_text.lines().next(),
            Some("a => 👨‍👩‍👧‍👦 != 世 -> ❤️ === 🇺🇸")
        );
    }

    #[test]
    fn dirty_row_tracking_reuses_unchanged_rows_and_tracks_feed_scroll_resize_and_alt_screen() {
        let mut pane = TerminalPaneState::new(6, 40, false, Some(200));
        for i in 0..6 {
            pane.feed(format!("\x1b[{};1Hrow-{i:02} static", i + 1).as_bytes());
        }

        // First cached snapshot marks all 6 rows dirty.
        let snap1 = pane.cached_viewport_snapshot();
        assert_eq!(snap1.dirty_row_count, 6);
        assert_eq!(snap1.rows.len(), 6);

        // Consecutive snapshot without terminal mutations is a zero-dirty fast path
        // reusing identical Arc<StyledRow> buffers.
        let snap2 = pane.cached_viewport_snapshot();
        assert_eq!(snap2.dirty_row_count, 0);
        for r in 0..6 {
            assert!(!snap2.dirty_rows[r]);
            assert_eq!(snap2.row_revisions[r], snap1.row_revisions[r]);
            assert!(Arc::ptr_eq(&snap2.rows[r], &snap1.rows[r]));
        }

        // Selection and search highlight updates do not dirty any row buffers.
        pane.set_selection(Some(SelectionRange::ordered(
            GridPoint { line: 0, col: 0 },
            GridPoint { line: 0, col: 5 },
        )));
        pane.find_bar.open();
        pane.find_bar.set_query("row-00");
        assert!(pane.run_search() >= 1);
        let snap_hl = pane.cached_viewport_snapshot();
        assert_eq!(snap_hl.dirty_row_count, 0);
        assert!(!snap_hl.highlights.is_empty());
        assert!(Arc::ptr_eq(&snap_hl.rows[0], &snap1.rows[0]));

        // Updating only row 5 marks only row 5 dirty; rows 0..5 reuse Arc<StyledRow>.
        pane.feed(b"\x1b[6;1Hrow-05 UPDATED");
        let snap3 = pane.cached_viewport_snapshot();
        assert_eq!(snap3.dirty_row_count, 1);
        for r in 0..5 {
            assert!(!snap3.dirty_rows[r]);
            assert_eq!(snap3.row_revisions[r], snap1.row_revisions[r]);
            assert!(Arc::ptr_eq(&snap3.rows[r], &snap1.rows[r]));
        }
        assert!(snap3.dirty_rows[5]);
        assert_ne!(snap3.row_revisions[5], snap1.row_revisions[5]);
        assert!(!Arc::ptr_eq(&snap3.rows[5], &snap1.rows[5]));
        assert_ne!(snap3.rows[5].content_hash, snap1.rows[5].content_hash);

        // Push scrollback history and verify scroll_lines / scroll_to_bottom dirty visible rows.
        for i in 0..10 {
            pane.feed(format!("\x1b[6;1H\r\nhist-{i:02}").as_bytes());
        }
        let _ = pane.cached_viewport_snapshot();
        pane.scroll_lines(3);
        let snap_scrolled = pane.cached_viewport_snapshot();
        assert!(snap_scrolled.dirty_row_count > 0);
        pane.scroll_to_bottom();
        let snap_bottom = pane.cached_viewport_snapshot();
        assert!(snap_bottom.dirty_row_count > 0);

        // Alternate screen swap marks changed rows dirty.
        pane.feed(b"\x1b[?1049h\x1b[1;1Halt-screen-line");
        let snap_alt = pane.cached_viewport_snapshot();
        assert!(snap_alt.dirty_row_count > 0);
        pane.feed(b"\x1b[?1049l");
        let snap_primary = pane.cached_viewport_snapshot();
        assert!(snap_primary.dirty_row_count > 0);

        // Resize invalidates all rows for the new geometry.
        pane.resize(8, 50);
        let snap_resized = pane.cached_viewport_snapshot();
        assert_eq!(snap_resized.screen_rows, 8);
        assert_eq!(snap_resized.screen_cols, 50);
        assert_eq!(snap_resized.dirty_row_count, 8);
    }
}
