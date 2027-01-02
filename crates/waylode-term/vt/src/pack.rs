// SPDX-FileCopyrightText: 2026 Stencil Labs, Inc.
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT

//! The compact form of rows in history.
//!
//! A row is a flag byte, its number of cells and its text in UTF-8, without trailing blanks. How many
//! cells a character takes and which marks it carries need no saying: reading prints the text again.
//! Between the characters stand, as bytes that no text has, changes of pen and hyperlink and the few cells
//! that printing would not give. Ordinary text costs about a byte a cell, and is in this form when it
//! arrives: a row that was only appended to has it ready ([`Line::recorded`]).

use crate::cell::{Cell, Line, Small, Style};
use crate::width::width;

const WRAPPED: u8 = 1;
/// The text is ASCII in the default pen.
const PLAIN: u8 = 2;
/// The flags and the number of cells.
const HEAD: usize = 3;

/// A cell nothing was printed into.
const NULL: u8 = 0;
/// A cell spelt out: its width, the bytes of its marks (one byte each), its character, the marks.
const EXACT: u8 = 1;
/// The second half of a wide character without the first.
const HALF: u8 = 2;
/// Four bytes: the hyperlink of the cells from here on.
const LINK: u8 = 3;
/// With the bits below: the pen of the cells from here on, as those of its three words that are not
/// zero. UTF-8 has no bytes from here up.
const PEN: u8 = 0xf8;

/// The bytes for the change from one style and hyperlink to another, and how many they are.
#[inline]
pub(crate) fn pen_change(old: (Style, u32), new: (Style, u32)) -> ([u8; 18], usize) {
    let mut bytes = [0; 18];
    let mut len = 0;
    if new.0 != old.0 {
        let mut head = PEN;
        len = 1;
        for (bit, word) in new.0.words().into_iter().enumerate() {
            // A word that is zero is overwritten by the next.
            bytes[len..len + 4].copy_from_slice(&word.to_le_bytes());
            head |= u8::from(word != 0) << bit;
            len += 4 * usize::from(word != 0);
        }
        bytes[0] = head;
    }
    if new.1 != old.1 {
        bytes[len] = LINK;
        bytes[len + 1..len + 5].copy_from_slice(&new.1.to_le_bytes());
        len += 5;
    }
    (bytes, len)
}

/// Collects a row's bytes on the stack, where writing one needs no look at the page.
struct Writer<'a> {
    out: &'a mut Vec<u8>,
    buffer: [u8; 256],
    len: usize,
}

impl Writer<'_> {
    #[inline(always)]
    fn word(&mut self, word: u32, len: usize) {
        if self.len > self.buffer.len() - 4 {
            self.flush();
        }
        self.buffer[self.len..self.len + 4].copy_from_slice(&word.to_le_bytes());
        self.len += len;
    }

    fn flush(&mut self) {
        self.out.extend_from_slice(&self.buffer[..self.len]);
        self.len = 0;
    }

    #[inline(always)]
    fn byte(&mut self, byte: u8) {
        self.word(u32::from(byte), 1);
    }

    #[inline(always)]
    fn char(&mut self, code: u32) {
        let last = |shift: u32| 0x80 | code >> shift & 0x3f;
        match code {
            0..0x80 => self.word(code, 1),
            0x80..0x800 => self.word(0xc0 | code >> 6 | last(0) << 8, 2),
            0x800..0x1_0000 => self.word(0xe0 | code >> 12 | last(6) << 8 | last(0) << 16, 3),
            _ => self.word(
                0xf0 | code >> 18 | last(12) << 8 | last(6) << 16 | last(0) << 24,
                4,
            ),
        }
    }

    /// A cell that is more than its character: with marks, or not what printing gives.
    fn marked(&mut self, line: &Line, cell: Cell, whole: bool) {
        let marks = line.marks(cell);
        if !cell.has_content() {
            return self.byte(HALF);
        }
        let plain_marks = marks.chars().all(|ch| width(ch as u32) == 0);
        if (whole || cell.width() == 1) && width(cell.code()) == cell.width() && plain_marks {
            self.char(cell.code());
            marks.bytes().for_each(|byte| self.byte(byte));
        } else {
            self.byte(EXACT);
            self.byte(cell.width());
            self.byte(marks.len() as u8);
            self.char(cell.code());
            marks.bytes().for_each(|byte| self.byte(byte));
            if whole {
                self.byte(HALF);
            }
        }
    }
}

/// Appends the packed form of `line` to `out`.
pub(crate) fn pack(line: &Line, out: &mut Vec<u8>) {
    let Some((bytes, plain)) = line.recorded() else {
        return pack_cells(line, out);
    };
    let flags = (u8::from(line.wrapped) * WRAPPED) | (u8::from(plain) * PLAIN);
    let [low, high] = (line.len() as u16).to_le_bytes();
    out.reserve(HEAD + bytes.len());
    out.extend_from_slice(&[flags, low, high]);
    out.extend_from_slice(bytes);
    debug_assert!(
        same_cells(line, bytes, plain),
        "the record of a row is not its cells"
    );
}

/// Whether the packed `bytes` give the cells of `line`.
fn same_cells(line: &Line, bytes: &[u8], plain: bool) -> bool {
    let mut read = Line::default();
    let head = [u8::from(plain) * PLAIN, 0, 0];
    unpack(&[&head, bytes].concat(), &mut read);
    let one = |line: &Line, col| {
        let cell: Cell = line.cell(col);
        (
            cell.code(),
            cell.width(),
            cell.style,
            cell.link,
            line.marks(cell).to_owned(),
        )
    };
    line.len() == line.used()
        && line.len() == read.len()
        && (0..line.len()).all(|col| one(line, col) == one(&read, col))
}

/// Packs a row from its cells.
fn pack_cells(line: &Line, out: &mut Vec<u8>) {
    let cells = &line.stored()[..line.used()];
    let start = out.len();
    let wrapped = u8::from(line.wrapped) * WRAPPED;
    out.reserve(HEAD + 2 * cells.len());
    let [low, high] = (cells.len() as u16).to_le_bytes();
    out.extend_from_slice(&[wrapped | PLAIN, low, high]);

    // A cell nothing was printed into has the character 0, and so its byte is NULL.
    let plain = plain_prefix(cells);
    out.extend(cells[..plain].iter().map(|cell| cell.word() as u8));
    if plain == cells.len() {
        return;
    }
    out[start] = wrapped;
    let mut out = Writer {
        out,
        buffer: [0; 256],
        len: 0,
    };
    let mut at = plain;
    let mut pen = 0;
    let mut old = line.pen(pen);
    while let Some(&cell) = cells.get(at) {
        at += 1;
        if cell.pen() != pen {
            pen = cell.pen();
            let new = line.pen(pen);
            out.flush();
            let (bytes, len) = pen_change(old, new);
            out.out.extend_from_slice(&bytes[..len]);
            old = new;
        }
        // What is left of a character in this pen is the character, unless it is wide or has marks.
        let rest = cell.word() ^ Small::new(0, 1, pen).word();
        if rest < 0x80 {
            out.byte(rest as u8);
            continue;
        }
        let whole = cells.get(at) == Some(&Small::new(0, 0, pen));
        let wide = rest ^ Small::new(0, 2, 0).word();
        if rest <= CHARS && width(rest as u32) == 1 {
            out.char(rest as u32);
        } else if wide <= CHARS && wide != 0 && whole && width(wide as u32) == 2 {
            at += 1;
            out.char(wide as u32);
        } else {
            let cell = line.spell_out(cell);
            let whole = whole && cell.width() == 2;
            at += usize::from(whole);
            out.marked(line, cell, whole);
        }
    }
    out.flush();
}

/// The largest character.
const CHARS: u64 = 0x10_ffff;

/// How many cells lead the row that are ASCII or nothing in the default pen.
fn plain_prefix(cells: &[Small]) -> usize {
    let plain = |cell: &Small| cell.word() <= Small::PLAIN;
    let chunks = cells.as_chunks::<16>().0.iter();
    let whole = chunks
        .take_while(|chunk| chunk.iter().fold(0, |all, cell| all | cell.word()) <= Small::PLAIN);
    let at = 16 * whole.count();
    at + cells[at..].iter().take_while(|cell| plain(cell)).count()
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn byte(&mut self) -> u8 {
        let (&first, rest) = self.0.split_first().expect("packed row ends early");
        self.0 = rest;
        first
    }

    fn take(&mut self, len: usize) -> &'a [u8] {
        let (taken, rest) = self.0.split_at(len);
        self.0 = rest;
        taken
    }

    fn word(&mut self) -> u32 {
        u32::from_le_bytes([self.byte(), self.byte(), self.byte(), self.byte()])
    }

    /// The character that starts with `lead`.
    fn char(&mut self, lead: u8) -> u32 {
        let len = lead.leading_ones();
        if len == 0 {
            return u32::from(lead);
        }
        let first = u32::from(lead) & (0x7f >> len);
        self.take(len as usize - 1)
            .iter()
            .fold(first, |cp, &b| cp << 6 | u32::from(b & 0x3f))
    }
}

/// Reads a packed row into `line`, which it gets empty.
pub(crate) fn unpack(row: &[u8], line: &mut Line) {
    line.wrapped = row[0] & WRAPPED != 0;
    if row[0] & PLAIN != 0 {
        line.write_ascii(0, &row[HEAD..], Style::DEFAULT, 0);
        return;
    }
    let mut row = Reader(&row[HEAD..]);
    let (mut pen, mut link) = (Style::DEFAULT, 0);
    while !row.0.is_empty() {
        match row.byte() {
            NULL => line.push(Cell::null(pen, link)),
            HALF => line.push(Cell::spacer(pen, link)),
            LINK => link = row.word(),
            EXACT => {
                let (width, marks) = (row.byte(), row.byte());
                let lead = row.byte();
                let cell = Cell::new(row.char(lead), width, pen, link);
                let marks = std::str::from_utf8(row.take(usize::from(marks))).unwrap_or_default();
                line.push_marked(cell, marks);
            }
            words @ PEN.. => {
                let mut word = |bit: u8| if words & bit != 0 { row.word() } else { 0 };
                pen = Style::from_words([word(1), word(2), word(4)]);
            }
            lead => {
                let code = row.char(lead);
                match width(code) {
                    0 => line.mark_last(char::from_u32(code).unwrap_or_default()),
                    2 => {
                        line.push(Cell::new(code, 2, pen, link));
                        line.push(Cell::spacer(pen, link));
                    }
                    _ => line.push(Cell::new(code, 1, pen, link)),
                }
            }
        }
    }
}

/// Whether a packed row continues the one above it.
pub(crate) fn is_wrapped(row: &[u8]) -> bool {
    row[0] & WRAPPED != 0
}

/// How many cells a packed row has.
pub(crate) fn cells(row: &[u8]) -> usize {
    usize::from(u16::from_le_bytes([row[1], row[2]]))
}
