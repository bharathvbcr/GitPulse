// SPDX-FileCopyrightText: 2026 Stencil Labs, Inc.
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT

//! Cells and rows.
//!
//! A [`Cell`] says all there is to one column: the character and its width role, three packed colour
//! words that also hold the attributes, and a hyperlink. A row stores each in 8 bytes ([`Small`]),
//! with the pens and combining marks its cells use beside them, so a row that moves takes all it needs
//! along and nothing has to be collected.
//!
//! A [`Line`] ends at its last written cell. The columns after it read as [`Cell::BLANK`], so a
//! row that scrolls in costs nothing until something is written to it.

use std::cell::Cell as Slot;

use waylode_term_core::grid::{RgbColor, TermColor};

use crate::pack;
use crate::width::width;

/// Most bytes of combining marks one cell keeps: a bound on what a program can pile onto it.
const MAX_MARK_BYTES: usize = 96;

/// Attribute bits of a [`Style`]. The low six live in the foreground word, the rest in the
/// background word.
pub(crate) mod attrs {
    pub(crate) const BOLD: u32 = 1 << 0;
    pub(crate) const DIM: u32 = 1 << 1;
    pub(crate) const ITALIC: u32 = 1 << 2;
    pub(crate) const BLINK: u32 = 1 << 3;
    pub(crate) const INVERSE: u32 = 1 << 4;
    pub(crate) const HIDDEN: u32 = 1 << 5;
    pub(crate) const STRIKE: u32 = 1 << 6;
    pub(crate) const OVERLINE: u32 = 1 << 7;
    /// DECSCA: selective erase leaves the cell alone.
    pub(crate) const PROTECTED: u32 = 1 << 8;
}

const INDEXED: u32 = 1 << 24;
const RGB: u32 = 2 << 24;
const COLOR_MASK: u32 = (1 << 26) - 1;
const SPARE_SHIFT: u32 = 26;
const UNDERLINE_SHIFT: u32 = SPARE_SHIFT + 3;

const fn pack_color(color: TermColor) -> u32 {
    match color {
        TermColor::Default => 0,
        TermColor::Indexed(i) => INDEXED | i as u32,
        TermColor::Rgb(c) => RGB | (c.r as u32) << 16 | (c.g as u32) << 8 | c.b as u32,
    }
}

const fn unpack_color(word: u32) -> TermColor {
    match word & (COLOR_MASK ^ 0xff_ffff) {
        INDEXED => TermColor::Indexed(word as u8),
        RGB => TermColor::Rgb(RgbColor::new(
            (word >> 16) as u8,
            (word >> 8) as u8,
            word as u8,
        )),
        _ => TermColor::Default,
    }
}

/// Colours and attributes, packed. The default pen is all zeros.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub(crate) struct Style {
    fg: u32,
    bg: u32,
    underline: u32,
}

impl Style {
    pub(crate) const DEFAULT: Self = Self {
        fg: 0,
        bg: 0,
        underline: 0,
    };

    pub(crate) const fn attrs(self) -> u32 {
        self.fg >> SPARE_SHIFT | (self.bg >> SPARE_SHIFT & 0b111) << 6
    }

    pub(crate) const fn set_attrs(&mut self, flags: u32, on: bool) {
        let low = (flags & 0x3f) << SPARE_SHIFT;
        let high = (flags >> 6 & 0b111) << SPARE_SHIFT;
        if on {
            self.fg |= low;
            self.bg |= high;
        } else {
            self.fg &= !low;
            self.bg &= !high;
        }
    }

    /// 0 none, 1 single, 2 double, 3 curly, 4 dotted, 5 dashed.
    pub(crate) const fn underline(self) -> u32 {
        self.bg >> UNDERLINE_SHIFT
    }

    pub(crate) const fn set_underline(&mut self, kind: u32) {
        self.bg = self.bg & !(0b111 << UNDERLINE_SHIFT) | kind << UNDERLINE_SHIFT;
    }

    pub(crate) const fn fg(self) -> TermColor {
        unpack_color(self.fg)
    }

    pub(crate) const fn bg(self) -> TermColor {
        unpack_color(self.bg)
    }

    pub(crate) const fn underline_color(self) -> TermColor {
        unpack_color(self.underline)
    }

    pub(crate) const fn set_fg(&mut self, color: TermColor) {
        self.fg = self.fg & !COLOR_MASK | pack_color(color);
    }

    pub(crate) const fn set_bg(&mut self, color: TermColor) {
        self.bg = self.bg & !COLOR_MASK | pack_color(color);
    }

    pub(crate) const fn set_underline_color(&mut self, color: TermColor) {
        self.underline = pack_color(color);
    }

    /// The pen erased cells take: only the background colour stays.
    pub(crate) const fn erased(self) -> Self {
        Self {
            fg: 0,
            bg: self.bg & COLOR_MASK,
            underline: 0,
        }
    }

    /// The three words, for packing.
    pub(crate) const fn words(self) -> [u32; 3] {
        [self.fg, self.bg, self.underline]
    }

    pub(crate) const fn from_words([fg, bg, underline]: [u32; 3]) -> Self {
        Self { fg, bg, underline }
    }
}

const CHAR_MASK: u32 = (1 << 21) - 1;
const WIDE: u32 = 1 << 21;
const NO_WIDTH: u32 = 2 << 21;
const WIDTH_MASK: u32 = 3 << 21;

/// One grid cell.
///
/// The character is 0 where nothing was printed. Such a cell draws as a space but is not text:
/// trimming, copying and reflow drop it, and keep printed spaces.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Cell {
    /// Character (21 bits) and width role: one cell, the first half of two, or no width (the
    /// second half, or a combining mark that had nothing to join).
    bits: u32,
    pub(crate) style: Style,
    /// Hyperlink id, 0 for none.
    pub(crate) link: u32,
    /// 1-based index of the row's combining marks for this cell, 0 for none.
    extra: u16,
}

impl Cell {
    pub(crate) const BLANK: Self = Self::null(Style::DEFAULT, 0);

    /// A cell nothing was printed into.
    pub(crate) const fn null(style: Style, link: u32) -> Self {
        Self {
            bits: 0,
            style,
            link,
            extra: 0,
        }
    }

    /// A character of the given width (0, 1 or 2).
    pub(crate) const fn new(ch: u32, width: u8, style: Style, link: u32) -> Self {
        let role = match width {
            0 => NO_WIDTH,
            2 => WIDE,
            _ => 0,
        };
        Self {
            bits: ch | role,
            style,
            link,
            extra: 0,
        }
    }

    /// The second half of a wide character.
    pub(crate) const fn spacer(style: Style, link: u32) -> Self {
        Self {
            bits: NO_WIDTH,
            style,
            link,
            extra: 0,
        }
    }

    /// The scalar value, 0 where nothing was printed.
    pub(crate) const fn code(self) -> u32 {
        self.bits & CHAR_MASK
    }

    pub(crate) const fn ch(self) -> char {
        match char::from_u32(self.code()) {
            Some(ch) => ch,
            None => char::REPLACEMENT_CHARACTER,
        }
    }

    /// The character as text: a space where nothing was printed.
    pub(crate) const fn text(self) -> char {
        if self.has_content() { self.ch() } else { ' ' }
    }

    pub(crate) const fn width(self) -> u8 {
        match self.bits & WIDTH_MASK {
            0 => 1,
            WIDE => 2,
            _ => 0,
        }
    }

    /// Whether something was printed into the cell.
    pub(crate) const fn has_content(self) -> bool {
        self.code() != 0
    }

    pub(crate) const fn is_protected(self) -> bool {
        self.style.attrs() & attrs::PROTECTED != 0
    }
}

/// A cell as a row stores it: `bits` of [`Cell`], the row's number for its pen, and its marks. Zero is
/// [`Cell::BLANK`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(transparent)]
pub(crate) struct Small(u64);

impl Small {
    /// ASCII or nothing, in the default pen, without marks.
    pub(crate) const PLAIN: u64 = 0x7f;

    #[inline(always)]
    pub(crate) const fn new(code: u32, width: u8, pen: u16) -> Self {
        let role = match width {
            0 => NO_WIDTH,
            2 => WIDE,
            _ => 0,
        };
        Self((code | role) as u64 | (pen as u64) << 32)
    }

    #[inline(always)]
    pub(crate) const fn word(self) -> u64 {
        self.0
    }

    #[inline(always)]
    pub(crate) const fn bits(self) -> u32 {
        self.0 as u32
    }

    #[inline(always)]
    pub(crate) const fn pen(self) -> u16 {
        (self.0 >> 32) as u16
    }

    const fn extra(self) -> u16 {
        (self.0 >> 48) as u16
    }

    #[inline(always)]
    const fn width(self) -> u8 {
        match self.bits() & WIDTH_MASK {
            0 => 1,
            WIDE => 2,
            _ => 0,
        }
    }

    const fn with_extra(self, extra: u16) -> Self {
        Self(self.0 & ((1 << 48) - 1) | (extra as u64) << 48)
    }

    const fn with_pen(self, pen: u16) -> Self {
        Self(self.0 & !(0xffff << 32) | (pen as u64) << 32)
    }

    #[inline(always)]
    const fn with_width(self, width: u8) -> Self {
        let role = match width {
            0 => NO_WIDTH,
            2 => WIDE,
            _ => 0,
        };
        Self((self.0 & !(WIDTH_MASK as u64)) | role as u64)
    }
}

/// The combining marks of a row's cells, in one buffer.
#[derive(Clone, Debug, Default)]
struct Marks {
    text: String,
    /// Byte range of each entry; cells index this, counted from 1.
    spans: Vec<(u32, u32)>,
}

impl Marks {
    fn get(&self, extra: u16) -> &str {
        match usize::from(extra)
            .checked_sub(1)
            .and_then(|i| self.spans.get(i))
        {
            Some(&(from, to)) => &self.text[from as usize..to as usize],
            None => "",
        }
    }

    fn add(&mut self, text: &str) -> u16 {
        let from = self.text.len();
        self.text.push_str(text);
        self.end(from)
    }

    /// Makes the text from `from` on an entry.
    fn end(&mut self, from: usize) -> u16 {
        self.spans.push((from as u32, self.text.len() as u32));
        self.spans.len() as u16
    }
}

/// What a row's packed form will be, written along with its cells: text that is only appended to a row
/// is that form already, and leaves for history in one copy. Any other change ends the record.
#[derive(Debug, Default)]
struct Record {
    /// The first `len` are the record. The rest is room, so that short writes need no call.
    bytes: Vec<u8>,
    len: usize,
    /// The cells the bytes give: all of the row's, or [`BROKEN`].
    cells: usize,
    pen: u16,
    /// Something in it is not ASCII in the default pen.
    rich: bool,
}

/// The row was changed in another way than by appending.
const BROKEN: usize = usize::MAX;
/// The same, and the change was a mark that joined a character.
const MARKED: usize = usize::MAX - 1;

impl Record {
    fn clear(&mut self) {
        self.len = 0;
        self.cells = 0;
        self.pen = 0;
        self.rich = false;
    }

    /// The next `len` bytes, to be written.
    #[inline]
    fn room(&mut self, len: usize) -> &mut [u8] {
        if self.bytes.len() < self.len + len {
            self.bytes.resize((self.len + len).next_power_of_two(), 0);
        }
        &mut self.bytes[self.len..self.len + len]
    }
}

/// One row.
#[derive(Debug, Default)]
pub(crate) struct Line {
    cells: Vec<Small>,
    record: Record,
    /// Styles and links by the number cells have for them, counted from 1; 0 is the default pen.
    pens: Vec<(Style, u32)>,
    /// Kept when the row is emptied, for the next marks written to it.
    marks: Option<Box<Marks>>,
    /// Names what the row draws; 0 since the last change until somebody asks.
    stamp: Slot<u64>,
    /// The row continues the one above it: it was reached by autowrap, not by a newline.
    pub(crate) wrapped: bool,
}

impl Line {
    /// A row with room for `cols` cells and none written.
    pub(crate) fn with_room(cols: usize) -> Self {
        Self {
            cells: Vec::with_capacity(cols),
            ..Self::default()
        }
    }

    /// Empties the row for reuse and fills it with `blank`.
    pub(crate) fn reset(&mut self, cols: usize, blank: Cell) {
        self.cells.clear();
        self.pens.clear();
        self.record.clear();
        if let Some(marks) = &mut self.marks {
            marks.text.clear();
            marks.spans.clear();
        }
        self.wrapped = false;
        self.stamp.set(0);
        if blank != Cell::BLANK {
            self.touch();
            let blank = self.small(blank);
            self.cells.resize(cols, blank);
        }
    }

    /// Notes a change that is not an append.
    #[inline]
    pub(crate) fn touch(&mut self) {
        self.stamp.set(0);
        self.record.cells = BROKEN;
    }

    /// Whether what is written to column `col` in the pen with number `pen` can be recorded; says so
    /// about the pen.
    #[inline]
    fn records(&mut self, col: usize, pen: u16) -> bool {
        if self.record.cells != col {
            self.record.cells = BROKEN;
            return false;
        }
        if self.record.pen != pen {
            let (old, new) = (self.pen(self.record.pen), self.pen(pen));
            let (bytes, len) = pack::pen_change(old, new);
            self.record.room(bytes.len()).copy_from_slice(&bytes);
            self.record.len += len;
            self.record.pen = pen;
            self.record.rich = true;
        }
        true
    }

    /// Notes that `text`, which is `cells` cells of the pen with number `pen`, was [`put`](Self::put)
    /// from column `col` on.
    pub(crate) fn note(&mut self, col: usize, text: &[u8], cells: usize, pen: u16) {
        if self.records(col, pen) {
            self.record.room(text.len()).copy_from_slice(text);
            self.record.len += text.len();
            self.record.cells += cells;
            self.record.rich = true;
        }
    }

    /// The row's cells in packed form and whether they are ASCII in the default pen, if the row was
    /// only appended to.
    #[inline]
    pub(crate) fn recorded(&self) -> Option<(&[u8], bool)> {
        let whole = self.record.cells == self.cells.len();
        whole.then(|| (&self.record.bytes[..self.record.len], !self.record.rich))
    }

    /// A number that is new after every change and stays with the row as it moves.
    pub(crate) fn stamp(&self, next: &Slot<u64>) -> u64 {
        if self.stamp.get() == 0 {
            next.set(next.get() + 1);
            self.stamp.set(next.get());
        }
        self.stamp.get()
    }

    /// How many cells are written; every column after them is blank.
    pub(crate) fn len(&self) -> usize {
        self.cells.len()
    }

    /// The written cells as they are stored.
    pub(crate) fn stored(&self) -> &[Small] {
        &self.cells
    }

    /// The style and link a cell's number stands for.
    #[inline]
    pub(crate) fn pen(&self, pen: u16) -> (Style, u32) {
        match usize::from(pen).checked_sub(1) {
            Some(at) => self.pens[at],
            None => (Style::DEFAULT, 0),
        }
    }

    /// The row's number for a style and link.
    #[inline]
    pub(crate) fn pen_number(&mut self, style: Style, link: u32) -> u16 {
        if style == Style::DEFAULT && link == 0 {
            return 0;
        }
        if self.pens.last() == Some(&(style, link)) {
            return self.pens.len() as u16;
        }
        self.new_pen_number(style, link)
    }

    fn new_pen_number(&mut self, style: Style, link: u32) -> u16 {
        // Programs that redraw go back and forth between a few pens; a row written once has no use for
        // the search.
        let recent = if self.pens.len() < 32 {
            self.pens.len()
        } else {
            self.pens.len() - 8
        };
        if let Some(at) = self.pens[recent..]
            .iter()
            .position(|pen| *pen == (style, link))
        {
            return (recent + at) as u16 + 1;
        }
        if self.pens.len() > 4 * self.cells.len() + 8 {
            self.compact_pens();
        }
        self.pens.push((style, link));
        self.pens.len() as u16
    }

    /// Drops the pens of overwritten cells.
    fn compact_pens(&mut self) {
        self.touch();
        let mut numbers = vec![0; self.pens.len() + 1];
        let mut pens = Vec::new();
        for cell in &mut self.cells {
            let old = usize::from(cell.pen());
            if old != 0 && numbers[old] == 0 {
                pens.push(self.pens[old - 1]);
                numbers[old] = pens.len() as u16;
            }
            *cell = cell.with_pen(numbers[old]);
        }
        self.pens = pens;
    }

    fn small(&mut self, cell: Cell) -> Small {
        let pen = self.pen_number(cell.style, cell.link);
        Small(u64::from(cell.bits))
            .with_pen(pen)
            .with_extra(cell.extra)
    }

    pub(crate) fn spell_out(&self, cell: Small) -> Cell {
        let (style, link) = self.pen(cell.pen());
        Cell {
            bits: cell.bits(),
            style,
            link,
            extra: cell.extra(),
        }
    }

    #[inline]
    pub(crate) fn cell(&self, col: usize) -> Cell {
        self.cells
            .get(col)
            .map_or(Cell::BLANK, |cell| self.spell_out(*cell))
    }

    /// The marks of `cell`, one of this row's.
    pub(crate) fn marks(&self, cell: Cell) -> &str {
        self.stored_marks(cell.extra)
    }

    /// Whether column `col` carries any combining marks.
    #[inline(always)]
    pub(crate) fn has_marks(&self, col: usize) -> bool {
        self.cells.get(col).is_some_and(|cell| cell.extra() != 0)
    }

    fn stored_marks(&self, extra: u16) -> &str {
        match &self.marks {
            Some(marks) if extra != 0 => marks.get(extra),
            _ => "",
        }
    }

    /// Appends `cell` of `from` with its marks.
    pub(crate) fn push_from(&mut self, cell: Cell, from: &Self) {
        self.push_marked(cell, from.marks(cell));
    }

    /// Appends `cell` with `marks`.
    pub(crate) fn push_marked(&mut self, mut cell: Cell, marks: &str) {
        // An empty entry says that printing the character does not give this cell.
        let printed = !cell.has_content() || width(cell.code()) == cell.width();
        cell.extra = if marks.is_empty() && printed {
            0
        } else {
            self.marks.get_or_insert_default().add(marks)
        };
        self.push(cell);
    }

    #[inline]
    pub(crate) fn push(&mut self, cell: Cell) {
        self.touch();
        let cell = self.small(cell);
        self.cells.push(cell);
    }

    /// Joins a mark to the character printed last.
    pub(crate) fn mark_last(&mut self, mark: char) {
        self.mark_before(self.cells.len(), mark);
    }

    /// Joins a mark to the character that ends in front of column `col`.
    pub(crate) fn mark_before(&mut self, col: usize, mark: char) {
        let second = col > 0
            && self
                .cells
                .get(col - 1)
                .is_some_and(|cell| cell.width() == 0);
        if let Some(col) = col.checked_sub(if second { 2 } else { 1 }) {
            self.add_mark(col, mark);
        }
    }

    /// [`mark_before`](Self::mark_before) for a mark that [`note`](Self::note) will be told of. False
    /// if the mark did not join a character.
    pub(crate) fn mark_noted(&mut self, col: usize, mark: char) -> bool {
        let before = self.record.cells;
        self.mark_before(col, mark);
        let joined = self.record.cells == MARKED;
        self.record.cells = before;
        joined
    }

    /// Writes blanks up to column `cols`, so that each column below it has a cell.
    fn fill_to(&mut self, cols: usize) -> &mut [Small] {
        self.touch();
        if self.cells.len() < cols {
            self.cells.resize(cols, Small::default());
        }
        &mut self.cells
    }

    pub(crate) fn truncate(&mut self, cols: usize) {
        if self.cells.len() > cols {
            self.touch();
            self.cells.truncate(cols);
        }
    }

    /// Makes the row `cols` cells long for [`put`](Self::put) and returns what its length was. After
    /// writing, [`note`](Self::note) says what and [`close`](Self::close) takes the blanks off again.
    pub(crate) fn open(&mut self, cols: usize) -> usize {
        self.stamp.set(0);
        let len = self.cells.len();
        if len < cols {
            self.cells.resize(cols, Small::default());
        }
        len
    }

    pub(crate) fn close(&mut self, len: usize) {
        self.cells.truncate(len);
    }

    #[inline(always)]
    pub(crate) fn put(&mut self, col: usize, cell: Small) {
        self.cells[col] = cell;
    }

    #[inline]
    pub(crate) fn set(&mut self, col: usize, cell: Cell) {
        let cell = self.small(cell);
        self.fill_to(col + 1)[col] = cell;
    }

    /// Widens the character in column `col` from 1 cell to 2 cells, keeping its pen and marks.
    #[inline]
    pub(crate) fn widen(&mut self, col: usize) {
        self.touch();
        if let Some(cell) = self.cells.get_mut(col) {
            *cell = cell.with_width(2);
        }
    }

    /// An overwritten second half leaves a wide character without it; a blank takes its place. `col` is
    /// where printing starts.
    #[inline]
    pub(crate) fn cut_before(&mut self, col: usize, style: Style, link: u32) {
        if col > 0
            && self
                .cells
                .get(col - 1)
                .is_some_and(|cell| cell.width() == 2)
        {
            self.set(col - 1, Cell::null(style, link));
        }
    }

    /// The same for the second half of a wide character whose first was overwritten; printing ended in
    /// front of `col`.
    #[inline]
    pub(crate) fn cut_after(&mut self, col: usize, style: Style, link: u32) {
        if self
            .cells
            .get(col)
            .is_some_and(|cell| cell.bits() == NO_WIDTH)
        {
            self.set(col, Cell::null(style, link));
        }
    }

    /// Writes narrow ASCII from column `col`.
    #[inline]
    pub(crate) fn write_ascii(&mut self, col: usize, text: &[u8], style: Style, link: u32) {
        self.stamp.set(0);
        let number = self.pen_number(style, link);
        let pen = u64::from(number) << 32;
        if self.records(col, number) {
            // Both at once: most runs are a word, and too short to be worth a copy each.
            self.cells.resize(col + text.len(), Small::default());
            let cells = self.cells[col..].iter_mut();
            for ((cell, slot), &byte) in cells.zip(self.record.room(text.len())).zip(text) {
                *cell = Small(u64::from(byte) | pen);
                *slot = byte;
            }
            self.record.len += text.len();
            self.record.cells += text.len();
            return;
        }
        let cell = |&byte: &u8| Small(u64::from(byte) | pen);
        if self.cells.len() < col {
            self.cells.resize(col, Small::default());
        }
        let over = (self.cells.len() - col).min(text.len());
        let (old, new) = text.split_at(over);
        for (slot, byte) in self.cells[col..].iter_mut().zip(old) {
            *slot = cell(byte);
        }
        self.cells.extend(new.iter().map(cell));
    }

    /// Fills columns `from..to` with `blank`. Blanks at the end of the row are cut instead.
    pub(crate) fn fill(&mut self, from: usize, to: usize, blank: Cell) {
        if blank == Cell::BLANK && to >= self.cells.len() {
            self.truncate(from);
        } else if from < to {
            let blank = self.small(blank);
            self.fill_to(to)[from..to].fill(blank);
        }
    }

    /// Moves the cells from `at` on `count` columns right, off the end of the row.
    pub(crate) fn insert(&mut self, cols: usize, at: usize, count: usize, blank: Cell) {
        if at > 0 && self.cell(at - 1).width() == 2 {
            self.set(at - 1, blank);
        }
        let blank = self.small(blank);
        let cells = &mut self.fill_to(cols)[..cols];
        let count = count.min(cols - at);
        cells.copy_within(at..cols - count, at + count);
        cells[at..at + count].fill(blank);
        if cells[cols - 1].width() == 2 {
            cells[cols - 1] = blank;
        }
    }

    /// Moves the cells after the `count` from `at` on left over them.
    pub(crate) fn delete(&mut self, cols: usize, at: usize, count: usize, blank: Cell) {
        let blank = self.small(blank);
        let cells = &mut self.fill_to(cols)[..cols];
        let count = count.min(cols - at);
        cells.copy_within(at + count.., at);
        cells[cols - count..].fill(blank);
        if at > 0 && cells[at - 1].width() == 2 {
            cells[at - 1] = blank;
        }
        if cells[at].width() == 0 && cells[at].bits() & CHAR_MASK == 0 {
            cells[at] = blank;
        }
    }

    /// Joins a combining mark to the character in column `col`. Past the limit it is dropped.
    pub(crate) fn add_mark(&mut self, col: usize, mark: char) {
        if self
            .marks
            .as_ref()
            .is_some_and(|marks| marks.spans.len() > 2 * self.cells.len())
        {
            self.compact_marks();
        }
        let cell = &mut self.fill_to(col + 1)[col];
        let extra = cell.extra();
        if cell.bits() & CHAR_MASK == 0 {
            // Nothing to join: xterm keeps the mark as a character one cell wide. The empty entry says
            // that this is not what printing it gives.
            let marks = self.marks.get_or_insert_default().add("");
            let cell = &mut self.cells[col];
            *cell = Small::new(mark as u32, 1, cell.pen()).with_extra(marks);
            return;
        }
        let marks = self.marks.get_or_insert_default();
        let (from, to) = match usize::from(extra).checked_sub(1) {
            Some(at) => marks.spans[at],
            None => (0, 0),
        };
        if (to - from) as usize + mark.len_utf8() > MAX_MARK_BYTES {
            return;
        }
        self.record.cells = MARKED;
        if extra != 0 && usize::from(extra) == marks.spans.len() {
            // The newest entry ends the buffer, so it grows in place.
            marks.text.push(mark);
            marks.spans[usize::from(extra) - 1].1 = marks.text.len() as u32;
            return;
        }
        let start = marks.text.len();
        marks.text.extend_from_within(from as usize..to as usize);
        marks.text.push(mark);
        let extra = marks.end(start);
        self.cells[col] = self.cells[col].with_extra(extra);
    }

    /// Drops the marks of overwritten cells.
    fn compact_marks(&mut self) {
        let Some(old) = self.marks.take() else { return };
        let mut new = Marks::default();
        for cell in self.cells.iter_mut().filter(|cell| cell.extra() != 0) {
            *cell = cell.with_extra(new.add(old.get(cell.extra())));
        }
        self.marks = Some(Box::new(new));
    }

    /// Cells up to the last one holding text; the second half of a wide character counts. As in
    /// xterm, a mark standing alone in the last place adds nothing.
    pub(crate) fn trimmed(&self) -> usize {
        let last = self
            .cells
            .iter()
            .rposition(|cell| cell.bits() & CHAR_MASK != 0);
        last.map_or(0, |at| at + usize::from(self.cells[at].width()))
    }

    /// Cells up to the last one that differs from a blank.
    pub(crate) fn used(&self) -> usize {
        self.cells
            .iter()
            .rposition(|cell| cell.0 != 0)
            .map_or(0, |at| at + 1)
    }

    /// The cells of columns `from..to` that stand for text, with their columns: all but the second
    /// halves of wide characters.
    pub(crate) fn characters(&self, from: usize, to: usize) -> impl Iterator<Item = (usize, Cell)> {
        let mut next = from;
        std::iter::from_fn(move || {
            let col = next;
            (col < to).then(|| {
                let cell = self.cell(col);
                next += usize::from(cell.width().max(1));
                (col, cell)
            })
        })
    }

    /// Appends the text of columns `from..to` to `out`; what was never printed reads as spaces,
    /// and is dropped from the end when `trim` is set.
    pub(crate) fn text(&self, from: usize, to: usize, trim: bool, out: &mut String) {
        let to = if trim { to.min(self.trimmed()) } else { to };
        for (_, cell) in self.characters(from, to) {
            out.push(cell.text());
            out.push_str(self.marks(cell));
        }
    }

    /// Memory the row holds outside itself.
    pub(crate) fn heap_bytes(&self) -> usize {
        let marks = self
            .marks
            .as_ref()
            .map_or(0, |m| m.text.capacity() + m.spans.capacity() * 8);
        self.cells.capacity() * size_of::<Small>()
            + self.record.bytes.capacity()
            + self.pens.capacity() * size_of::<(Style, u32)>()
            + marks
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pen() -> Style {
        let mut style = Style::DEFAULT;
        style.set_fg(TermColor::Rgb(RgbColor::new(1, 2, 3)));
        style.set_bg(TermColor::Indexed(200));
        style.set_underline(3);
        style.set_underline_color(TermColor::Indexed(9));
        style
    }

    #[test]
    fn a_style_keeps_each_field_apart() {
        let mut style = pen();
        for bit in 0..9 {
            style.set_attrs(1 << bit, true);
            assert_eq!(style.attrs(), 1 << bit);
            assert_eq!(style.fg(), TermColor::Rgb(RgbColor::new(1, 2, 3)));
            assert_eq!(style.bg(), TermColor::Indexed(200));
            assert_eq!(
                (style.underline(), style.underline_color()),
                (3, TermColor::Indexed(9))
            );
            style.set_attrs(1 << bit, false);
        }
        assert_eq!(style, pen());
        assert_eq!(style.erased().bg(), TermColor::Indexed(200));
        assert_eq!(
            (style.erased().fg(), style.erased().underline()),
            (TermColor::Default, 0)
        );
    }

    #[test]
    fn writing_past_the_end_leaves_blanks_between() {
        let mut line = Line::with_room(10);
        line.write_ascii(3, b"abc", pen(), 0);
        assert_eq!(line.cell(2), Cell::BLANK);
        line.write_ascii(5, b"xyz", Style::DEFAULT, 7);
        let mut text = String::new();
        line.text(0, 10, true, &mut text);
        assert_eq!(text, "   abxyz");
        assert_eq!((line.cell(4).style, line.cell(5).link), (pen(), 7));
        line.fill(4, 10, Cell::BLANK);
        assert_eq!(line.len(), 4);
    }

    #[test]
    fn marks_stay_with_their_cells_and_are_bounded() {
        let mut line = Line::with_room(4);
        line.write_ascii(0, b"ab", Style::DEFAULT, 0);
        line.add_mark(0, '\u{301}');
        line.add_mark(1, '\u{302}');
        line.add_mark(0, '\u{303}');
        assert_eq!(line.marks(line.cell(0)), "\u{301}\u{303}");
        assert_eq!(line.marks(line.cell(1)), "\u{302}");
        for _ in 0..1000 {
            line.add_mark(1, '\u{304}');
            line.add_mark(0, '\u{305}');
        }
        assert!(line.marks(line.cell(1)).len() <= MAX_MARK_BYTES);
        assert!(line.heap_bytes() < 4096, "{}", line.heap_bytes());
    }

    #[test]
    fn pens_stay_with_their_cells_and_are_bounded() {
        let mut line = Line::with_room(4);
        let styled = |n: u32| {
            let mut style = Style::DEFAULT;
            style.set_fg(TermColor::Rgb(RgbColor::new(n as u8, (n >> 8) as u8, 1)));
            style
        };
        for n in 0..1000 {
            line.set(n as usize % 4, Cell::new('x' as u32, 1, styled(n), n));
        }
        for col in 0..4 {
            let cell = line.cell(col);
            assert_eq!(
                (cell.style, cell.link),
                (styled(996 + col as u32), 996 + col as u32)
            );
        }
        assert!(line.heap_bytes() < 1024, "{}", line.heap_bytes());
    }

    #[test]
    fn a_stamp_is_new_only_after_a_change() {
        let next = Slot::new(0);
        let mut line = Line::with_room(4);
        let first = line.stamp(&next);
        assert_eq!(line.stamp(&next), first);
        line.set(0, Cell::new('x' as u32, 1, Style::DEFAULT, 0));
        assert_ne!(line.stamp(&next), first);
    }
}
