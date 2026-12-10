//! Mobile-safe Rust VT100/ANSI terminal emulator grid for native mobile rendering.
//!
//! Wraps `vt100::Parser` to turn raw PTY byte streams (UTF-8, ANSI 16/256/truecolor
//! SGR attributes, cursor addressing, alternate screen buffers, and bounded scrollback)
//! into compact span-coalesced row snapshots suitable for crossing the UniFFI bridge
//! into React Native (`FlashList`) without WebView overhead.

use serde::{Deserialize, Serialize};
use std::num::NonZeroU16;

fn nz_u16(n: u16) -> NonZeroU16 {
    NonZeroU16::new(n.max(1)).expect("max(1) is always non-zero")
}

/// Maximum scrollback rows retained per mobile terminal grid session.
pub const MAX_SCROLLBACK_ROWS: usize = 2000;

/// Default scrollback rows retained when callers do not specify a bound.
pub const DEFAULT_SCROLLBACK_ROWS: usize = 1000;

/// Terminal foreground or background color extracted from a VT100 cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TerminalColor {
    /// Terminal default foreground or background color.
    Default,
    /// ANSI 16-color or 256-color palette index (`0..=255`).
    Idx {
        /// Palette index.
        idx: u8,
    },
    /// 24-bit truecolor RGB value.
    Rgb {
        /// Red channel (`0..=255`).
        r: u8,
        /// Green channel (`0..=255`).
        g: u8,
        /// Blue channel (`0..=255`).
        b: u8,
    },
}

impl From<vt100::Color> for TerminalColor {
    fn from(color: vt100::Color) -> Self {
        match color {
            vt100::Color::Default => Self::Default,
            vt100::Color::Idx(idx) => Self::Idx { idx },
            vt100::Color::Rgb(r, g, b) => Self::Rgb { r, g, b },
        }
    }
}

/// Coalesced run of contiguous cells on a single row sharing identical SGR attributes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalSpan {
    /// UTF-8 text contents of this run.
    pub text: String,
    /// Foreground color.
    pub fg: TerminalColor,
    /// Background color.
    pub bg: TerminalColor,
    /// Bold SGR attribute.
    #[serde(default, skip_serializing_if = "is_false")]
    pub bold: bool,
    /// Italic SGR attribute.
    #[serde(default, skip_serializing_if = "is_false")]
    pub italic: bool,
    /// Underline SGR attribute.
    #[serde(default, skip_serializing_if = "is_false")]
    pub underline: bool,
    /// Inverse video SGR attribute.
    #[serde(default, skip_serializing_if = "is_false")]
    pub inverse: bool,
    /// Dim/faint SGR attribute.
    #[serde(default, skip_serializing_if = "is_false")]
    pub dim: bool,
}

fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CellStyle {
    fg: TerminalColor,
    bg: TerminalColor,
    bold: bool,
    italic: bool,
    underline: bool,
    inverse: bool,
    dim: bool,
}

impl CellStyle {
    fn default_plain() -> Self {
        Self {
            fg: TerminalColor::Default,
            bg: TerminalColor::Default,
            bold: false,
            italic: false,
            underline: false,
            inverse: false,
            dim: false,
        }
    }

    fn from_cell(cell: &vt100::Cell) -> Self {
        Self {
            fg: TerminalColor::from(cell.fgcolor()),
            bg: TerminalColor::from(cell.bgcolor()),
            bold: cell.bold(),
            italic: cell.italic(),
            underline: cell.underline(),
            inverse: cell.inverse(),
            dim: cell.dim(),
        }
    }
}

/// A single rendered terminal row consisting of SGR-coalesced [`TerminalSpan`] runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalRow {
    /// 0-based row index within the snapshot slice.
    pub index: usize,
    /// Styled text runs in left-to-right column order.
    pub spans: Vec<TerminalSpan>,
    /// True when this row soft-wrapped onto the following row.
    #[serde(default, skip_serializing_if = "is_false")]
    pub wrapped: bool,
}

/// Cursor position and visibility for the active terminal viewport.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalCursor {
    /// 0-based cursor row in the visible viewport.
    pub row: u16,
    /// 0-based cursor column in the visible viewport.
    pub col: u16,
    /// True when the cursor should be rendered.
    pub visible: bool,
}

/// Snapshot of the active visible terminal viewport returned across UniFFI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalGridSnapshot {
    /// Active viewport height in rows.
    pub rows: u16,
    /// Active viewport width in columns.
    pub cols: u16,
    /// True when the terminal is currently in the alternate screen buffer (e.g., full-screen TUI).
    pub alternate_screen: bool,
    /// Number of scrollback rows currently retained above the visible viewport.
    pub scrollback_len: usize,
    /// Current cursor position and visibility.
    pub cursor: TerminalCursor,
    /// Styled visible rows in top-to-bottom order (`len == rows`).
    pub visible_rows: Vec<TerminalRow>,
}

/// Opaque per-session VT100 terminal emulator state machine.
pub struct TerminalGrid {
    parser: vt100::Parser,
    scrollback_cap: usize,
}

impl std::fmt::Debug for TerminalGrid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (rows, cols) = self.parser.screen().size();
        f.debug_struct("TerminalGrid")
            .field("rows", &rows)
            .field("cols", &cols)
            .field("scrollback_cap", &self.scrollback_cap)
            .field("alternate_screen", &self.parser.screen().alternate_screen())
            .finish()
    }
}

impl TerminalGrid {
    /// Creates a new VT100 terminal grid with the given dimensions and bounded scrollback.
    pub fn new(rows: u16, cols: u16, scrollback_len: usize) -> Self {
        let scrollback_cap = scrollback_len.min(MAX_SCROLLBACK_ROWS);
        Self {
            parser: vt100::Parser::new(nz_u16(rows), nz_u16(cols), scrollback_cap),
            scrollback_cap,
        }
    }

    /// Feeds raw PTY output bytes (UTF-8 and VT100/ANSI escape sequences) into the emulator.
    pub fn feed_bytes(&mut self, bytes: &[u8]) {
        if !bytes.is_empty() {
            self.parser.process(bytes);
        }
    }

    /// Resizes the active terminal viewport to `(rows, cols)`.
    pub fn resize(&mut self, rows: u16, cols: u16) {
        self.parser
            .screen_mut()
            .set_size(nz_u16(rows), nz_u16(cols));
    }

    /// Returns the current `(rows, cols)` viewport size.
    pub fn size(&self) -> (u16, u16) {
        let (rows, cols) = self.parser.screen().size();
        (rows.get(), cols.get())
    }

    /// Returns the number of scrollback rows currently available above the live viewport.
    pub fn scrollback_len(&mut self) -> usize {
        if self.parser.screen().alternate_screen() || self.scrollback_cap == 0 {
            return 0;
        }
        let screen = self.parser.screen_mut();
        screen.set_scrollback(usize::MAX);
        let available = screen.scrollback();
        screen.set_scrollback(0);
        available
    }

    /// Captures a styled snapshot of the visible viewport rows and cursor state.
    pub fn snapshot_visible_rows(&mut self) -> TerminalGridSnapshot {
        let scrollback_len = self.scrollback_len();
        let screen = self.parser.screen();
        let (rows_nz, cols_nz) = screen.size();
        let (rows, cols) = (rows_nz.get(), cols_nz.get());
        let (cursor_row, cursor_col) = screen.cursor_position();
        let cursor = TerminalCursor {
            row: cursor_row,
            col: cursor_col,
            visible: !screen.hide_cursor(),
        };

        let mut visible_rows = Vec::with_capacity(usize::from(rows));
        for row_idx in 0..rows {
            visible_rows.push(extract_row(screen, row_idx, cols, usize::from(row_idx)));
        }

        TerminalGridSnapshot {
            rows,
            cols,
            alternate_screen: screen.alternate_screen(),
            scrollback_len,
            cursor,
            visible_rows,
        }
    }

    /// Captures a slice of bounded scrollback rows above the live viewport.
    ///
    /// `offset` is 0-based from the oldest retained scrollback row; at most `limit`
    /// rows are returned. Returns an empty vector when in the alternate screen buffer.
    pub fn snapshot_scrollback(&mut self, offset: usize, limit: usize) -> Vec<TerminalRow> {
        if limit == 0 || self.parser.screen().alternate_screen() || self.scrollback_cap == 0 {
            return Vec::new();
        }
        let total = self.scrollback_len();
        if offset >= total {
            return Vec::new();
        }
        let count = (total - offset).min(limit);
        let (rows, cols) = self.size();
        let rows_usize = usize::from(rows);
        let mut out = Vec::with_capacity(count);

        let mut emitted = 0usize;
        while emitted < count {
            let logical_idx = offset + emitted;
            // Setting scrollback to `total - logical_idx` places `logical_idx` at viewport row 0.
            let scrollback_pos = total - logical_idx;
            let screen = self.parser.screen_mut();
            screen.set_scrollback(scrollback_pos);
            let actual_pos = screen.scrollback();
            let batch = (count - emitted).min(rows_usize).min(actual_pos);
            if batch == 0 {
                break;
            }
            for r in 0..batch {
                out.push(extract_row(screen, r as u16, cols, logical_idx + r));
            }
            emitted += batch;
        }

        // Always restore live viewport position.
        self.parser.screen_mut().set_scrollback(0);
        out
    }
}

fn extract_row(screen: &vt100::Screen, row_idx: u16, cols: u16, out_index: usize) -> TerminalRow {
    let mut spans: Vec<TerminalSpan> = Vec::new();
    let mut current_style: Option<CellStyle> = None;
    let mut current_text = String::new();

    for col_idx in 0..cols {
        let Some(cell) = screen.cell(row_idx, col_idx) else {
            continue;
        };
        if cell.is_wide_continuation() {
            continue;
        }
        let style = CellStyle::from_cell(cell);
        let contents = cell.contents();
        let ch = if contents.is_empty() { " " } else { contents };

        match current_style {
            Some(prev) if prev == style => {
                current_text.push_str(ch);
            }
            Some(prev) => {
                spans.push(span_from_style(prev, std::mem::take(&mut current_text)));
                current_style = Some(style);
                current_text.push_str(ch);
            }
            None => {
                current_style = Some(style);
                current_text.push_str(ch);
            }
        }
    }

    if let Some(style) = current_style {
        spans.push(span_from_style(style, current_text));
    }

    // Trim trailing plain spaces with default background so React Native does not
    // allocate unnecessary trailing whitespace in every row.
    let plain = CellStyle::default_plain();
    while let Some(last) = spans.last_mut() {
        let is_plain_bg = last.bg == plain.bg && !last.inverse && !last.underline;
        if !is_plain_bg {
            break;
        }
        let trimmed_len = last.text.trim_end_matches(' ').len();
        if trimmed_len == 0 {
            spans.pop();
        } else {
            last.text.truncate(trimmed_len);
            break;
        }
    }

    TerminalRow {
        index: out_index,
        spans,
        wrapped: screen.row_wrapped(row_idx),
    }
}

fn span_from_style(style: CellStyle, text: String) -> TerminalSpan {
    TerminalSpan {
        text,
        fg: style.fg,
        bg: style.bg,
        bold: style.bold,
        italic: style.italic,
        underline: style.underline,
        inverse: style.inverse,
        dim: style.dim,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_utf8_256_and_truecolor_sgr_without_raw_escapes() {
        let mut grid = TerminalGrid::new(6, 40, 100);
        // Cyan bold prompt + 256-color amber path + truecolor RGB text + multi-byte UTF-8
        grid.feed_bytes(
            b"\x1b[1;36mclaude\x1b[0m:\x1b[38;5;214m~/repo\x1b[0m \x1b[38;2;16;185;129m\xe2\x9c\x93 ok \xf0\x9f\x9a\x80\x1b[0m\r\n",
        );

        let snap = grid.snapshot_visible_rows();
        assert_eq!(snap.rows, 6);
        assert_eq!(snap.cols, 40);
        assert!(!snap.alternate_screen);
        assert_eq!(snap.cursor.row, 1);
        assert_eq!(snap.cursor.col, 0);

        let row0 = &snap.visible_rows[0];
        let joined: String = row0.spans.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(joined, "claude:~/repo ✓ ok 🚀");
        assert!(!joined.contains('\x1b'));

        assert!(row0.spans[0].bold);
        assert_eq!(row0.spans[0].fg, TerminalColor::Idx { idx: 6 });
        assert_eq!(row0.spans[2].fg, TerminalColor::Idx { idx: 214 });
        assert_eq!(
            row0.spans[4].fg,
            TerminalColor::Rgb {
                r: 16,
                g: 185,
                b: 129
            }
        );
    }

    #[test]
    fn handles_cursor_addressing_and_alternate_screen_buffer() {
        let mut grid = TerminalGrid::new(4, 20, 50);
        grid.feed_bytes(b"main line 1\r\n");

        // Enter alternate screen buffer (DECSET 1049) and draw at row 2, col 5
        grid.feed_bytes(b"\x1b[?1049h\x1b[2;5HALT TUI");
        let alt = grid.snapshot_visible_rows();
        assert!(alt.alternate_screen);
        assert_eq!(alt.scrollback_len, 0);
        let row1: String = alt.visible_rows[1]
            .spans
            .iter()
            .map(|s| s.text.as_str())
            .collect();
        assert_eq!(row1, "    ALT TUI");

        // Exit alternate screen buffer (DECRST 1049) -> primary screen restored
        grid.feed_bytes(b"\x1b[?1049l");
        let primary = grid.snapshot_visible_rows();
        assert!(!primary.alternate_screen);
        let row0: String = primary.visible_rows[0]
            .spans
            .iter()
            .map(|s| s.text.as_str())
            .collect();
        assert_eq!(row0, "main line 1");
    }

    #[test]
    fn preserves_bounded_scrollback_and_resize() {
        let mut grid = TerminalGrid::new(3, 20, 10);
        for i in 0..12 {
            grid.feed_bytes(format!("line-{i:02}\r\n").as_bytes());
        }

        let snap = grid.snapshot_visible_rows();
        assert!(snap.scrollback_len > 0);
        assert!(snap.scrollback_len <= 10);

        let sb = grid.snapshot_scrollback(0, 100);
        assert_eq!(sb.len(), snap.scrollback_len);
        let first_sb: String = sb[0].spans.iter().map(|s| s.text.as_str()).collect();
        assert!(first_sb.starts_with("line-"));

        grid.resize(5, 30);
        assert_eq!(grid.size(), (5, 30));
    }
}
