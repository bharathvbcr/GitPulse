// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Credentials taken out of a session's output before it is saved.
//!
//! The rules (`ledger::redact`) read text; a terminal's output is text with
//! escape sequences in it. So the output is read as a terminal reads it, into
//! what is printed and what is not, and the rules see only what is printed. A
//! colour code neither hides a secret nor is taken for part of one, and what is
//! removed is the secret's own characters: every escape sequence stays, in
//! order, with [`REDACTED`] where the secret began.
//!
//! **Segments.** Text is joined across what does not move the cursor (colours,
//! titles, modes) and cut wherever the next character is printed somewhere else:
//! a line's end, a cursor move, an erase. A rule sees one segment at a time, so a
//! value ends there too and one secret never takes the rest of a screen with it.
//!
//! **Lines.** A line longer than the terminal is wide goes on in the next row,
//! and what draws it there moves the cursor on the way: a shell being typed
//! into, `less`, an editor. So the rules see each line a second time, as the
//! cells the segments left in its rows ([`Line`]), and what they find there is
//! taken out as well. That needs the terminal's width.
//!
//! **Values over more than one line.** A private key's lines are hidden for as
//! long as lines like them follow its first. A value that opens a bracket after
//! a credential's name is hidden to the bracket that closes it, or for
//! [`NESTED_MAX`] bytes.
//!
//! **What this misses**, because it reads one line at a time and not the screen:
//! a secret, or a name and its value, drawn in parts in different places (some
//! full-screen programs), one a program wraps short of the terminal's edge, one
//! encoded in some other form (base64, an image), a private key's lines without
//! its first line, and any secret with no name beside it and no known shape.

use super::key_marker;
use crate::ledger::redact::{
    goes_on, may_hold_secret, merged, open_nested, quote_end, secret_spans, unfinished_token,
    GoesOn, Nested, SecretSpan, REDACTED,
};
use crate::terminal::orchestrate::session_token_spans;
use std::ops::Range;
use unicode_width::UnicodeWidthChar;

/// Most bytes of an unfinished segment held back. A longer one is saved in
/// pieces.
const HELD_MAX: usize = 16 * 1024;
/// How much of a long segment stays held after a piece of it is saved, so what
/// crosses the cut is still seen whole.
const OVERLAP: usize = 4 * 1024;
/// The least a cut has to save, so a long segment costs time in proportion.
const CUT_MIN: usize = HELD_MAX / 4;
/// Longest control sequence read as one; a longer one is not a sequence.
const SEQUENCE_MAX: usize = 256;
/// The least base64 in a row that is taken for a private key's, and the least
/// that is by its length alone, not its mix of letters and digits.
const KEY_RUN_MIN: usize = 16;
const KEY_RUN_SURE: usize = 40;
/// How many other lines in a row end the key.
const KEY_GAP_MAX: u8 = 4;
/// How much is hidden of a value in brackets that nothing closes.
const NESTED_MAX: usize = 16 * 1024;
/// Most cells of one line kept to see it as it is drawn. A terminal wider than
/// this is read as one whose width is not known.
const CELLS_MAX: usize = 4096;
/// Most cells printed on one line, over each other too, that are kept.
const PRINTED_MAX: usize = 4 * CELLS_MAX;
/// How many cells of one line are looked at for secrets, counted again each time
/// something is printed over them.
const LOOKED_MAX: usize = 16 * CELLS_MAX;
/// The most a number in a control sequence counts for: more than any terminal's
/// size, and little enough to add to.
const NUMBER_MAX: usize = 1 << 16;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
enum State {
    /// Printing.
    #[default]
    Ground,
    /// After `ESC`, which is at this offset.
    Escape(usize),
    /// In a control sequence whose `ESC` is at this offset.
    Control(usize),
    /// In a string (a title, a link, an image) whose text starts at `text`.
    /// `osc` ones also end at a bell.
    Text { text: usize, osc: bool },
    /// After an `ESC` in that string.
    TextEscape { text: usize, osc: bool },
}

/// What of a secret goes on past what is already saved.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
enum Carry {
    #[default]
    Nothing,
    /// To the end of the word.
    Word,
    /// The next word, wherever it is: output was lost before it.
    Next,
    /// To the closing quote, or the end of the line.
    Quote(u8, usize),
    /// To the end of the line.
    Line,
    /// To the private key's last line.
    Key,
}

/// A private key whose first line has been printed.
#[derive(Debug, Clone, Copy, Default)]
struct KeyLines {
    /// Lines in a row that were not the key's.
    others: u8,
    /// The line before was one of the key's, so a short one is its last.
    after_line: bool,
}

/// Where the cursor goes after a segment.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Move {
    /// To the first column.
    Return,
    /// Down a row, in the same column.
    Down,
    /// To this column of some other row, counted from 0.
    Row(usize),
    /// Within the row: left, right, or to a column.
    Left(usize),
    Right(usize),
    Column(usize),
    /// Up this many rows, in the same column.
    Up(usize),
    /// Nowhere, erasing from the cursor, up to it, or the whole row.
    EraseAfter,
    EraseBefore,
    EraseRow,
    /// Somewhere that is not followed.
    Away,
}

/// A character of the line as it is drawn, and where in `view` it was printed.
/// The second cell of a wide one has no character of its own.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Cell {
    is: Option<char>,
    at: usize,
}

const BLANK: Cell = Cell {
    is: Some(' '),
    at: usize::MAX,
};

/// The line the cursor is on: every row it takes, end to end, so a column is a
/// position's remainder by the terminal's width.
#[derive(Debug, Clone, Default)]
struct Line {
    /// The terminal's width; 0 when it is not known, and no row is ever full.
    width: usize,
    /// Where the next character goes, and how far the line has been written.
    at: usize,
    len: usize,
    /// The last character filled its row: the cursor is still on it.
    full: bool,
    /// The one segment printed on it: where in `view`, and where on the line.
    only: Option<(Range<usize>, usize)>,
    /// With more than one: what they left there, and all that they printed.
    cells: Vec<Cell>,
    printed: Vec<(usize, Cell)>,
    /// How many of its cells have been looked at for secrets, each time.
    looked: usize,
    /// It may show a secret and was printed over too often to go on looking:
    /// all that is still printed on it is taken for one.
    hidden: bool,
}

impl Line {
    fn starting_at(width: usize, at: usize) -> Self {
        Self {
            width,
            at,
            len: at,
            ..Self::default()
        }
    }

    /// The rest of this line, when what was printed on it is let go.
    fn rest(&self, width: usize, at: usize) -> Self {
        Self {
            looked: self.looked,
            hidden: self.hidden,
            ..Self::starting_at(width, at)
        }
    }

    /// The position of the first column of the cursor's row.
    fn row(&self) -> usize {
        match self.width {
            0 => 0,
            width if self.full => self.at.saturating_sub(width),
            width => self.at - self.at % width,
        }
    }

    /// Whether the row before `end` is written to its last cell with something
    /// that a line goes on from: not a blank, nor the frame of a table.
    fn goes_on_after(&self, end: usize, view: &[u8]) -> bool {
        if self.width == 0 || end == 0 || !end.is_multiple_of(self.width) || self.len < end {
            return false;
        }
        if self.hidden {
            return true;
        }
        let last = if self.cells.is_empty() {
            let Some((text, from)) = &self.only else {
                return false;
            };
            let mut cells = Vec::new();
            each_cell(&view[text.clone()], text.start, *from, |at, cell| {
                if at.saturating_add(2) >= end && at < end {
                    cells.push(cell);
                }
            });
            cells.last().copied()
        } else {
            self.cells.get(end - 1).copied()
        };
        last.is_some_and(|cell| {
            cell.is.is_none_or(|is| {
                !is.is_whitespace() && is != '|' && !matches!(is, '\u{2500}'..='\u{257f}')
            })
        })
    }

    /// Forgets the first `view` bytes held, which are before the line.
    fn drop_first(&mut self, view: usize) {
        if let Some((text, _)) = &mut self.only {
            *text = text.start - view..text.end - view;
        }
        let cells = self.cells.iter_mut();
        for cell in cells.chain(self.printed.iter_mut().map(|(_, cell)| cell)) {
            if cell.at != usize::MAX {
                cell.at -= view;
            }
        }
    }

    /// Whether the row that starts at `row` has at most its first cell written,
    /// with what is printed there only to get into it: a space, or the last
    /// character of the row before again.
    fn is_blank_from(&self, row: usize, view: &[u8]) -> bool {
        if self.len <= row {
            return true;
        }
        if self.hidden {
            return self.len == row.saturating_add(1);
        }
        let filler = |last: Option<char>, before: Option<char>| last == Some(' ') || last == before;
        self.len == row.saturating_add(1)
            && row > 0
            && match &self.only {
                Some((text, _)) => {
                    let tail = one_byte_each(&view[text.end - text.len().min(8)..text.end]);
                    let mut last = tail.chars().rev();
                    filler(last.next(), last.next())
                }
                // What was erased there is blank.
                None => {
                    let cell = |at: usize| self.cells.get(at).map_or(Some(' '), |cell| cell.is);
                    filler(cell(row), cell(row - 1))
                }
            }
    }
}

/// Calls `cell` with the position of every cell that `text`, printed from the
/// position `at`, takes. `start` is where `text` is in `view`.
fn each_cell(text: &[u8], start: usize, mut at: usize, mut cell: impl FnMut(usize, Cell)) {
    let mut offset = start;
    for chunk in text.utf8_chunks() {
        for (index, is) in chunk.valid().char_indices() {
            let printed = offset + index;
            if is == '\t' {
                for _ in 0..8 - at % 8 {
                    let is = Some(' ');
                    cell(at, Cell { is, at: printed });
                    at += 1;
                }
                continue;
            }
            let width = is.width().unwrap_or(0);
            for part in 0..width {
                let is = (part == 0).then_some(is);
                cell(at, Cell { is, at: printed });
                at += 1;
            }
        }
        offset += chunk.valid().len();
        for index in 0..chunk.invalid().len() {
            let is = Some('?');
            cell(
                at,
                Cell {
                    is,
                    at: offset + index,
                },
            );
            at += 1;
        }
        offset += chunk.invalid().len();
    }
}

/// How many cells `text` takes, printed from the position `at`.
fn cells_of(text: &[u8], at: usize) -> usize {
    if text.is_ascii() && !text.contains(&b'\t') {
        return text.len();
    }
    let mut end = at;
    each_cell(text, 0, at, |at, _| end = at + 1);
    end - at
}

#[derive(Debug, Clone, Default)]
pub(super) struct StreamRedactor {
    /// What is held, as printed.
    raw: Vec<u8>,
    /// Its printed characters alone, with a line feed at each segment's end.
    view: Vec<u8>,
    /// Where each unbroken run of `view` starts there, and in `raw`.
    runs: Vec<(usize, usize)>,
    /// Where each finished segment ends: in `raw`, past what ended it, and in
    /// `view`, past its line feed.
    ends: Vec<(usize, usize)>,
    /// The line the cursor is on, and how much is before it: what may be saved.
    line: Line,
    before: (usize, usize),
    /// What the lines as they are drawn showed to be secret, in `view`: each
    /// piece, and whether it is a secret's first.
    drawn: Vec<(Range<usize>, bool)>,
    /// Values in brackets still open at the end of a line drawn, by where in
    /// `view` that is.
    drawn_open: Vec<(usize, Nested)>,
    /// The text of each finished string, in `raw`.
    strings: Vec<Range<usize>>,
    state: State,
    /// Where in `raw` a colour sequence ended with nothing after it yet.
    coloured: Option<usize>,
    carry: Carry,
    /// The unfinished string is one a secret was found in when a piece of it
    /// was saved. The rest of it goes too.
    string_hidden: bool,
    /// Where in `view` no value in brackets goes on: a prompt, another screen.
    fresh: Vec<usize>,
    /// Where in `view` each segment ends that is hidden whole.
    hidden: Vec<usize>,
    /// What goes on where a line was cut, by where in `view` that is.
    cuts: Vec<(usize, Carry)>,
    key: Option<KeyLines>,
    /// A value in brackets, and how much more of it is hidden at most.
    nested: Option<(Nested, usize)>,
}

impl StreamRedactor {
    /// For output that starts inside a private key.
    pub(super) fn inside_key() -> Self {
        Self {
            carry: Carry::Key,
            key: Some(KeyLines::default()),
            ..Self::default()
        }
    }

    /// The terminal is `columns` wide from here on. The text being printed goes
    /// on, and so does what was before it on its line: a program does not know of
    /// the new size yet.
    pub(super) fn resize(&mut self, columns: u16) {
        let width = match usize::from(columns) {
            width if width > CELLS_MAX => 0,
            width => width,
        };
        if width == self.line.width {
            return;
        }
        self.cut_line(self.ends.last().copied().unwrap_or_default());
        let at = match width {
            0 => self.line.at,
            width => self.line.at.min(width - 1),
        };
        self.line = self.line.rest(width, at);
    }

    /// Takes the next chunk and returns what may be saved now.
    pub(super) fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(chunk.len() + self.raw.len());
        for piece in chunk.chunks(HELD_MAX) {
            self.read(piece);
            self.save_finished(&mut out);
            if self.raw.len() >= HELD_MAX {
                self.cut_line(self.ends.last().copied().unwrap_or_default());
                self.save_finished(&mut out);
            }
            while self.raw.len() >= HELD_MAX {
                self.save_piece(&mut out);
            }
        }
        out
    }

    /// Lets go of what is held, redacted: the output is over.
    fn flush(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        self.end_text();
        self.end_segment(Move::Away);
        self.save_finished(&mut out);
        out
    }

    /// The same because output was lost here. What comes next may be the rest of
    /// a word whose start is gone, or the value of a name that is, so its first
    /// word is taken out; and what is held may be the start of a secret that is
    /// not one yet.
    pub(super) fn gap(&mut self) -> Vec<u8> {
        let from = self.ends.last().map_or(0, |(_, view)| *view);
        let held = one_byte_each(&self.view[from..]);
        if let Some(token) = unfinished_token(&held) {
            self.drawn
                .push((from + token.start..from + token.end, true));
        }
        let goes = goes_on(&held);
        let out = self.flush();
        self.carry = match goes {
            GoesOn::Quote(quote, level) => Carry::Quote(quote, level),
            GoesOn::Line => Carry::Line,
            GoesOn::Nested(nested) => {
                self.nested = Some((nested, NESTED_MAX));
                Carry::Nothing
            }
            GoesOn::Word | GoesOn::Nothing => Carry::Next,
        };
        out
    }

    /// The last of the output, when the session or the host ends.
    pub(super) fn finish(mut self) -> Vec<u8> {
        self.flush()
    }

    /// What is held, as it would be saved if the output ended here. The
    /// redactor itself is left as it is.
    #[cfg(test)]
    pub(super) fn held(&self) -> Vec<u8> {
        self.clone().finish()
    }

    /// Bytes of output taken in and not yet given back.
    pub(super) fn held_len(&self) -> usize {
        self.raw.len()
    }

    // -- reading what a terminal would print ---------------------------------

    fn read(&mut self, bytes: &[u8]) {
        let mut at = 0;
        while at < bytes.len() {
            if self.state == State::Ground {
                let printed = bytes[at..]
                    .iter()
                    .position(|b| (*b < 0x20 && *b != b'\t') || *b == 0x7f)
                    .unwrap_or(bytes.len() - at);
                if printed > 0 {
                    self.print(&bytes[at..at + printed]);
                    at += printed;
                    continue;
                }
            }
            self.control(bytes[at]);
            at += 1;
        }
    }

    fn print(&mut self, text: &[u8]) {
        let here = (self.view.len(), self.raw.len());
        // Goes on from the run before when nothing was between them, not even
        // a segment's end: the segments before are dropped with their runs.
        let follows = self.view.last() != Some(&b'\n')
            && self
                .runs
                .last()
                .is_some_and(|(view, raw)| here.0 - view == here.1 - raw);
        if !follows {
            self.runs.push(here);
        }
        self.view.extend_from_slice(text);
        self.raw.extend_from_slice(text);
        self.coloured = None;
    }

    fn control(&mut self, byte: u8) {
        self.raw.push(byte);
        let here = self.raw.len();
        match self.state {
            State::Ground => match byte {
                0x1b => self.state = State::Escape(here - 1),
                b'\r' => self.end_segment(Move::Return),
                0x08 => self.end_segment(Move::Left(1)),
                b'\n' | 0x0b | 0x0c => self.end_segment(Move::Down),
                _ => {}
            },
            State::Escape(start) => match byte {
                b'[' => self.state = State::Control(start),
                b']' => {
                    self.state = State::Text {
                        text: here,
                        osc: true,
                    }
                }
                b'P' | b'X' | b'^' | b'_' => {
                    self.state = State::Text {
                        text: here,
                        osc: false,
                    }
                }
                // Intermediates, as in `ESC ( B`.
                0x20..=0x2f if here - start <= SEQUENCE_MAX => {}
                // Cursor saved, restored or moved, or the terminal reset. Not
                // after an intermediate, where the same byte means a font.
                b'7' | b'8' | b'D' | b'E' | b'M' | b'c' if here - start == 2 => {
                    self.state = State::Ground;
                    self.end_segment(match byte {
                        b'D' => Move::Down,
                        b'E' => Move::Row(0),
                        _ => Move::Away,
                    });
                }
                // The other sequences of two that are in use, and a font's name.
                b'=' | b'>' | b'H' | b'Z' => self.state = State::Ground,
                0x30..=0x7e if here - start > 2 => self.state = State::Ground,
                // Not a sequence. The character may begin a secret.
                _ => self.again(byte),
            },
            State::Control(start) => match byte {
                0x20..=0x3f if here - start <= SEQUENCE_MAX => {}
                0x40..=0x7e => {
                    self.state = State::Ground;
                    self.end_control(start);
                }
                _ => self.again(byte),
            },
            State::Text { text, osc } => match byte {
                0x07 if osc => self.end_string(text, here - 1),
                0x18 | 0x1a => self.end_string(text, here - 1),
                0x1b => self.state = State::TextEscape { text, osc },
                _ => {}
            },
            State::TextEscape { text, .. } => {
                self.end_string(text, here - 2);
                // Anything but the string's own end starts a sequence.
                if byte != b'\\' {
                    self.raw.pop();
                    self.state = State::Escape(here - 2);
                    self.control(byte);
                }
            }
        }
    }

    /// `byte` does not go on the sequence it is in: that one is over, and the
    /// byte is read on its own.
    fn again(&mut self, byte: u8) {
        self.raw.pop();
        self.state = State::Ground;
        self.read(&[byte]);
    }

    fn end_control(&mut self, start: usize) {
        let body = &self.raw[start + 2..];
        let (parameters, last) = body.split_at(body.len() - 1);
        let private = matches!(parameters.first(), Some(b'<'..=b'?'));
        let number = |index: usize, missing: usize| {
            parameters
                .split(|b| *b == b';')
                .nth(index)
                .filter(|digits| digits.iter().all(u8::is_ascii_digit))
                .map(|digits| {
                    digits.iter().fold(0, |number: usize, digit| {
                        (number * 10 + usize::from(digit - b'0')).min(NUMBER_MAX)
                    })
                })
                .filter(|number| *number > 0)
                .unwrap_or(missing)
        };
        let mode = |of: &[&[u8]]| {
            private
                && parameters[1..]
                    .split(|b| *b == b';')
                    .any(|mode| of.contains(&mode))
        };
        let to = match last[0] {
            b'm' => {
                self.coloured = Some(self.raw.len());
                return;
            }
            // `grep` and `gcc` erase the rest of the line after every colour.
            // The next character is printed right after the last one.
            b'K' if matches!(parameters, b"" | b"0") && self.coloured == Some(start) => return,
            b'K' => match number(0, 0) {
                0 => Move::EraseAfter,
                1 => Move::EraseBefore,
                _ => Move::EraseRow,
            },
            b'h' | b'l' if mode(&[b"47", b"1047", b"1049"]) => {
                self.end_segment(Move::Away);
                self.fresh.push(self.view.len());
                return;
            }
            // A shell takes a line: its prompt is there, or comes next.
            b'h' if mode(&[b"2004"]) => {
                self.end_segment(Move::Right(0));
                self.fresh.push(self.view.len());
                return;
            }
            b'h' | b'l' => return,
            b'J' => {
                let whole = number(0, 0) >= 2;
                self.end_segment(Move::Away);
                if whole {
                    self.fresh.push(self.view.len());
                }
                return;
            }
            b'c' | b'g' | b'n' | b'p' | b'q' | b't' => return,
            b'u' if private => return,
            b'H' | b'f' => Move::Row(number(1, 1).saturating_sub(1)),
            b'E' | b'F' => Move::Row(0),
            b'A' => Move::Up(number(0, 1)),
            b'C' | b'a' => Move::Right(number(0, 1)),
            b'D' => Move::Left(number(0, 1)),
            b'G' | b'`' => Move::Column(number(0, 1).saturating_sub(1)),
            _ => Move::Away,
        };
        self.end_segment(to);
    }

    fn end_string(&mut self, text: usize, end: usize) {
        self.strings.push(text..end);
        self.state = State::Ground;
    }

    /// The secrets in the text of the string `text`.
    fn string_cuts(&self, text: &Range<usize>, mut found: impl FnMut(Range<usize>)) {
        if self.string_hidden && self.strings.first() == Some(text) {
            found(0..text.len());
        } else {
            string_secrets(&self.raw[text.clone()], found);
        }
    }

    /// Ends whatever sequence is unfinished, as if the output stopped here.
    fn end_text(&mut self) {
        if let State::Text { text, .. } | State::TextEscape { text, .. } = self.state {
            self.strings.push(text..self.raw.len());
        }
        self.state = State::Ground;
    }

    /// The next character is printed somewhere else: the text since the last
    /// such move is a segment, and is now part of the line.
    fn end_segment(&mut self, to: Move) {
        let from = self.ends.last().map_or(0, |(_, view)| *view);
        let text = from..self.view.len();
        self.view.push(b'\n');
        self.ends.push((self.raw.len(), self.view.len()));
        self.coloured = None;
        self.draw(text);
        self.go(to);
    }

    // -- the line as it is drawn ----------------------------------------------

    /// Adds the segment `text` of `view` to the line.
    fn draw(&mut self, text: Range<usize>) {
        if text.is_empty() {
            return;
        }
        let line = &mut self.line;
        let from = line.at;
        line.at = from.saturating_add(cells_of(&self.view[text.clone()], from));
        line.full = line.width > 0 && line.at > from && line.at.is_multiple_of(line.width);
        line.len = line.len.max(line.at);
        if line.hidden {
            self.hide(text);
            return;
        }
        if line.only.is_none() && line.cells.is_empty() {
            line.only = Some((text, from));
            return;
        }
        if line.looked >= LOOKED_MAX && self.may_show_a_secret(&text) {
            // What was printed since the last look is not hidden by this.
            self.look();
            self.line.hidden = true;
            self.line.only = None;
            self.line.cells = Vec::new();
            self.line.printed = Vec::new();
            self.hide(text);
            return;
        }
        let line = &mut self.line;
        if line.len > CELLS_MAX || line.printed.len() > PRINTED_MAX || line.looked >= LOOKED_MAX {
            if line.looked >= LOOKED_MAX {
                // With nothing like a secret on it, it is followed anew.
                line.looked = 0;
            }
            let earlier = self.ends.len().checked_sub(2).map(|last| self.ends[last]);
            let (at, full) = (line.at, line.full);
            (line.at, line.full) = (from, false);
            self.cut_line(earlier.unwrap_or_default());
            let line = &mut self.line;
            let past = at.saturating_sub(from);
            line.only = Some((text, line.at));
            line.at = line.at.saturating_add(past);
            line.len = line.at;
            line.full = full;
            return;
        }
        if let Some((first, from)) = self.line.only.take() {
            self.place(first, from);
        }
        // Looked at before a character of it is printed over, and is gone.
        let mut over = false;
        let cells = &self.line.cells;
        each_cell(&self.view[text.clone()], text.start, from, |at, cell| {
            over |= cells
                .get(at)
                .is_some_and(|was| was.is != Some(' ') && was.is != cell.is);
        });
        if over {
            self.look();
        }
        self.place(text, from);
    }

    /// Whether the line, or `text` that is printed on it now, may show one.
    fn may_show_a_secret(&self, text: &Range<usize>) -> bool {
        may_hold_secret(self.drawn_text().0.as_bytes()) || may_hold_secret(&self.view[text.clone()])
    }

    /// Takes the segment `text`, the last one, for a secret.
    fn hide(&mut self, text: Range<usize>) {
        self.hidden.push(text.end + 1);
        self.drawn.push((text, true));
    }

    /// Keeps `text`, whose place on the line is known to be within [`CELLS_MAX`].
    fn place(&mut self, text: Range<usize>, from: usize) {
        let Line { cells, printed, .. } = &mut self.line;
        each_cell(&self.view[text.clone()], text.start, from, |at, cell| {
            if cells.len() <= at {
                cells.resize(at.saturating_add(1), BLANK);
            }
            cells[at] = cell;
            printed.push((at, cell));
        });
        #[cfg(test)]
        assert!(
            cells.len() <= CELLS_MAX && printed.len() <= PRINTED_MAX + 8 * HELD_MAX,
            "{} cells and {} printed are held for one line",
            cells.len(),
            printed.len()
        );
    }

    fn erase(&mut self, range: Range<usize>) {
        if range.start >= self.line.len || self.line.hidden {
            return;
        }
        if self.line.len > CELLS_MAX {
            // Too long to follow: what is on it stays as it was printed, and
            // each piece of it is read on its own.
            self.cut_line(self.ends.last().copied().unwrap_or_default());
            return;
        }
        if let Some((first, from)) = self.line.only.take() {
            self.place(first, from);
        }
        let end = range.end.min(self.line.cells.len());
        let start = range.start.min(end);
        if self.line.cells[start..end]
            .iter()
            .any(|cell| cell.is != Some(' '))
        {
            self.look();
        }
        self.line.cells[start..end].fill(BLANK);
        if end == self.line.cells.len() {
            self.line.cells.truncate(start);
            self.line.len = self.line.len.min(start.max(self.line.at));
        }
    }

    fn go(&mut self, to: Move) {
        let row = self.line.row();
        let (width, at) = (self.line.width, self.line.at);
        let row_end = match width {
            0 => usize::MAX,
            width => row.saturating_add(width),
        };
        let last = |at: usize| match width {
            0 => at.min(CELLS_MAX),
            _ => at.min(row_end.saturating_sub(1)),
        };
        let next = match to {
            Move::Return => row,
            // Nothing moved.
            Move::Right(0) => return,
            Move::Left(by) => last(at).saturating_sub(by).max(row),
            Move::Right(by) => last(at.saturating_add(by)),
            Move::Column(column) => last(row.saturating_add(column)),
            Move::Up(rows) if width > 0 && rows <= row / width => {
                last(at).saturating_sub(rows.saturating_mul(width))
            }
            Move::EraseAfter => return self.erase(last(at)..row_end),
            Move::EraseBefore => return self.erase(row..last(at).saturating_add(1)),
            Move::EraseRow => return self.erase(row..row_end),
            // The next row, from its start: more of the line when this one is
            // full to its edge.
            Move::Down | Move::Row(0)
                if (to != Move::Down || at == row || self.line.full)
                    && self.line.len == row_end
                    && self.line.goes_on_after(row_end, &self.view) =>
            {
                row_end
            }
            // The row it is in already, which the last one went on into.
            Move::Row(0)
                if at <= row.saturating_add(1)
                    && self.line.is_blank_from(row, &self.view)
                    && self.line.goes_on_after(row, &self.view) =>
            {
                row
            }
            Move::Down | Move::Up(_) => return self.end_line(last(at).saturating_sub(row)),
            Move::Row(column) => {
                let widest = if width == 0 { CELLS_MAX } else { width - 1 };
                return self.end_line(column.min(widest));
            }
            Move::Away => return self.end_line(0),
        };
        self.line.at = next;
        self.line.full = false;
    }

    /// Nothing more is printed on the line: what is held of it may be saved.
    fn end_line(&mut self, column: usize) {
        self.look();
        if !self.line.cells.is_empty() {
            let text = self.drawn_text().0;
            if let Some((nested, _)) =
                open_nested(&text).filter(|(_, at)| opens_block(&text[*at..]))
            {
                self.drawn_open.push((self.view.len(), nested));
            }
        }
        self.line = Line::starting_at(self.line.width, column);
        self.before = self.ends.last().copied().unwrap_or_default();
    }

    /// The same for a line that goes on but is too long to hold: what is printed
    /// of it up to `end`, in `raw` and in `view`, may be saved. What it was in
    /// the middle of there goes on.
    fn cut_line(&mut self, end: (usize, usize)) {
        if end.1 == 0 {
            return;
        }
        if let Some((first, from)) = self.line.only.take() {
            if self.line.len <= CELLS_MAX {
                self.place(first, from);
            } else {
                self.line.only = Some((first, from));
            }
        }
        // It may be cut in a token too short to be known for one yet.
        self.look_at(true);
        let mut text = match &self.line.only {
            Some((text, _)) => one_byte_each(&self.view[text.clone()]),
            None => self.drawn_text().0,
        };
        let row = self.line.row();
        if self.line.at == row
            && self.line.is_blank_from(row, &self.view)
            && self.line.goes_on_after(row, &self.view)
        {
            // Not what was printed only to get into the row.
            text.truncate(text.trim_end_matches(' ').len());
        }
        let carry = match goes_on(&text) {
            GoesOn::Nothing | GoesOn::Nested(_) => Carry::Nothing,
            GoesOn::Word => Carry::Next,
            GoesOn::Quote(quote, level) => Carry::Quote(quote, level),
            GoesOn::Line => Carry::Line,
        };
        // Nothing printed since the last cut is nothing more to know.
        if !text.is_empty() {
            self.cuts.push((end.1, carry));
        }
        let column = match self.line.width {
            0 => 0,
            _ => self.line.at.saturating_sub(row),
        };
        self.line = self.line.rest(self.line.width, column);
        self.before = end;
    }

    /// The line as it is drawn, and where in `view` each character of it is.
    fn drawn_text(&self) -> (String, Vec<(usize, usize, usize)>) {
        let mut text = String::with_capacity(self.line.cells.len());
        let mut from = Vec::with_capacity(self.line.cells.len());
        for (position, cell) in self.line.cells.iter().enumerate() {
            if let Some(is) = cell.is {
                from.push((text.len(), position, cell.at));
                text.push(is);
            }
        }
        (text, from)
    }

    /// Finds the secrets in the line as it is drawn, which none of its segments
    /// may show.
    fn look(&mut self) {
        self.look_at(false);
    }

    /// The same, and for the start of a token when the line is `cut` here.
    fn look_at(&mut self, cut: bool) {
        if self.line.cells.is_empty() {
            return;
        }
        self.line.looked = self.line.looked.saturating_add(self.line.cells.len());
        let (text, from) = self.drawn_text();
        if !may_hold_secret(text.as_bytes()) {
            return;
        }
        let spans = secret_spans(&text).into_iter().map(|span| span.secret);
        let start = unfinished_token(text.trim_end_matches(' ')).filter(|_| cut);
        for secret in spans.chain(session_token_spans(&text)).chain(start) {
            let index = |offset: usize| from.partition_point(|(at, _, _)| *at < offset);
            let of = &from[index(secret.start)..index(secret.end)];
            let mut pieces: Vec<Range<usize>> = Vec::new();
            let mut take = |at: usize| {
                if at == usize::MAX {
                    return;
                }
                // One character, not all that is held after it.
                let most = self.view.len().min(at.saturating_add(4));
                let width = self.view[at..most].utf8_chunks().next().map_or(1, |chunk| {
                    chunk.valid().chars().next().map_or(1, char::len_utf8)
                });
                match pieces.last_mut() {
                    Some(last) if last.end == at => last.end = at + width,
                    _ => pieces.push(at..at + width),
                }
            };
            for (_, _, at) in of {
                take(*at);
            }
            // The same characters printed there before: a shell draws the first
            // one of a row twice.
            let (Some(first), Some(last)) = (of.first(), of.last()) else {
                continue;
            };
            for (position, cell) in &self.line.printed {
                if (first.1..=last.1).contains(position)
                    && self.line.cells[*position] != *cell
                    && self.line.cells[*position].is == cell.is
                {
                    take(cell.at);
                }
            }
            let start = pieces.iter().map(|piece| piece.start).min();
            self.drawn.extend(
                pieces
                    .into_iter()
                    .map(|piece| (piece.clone(), Some(piece.start) == start)),
            );
        }
    }

    // -- saving ---------------------------------------------------------------

    /// Moves every finished line to `out`, redacted.
    fn save_finished(&mut self, out: &mut Vec<u8>) {
        let (raw_end, view_end) = std::mem::take(&mut self.before);
        if view_end == 0 {
            return;
        }
        let clean = self.key.is_none()
            && self.nested.is_none()
            && self.carry == Carry::Nothing
            && self.cuts.is_empty()
            && self.drawn.is_empty()
            && self.drawn_open.is_empty()
            && !self.string_hidden
            && !may_hold_secret(&self.view[..view_end])
            && self
                .strings
                .iter()
                .all(|text| !holds_something(&self.raw[text.clone()]));
        if clean {
            out.extend_from_slice(&self.raw[..raw_end]);
        } else {
            let mut from = 0;
            let mut secrets = Vec::new();
            let finished = self.ends.partition_point(|(_, view)| *view <= view_end);
            for index in 0..finished {
                let end = self.ends[index].1;
                if self.hidden.binary_search(&end).is_ok() {
                    // All of it is taken out already.
                    self.carry = Carry::Nothing;
                    let text = one_byte_each(&self.view[from..end - 1]);
                    if self.key.is_none() && opens_key(&text.to_ascii_lowercase()) {
                        self.key = Some(KeyLines::default());
                    }
                } else {
                    // Without the line feed that ends it.
                    secrets.extend(self.segment_secrets(from..end - 1, true).0);
                }
                for (_, nested) in self.drawn_open.iter().filter(|(at, _)| *at == end) {
                    self.nested = Some((*nested, NESTED_MAX));
                }
                if self.fresh.contains(&end) {
                    self.nested = None;
                }
                for (_, carry) in self.cuts.iter().filter(|(at, _)| *at == end) {
                    self.carry = *carry;
                }
                from = end;
            }
            self.save(raw_end, &secrets, out);
            self.string_hidden = false;
        }
        self.drop_first(raw_end, view_end);
    }

    /// Saves the first part of a segment that is too long to hold.
    fn save_piece(&mut self, out: &mut Vec<u8>) {
        let raw_len = self.raw.len();
        let target = raw_len - OVERLAP;
        // Nothing but the text of one long string (an image): it is cut itself.
        if let State::Text { text, osc } | State::TextEscape { text, osc } = self.state {
            if text <= target {
                let mut secret = None;
                string_secrets(&self.raw[text..], |found| {
                    if found.end > target - text {
                        secret.get_or_insert(text + found.start);
                    }
                });
                let hidden = self.string_hidden || secret.is_some();
                self.strings.push(text..target);
                let (secrets, _) = self.segment_secrets(0..self.view.len(), false);
                self.save(target, &secrets, out);
                self.string_hidden = hidden;
                self.pass(self.view.len());
                self.drop_first(target, self.view.len());
                self.state = match self.state {
                    State::TextEscape { .. } => State::TextEscape { text: 0, osc },
                    _ => State::Text { text: 0, osc },
                };
                return;
            }
        }
        let key = self.key;
        let (secrets, wholes) = if self.line.hidden {
            (std::iter::once(0..self.view.len()).collect(), Vec::new())
        } else {
            self.segment_secrets(0..self.view.len(), false)
        };
        // Where the unfinished sequence starts, which is never cut.
        let sequence = match self.state {
            State::Ground => raw_len,
            State::Escape(start) | State::Control(start) => start,
            State::Text { text, .. } | State::TextEscape { text, .. } => text - 2,
        };
        let mut cut = self.view_offset(target);
        while cut > 0 && self.view.get(cut).is_some_and(|b| b & 0xc0 == 0x80) {
            cut -= 1;
        }
        let mut inside = false;
        if let Some(whole) = wholes.iter().find(|w| w.start < cut && cut < w.end) {
            if self.raw_offset(whole.start) >= CUT_MIN {
                cut = whole.start;
            } else {
                cut = whole.end;
                inside = cut == self.view.len();
            }
        }
        let raw_cut = if cut == self.view.len() || self.raw_offset(cut) < CUT_MIN {
            cut = self.view.len();
            sequence
        } else {
            self.raw_offset(cut)
        };
        self.save(raw_cut, &secrets, out);
        self.pass(cut);
        let rest = self.raw.split_off(raw_cut);
        *self = Self {
            line: std::mem::take(&mut self.line),
            // The first part's own have ended where it does, unless the cut is
            // inside one: a later one is seen again in the rest.
            carry: if inside {
                self.inside()
            } else {
                Carry::Nothing
            },
            key: if inside { self.key } else { key },
            nested: self.nested.filter(|_| inside),
            ..Self::default()
        };
        self.read(&rest);
        // A sequence that alone is too long to hold is not one.
        if self.raw.len() >= HELD_MAX {
            self.end_text();
            let (len, view) = (self.raw.len(), self.view.len());
            self.save(len, &[], out);
            self.pass(view);
            self.drop_first(len, view);
        }
    }

    /// What goes on past the end of `view`, which is inside a secret.
    fn inside(&self) -> Carry {
        if self.carry != Carry::Nothing {
            return self.carry;
        }
        let text = one_byte_each(&self.view);
        if opens_key(&text.to_ascii_lowercase()) {
            return Carry::Key;
        }
        match goes_on(&text) {
            GoesOn::Quote(quote, level) => Carry::Quote(quote, level),
            GoesOn::Line => Carry::Line,
            GoesOn::Nested(_) => Carry::Nothing,
            GoesOn::Word | GoesOn::Nothing if self.nested.is_some() => Carry::Nothing,
            GoesOn::Word | GoesOn::Nothing => Carry::Word,
        }
    }

    /// The cursor is past the first `view` bytes of a segment that is not yet
    /// part of the line.
    fn pass(&mut self, view: usize) {
        let past = cells_of(&self.view[..view], self.line.at);
        let at = self.line.at.saturating_add(past);
        let width = self.line.width;
        self.line = self.line.rest(width, if width == 0 { 0 } else { at });
    }

    /// The secrets in one segment of `view`, and in each what it was known by.
    /// It is all there is of the segment when it has `ended`.
    fn segment_secrets(
        &mut self,
        segment: Range<usize>,
        ended: bool,
    ) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
        let text = one_byte_each(&self.view[segment.clone()]);
        let mut found = Vec::new();
        let mask = |range: Range<usize>| SecretSpan {
            secret: range.clone(),
            whole: range,
        };
        let word_end = |from: usize| {
            text[from..]
                .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ','))
                .map_or(text.len(), |end| from + end)
        };
        let carry = std::mem::take(&mut self.carry);
        let (start, mut from) = match carry {
            Carry::Nothing => (0, 0),
            Carry::Word => (0, word_end(0)),
            Carry::Next => {
                match text.find(|c: char| !c.is_whitespace() && !matches!(c, '"' | '\'' | ',')) {
                    Some(start) => (start, word_end(start)),
                    None => {
                        self.carry = Carry::Next;
                        (0, 0)
                    }
                }
            }
            Carry::Quote(quote, level) => (0, quote_end(&text, quote, level).unwrap_or(text.len())),
            Carry::Line => (0, text.len()),
            Carry::Key => match key_marker(&text.to_ascii_lowercase(), "-----end") {
                Some((_, end)) => {
                    self.key = None;
                    (0, end)
                }
                None => (0, text.len()),
            },
        };
        found.push(mask(start..from));
        if !ended && from == text.len() && from > start {
            self.carry = if carry == Carry::Next {
                Carry::Word
            } else {
                carry
            };
        }
        if let Some((mut nested, left)) = self.nested.take() {
            let end = nested.end_in(&text[from..]).map(|end| from + end);
            let shown = &text[from..end.unwrap_or(text.len())];
            let inner = |c: char| c.is_ascii_graphic() && c != '|';
            if let (Some(first), Some(last)) = (shown.find(inner), shown.rfind(inner)) {
                // To the very end when it goes on, so no cut falls before it.
                let last = if ended { last + 1 } else { shown.len() };
                found.push(mask(from + first..from + last));
            }
            // A key in it is hidden with it, but may go on after it.
            self.key_line(shown);
            if self.key.is_none()
                && shown.contains("-----")
                && opens_key(&shown.to_ascii_lowercase())
            {
                self.key = Some(KeyLines::default());
            }
            if end.is_none() {
                if ended {
                    nested.next_line();
                }
                let left = left.saturating_sub(shown.len() + 1);
                self.nested = (left > 0 || !ended).then_some((nested, left));
            }
            from = end.unwrap_or(text.len());
        }
        for line in self.key_line(&text[from..]) {
            found.push(mask(from + line.start..from + line.end));
        }
        let rest = &text[from..];
        if may_hold_secret(rest.as_bytes()) {
            let tokens = session_token_spans(rest).map(mask);
            found.extend(
                secret_spans(rest)
                    .into_iter()
                    .chain(tokens)
                    .map(|span| SecretSpan {
                        secret: from + span.secret.start..from + span.secret.end,
                        whole: from + span.whole.start..from + span.whole.end,
                    }),
            );
            if self.key.is_none() && opens_key(&rest.to_ascii_lowercase()) {
                self.key = Some(KeyLines::default());
            }
            if let Some((mut nested, at)) = open_nested(rest) {
                if ended {
                    nested.next_line();
                }
                if !ended || opens_block(&rest[at..]) {
                    self.nested = Some((nested, NESTED_MAX));
                }
            }
        }
        let place = |range: Range<usize>| segment.start + range.start..segment.start + range.end;
        merged(found)
            .into_iter()
            .map(|span| (place(span.secret), place(span.whole)))
            .unzip()
    }

    /// The parts of `text` that belong to the private key being printed, if one
    /// is. The key ends with its last line, or once other lines follow.
    fn key_line(&mut self, text: &str) -> Vec<Range<usize>> {
        let Some(mut key) = self.key else {
            return Vec::new();
        };
        if !text.contains(|c: char| c.is_ascii_alphanumeric()) {
            return Vec::new();
        }
        if let Some((marker, end)) = key_marker(&text.to_ascii_lowercase(), "-----end") {
            self.key = None;
            let runs = key_runs(&text[..marker], key.after_line).0;
            let start = runs.first().map_or(marker, |run| run.start);
            return std::iter::once(start..end).collect();
        }
        let (runs, sure) = key_runs(text, key.after_line);
        key.after_line = sure;
        key.others = if sure { 0 } else { key.others + 1 };
        self.key = (key.others < KEY_GAP_MAX).then_some(key);
        runs
    }

    /// Writes the first `raw_end` bytes held to `out` without the secrets,
    /// which are in `view`, or those in the text of a string.
    fn save(&self, raw_end: usize, secrets: &[Range<usize>], out: &mut Vec<u8>) {
        let mut cuts: Vec<(Range<usize>, bool)> = Vec::new();
        for secret in secrets {
            let mut at = secret.start;
            while at < secret.end {
                let run = self.runs.partition_point(|(view, _)| *view <= at) - 1;
                let next = self.runs.get(run + 1).map_or(usize::MAX, |(view, _)| *view);
                let end = secret.end.min(next);
                let (view, raw) = self.runs[run];
                cuts.push((raw + at - view..raw + end - view, at == secret.start));
                at = end;
            }
        }
        // The same can be found in a segment and in the line as it is drawn.
        cuts.extend(self.drawn.iter().flat_map(|(piece, first)| {
            let mut first = *first;
            let mut at = piece.start;
            std::iter::from_fn(move || {
                let run = self.runs.partition_point(|(view, _)| *view <= at);
                let (view, raw) = *self.runs.get(run.checked_sub(1)?)?;
                let next = self.runs.get(run).map_or(usize::MAX, |(view, _)| *view);
                let end = piece.end.min(next);
                (at < end).then(|| {
                    let cut = (
                        raw + at - view..raw + end - view,
                        std::mem::take(&mut first),
                    );
                    at = end;
                    cut
                })
            })
        }));
        for text in &self.strings {
            self.string_cuts(text, |secret| {
                cuts.push((text.start + secret.start..text.start + secret.end, true));
            });
        }
        cuts.sort_by_key(|(range, first)| (range.start, !first));
        let mut at = 0;
        for (range, first) in cuts {
            if range.start >= raw_end {
                break;
            }
            // Part of the one before, or all of it.
            if range.start < at {
                at = at.max(range.end.min(raw_end));
                continue;
            }
            out.extend_from_slice(&self.raw[at..range.start]);
            if first && !(range.start == at && out.ends_with(REDACTED.as_bytes())) {
                out.extend_from_slice(REDACTED.as_bytes());
            }
            at = range.end.min(raw_end);
        }
        out.extend_from_slice(&self.raw[at..raw_end]);
    }

    /// Forgets the first `raw` bytes held, whose text is the first `view`.
    fn drop_first(&mut self, raw: usize, view: usize) {
        self.raw.drain(..raw);
        self.view.drain(..view);
        self.ends.retain(|(_, end)| *end > view);
        for (in_raw, in_view) in &mut self.ends {
            *in_raw -= raw;
            *in_view -= view;
        }
        self.line.drop_first(view);
        self.drawn.retain(|(piece, _)| piece.start >= view);
        for (piece, _) in &mut self.drawn {
            *piece = piece.start - view..piece.end - view;
        }
        self.cuts.clear();
        self.hidden.retain(|at| *at > view);
        for at in &mut self.hidden {
            *at -= view;
        }
        self.fresh.retain(|at| *at > view);
        for at in &mut self.fresh {
            *at -= view;
        }
        self.drawn_open.clear();
        self.strings.retain(|text| text.start >= raw);
        for text in &mut self.strings {
            *text = text.start - raw..text.end - raw;
        }
        // What is left starts a segment: its runs all start after.
        self.runs.retain(|(run, _)| *run >= view);
        for (in_view, in_raw) in &mut self.runs {
            *in_view -= view;
            *in_raw -= raw;
        }
        self.coloured = self.coloured.and_then(|at| at.checked_sub(raw));
        match &mut self.state {
            State::Ground => {}
            State::Escape(at)
            | State::Control(at)
            | State::Text { text: at, .. }
            | State::TextEscape { text: at, .. } => *at = at.saturating_sub(raw),
        }
    }

    /// How much of `view` is printed before `raw` offset `at`.
    fn view_offset(&self, at: usize) -> usize {
        let next = self.runs.partition_point(|(_, raw)| *raw <= at);
        let end = self
            .runs
            .get(next)
            .map_or(self.view.len(), |(view, _)| *view);
        match next.checked_sub(1).map(|run| self.runs[run]) {
            Some((view, raw)) => (view + at - raw).min(end),
            None => 0,
        }
    }

    /// Where the `view` offset `at` is in `raw`.
    fn raw_offset(&self, at: usize) -> usize {
        let next = self.runs.partition_point(|(view, _)| *view <= at);
        next.checked_sub(1).map_or(0, |run| {
            let (view, raw) = self.runs[run];
            raw + at - view
        })
    }
}

/// Whether the text of a string is worth looking into.
fn holds_something(text: &[u8]) -> bool {
    text.starts_with(b"52;") || may_hold_secret(text)
}

/// The secrets in the text of a string, each line on its own. What a program
/// puts on the clipboard (`52`) is base64, which no rule reads, and is there to
/// be pasted, not seen: it goes whole.
fn string_secrets(text: &[u8], mut found: impl FnMut(Range<usize>)) {
    if text.starts_with(b"52;") {
        if let Some(second) = text[3..].iter().position(|b| *b == b';') {
            let from = 3 + second + 1;
            if !matches!(&text[from..], b"" | b"?") {
                found(from..text.len());
            }
        }
        return;
    }
    if !may_hold_secret(text) {
        return;
    }
    let mut start = 0;
    for line in text.split(|b| matches!(b, b'\n' | b'\r')) {
        let clean = one_byte_each(line);
        let spans = secret_spans(&clean);
        let spans = spans.into_iter().map(|span| span.secret);
        for secret in spans.chain(session_token_spans(&clean)) {
            found(start + secret.start..start + secret.end);
        }
        start += line.len() + 1;
    }
}

/// Whether a private key's first line is in `lower` with no last one after it.
fn opens_key(lower: &str) -> bool {
    let mut from = 0;
    while let Some((_, begun)) = key_marker(&lower[from..], "-----begin") {
        from += begun;
        match key_marker(&lower[from..], "-----end") {
            Some((_, end)) => from += end,
            None => return true,
        }
    }
    false
}

/// The private key's own characters in one of its lines, whatever numbers or
/// frames it: every long run of base64 in it, and after a line of the key a
/// short one that is all there is, which is its last. And whether they are
/// surely that: long, or as mixed as base64 is and words are not.
fn key_runs(text: &str, last: bool) -> (Vec<Range<usize>>, bool) {
    let mut runs = Vec::new();
    let mut words = Vec::new();
    let mut sure = false;
    let mut start = 0;
    let base64 = |b: &u8| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=');
    for run in text.as_bytes().split(|b| !base64(b)) {
        let range = start..start + run.len();
        start = range.end + 1;
        if run.iter().all(u8::is_ascii_digit) {
            continue;
        }
        let has = |of: fn(&u8) -> bool| run.iter().any(of);
        if run.len() >= KEY_RUN_MIN && has(u8::is_ascii_uppercase) && has(u8::is_ascii_lowercase) {
            sure |= run.len() >= KEY_RUN_SURE || has(u8::is_ascii_digit);
            runs.push(range.clone());
        }
        words.push(range);
    }
    if last && words.len() == 1 {
        runs = words;
    }
    (runs, sure)
}

/// Whether `value`, from the bracket that nothing closes in its line, goes on in
/// the next as JSON, TOML or source code printed over several do: it ends in a
/// bracket or a comma, or has a comment, a string or a name with a value in it.
/// Prose in brackets has none of these, and only hides its own line.
fn opens_block(value: &str) -> bool {
    let inner = value.get(1..).unwrap_or_default();
    let comment = ["//", "/*", "#", "--", ";"];
    let start = inner.trim_start();
    comment.iter().any(|mark| start.starts_with(mark))
        || inner.contains(['"', '\'', '=', ':'])
        || value
            .trim_end_matches(|c: char| {
                !(c.is_ascii_alphanumeric()
                    || matches!(c, '{' | '}' | '[' | ']' | '(' | ')' | ',' | ';'))
            })
            .ends_with(['{', '[', ','])
}

/// `bytes` as text of the same length: a byte that is not text is a `?`.
fn one_byte_each(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        text.push_str(chunk.valid());
        text.extend(chunk.invalid().iter().map(|_| '?'));
    }
    text
}

#[cfg(test)]
#[path = "stream_redact_tests.rs"]
mod tests;
