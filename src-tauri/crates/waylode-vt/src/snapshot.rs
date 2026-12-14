//! Structured terminal screen snapshot captured atomically from [`VtCore`].
//!
//! Serializes scrollback + visible rows (run-length encoded by cell style),
//! active terminal modes, cursor position/shape/visibility, custom palette
//! overrides, and window title so a reattaching frontend can hydrate xterm.js
//! directly without re-parsing raw byte history.

use alacritty_terminal::grid::{Dimensions, Row};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::color::COUNT as COLOR_COUNT;
use alacritty_terminal::term::{Term, TermMode};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor};
use serde::{Deserialize, Serialize};

use crate::core::Listener;

/// Bitmask flags on [`SnapshotRun::flags`].
pub mod run_flags {
    pub const BOLD: u16 = 1 << 0;
    pub const DIM: u16 = 1 << 1;
    pub const ITALIC: u16 = 1 << 2;
    pub const UNDERLINE: u16 = 1 << 3;
    pub const DOUBLE_UNDERLINE: u16 = 1 << 4;
    pub const UNDERCURL: u16 = 1 << 5;
    pub const DOTTED_UNDERLINE: u16 = 1 << 6;
    pub const DASHED_UNDERLINE: u16 = 1 << 7;
    pub const INVERSE: u16 = 1 << 8;
    pub const HIDDEN: u16 = 1 << 9;
    pub const STRIKEOUT: u16 = 1 << 10;
}

fn is_zero_u16(v: &u16) -> bool {
    *v == 0
}

fn is_zero_u8(v: &u8) -> bool {
    *v == 0
}

fn is_false(v: &bool) -> bool {
    !*v
}

fn is_default_color(c: &SnapshotColor) -> bool {
    matches!(c, SnapshotColor::Default)
}

/// Terminal color value for foreground, background, or underline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "k", rename_all = "snake_case")]
pub enum SnapshotColor {
    #[default]
    Default,
    /// Standard ANSI 0..=15 or bright/dim named color index.
    Named { idx: u8 },
    /// 256-color palette index.
    Indexed { idx: u8 },
    /// 24-bit truecolor RGB.
    Rgb { r: u8, g: u8, b: u8 },
}

fn convert_color(color: Color, is_fg: bool) -> SnapshotColor {
    match color {
        Color::Named(named) => match named {
            NamedColor::Foreground if is_fg => SnapshotColor::Default,
            NamedColor::Background if !is_fg => SnapshotColor::Default,
            NamedColor::Black => SnapshotColor::Named { idx: 0 },
            NamedColor::Red => SnapshotColor::Named { idx: 1 },
            NamedColor::Green => SnapshotColor::Named { idx: 2 },
            NamedColor::Yellow => SnapshotColor::Named { idx: 3 },
            NamedColor::Blue => SnapshotColor::Named { idx: 4 },
            NamedColor::Magenta => SnapshotColor::Named { idx: 5 },
            NamedColor::Cyan => SnapshotColor::Named { idx: 6 },
            NamedColor::White => SnapshotColor::Named { idx: 7 },
            NamedColor::BrightBlack => SnapshotColor::Named { idx: 8 },
            NamedColor::BrightRed => SnapshotColor::Named { idx: 9 },
            NamedColor::BrightGreen => SnapshotColor::Named { idx: 10 },
            NamedColor::BrightYellow => SnapshotColor::Named { idx: 11 },
            NamedColor::BrightBlue => SnapshotColor::Named { idx: 12 },
            NamedColor::BrightMagenta => SnapshotColor::Named { idx: 13 },
            NamedColor::BrightCyan => SnapshotColor::Named { idx: 14 },
            NamedColor::BrightWhite => SnapshotColor::Named { idx: 15 },
            NamedColor::DimBlack => SnapshotColor::Named { idx: 0 },
            NamedColor::DimRed => SnapshotColor::Named { idx: 1 },
            NamedColor::DimGreen => SnapshotColor::Named { idx: 2 },
            NamedColor::DimYellow => SnapshotColor::Named { idx: 3 },
            NamedColor::DimBlue => SnapshotColor::Named { idx: 4 },
            NamedColor::DimMagenta => SnapshotColor::Named { idx: 5 },
            NamedColor::DimCyan => SnapshotColor::Named { idx: 6 },
            NamedColor::DimWhite => SnapshotColor::Named { idx: 7 },
            _ => SnapshotColor::Default,
        },
        Color::Indexed(idx) => SnapshotColor::Indexed { idx },
        Color::Spec(rgb) => SnapshotColor::Rgb {
            r: rgb.r,
            g: rgb.g,
            b: rgb.b,
        },
    }
}

fn convert_flags(flags: Flags) -> u16 {
    let mut out = 0u16;
    if flags.contains(Flags::BOLD) {
        out |= run_flags::BOLD;
    }
    if flags.contains(Flags::DIM) {
        out |= run_flags::DIM;
    }
    if flags.contains(Flags::ITALIC) {
        out |= run_flags::ITALIC;
    }
    if flags.contains(Flags::UNDERLINE) {
        out |= run_flags::UNDERLINE;
    }
    if flags.contains(Flags::DOUBLE_UNDERLINE) {
        out |= run_flags::DOUBLE_UNDERLINE;
    }
    if flags.contains(Flags::UNDERCURL) {
        out |= run_flags::UNDERCURL;
    }
    if flags.contains(Flags::DOTTED_UNDERLINE) {
        out |= run_flags::DOTTED_UNDERLINE;
    }
    if flags.contains(Flags::DASHED_UNDERLINE) {
        out |= run_flags::DASHED_UNDERLINE;
    }
    if flags.contains(Flags::INVERSE) {
        out |= run_flags::INVERSE;
    }
    if flags.contains(Flags::HIDDEN) {
        out |= run_flags::HIDDEN;
    }
    if flags.contains(Flags::STRIKEOUT) {
        out |= run_flags::STRIKEOUT;
    }
    out
}

/// A contiguous run of cells on one row sharing identical SGR style and hyperlink.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotRun {
    pub text: String,
    #[serde(default, skip_serializing_if = "is_default_color")]
    pub fg: SnapshotColor,
    #[serde(default, skip_serializing_if = "is_default_color")]
    pub bg: SnapshotColor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ul: Option<SnapshotColor>,
    #[serde(default, skip_serializing_if = "is_zero_u16")]
    pub flags: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}

/// One physical row in scrollback or the visible viewport.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotRow {
    #[serde(default, skip_serializing_if = "is_false")]
    pub wrapped: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runs: Vec<SnapshotRun>,
}

/// Cursor shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotCursorShape {
    #[default]
    Block,
    Underline,
    Beam,
    HollowBlock,
    Hidden,
}

/// Cursor position and appearance at the snapshot cut.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotCursor {
    pub row: u16,
    pub col: u16,
    pub visible: bool,
    #[serde(default)]
    pub shape: SnapshotCursorShape,
    #[serde(default, skip_serializing_if = "is_false")]
    pub blinking: bool,
}

/// Active terminal modes at the snapshot cut.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SnapshotModes {
    #[serde(default, skip_serializing_if = "is_false")]
    pub alt_screen: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub app_cursor: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub app_keypad: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub bracketed_paste: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub mouse_click: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub mouse_drag: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub mouse_motion: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub sgr_mouse: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub utf8_mouse: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub focus_in_out: bool,
    #[serde(default)]
    pub line_wrap: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub insert: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub origin: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub alternate_scroll: bool,
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub kitty_keyboard: u8,
}

/// One customized color palette entry (OSC 4 / 10 / 11 / 12).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaletteOverride {
    pub index: u16,
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

/// Atomic terminal state snapshot captured at [`VtCore::applied()`](crate::VtCore::applied).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VtSnapshot {
    pub applied_offset: u64,
    pub rows: u16,
    pub cols: u16,
    pub scrollback_len: usize,
    pub lines: Vec<SnapshotRow>,
    pub cursor: SnapshotCursor,
    pub modes: SnapshotModes,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub palette: Vec<PaletteOverride>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

fn cell_style(
    cell: &Cell,
) -> (
    SnapshotColor,
    SnapshotColor,
    Option<SnapshotColor>,
    u16,
    Option<String>,
) {
    let fg = convert_color(cell.fg, true);
    let bg = convert_color(cell.bg, false);
    let ul = cell.underline_color().map(|c| convert_color(c, true));
    let flags = convert_flags(cell.flags);
    let link = cell.hyperlink().map(|h| h.uri().to_owned());
    (fg, bg, ul, flags, link)
}

fn is_plain_blank(run: &SnapshotRun) -> bool {
    run.fg == SnapshotColor::Default
        && run.bg == SnapshotColor::Default
        && run.ul.is_none()
        && run.flags == 0
        && run.link.is_none()
}

fn capture_row(row: &Row<Cell>, columns: usize) -> SnapshotRow {
    let wrapped = columns > 0 && row[Column(columns - 1)].flags.contains(Flags::WRAPLINE);
    let mut runs: Vec<SnapshotRun> = Vec::new();
    for col in 0..columns {
        let cell = &row[Column(col)];
        let second_half = cell.flags.contains(Flags::WIDE_CHAR_SPACER)
            && col > 0
            && row[Column(col - 1)].flags.contains(Flags::WIDE_CHAR);
        let margin_blank =
            cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) && col + 1 == columns;
        if second_half || margin_blank {
            continue;
        }
        let (fg, bg, ul, flags, link) = cell_style(cell);
        let ch = if cell.c == '\t' { ' ' } else { cell.c };
        let can_append = runs.last().is_some_and(|last| {
            last.fg == fg
                && last.bg == bg
                && last.ul == ul
                && last.flags == flags
                && last.link == link
        });
        if can_append {
            let last = runs.last_mut().expect("checked above");
            last.text.push(ch);
            if let Some(extra) = cell.zerowidth() {
                last.text.extend(extra.iter());
            }
        } else {
            let mut text = String::new();
            text.push(ch);
            if let Some(extra) = cell.zerowidth() {
                text.extend(extra.iter());
            }
            runs.push(SnapshotRun {
                text,
                fg,
                bg,
                ul,
                flags,
                link,
            });
        }
    }
    // Trim trailing default-styled spaces on non-wrapped rows to keep wire size compact.
    if !wrapped {
        while let Some(last) = runs.last_mut() {
            if !is_plain_blank(last) {
                break;
            }
            let trimmed_len = last.text.trim_end_matches(' ').len();
            if trimmed_len == 0 {
                runs.pop();
            } else {
                last.text.truncate(trimmed_len);
                break;
            }
        }
    }
    SnapshotRow { wrapped, runs }
}

fn capture_modes(mode: TermMode) -> SnapshotModes {
    let mut kitty = 0u8;
    if mode.contains(TermMode::DISAMBIGUATE_ESC_CODES) {
        kitty |= 1 << 0;
    }
    if mode.contains(TermMode::REPORT_EVENT_TYPES) {
        kitty |= 1 << 1;
    }
    if mode.contains(TermMode::REPORT_ALTERNATE_KEYS) {
        kitty |= 1 << 2;
    }
    if mode.contains(TermMode::REPORT_ALL_KEYS_AS_ESC) {
        kitty |= 1 << 3;
    }
    if mode.contains(TermMode::REPORT_ASSOCIATED_TEXT) {
        kitty |= 1 << 4;
    }
    SnapshotModes {
        alt_screen: mode.contains(TermMode::ALT_SCREEN),
        app_cursor: mode.contains(TermMode::APP_CURSOR),
        app_keypad: mode.contains(TermMode::APP_KEYPAD),
        bracketed_paste: mode.contains(TermMode::BRACKETED_PASTE),
        mouse_click: mode.contains(TermMode::MOUSE_REPORT_CLICK),
        mouse_drag: mode.contains(TermMode::MOUSE_DRAG),
        mouse_motion: mode.contains(TermMode::MOUSE_MOTION),
        sgr_mouse: mode.contains(TermMode::SGR_MOUSE),
        utf8_mouse: mode.contains(TermMode::UTF8_MOUSE),
        focus_in_out: mode.contains(TermMode::FOCUS_IN_OUT),
        line_wrap: mode.contains(TermMode::LINE_WRAP),
        insert: mode.contains(TermMode::INSERT),
        origin: mode.contains(TermMode::ORIGIN),
        alternate_scroll: mode.contains(TermMode::ALTERNATE_SCROLL),
        kitty_keyboard: kitty,
    }
}

/// Captures an atomic structured snapshot of `term` at `applied_offset`.
pub fn capture_snapshot(
    term: &Term<Listener>,
    applied_offset: u64,
    title: Option<String>,
) -> VtSnapshot {
    let columns = term.columns();
    let screen_lines = term.screen_lines();
    let mode = *term.mode();
    let alt_screen = mode.contains(TermMode::ALT_SCREEN);
    let scrollback_len = if alt_screen { 0 } else { term.history_size() };
    let top = -(scrollback_len as i32);
    let bottom = screen_lines as i32;

    let mut lines = Vec::with_capacity(scrollback_len + screen_lines);
    for line in top..bottom {
        let row = &term.grid()[Line(line)];
        lines.push(capture_row(row, columns));
    }

    let cursor_point = term.grid().cursor.point;
    let style = term.cursor_style();
    let shape = match style.shape {
        CursorShape::Block => SnapshotCursorShape::Block,
        CursorShape::Underline => SnapshotCursorShape::Underline,
        CursorShape::Beam => SnapshotCursorShape::Beam,
        CursorShape::HollowBlock => SnapshotCursorShape::HollowBlock,
        CursorShape::Hidden => SnapshotCursorShape::Hidden,
    };
    let cursor = SnapshotCursor {
        row: cursor_point.line.0.max(0) as u16,
        col: cursor_point.column.0 as u16,
        visible: mode.contains(TermMode::SHOW_CURSOR),
        shape,
        blinking: style.blinking,
    };

    let colors = term.colors();
    let mut palette = Vec::new();
    for idx in 0..COLOR_COUNT {
        if let Some(rgb) = colors[idx] {
            palette.push(PaletteOverride {
                index: idx as u16,
                r: rgb.r,
                g: rgb.g,
                b: rgb.b,
            });
        }
    }

    VtSnapshot {
        applied_offset,
        rows: screen_lines as u16,
        cols: columns as u16,
        scrollback_len,
        lines,
        cursor,
        modes: capture_modes(mode),
        palette,
        title,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::VtCore;

    #[test]
    fn snapshot_captures_scrollback_attributes_modes_cursor_palette_and_title() {
        let mut vt = VtCore::new(6, 40, 2000);
        // Set title, palette override for index 4, bracketed paste, SGR mouse, bold red text.
        vt.feed(b"\x1b]0;Waylode Session\x07");
        vt.feed(b"\x1b]4;4;rgb:11/22/33\x07");
        vt.feed(b"\x1b[?2004h\x1b[?1000h\x1b[?1006h");
        for i in 0..10 {
            vt.feed(format!("\x1b[1;31mline-{i}\x1b[0m\r\n").as_bytes());
        }
        vt.feed(b"\x1b[?25l");

        let snap = vt.snapshot();
        assert_eq!(snap.applied_offset, vt.applied());
        assert_eq!(snap.rows, 6);
        assert_eq!(snap.cols, 40);
        assert!(snap.scrollback_len >= 4);
        assert_eq!(snap.lines.len(), snap.scrollback_len + 6);
        assert_eq!(snap.title.as_deref(), Some("Waylode Session"));
        assert!(snap.modes.bracketed_paste);
        assert!(snap.modes.mouse_click);
        assert!(snap.modes.sgr_mouse);
        assert!(!snap.cursor.visible);
        assert!(snap
            .palette
            .iter()
            .any(|p| p.index == 4 && p.r == 0x11 && p.g == 0x22 && p.b == 0x33));
        // First scrollback line should have bold red "line-0".
        let first = &snap.lines[0];
        assert_eq!(first.runs.len(), 1);
        assert_eq!(first.runs[0].text, "line-0");
        assert_eq!(first.runs[0].fg, SnapshotColor::Named { idx: 1 });
        assert_ne!(first.runs[0].flags & run_flags::BOLD, 0);
    }

    #[test]
    fn snapshot_preserves_scrollback_beyond_512_kib_output() {
        let mut vt = VtCore::new(24, 80, 2000);
        // Emit ~700 KiB of output across 1500 lines (well above 512 KiB ring cap).
        for i in 0..1500 {
            let line = format!("row-{i:04}: {}\r\n", "x".repeat(460));
            vt.feed(line.as_bytes());
        }
        assert!(vt.fed() > 600 * 1024);
        let snap = vt.snapshot();
        assert!(snap.scrollback_len >= 1400);
        assert_eq!(snap.applied_offset, vt.applied());
    }
}
