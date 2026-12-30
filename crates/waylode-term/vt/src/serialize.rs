// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The screen and its history as output that brings them back.
//!
//! Fed to a new terminal of the same size and history limit, the bytes leave the same rows, cells,
//! styles, links, wrap marks, cursor and modes. Not kept: the saved cursor, tab stops, colours set by
//! OSC 4 and 10 to 12, character sets, anchors, and a wrap still to come after a row whose last cell was
//! erased since. Blanks with a link, or more
//! than a background colour, come back as printed spaces.
//!
//! The result is bounded: the oldest rows, and before them the links of the oldest rows, are left out.

use std::io::Write;

use waylode_term_core::grid::{CursorShape, TermColor};

use crate::api::Mouse;
use crate::cell::{Cell, Line, Style, attrs};
use crate::screen::{Buffer, MouseEncoding, RowRef, Screen};
use crate::width::width_for;

/// Most bytes of the result.
const MAX_BYTES: usize = 32 << 20;
/// Most bytes of it that are addresses: output has to name one again wherever it goes on.
const MAX_LINK_BYTES: usize = 8 << 20;

/// Output that knows the pen and link it left behind.
#[derive(Default)]
struct Writer {
    out: Vec<u8>,
    pen: Style,
    link: u32,
    /// The rows being written go without their links.
    unlinked: bool,
}

impl Writer {
    fn put(&mut self, args: std::fmt::Arguments<'_>) {
        self.out.write_fmt(args).expect("writing to memory");
    }

    fn color(&mut self, base: u8, color: TermColor) {
        match color {
            TermColor::Default => {}
            TermColor::Indexed(index) => self.put(format_args!(";{base};5;{index}")),
            TermColor::Rgb(c) => self.put(format_args!(";{base};2;{};{};{}", c.r, c.g, c.b)),
        }
    }

    fn style(&mut self, pen: Style) {
        if pen == self.pen {
            return;
        }
        let was_protected = self.pen.attrs() & attrs::PROTECTED != 0;
        self.pen = pen;
        self.out.extend(b"\x1b[0");
        const CODES: [(u32, u8); 8] = [
            (attrs::BOLD, 1),
            (attrs::DIM, 2),
            (attrs::ITALIC, 3),
            (attrs::BLINK, 5),
            (attrs::INVERSE, 7),
            (attrs::HIDDEN, 8),
            (attrs::STRIKE, 9),
            (attrs::OVERLINE, 53),
        ];
        for (_, code) in CODES.iter().filter(|(bit, _)| pen.attrs() & bit != 0) {
            self.put(format_args!(";{code}"));
        }
        if pen.underline() != 0 {
            self.put(format_args!(";4:{}", pen.underline()));
        }
        self.color(38, pen.fg());
        self.color(48, pen.bg());
        self.color(58, pen.underline_color());
        self.out.push(b'm');
        // SGR 0 ended the protection too.
        if pen.attrs() & attrs::PROTECTED != 0 {
            self.out.extend(b"\x1b[1\"q");
        } else if was_protected {
            self.out.extend(b"\x1b[0\"q");
        }
    }
}

/// The rows of one buffer, history first.
struct Rows<'a> {
    screen: &'a Screen,
    alt: bool,
}

impl<'a> Rows<'a> {
    fn get(&self, index: usize) -> Option<RowRef<'a>> {
        self.screen.row_of(index, self.alt)
    }
}

/// No text reaches the last column. A second half whose first is gone is no text.
fn ends_in_gap(line: &Line, cols: usize) -> bool {
    !line.cell(cols - 1).has_content() && line.cell(cols - 2).width() != 2
}

/// The cell at the end of a row is what a wide character left when it had to wrap.
fn left_by_wide(last: Cell, next: Cell) -> bool {
    let empty = !last.has_content() && last.width() == 1;
    empty && next.width() == 2 && (last.style, last.link) == (next.style, next.link)
}

impl Screen {
    pub(crate) fn serialize(&self) -> Vec<u8> {
        let history = self.history.len();
        let mut first = 0;
        loop {
            if let Some(out) = self.serialize_from(first) {
                return out;
            }
            // Half of the rows left, until it fits; at last the screen alone, whatever it takes: the
            // window decides how many cells that is, not the program.
            first = history - (history - first) / 2;
        }
    }

    /// Leaves out the rows before `first`. `None`: too many are left.
    fn serialize_from(&self, first: usize) -> Option<Vec<u8>> {
        let mut writer = Writer::default();
        if !self.flags.grapheme_clustering {
            writer.out.extend(b"\x1b[?2027l");
        }
        let normal = if self.alt { &self.other } else { &self.buf };
        let mut room = MAX_LINK_BYTES;
        let alt_links = if self.alt {
            self.links_from(true, 0, &mut room)
        } else {
            0
        };
        let links = self.links_from(false, first, &mut room);
        let limited = first < self.history.len();
        if !self.write_rows(&mut writer, false, first, links) && limited {
            return None;
        }
        if self.alt {
            self.write_cursor(&mut writer, normal, false);
            writer.style(Style::DEFAULT);
            self.write_link(&mut writer, 0);
            writer.out.extend(b"\x1b[?1049h\x1b[H");
            self.write_rows(&mut writer, true, 0, alt_links);
        }
        self.write_modes(&mut writer);
        // A shell that waits at its prompt will draw it again on the next new width (`prompt.rs`).
        if self.prompt.open && !self.alt {
            writer.out.extend(b"\x1b]133;B\x07");
        }
        Some(writer.out)
    }

    /// The first row from `first` on whose links, with those of all rows below, fit in `room`.
    fn links_from(&self, alt: bool, first: usize, room: &mut usize) -> usize {
        if self.links.is_empty() {
            return first;
        }
        let total = if alt { 0 } else { self.history.len() } + self.rows;
        for index in (first..total).rev() {
            let Some(row) = self.row_of(index, alt) else {
                continue;
            };
            let mut last = 0;
            for cell in row.stored() {
                let link = row.pen(cell.pen()).1;
                if link == std::mem::replace(&mut last, link) {
                    continue;
                }
                let (name, uri) = self.links.get(link).unwrap_or_default();
                let bytes = uri.len() + name.map_or(0, str::len) + 16;
                let Some(left) = room.checked_sub(bytes) else {
                    *room = 0;
                    return index + 1;
                };
                *room = left;
            }
        }
        first
    }

    fn write_link(&self, writer: &mut Writer, link: u32) {
        let link = if writer.unlinked { 0 } else { link };
        if writer.link == link {
            return;
        }
        writer.link = link;
        let (name, uri) = self.links.get(link).unwrap_or_default();
        match name {
            Some(name) => writer.put(format_args!("\x1b]8;id={name};{uri}\x1b\\")),
            None => writer.put(format_args!("\x1b]8;;{uri}\x1b\\")),
        }
    }

    /// Writes the rows from `first` on, those before `links` without theirs. False: they are too many.
    fn write_rows(&self, writer: &mut Writer, alt: bool, first: usize, links: usize) -> bool {
        let rows = Rows { screen: self, alt };
        let buffer = if alt == self.alt {
            &self.buf
        } else {
            &self.other
        };
        let total = if alt { 0 } else { self.history.len() } + self.rows;
        // Rows after the last one in use are blank already.
        let screen = total - self.rows;
        let used = (screen..total)
            .rev()
            .find(|index| {
                rows.get(*index)
                    .is_some_and(|row| row.used() > 0 || row.wrapped)
            })
            .map_or(0, |index| index + 1);
        let total = used
            .max(screen + buffer.y + 1)
            .max(if screen > 0 { total } else { 0 });
        let mut row = rows.get(first);
        // The row was reached by printing its first character.
        let mut printed_into = false;
        for index in first..total {
            let Some(line) = row else { break };
            if writer.out.len() > MAX_BYTES {
                return false;
            }
            writer.unlinked = index < links;
            // Doubling would hold three times the limit while it copies.
            let len = writer.out.len();
            if writer.out.capacity() - len < 1 << 16 {
                writer.out.reserve_exact(len.clamp(1 << 16, 4 << 20));
            }
            let next = rows.get(index + 1).filter(|_| index + 1 < total);
            let goes_on = next.as_ref().is_some_and(|next| next.wrapped);
            let below = next.as_ref().map_or(Cell::BLANK, |next| next.cell(0));
            let left = goes_on && ends_in_gap(&line, self.cols);
            let mut from = 0;
            if printed_into && line.cell(0).style.erased() != Style::DEFAULT {
                // The row may have scrolled in with that character's background.
                from = usize::from(line.cell(0).width());
                self.write_cells(writer, &line, 0, from);
                writer.style(Style::DEFAULT);
                writer.out.extend(b"\x1b[K");
            }
            self.write_cells(writer, &line, from, self.cols - usize::from(left));
            printed_into = false;
            if goes_on {
                printed_into = self.write_wrap(writer, &line, below);
            } else if next.is_some() {
                // The row that scrolls in takes the pen's background.
                writer.style(Style::DEFAULT);
                writer.out.extend(b"\r\n");
            }
            row = next;
        }
        writer.unlinked = false;
        true
    }

    /// Writes a row up to column `to` from the cursor's place, which is column `from`.
    fn write_cells(&self, writer: &mut Writer, line: &Line, from: usize, to: usize) {
        let to = line.used().min(to);
        let mut col = from;
        while col < to {
            let cell = line.cell(col);
            if cell.has_content() {
                writer.style(cell.style);
                self.write_link(writer, cell.link);
                if width_for(cell.code(), self.flags.grapheme_clustering) == 0 {
                    // A mark that stands alone; after a control it joins nothing.
                    writer.out.push(0);
                }
                writer.put(format_args!("{}{}", cell.ch(), line.marks(cell)));
                col += usize::from(cell.width().max(1));
                continue;
            }
            let same = |other: &Cell| {
                !other.has_content() && (other.style, other.link) == (cell.style, cell.link)
            };
            let run = (col..to).map(|col| line.cell(col)).take_while(same).count();
            col += run;
            if cell.style != cell.style.erased() || cell.link != 0 {
                // Erasing keeps no more than the background, so these become printed spaces.
                writer.style(cell.style);
                self.write_link(writer, cell.link);
                writer.out.resize(writer.out.len() + run, b' ');
                continue;
            }
            if cell.style != Style::DEFAULT {
                writer.style(cell.style);
                writer.put(format_args!("\x1b[{run}X"));
            }
            if col < self.cols {
                writer.put(format_args!("\x1b[{run}C"));
            }
        }
    }

    /// Goes from the end of `line` to the next row in the way that marks it as continuing this one.
    /// True if it takes the first character of that row to do so.
    fn write_wrap(&self, writer: &mut Writer, line: &Line, next: Cell) -> bool {
        let last = line.cell(self.cols - 1);
        if left_by_wide(last, next) {
            // The wide character does the same again.
            writer.put(format_args!("\x1b[{}G", self.cols));
            return true;
        }
        if ends_in_gap(line, self.cols) {
            // Only a wide character wraps from here without filling the cell; it is taken out again.
            writer.style(last.style);
            self.write_link(writer, last.link);
            writer.put(format_args!("\x1b[{}G\u{6f22}\r", self.cols));
            writer.style(Style::DEFAULT);
            writer.put(format_args!("\x1b[{}X", self.cols));
            return false;
        }
        writer.style(Style::DEFAULT);
        if next.has_content() && next.width() != 0 {
            return true;
        }
        // Printing is what wraps, so a space goes in and is taken out again.
        writer.out.extend(b" \r\x1b[X");
        false
    }

    /// Puts the cursor where it is in `buffer`; a row it just filled is filled again.
    fn write_cursor(&self, writer: &mut Writer, buffer: &Buffer, origin: bool) {
        let line = &buffer.rows[buffer.y];
        // In origin mode the cursor may be above the region, but output cannot put it there.
        let row = 1 + if origin {
            buffer.y.saturating_sub(buffer.top)
        } else {
            buffer.y
        };
        let mut col = buffer.x;
        if buffer.x >= self.cols {
            col = self.cols - 1;
            if line.cell(col).width() == 0 && !line.cell(col).has_content() {
                col -= 1;
            }
        }
        writer.put(format_args!("\x1b[{row};{}H", col + 1));
        let inside = !origin || (buffer.top..=buffer.bottom).contains(&buffer.y);
        if buffer.x >= self.cols && line.cell(col).has_content() && inside {
            self.write_cells(writer, line, col, self.cols);
        }
    }

    fn write_modes(&self, writer: &mut Writer) {
        let flags = &self.flags;
        if (self.buf.top, self.buf.bottom) != (0, self.rows - 1) {
            writer.put(format_args!(
                "\x1b[{};{}r",
                self.buf.top + 1,
                self.buf.bottom + 1
            ));
        }
        let mouse = match self.mouse {
            Mouse::Off => 0,
            Mouse::Press => 9,
            Mouse::Click => 1000,
            Mouse::Drag => 1002,
            Mouse::Motion => 1003,
        };
        let encoding = match self.mouse_encoding {
            MouseEncoding::Bytes => 0,
            MouseEncoding::Sgr => 1006,
            MouseEncoding::SgrPixels => 1016,
        };
        let modes = [
            (flags.app_cursor, 1),
            (flags.origin, 6),
            (flags.reverse_wrap, 45),
            (flags.app_keypad, 66),
            (flags.focus_reports, 1004),
            (flags.bracketed_paste, 2004),
            (flags.grapheme_clustering, 2027),
            (flags.color_reports, 2031),
            (mouse != 0, mouse),
            (encoding != 0, encoding),
        ];
        for (_, mode) in modes.iter().filter(|(on, _)| *on) {
            writer.put(format_args!("\x1b[?{mode}h"));
        }
        if let Some((shape, blinks)) = flags.cursor {
            let shape = match shape {
                CursorShape::Underline => 4,
                CursorShape::Beam => 6,
                _ => 2,
            };
            writer.put(format_args!("\x1b[{} q", shape - i32::from(blinks)));
        }
        self.write_cursor(writer, &self.buf, flags.origin);
        writer.style(self.pen);
        self.write_link(writer, self.link);
        // These would change what the text above does.
        for (on, sequence) in [
            (flags.insert, "\x1b[4h"),
            (self.newline, "\x1b[20h"),
            (!flags.autowrap, "\x1b[?7l"),
            (!flags.grapheme_clustering, "\x1b[?2027l"),
            (self.cursor_hidden, "\x1b[?25l"),
        ] {
            if on {
                writer.out.extend(sequence.bytes());
            }
        }
    }
}
