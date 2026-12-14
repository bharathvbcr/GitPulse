//! VT state serializer: exports a [`Term`]'s primary scrollback, visible screen,
//! optional alternate screen, cursor position, window title, and active terminal
//! modes as standard ANSI/VT escape sequences.
//!
//! The serialized byte stream never emits any terminal query sequences (DSR, DA,
//! OSC color/size queries), so feeding it to an attaching view never triggers
//! duplicate replies back to the PTY.

use std::fmt::Write as _;

use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::{Dimensions, Grid, Row};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::{Term, TermMode};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor};

#[derive(Clone, PartialEq, Eq)]
struct Pen {
    fg: Color,
    bg: Color,
    flags: Flags,
    underline_color: Option<Color>,
    hyperlink: Option<(String, String)>,
}

impl Default for Pen {
    fn default() -> Self {
        Self {
            fg: Color::Named(NamedColor::Foreground),
            bg: Color::Named(NamedColor::Background),
            flags: Flags::empty(),
            underline_color: None,
            hyperlink: None,
        }
    }
}

/// Flags that represent visual SGR attributes (excluding layout/spacer flags).
const STYLE_FLAGS: Flags = Flags::from_bits_truncate(
    Flags::INVERSE.bits()
        | Flags::BOLD.bits()
        | Flags::ITALIC.bits()
        | Flags::UNDERLINE.bits()
        | Flags::DIM.bits()
        | Flags::HIDDEN.bits()
        | Flags::STRIKEOUT.bits()
        | Flags::DOUBLE_UNDERLINE.bits()
        | Flags::UNDERCURL.bits()
        | Flags::DOTTED_UNDERLINE.bits()
        | Flags::DASHED_UNDERLINE.bits(),
);

fn cell_style_flags(cell: &Cell) -> Flags {
    cell.flags & STYLE_FLAGS
}

fn is_default_blank(cell: &Cell) -> bool {
    (cell.c == ' ' || cell.c == '\t' || cell.c == '\0')
        && cell.fg == Color::Named(NamedColor::Foreground)
        && cell.bg == Color::Named(NamedColor::Background)
        && cell_style_flags(cell).is_empty()
        && cell.zerowidth().is_none()
        && cell.underline_color().is_none()
        && cell.hyperlink().is_none()
}

fn write_color_sgr(params: &mut String, color: Color, is_fg: bool) {
    let sep = if params.is_empty() { "" } else { ";" };
    match color {
        Color::Named(named) => {
            let code = match named {
                NamedColor::Black | NamedColor::DimBlack => Some(if is_fg { 30 } else { 40 }),
                NamedColor::Red | NamedColor::DimRed => Some(if is_fg { 31 } else { 41 }),
                NamedColor::Green | NamedColor::DimGreen => Some(if is_fg { 32 } else { 42 }),
                NamedColor::Yellow | NamedColor::DimYellow => Some(if is_fg { 33 } else { 43 }),
                NamedColor::Blue | NamedColor::DimBlue => Some(if is_fg { 34 } else { 44 }),
                NamedColor::Magenta | NamedColor::DimMagenta => Some(if is_fg { 35 } else { 45 }),
                NamedColor::Cyan | NamedColor::DimCyan => Some(if is_fg { 36 } else { 46 }),
                NamedColor::White | NamedColor::DimWhite => Some(if is_fg { 37 } else { 47 }),
                NamedColor::BrightBlack => Some(if is_fg { 90 } else { 100 }),
                NamedColor::BrightRed => Some(if is_fg { 91 } else { 101 }),
                NamedColor::BrightGreen => Some(if is_fg { 92 } else { 102 }),
                NamedColor::BrightYellow => Some(if is_fg { 93 } else { 103 }),
                NamedColor::BrightBlue => Some(if is_fg { 94 } else { 104 }),
                NamedColor::BrightMagenta => Some(if is_fg { 95 } else { 105 }),
                NamedColor::BrightCyan => Some(if is_fg { 96 } else { 106 }),
                NamedColor::BrightWhite => Some(if is_fg { 97 } else { 107 }),
                NamedColor::Foreground
                | NamedColor::BrightForeground
                | NamedColor::DimForeground => Some(if is_fg { 39 } else { 49 }),
                NamedColor::Background | NamedColor::Cursor => Some(if is_fg { 39 } else { 49 }),
            };
            if let Some(code) = code {
                let _ = write!(params, "{sep}{code}");
            }
        }
        Color::Indexed(idx) => {
            let base = if is_fg { 38 } else { 48 };
            let _ = write!(params, "{sep}{base};5;{idx}");
        }
        Color::Spec(rgb) => {
            let base = if is_fg { 38 } else { 48 };
            let _ = write!(params, "{sep}{base};2;{};{};{}", rgb.r, rgb.g, rgb.b);
        }
    }
}

fn write_underline_color_sgr(params: &mut String, color: Option<Color>) {
    let sep = if params.is_empty() { "" } else { ";" };
    match color {
        None => {
            let _ = write!(params, "{sep}59");
        }
        Some(Color::Indexed(idx)) => {
            let _ = write!(params, "{sep}58;5;{idx}");
        }
        Some(Color::Spec(rgb)) => {
            let _ = write!(params, "{sep}58;2;{};{};{}", rgb.r, rgb.g, rgb.b);
        }
        Some(Color::Named(named)) => {
            let idx = named as u16;
            if idx < 16 {
                let _ = write!(params, "{sep}58;5;{idx}");
            } else {
                let _ = write!(params, "{sep}59");
            }
        }
    }
}

fn push_sgr_param(params: &mut String, code: &str) {
    if !params.is_empty() {
        params.push(';');
    }
    params.push_str(code);
}

fn emit_style_transition(
    out: &mut Vec<u8>,
    pen: &mut Pen,
    fg: Color,
    bg: Color,
    flags: Flags,
    underline_color: Option<Color>,
    hyperlink: Option<(String, String)>,
) {
    if pen.hyperlink != hyperlink {
        match &hyperlink {
            Some((id, uri)) => {
                out.extend_from_slice(b"\x1b]8;id=");
                write_sanitized_osc(out, id);
                out.push(b';');
                write_sanitized_osc(out, uri);
                out.push(b'\x07');
            }
            None => {
                out.extend_from_slice(b"\x1b]8;;\x07");
            }
        }
        pen.hyperlink = hyperlink;
    }

    if pen.fg == fg && pen.bg == bg && pen.flags == flags && pen.underline_color == underline_color
    {
        return;
    }

    let default_fg = Color::Named(NamedColor::Foreground);
    let default_bg = Color::Named(NamedColor::Background);
    if fg == default_fg && bg == default_bg && flags.is_empty() && underline_color.is_none() {
        out.extend_from_slice(b"\x1b[0m");
        pen.fg = fg;
        pen.bg = bg;
        pen.flags = flags;
        pen.underline_color = underline_color;
        return;
    }

    // If any flag was turned off (or underline style changed), a reset followed by
    // the active attributes is both compact and universally supported across VT parsers.
    let removed_flags = pen.flags & !flags;
    let mut params = String::new();
    let reset = !removed_flags.is_empty();
    if reset {
        params.push('0');
        pen.fg = default_fg;
        pen.bg = default_bg;
        pen.flags = Flags::empty();
        pen.underline_color = None;
    }

    let added = flags & !pen.flags;
    if added.contains(Flags::BOLD) {
        push_sgr_param(&mut params, "1");
    }
    if added.contains(Flags::DIM) {
        push_sgr_param(&mut params, "2");
    }
    if added.contains(Flags::ITALIC) {
        push_sgr_param(&mut params, "3");
    }
    if added.contains(Flags::UNDERLINE) {
        push_sgr_param(&mut params, "4");
    } else if added.contains(Flags::DOUBLE_UNDERLINE) {
        push_sgr_param(&mut params, "4:2");
    } else if added.contains(Flags::UNDERCURL) {
        push_sgr_param(&mut params, "4:3");
    } else if added.contains(Flags::DOTTED_UNDERLINE) {
        push_sgr_param(&mut params, "4:4");
    } else if added.contains(Flags::DASHED_UNDERLINE) {
        push_sgr_param(&mut params, "4:5");
    }
    if added.contains(Flags::INVERSE) {
        push_sgr_param(&mut params, "7");
    }
    if added.contains(Flags::HIDDEN) {
        push_sgr_param(&mut params, "8");
    }
    if added.contains(Flags::STRIKEOUT) {
        push_sgr_param(&mut params, "9");
    }
    if pen.fg != fg {
        write_color_sgr(&mut params, fg, true);
    }
    if pen.bg != bg {
        write_color_sgr(&mut params, bg, false);
    }
    if pen.underline_color != underline_color {
        write_underline_color_sgr(&mut params, underline_color);
    }

    if !params.is_empty() {
        out.extend_from_slice(b"\x1b[");
        out.extend_from_slice(params.as_bytes());
        out.push(b'm');
    }

    pen.fg = fg;
    pen.bg = bg;
    pen.flags = flags;
    pen.underline_color = underline_color;
}

fn reset_pen(out: &mut Vec<u8>, pen: &mut Pen) {
    emit_style_transition(
        out,
        pen,
        Color::Named(NamedColor::Foreground),
        Color::Named(NamedColor::Background),
        Flags::empty(),
        None,
        None,
    );
}

fn write_sanitized_osc(out: &mut Vec<u8>, s: &str) {
    for ch in s.chars() {
        // Strip C0 controls (including BEL/ESC/NUL) and C1 ST (U+009C) so
        // serialized OSC strings cannot inject arbitrary escape sequences.
        if ch < '\x20' || ch == '\x7f' || ch == '\u{9c}' {
            continue;
        }
        let mut buf = [0u8; 4];
        out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
    }
}

fn row_used_columns(row: &Row<Cell>, cols: usize, continues: bool) -> usize {
    if continues {
        return cols;
    }
    let mut end = cols;
    while end > 0 && is_default_blank(&row[Column(end - 1)]) {
        end -= 1;
    }
    end
}

fn serialize_row(out: &mut Vec<u8>, pen: &mut Pen, row: &Row<Cell>, cols: usize, limit: usize) {
    let mut utf8 = [0u8; 4];
    for col in 0..limit {
        let cell = &row[Column(col)];
        let second_half = cell.flags.contains(Flags::WIDE_CHAR_SPACER)
            && col > 0
            && row[Column(col - 1)].flags.contains(Flags::WIDE_CHAR);
        let margin_blank = cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) && col + 1 == cols;
        if second_half || margin_blank {
            continue;
        }

        let hyperlink = cell
            .hyperlink()
            .map(|h| (h.id().to_owned(), h.uri().to_owned()));
        emit_style_transition(
            out,
            pen,
            cell.fg,
            cell.bg,
            cell_style_flags(cell),
            cell.underline_color(),
            hyperlink,
        );

        let ch = if cell.c == '\t' || cell.c == '\0' {
            ' '
        } else {
            cell.c
        };
        out.extend_from_slice(ch.encode_utf8(&mut utf8).as_bytes());
        if let Some(extra) = cell.zerowidth() {
            for &zw in extra {
                out.extend_from_slice(zw.encode_utf8(&mut utf8).as_bytes());
            }
        }
    }
}

fn serialize_grid(out: &mut Vec<u8>, grid: &Grid<Cell>, include_history: bool) {
    let cols = grid.columns();
    let screen_lines = grid.screen_lines();
    if cols == 0 || screen_lines == 0 {
        return;
    }
    let top = if include_history {
        -(grid.history_size() as i32)
    } else {
        0
    };
    let bottom = screen_lines as i32;

    // Avoid emitting unnecessary trailing empty visible rows when there is no
    // scrollback history; when history is present, emitting all visible rows
    // ensures history lines scroll cleanly into the receiver's scrollback buffer.
    let last_line = if include_history && grid.history_size() > 0 {
        bottom - 1
    } else {
        let mut last = grid.cursor.point.line.0.clamp(0, bottom - 1);
        for line in (last + 1)..bottom {
            let row = &grid[Line(line)];
            if row_used_columns(row, cols, false) > 0 {
                last = line;
            }
        }
        last
    };

    let mut pen = Pen::default();
    for line in top..=last_line {
        let row = &grid[Line(line)];
        let continues = line < last_line && row[Column(cols - 1)].flags.contains(Flags::WRAPLINE);
        let limit = row_used_columns(row, cols, continues);
        serialize_row(out, &mut pen, row, cols, limit);

        if line < last_line {
            let next_row = &grid[Line(line + 1)];
            let next_continues =
                line + 1 < last_line && next_row[Column(cols - 1)].flags.contains(Flags::WRAPLINE);
            let next_nonempty = row_used_columns(next_row, cols, next_continues) > 0;
            if continues && next_nonempty {
                // Leave cursor in pending-wrap state so the next row's first
                // character wraps onto the next line and preserves WRAPLINE.
            } else {
                reset_pen(out, &mut pen);
                out.extend_from_slice(b"\r\n");
            }
        }
    }
    reset_pen(out, &mut pen);

    // Position the cursor (1-based row and column).
    let cur_row = (grid.cursor.point.line.0.clamp(0, bottom - 1) as usize) + 1;
    let cur_col = (grid.cursor.point.column.0.min(cols - 1)) + 1;
    let _ = write!(ByteWriter(out), "\x1b[{cur_row};{cur_col}H");
}

fn serialize_modes<L: EventListener>(out: &mut Vec<u8>, term: &Term<L>) {
    let mode = *term.mode();

    if mode.contains(TermMode::APP_CURSOR) {
        out.extend_from_slice(b"\x1b[?1h");
    }
    if mode.contains(TermMode::APP_KEYPAD) {
        out.extend_from_slice(b"\x1b=");
    }
    if mode.contains(TermMode::ORIGIN) {
        out.extend_from_slice(b"\x1b[?6h");
    }
    if !mode.contains(TermMode::LINE_WRAP) {
        out.extend_from_slice(b"\x1b[?7l");
    }
    if mode.contains(TermMode::INSERT) {
        out.extend_from_slice(b"\x1b[4h");
    }
    if mode.contains(TermMode::LINE_FEED_NEW_LINE) {
        out.extend_from_slice(b"\x1b[20h");
    }
    if mode.contains(TermMode::MOUSE_REPORT_CLICK) {
        out.extend_from_slice(b"\x1b[?1000h");
    }
    if mode.contains(TermMode::MOUSE_DRAG) {
        out.extend_from_slice(b"\x1b[?1002h");
    }
    if mode.contains(TermMode::MOUSE_MOTION) {
        out.extend_from_slice(b"\x1b[?1003h");
    }
    if mode.contains(TermMode::FOCUS_IN_OUT) {
        out.extend_from_slice(b"\x1b[?1004h");
    }
    if mode.contains(TermMode::UTF8_MOUSE) {
        out.extend_from_slice(b"\x1b[?1005h");
    }
    if mode.contains(TermMode::SGR_MOUSE) {
        out.extend_from_slice(b"\x1b[?1006h");
    }
    if mode.contains(TermMode::BRACKETED_PASTE) {
        out.extend_from_slice(b"\x1b[?2004h");
    }

    // Kitty keyboard protocol flags, if any are active.
    let mut kitty_flags: u8 = 0;
    if mode.contains(TermMode::DISAMBIGUATE_ESC_CODES) {
        kitty_flags |= 1;
    }
    if mode.contains(TermMode::REPORT_EVENT_TYPES) {
        kitty_flags |= 2;
    }
    if mode.contains(TermMode::REPORT_ALTERNATE_KEYS) {
        kitty_flags |= 4;
    }
    if mode.contains(TermMode::REPORT_ALL_KEYS_AS_ESC) {
        kitty_flags |= 8;
    }
    if mode.contains(TermMode::REPORT_ASSOCIATED_TEXT) {
        kitty_flags |= 16;
    }
    if kitty_flags != 0 {
        let _ = write!(ByteWriter(out), "\x1b[={kitty_flags};1u");
    }

    // Cursor shape (DECSCUSR) when non-default.
    let cursor_style = term.cursor_style();
    let decscusr = match (cursor_style.shape, cursor_style.blinking) {
        (CursorShape::Block, true) => Some(1),
        (CursorShape::Block, false) => None, // default
        (CursorShape::Underline, true) => Some(3),
        (CursorShape::Underline, false) => Some(4),
        (CursorShape::Beam, true) => Some(5),
        (CursorShape::Beam, false) => Some(6),
        (CursorShape::HollowBlock | CursorShape::Hidden, _) => None,
    };
    if let Some(code) = decscusr {
        let _ = write!(ByteWriter(out), "\x1b[{code} q");
    }

    // Restore active pen template so subsequent live bytes inherit current SGR.
    let template = &term.grid().cursor.template;
    let mut pen = Pen::default();
    emit_style_transition(
        out,
        &mut pen,
        template.fg,
        template.bg,
        cell_style_flags(template),
        template.underline_color(),
        template
            .hyperlink()
            .map(|h| (h.id().to_owned(), h.uri().to_owned())),
    );

    // Cursor visibility last (prologue hid the cursor to avoid repaint flicker).
    if mode.contains(TermMode::SHOW_CURSOR) {
        out.extend_from_slice(b"\x1b[?25h");
    } else {
        out.extend_from_slice(b"\x1b[?25l");
    }
}

struct ByteWriter<'a>(&'a mut Vec<u8>);

impl std::fmt::Write for ByteWriter<'_> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.0.extend_from_slice(s.as_bytes());
        Ok(())
    }
}

/// Serializes the full terminal state (window title, primary scrollback + screen,
/// alternate screen when active, cursor position, and active terminal modes) as
/// standard ANSI/VT escape sequences.
pub fn serialize_snapshot<L: EventListener>(term: &mut Term<L>, title: Option<&str>) -> Vec<u8> {
    let mut out = Vec::with_capacity(4096);

    // Clean prologue: reset SGR, hide cursor during rebuild, enable wrap, disable
    // origin mode, reset scroll region, clear screen and home cursor.
    out.extend_from_slice(b"\x1b[0m\x1b[?25l\x1b[?7h\x1b[?6l\x1b[r\x1b[2J\x1b[H");

    if let Some(title) = title {
        out.extend_from_slice(b"\x1b]0;");
        write_sanitized_osc(&mut out, title);
        out.push(b'\x07');
    }

    let in_alt = term.mode().contains(TermMode::ALT_SCREEN);
    if in_alt {
        // Save the active alternate screen, temporarily swap to primary to export
        // primary scrollback + primary screen + primary cursor, then restore.
        let alt_grid = term.grid().clone();
        term.swap_alt();
        serialize_grid(&mut out, term.grid(), true);
        term.swap_alt();
        *term.grid_mut() = alt_grid;

        // Enter alternate screen (saving the primary cursor we just positioned)
        // and draw the alternate screen.
        out.extend_from_slice(b"\x1b[?1049h\x1b[2J\x1b[H");
        serialize_grid(&mut out, term.grid(), false);
    } else {
        serialize_grid(&mut out, term.grid(), true);
    }

    serialize_modes(&mut out, term);
    out
}
