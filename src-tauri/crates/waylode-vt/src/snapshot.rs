//! Authoritative VT snapshot serializer.
//!
//! Exports the terminal's primary scrollback, primary viewport, active alternate
//! screen (when `TermMode::ALT_SCREEN` is set), SGR attributes, soft-wrap flags
//! (`WRAPLINE`), cursor position, window title, and active DEC private modes as
//! a clean, query-free ANSI restoration stream.

use std::fmt::Write as _;

use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::{Dimensions, Grid, Row};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::{Term, TermMode};
use alacritty_terminal::vte::ansi::{Color, NamedColor};

/// SGR style subset compared between adjacent cells so SGR escapes are emitted
/// only on transitions.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Style {
    flags: Flags,
    fg: Color,
    bg: Color,
}

const SGR_FLAGS_MASK: Flags = Flags::BOLD
    .union(Flags::DIM)
    .union(Flags::ITALIC)
    .union(Flags::UNDERLINE)
    .union(Flags::DOUBLE_UNDERLINE)
    .union(Flags::UNDERCURL)
    .union(Flags::DOTTED_UNDERLINE)
    .union(Flags::DASHED_UNDERLINE)
    .union(Flags::INVERSE)
    .union(Flags::HIDDEN)
    .union(Flags::STRIKEOUT);

impl Style {
    const DEFAULT: Self = Self {
        flags: Flags::empty(),
        fg: Color::Named(NamedColor::Foreground),
        bg: Color::Named(NamedColor::Background),
    };

    fn from_cell(cell: &Cell) -> Self {
        Self {
            flags: cell.flags & SGR_FLAGS_MASK,
            fg: cell.fg,
            bg: cell.bg,
        }
    }

    fn is_default(self) -> bool {
        self == Self::DEFAULT
    }
}

fn push_sgr(out: &mut String, style: Style) {
    if style.is_default() {
        out.push_str("\x1b[0m");
        return;
    }
    out.push_str("\x1b[0");
    if style.flags.contains(Flags::BOLD) {
        out.push_str(";1");
    }
    if style.flags.contains(Flags::DIM) {
        out.push_str(";2");
    }
    if style.flags.contains(Flags::ITALIC) {
        out.push_str(";3");
    }
    if style.flags.contains(Flags::DOUBLE_UNDERLINE) {
        out.push_str(";21");
    } else if style.flags.contains(Flags::UNDERCURL) {
        out.push_str(";4:3");
    } else if style.flags.contains(Flags::DOTTED_UNDERLINE) {
        out.push_str(";4:4");
    } else if style.flags.contains(Flags::DASHED_UNDERLINE) {
        out.push_str(";4:5");
    } else if style.flags.contains(Flags::UNDERLINE) {
        out.push_str(";4");
    }
    if style.flags.contains(Flags::INVERSE) {
        out.push_str(";7");
    }
    if style.flags.contains(Flags::HIDDEN) {
        out.push_str(";8");
    }
    if style.flags.contains(Flags::STRIKEOUT) {
        out.push_str(";9");
    }
    push_fg(out, style.fg);
    push_bg(out, style.bg);
    out.push('m');
}

fn push_fg(out: &mut String, color: Color) {
    match color {
        Color::Named(named) => match named {
            NamedColor::Black | NamedColor::DimBlack => out.push_str(";30"),
            NamedColor::Red | NamedColor::DimRed => out.push_str(";31"),
            NamedColor::Green | NamedColor::DimGreen => out.push_str(";32"),
            NamedColor::Yellow | NamedColor::DimYellow => out.push_str(";33"),
            NamedColor::Blue | NamedColor::DimBlue => out.push_str(";34"),
            NamedColor::Magenta | NamedColor::DimMagenta => out.push_str(";35"),
            NamedColor::Cyan | NamedColor::DimCyan => out.push_str(";36"),
            NamedColor::White | NamedColor::DimWhite => out.push_str(";37"),
            NamedColor::BrightBlack => out.push_str(";90"),
            NamedColor::BrightRed => out.push_str(";91"),
            NamedColor::BrightGreen => out.push_str(";92"),
            NamedColor::BrightYellow => out.push_str(";93"),
            NamedColor::BrightBlue => out.push_str(";94"),
            NamedColor::BrightMagenta => out.push_str(";95"),
            NamedColor::BrightCyan => out.push_str(";96"),
            NamedColor::BrightWhite => out.push_str(";97"),
            NamedColor::Foreground
            | NamedColor::BrightForeground
            | NamedColor::DimForeground
            | NamedColor::Background
            | NamedColor::Cursor => {}
        },
        Color::Indexed(idx) => {
            let _ = write!(out, ";38;5;{idx}");
        }
        Color::Spec(rgb) => {
            let _ = write!(out, ";38;2;{};{};{}", rgb.r, rgb.g, rgb.b);
        }
    }
}

fn push_bg(out: &mut String, color: Color) {
    match color {
        Color::Named(named) => match named {
            NamedColor::Black | NamedColor::DimBlack => out.push_str(";40"),
            NamedColor::Red | NamedColor::DimRed => out.push_str(";41"),
            NamedColor::Green | NamedColor::DimGreen => out.push_str(";42"),
            NamedColor::Yellow | NamedColor::DimYellow => out.push_str(";43"),
            NamedColor::Blue | NamedColor::DimBlue => out.push_str(";44"),
            NamedColor::Magenta | NamedColor::DimMagenta => out.push_str(";45"),
            NamedColor::Cyan | NamedColor::DimCyan => out.push_str(";46"),
            NamedColor::White | NamedColor::DimWhite => out.push_str(";47"),
            NamedColor::BrightBlack => out.push_str(";100"),
            NamedColor::BrightRed => out.push_str(";101"),
            NamedColor::BrightGreen => out.push_str(";102"),
            NamedColor::BrightYellow => out.push_str(";103"),
            NamedColor::BrightBlue => out.push_str(";104"),
            NamedColor::BrightMagenta => out.push_str(";105"),
            NamedColor::BrightCyan => out.push_str(";106"),
            NamedColor::BrightWhite => out.push_str(";107"),
            NamedColor::Background
            | NamedColor::Foreground
            | NamedColor::BrightForeground
            | NamedColor::DimForeground
            | NamedColor::Cursor => {}
        },
        Color::Indexed(idx) => {
            let _ = write!(out, ";48;5;{idx}");
        }
        Color::Spec(rgb) => {
            let _ = write!(out, ";48;2;{};{};{}", rgb.r, rgb.g, rgb.b);
        }
    }
}

/// Whether `cell` is an unwritten/default blank space.
fn is_default_blank(cell: &Cell) -> bool {
    (cell.c == ' ' || cell.c == '\t' || cell.c == '\0')
        && cell.bg == Color::Named(NamedColor::Background)
        && (cell.flags & SGR_FLAGS_MASK).is_empty()
        && cell.zerowidth().is_none()
}

/// Sanitizes a cell character so no C0/C1 control byte can ever inject an
/// escape or query sequence into the snapshot stream.
fn sanitize_cell_char(c: char) -> char {
    match c {
        '\t' | '\0' => ' ',
        c if (c as u32) < 0x20 || c == '\x7f' || ('\u{80}'..='\u{9f}').contains(&c) => ' ',
        c => c,
    }
}

fn row_last_non_blank(row: &Row<Cell>, columns: usize) -> Option<usize> {
    for col in (0..columns).rev() {
        let cell = &row[Column(col)];
        let second_half = cell.flags.contains(Flags::WIDE_CHAR_SPACER)
            && col > 0
            && row[Column(col - 1)].flags.contains(Flags::WIDE_CHAR);
        if second_half {
            return Some(col);
        }
        if !is_default_blank(cell) {
            return Some(col);
        }
    }
    None
}

fn emit_row(
    out: &mut String,
    row: &Row<Cell>,
    columns: usize,
    continues: bool,
    current_style: &mut Style,
) {
    let end_col = if continues {
        // When a wide glyph wrapped at the right margin, alacritty_terminal leaves
        // a LEADING_WIDE_CHAR_SPACER in the final column. Stopping before that
        // column leaves the cursor at `columns - 1`, so writing the next row's
        // wide glyph naturally recreates the wrap and spacer.
        if columns > 0
            && row[Column(columns - 1)]
                .flags
                .contains(Flags::LEADING_WIDE_CHAR_SPACER)
        {
            columns - 1
        } else {
            columns
        }
    } else {
        match row_last_non_blank(row, columns) {
            Some(last) => last + 1,
            None => 0,
        }
    };

    for col in 0..end_col {
        let cell = &row[Column(col)];
        let second_half = cell.flags.contains(Flags::WIDE_CHAR_SPACER)
            && col > 0
            && row[Column(col - 1)].flags.contains(Flags::WIDE_CHAR);
        if second_half {
            continue;
        }
        let style = Style::from_cell(cell);
        if style != *current_style {
            push_sgr(out, style);
            *current_style = style;
        }
        out.push(sanitize_cell_char(cell.c));
        if let Some(extra) = cell.zerowidth() {
            for &zw in extra {
                if (zw as u32) >= 0x20 && zw != '\x7f' && !('\u{80}'..='\u{9f}').contains(&zw) {
                    out.push(zw);
                }
            }
        }
    }
}

/// Serializes `grid` (scrollback history followed by viewport rows) into `out`.
fn emit_grid(out: &mut String, grid: &Grid<Cell>) {
    let columns = grid.columns();
    let screen_lines = grid.screen_lines();
    if columns == 0 || screen_lines == 0 {
        return;
    }

    let history_size = grid.history_size();
    let top = -(history_size as i32);

    // If there is scrollback history, we must emit every viewport row up to
    // `screen_lines - 1` so all `history_size` history lines scroll off the top
    // into scrollback and land at their exact offsets. Without history, stop at
    // the last non-empty row (or cursor line) to avoid trailing blank lines.
    let last_line: i32 = if history_size > 0 {
        screen_lines as i32 - 1
    } else {
        let mut last = -1i32;
        for line in (0..screen_lines as i32).rev() {
            let row = &grid[Line(line)];
            let continues = row[Column(columns - 1)].flags.contains(Flags::WRAPLINE);
            if continues || row_last_non_blank(row, columns).is_some() {
                last = line;
                break;
            }
        }
        last
    };

    if last_line < top {
        return;
    }

    let mut current_style = Style::DEFAULT;
    for line in top..=last_line {
        let row = &grid[Line(line)];
        let is_last = line == last_line;
        let continues = !is_last && row[Column(columns - 1)].flags.contains(Flags::WRAPLINE);
        emit_row(out, row, columns, continues, &mut current_style);
        if !is_last && !continues {
            // Reset non-default background before CRLF so BCE does not bleed.
            if current_style.bg != Color::Named(NamedColor::Background) {
                out.push_str("\x1b[0m");
                current_style = Style::DEFAULT;
            }
            out.push_str("\r\n");
        }
    }

    if !current_style.is_default() {
        out.push_str("\x1b[0m");
    }
}

fn emit_cursor_position(out: &mut String, grid: &Grid<Cell>) {
    let point = grid.cursor.point;
    let row = (point.line.0.max(0) as usize) + 1;
    let col = point.column.0 + 1;
    let _ = write!(out, "\x1b[{row};{col}H");
}

fn emit_title(out: &mut String, title: &str) {
    out.push_str("\x1b]0;");
    for ch in title.chars() {
        if (ch as u32) >= 0x20 && ch != '\x7f' && !('\u{80}'..='\u{9f}').contains(&ch) {
            out.push(ch);
        }
    }
    out.push('\x07');
}

fn emit_modes(out: &mut String, mode: TermMode) {
    // Application cursor keys (DECCKM, ?1)
    if mode.contains(TermMode::APP_CURSOR) {
        out.push_str("\x1b[?1h");
    } else {
        out.push_str("\x1b[?1l");
    }
    // Application keypad (DECKPAM / DECKPNM)
    if mode.contains(TermMode::APP_KEYPAD) {
        out.push_str("\x1b=");
    } else {
        out.push_str("\x1b>");
    }
    // Bracketed paste (?2004)
    if mode.contains(TermMode::BRACKETED_PASTE) {
        out.push_str("\x1b[?2004h");
    } else {
        out.push_str("\x1b[?2004l");
    }
    // Mouse tracking modes (?1000 / ?1002 / ?1003, ?1004, ?1005, ?1006)
    if mode.contains(TermMode::MOUSE_REPORT_CLICK) {
        out.push_str("\x1b[?1000h");
    } else {
        out.push_str("\x1b[?1000l");
    }
    if mode.contains(TermMode::MOUSE_DRAG) {
        out.push_str("\x1b[?1002h");
    } else {
        out.push_str("\x1b[?1002l");
    }
    if mode.contains(TermMode::MOUSE_MOTION) {
        out.push_str("\x1b[?1003h");
    } else {
        out.push_str("\x1b[?1003l");
    }
    if mode.contains(TermMode::FOCUS_IN_OUT) {
        out.push_str("\x1b[?1004h");
    } else {
        out.push_str("\x1b[?1004l");
    }
    if mode.contains(TermMode::UTF8_MOUSE) {
        out.push_str("\x1b[?1005h");
    } else {
        out.push_str("\x1b[?1005l");
    }
    if mode.contains(TermMode::SGR_MOUSE) {
        out.push_str("\x1b[?1006h");
    } else {
        out.push_str("\x1b[?1006l");
    }
    // Autowrap (DECAWM, ?7): was forced on during grid replay.
    if !mode.contains(TermMode::LINE_WRAP) {
        out.push_str("\x1b[?7l");
    }
    // Cursor visibility (DECTCEM, ?25): was hidden during replay.
    if mode.contains(TermMode::SHOW_CURSOR) {
        out.push_str("\x1b[?25h");
    }
}

/// Serializes `term` into a clean, query-free ANSI restoration byte stream.
///
/// When `TermMode::ALT_SCREEN` is active and `saved_primary` holds the primary
/// grid captured before entering alternate screen, the stream restores the
/// primary scrollback and viewport first, then enters alternate screen
/// (`\x1b[?1049h`) and restores the active alternate screen, cursor, and modes.
pub fn serialize<L: EventListener>(
    term: &Term<L>,
    saved_primary: Option<&Grid<Cell>>,
    title: Option<&str>,
) -> Vec<u8> {
    let mode = *term.mode();
    let in_alt = mode.contains(TermMode::ALT_SCREEN);

    let estimated_rows = if in_alt {
        saved_primary.map_or(0, |g| g.history_size() + g.screen_lines()) + term.screen_lines()
    } else {
        term.history_size() + term.screen_lines()
    };
    let mut out = String::with_capacity(estimated_rows.saturating_mul(64).max(256));

    // Clean baseline: leave alt screen if any, reset scroll region & SGR, clear
    // primary scrollback + viewport, home cursor, hide cursor, enable autowrap.
    out.push_str("\x1b[?1049l\x1b[r\x1b[0m\x1b[3J\x1b[2J\x1b[H\x1b[?25l\x1b[?7h");

    if in_alt {
        if let Some(primary) = saved_primary {
            emit_grid(&mut out, primary);
            emit_cursor_position(&mut out, primary);
        }
        // Enter alternate screen, clear it, and draw the active alt grid.
        out.push_str("\x1b[?1049h\x1b[0m\x1b[2J\x1b[H\x1b[?7h");
        emit_grid(&mut out, term.grid());
    } else {
        emit_grid(&mut out, term.grid());
    }

    // Restore active cursor position and active pen SGR template.
    emit_cursor_position(&mut out, term.grid());
    let template_style = Style::from_cell(&term.grid().cursor.template);
    if !template_style.is_default() {
        push_sgr(&mut out, template_style);
    }

    if let Some(title) = title {
        emit_title(&mut out, title);
    }

    emit_modes(&mut out, mode);

    out.into_bytes()
}
