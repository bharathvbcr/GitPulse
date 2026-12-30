// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The types the host exchanges with [`Terminal`](crate::Terminal).

/// Something the program did that the host must see, in the order it was parsed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event<'a> {
    /// Bytes to write back to the program.
    Reply(&'a [u8]),
    /// An OSC sequence the host handles: 7, 52, 133, 7501 and 7700. The terminal acts on none
    /// of them.
    Osc {
        code: u16,
        /// Everything after `code;`, as received.
        payload: &'a [u8],
        /// The anchor put on the cursor's row; 0 unless `code` is 133.
        anchor: u32,
        /// Absolute row of the cursor when the sequence was parsed.
        row: u64,
    },
    /// The window title (OSC 0 and 2).
    Title(&'a str),
    Bell,
    /// An anchor whose absolute row changed, or that is gone. Ordinary scrolling moves neither
    /// absolute rows nor anchors and reports nothing.
    Anchor {
        id: u32,
        row: Option<u64>,
    },
}

/// Which mouse events the program asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mouse {
    #[default]
    Off,
    /// Mode 9: presses only, without modifiers.
    Press,
    /// Mode 1000: presses, releases and the wheel.
    Click,
    /// Mode 1002: also movement while a button is held.
    Drag,
    /// Mode 1003: all movement.
    Motion,
}

/// The modes the host mirrors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Modes {
    pub bracketed_paste: bool,
    pub app_cursor: bool,
    pub app_keypad: bool,
    pub focus_reports: bool,
    pub alternate_scroll: bool,
    pub mouse: Mouse,
}

/// Modifier keys held.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Mods(pub u8);

impl Mods {
    pub const SHIFT: u8 = 1;
    pub const ALT: u8 = 2;
    pub const CTRL: u8 = 4;
    pub const META: u8 = 8;

    pub const fn shift(self) -> bool {
        self.0 & Self::SHIFT != 0
    }

    pub const fn alt(self) -> bool {
        self.0 & Self::ALT != 0
    }

    pub const fn ctrl(self) -> bool {
        self.0 & Self::CTRL != 0
    }

    pub const fn meta(self) -> bool {
        self.0 & Self::META != 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseKind {
    Down,
    Up,
    Move,
    WheelUp,
    WheelDown,
}

/// A pointer event over the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MouseEvent {
    pub kind: MouseKind,
    /// 0 left, 1 middle, 2 right, 3 none (movement without a button).
    pub button: u8,
    /// Cell, counted from 0.
    pub col: usize,
    pub row: usize,
    /// Pixel within the screen, counted from 0, for mode 1016.
    pub x: u32,
    pub y: u32,
    pub mods: Mods,
}

/// What a selection grows by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Unit {
    #[default]
    Cell,
    Word,
    /// Whole logical lines, wrapped rows included.
    Line,
    /// A rectangle of cells.
    Block,
}

/// Cells from (row index, column) to (row index, column), the end excluded. Row indices count
/// from the oldest row kept.
pub type CellRange = (usize, usize, usize, usize);

/// The answer to a search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Found {
    /// Which match is active, counted from 0 at the oldest; -1 when there is none.
    pub index: i32,
    /// How many matches there are.
    pub count: u32,
    /// Where the active one is.
    pub range: Option<CellRange>,
    /// Whether the query failed to compile as a regular expression.
    pub invalid: bool,
}
