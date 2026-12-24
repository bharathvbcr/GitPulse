// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The seam between the terminal grid and everything drawn or scrolled above it.
//!
//! A [`TermGrid`] answers what is in a row, whether a row changed, how far content moved and
//! where the cursor is. Scrolling, themes and the frame builder use nothing else, so they build
//! without any particular engine. Rows are read by converting them into a [`RowBuf`], whatever
//! the grid keeps inside.

/// Colour slot of the default foreground in [`TermGrid::palette_override`].
pub const PALETTE_FOREGROUND: usize = 256;
/// Colour slot of the default background in [`TermGrid::palette_override`].
pub const PALETTE_BACKGROUND: usize = 257;
/// Colour slot of the cursor in [`TermGrid::palette_override`].
pub const PALETTE_CURSOR: usize = 258;
/// Number of colour slots: 256 indexed colours, foreground, background, cursor.
pub const PALETTE_SLOTS: usize = 259;

/// 8-bit sRGB colour.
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

    /// Returns a dimmed (2/3 intensity) variant used for SGR 2.
    pub const fn dimmed(self) -> Self {
        Self {
            r: ((self.r as u16 * 2) / 3) as u8,
            g: ((self.g as u16 * 2) / 3) as u8,
            b: ((self.b as u16 * 2) / 3) as u8,
        }
    }
}

/// A colour as the program asked for it, before a theme gives it a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TermColor {
    /// The default foreground or background, whichever side it is used on.
    #[default]
    Default,
    /// One of the 256 indexed colours; 0 to 15 are the theme's ANSI colours.
    Indexed(u8),
    /// A 24-bit colour.
    Rgb(RgbColor),
}

/// Attribute bits of a [`Style`].
pub mod attr {
    pub const BOLD: u16 = 1 << 0;
    pub const ITALIC: u16 = 1 << 1;
    pub const DIM: u16 = 1 << 2;
    pub const INVERSE: u16 = 1 << 3;
    pub const HIDDEN: u16 = 1 << 4;
    pub const STRIKEOUT: u16 = 1 << 5;
    pub const UNDERLINE: u16 = 1 << 6;
    pub const DOUBLE_UNDERLINE: u16 = 1 << 7;
    pub const UNDERCURL: u16 = 1 << 8;
    pub const DOTTED_UNDERLINE: u16 = 1 << 9;
    pub const DASHED_UNDERLINE: u16 = 1 << 10;
    pub const OVERLINE: u16 = 1 << 11;
    pub const ANY_UNDERLINE: u16 =
        UNDERLINE | DOUBLE_UNDERLINE | UNDERCURL | DOTTED_UNDERLINE | DASHED_UNDERLINE;
}

/// Everything about a cell except its text. Cells refer to styles by index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Style {
    pub fg: TermColor,
    pub bg: TermColor,
    /// `None` draws the underline in the text colour.
    pub underline: Option<TermColor>,
    /// Bits from [`attr`].
    pub attrs: u16,
}

/// One cell of a converted row: 8 bytes.
///
/// `content` is a Unicode scalar value, or an index into the row's [`Graphemes`] when
/// the grapheme bit is set, in the low 21 bits; the width bits sit above it. `style` indexes
/// [`RowBuf::styles`].
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GridCell {
    pub content: u32,
    pub style: u32,
}

const _: () = assert!(std::mem::size_of::<GridCell>() == 8);

impl GridCell {
    const VALUE_MASK: u32 = (1 << 21) - 1;
    const GRAPHEME: u32 = 1 << 21;
    const WIDE: u32 = 1 << 22;
    const WIDE_TAIL: u32 = 1 << 23;
    const MARGIN_BLANK: u32 = 1 << 24;

    /// A cell holding one scalar value.
    pub const fn new(ch: char, style: u32) -> Self {
        Self {
            content: ch as u32,
            style,
        }
    }

    /// A cell holding entry `index` of the row's [`Graphemes`]. Indices of 2^21 and above
    /// do not fit and give a replacement character instead of another cell's text.
    pub const fn grapheme(index: u32, style: u32) -> Self {
        if index > Self::VALUE_MASK {
            return Self::new(char::REPLACEMENT_CHARACTER, style);
        }
        Self {
            content: index | Self::GRAPHEME,
            style,
        }
    }

    /// Marks the first half of a two-column glyph.
    pub const fn wide(self) -> Self {
        Self {
            content: self.content | Self::WIDE,
            style: self.style,
        }
    }

    /// The second half of a two-column glyph.
    pub const fn wide_tail(style: u32) -> Self {
        Self {
            content: ' ' as u32 | Self::WIDE_TAIL,
            style,
        }
    }

    /// The blank left in the last column when a two-column glyph wraps.
    pub const fn margin_blank(style: u32) -> Self {
        Self {
            content: ' ' as u32 | Self::MARGIN_BLANK,
            style,
        }
    }

    pub const fn is_wide(self) -> bool {
        self.content & Self::WIDE != 0
    }

    pub const fn is_wide_tail(self) -> bool {
        self.content & Self::WIDE_TAIL != 0
    }

    /// True for cells that carry no text of their own: a wide glyph's second half, or the
    /// blank a wrapped wide glyph left behind.
    pub const fn is_spacer(self) -> bool {
        self.content & (Self::WIDE_TAIL | Self::MARGIN_BLANK) != 0
    }

    const fn grapheme_index(self) -> Option<usize> {
        if self.content & Self::GRAPHEME != 0 {
            Some((self.content & Self::VALUE_MASK) as usize)
        } else {
            None
        }
    }
}

/// Character sequences too long for a cell: a base character and its zero-width marks.
#[derive(Debug, Clone, Default)]
pub struct Graphemes {
    ends: Vec<u32>,
    chars: Vec<char>,
}

impl Graphemes {
    pub fn clear(&mut self) {
        self.ends.clear();
        self.chars.clear();
    }

    /// Adds a base character with its marks and returns its index.
    pub fn push(&mut self, base: char, marks: &[char]) -> u32 {
        self.chars.push(base);
        self.chars.extend_from_slice(marks);
        self.ends.push(self.chars.len() as u32);
        (self.ends.len() - 1) as u32
    }

    /// The base character and marks of entry `index`; empty for an unknown index.
    pub fn get(&self, index: usize) -> &[char] {
        let Some(&end) = self.ends.get(index) else {
            return &[];
        };
        let start = match index {
            0 => 0,
            _ => self.ends[index - 1] as usize,
        };
        &self.chars[start..end as usize]
    }
}

/// One row, converted by [`TermGrid::read_row`]. Reused between calls, so reading rows
/// allocates only until the buffers have grown to the widest row.
#[derive(Debug, Clone, Default)]
pub struct RowBuf {
    /// Exactly [`TermGrid::columns`] cells.
    pub cells: Vec<GridCell>,
    pub styles: Vec<Style>,
    pub graphemes: Graphemes,
}

impl RowBuf {
    pub fn clear(&mut self) {
        self.cells.clear();
        self.styles.clear();
        self.graphemes.clear();
    }

    /// The index of `style` for the next cell. Runs of one style share an entry, so a grid
    /// that keeps styles inline needs no table of its own.
    pub fn style_index(&mut self, style: Style) -> u32 {
        if self.styles.last() != Some(&style) {
            self.styles.push(style);
        }
        self.styles.len() as u32 - 1
    }

    /// A cell for a character and its zero-width marks.
    pub fn text_cell(&mut self, base: char, marks: &[char], style: u32) -> GridCell {
        if marks.is_empty() {
            GridCell::new(base, style)
        } else {
            GridCell::grapheme(self.graphemes.push(base, marks), style)
        }
    }

    pub fn style(&self, cell: GridCell) -> Style {
        self.styles
            .get(cell.style as usize)
            .copied()
            .unwrap_or_default()
    }

    /// The cell's base character (blank, tab and NUL cells read as a space) and its
    /// zero-width marks.
    pub fn text(&self, cell: GridCell) -> (char, &[char]) {
        let (base, marks) = match cell.grapheme_index() {
            Some(index) => match self.graphemes.get(index).split_first() {
                Some((base, marks)) => (*base, marks),
                None => (char::REPLACEMENT_CHARACTER, &[][..]),
            },
            None => (
                char::from_u32(cell.content & GridCell::VALUE_MASK)
                    .unwrap_or(char::REPLACEMENT_CHARACTER),
                &[][..],
            ),
        };
        match base {
            '\t' | '\0' => (' ', marks),
            _ => (base, marks),
        }
    }
}

/// Shape of the text cursor.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CursorShape {
    #[default]
    Block = 0,
    Underline = 1,
    Beam = 2,
    HollowBlock = 3,
}

/// The text cursor in grid coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GridCursor {
    /// Screen row, `0..screen_rows`.
    pub line: usize,
    pub col: usize,
    pub shape: CursorShape,
    pub blinking: bool,
    /// DEC mode 25.
    pub visible: bool,
}

/// A terminal grid with scrollback, as the view and the frame builder read it.
///
/// Lines are numbered `0..screen_rows` on the live screen, `-1` for the newest history row
/// and `-history_rows` for the oldest, whatever the view shows. `line` arguments must lie in
/// that range. A line's absolute number is [`origin`](Self::origin) plus the line.
pub trait TermGrid {
    fn columns(&self) -> usize;
    fn screen_rows(&self) -> usize;
    fn history_rows(&self) -> usize;

    /// Replaces the contents of `buf` with a row of exactly [`columns`](Self::columns) cells.
    fn read_row(&self, line: i32, buf: &mut RowBuf);

    /// Damage: equal stamps of one line mean the row draws the same. A counter bumped
    /// on write or a content hash both satisfy this. Asked for each visible row
    /// whenever [`revision`](Self::revision) has moved.
    fn row_stamp(&self, line: i32) -> u64;

    /// Changes whenever a row, the cursor or the palette may have changed.
    fn revision(&self) -> u64;

    /// Absolute number of screen row 0. Rises by one for every row that scrolls off the top
    /// of the screen into history, including those the history cap then evicts, so an
    /// absolute number names the same content before and after output. Falls when a taller
    /// screen pulls rows back out of history.
    fn origin(&self) -> i64;

    /// Changes when absolute numbers stop naming the same content: the other screen buffer
    /// became active, columns changed (reflow), or history was cleared.
    fn epoch(&self) -> u64;

    /// How many of the changes of [`epoch`](Self::epoch) were only the other screen buffer becoming
    /// active. Without them it says whether the main screen and its history are still the same.
    fn switches(&self) -> u64 {
        0
    }

    /// The alternate screen is active. It has no history to scroll.
    fn alt_screen(&self) -> bool;

    fn cursor(&self) -> GridCursor;

    /// A colour the program set itself (OSC 4, 10, 11, 12), by slot (`0..PALETTE_SLOTS`).
    fn palette_override(&self, slot: usize) -> Option<RgbColor>;

    /// The open DEC 2026 synchronized update, if any: a number that is new for each update.
    fn open_update(&self) -> Option<u64>;

    /// Ends the open synchronized update because it took too long.
    fn end_update(&mut self);

    /// True while the rows above show part of an unfinished synchronized update. A grid that
    /// keeps answering with the picture from before the update never is.
    fn is_torn(&self) -> bool {
        false
    }
}
