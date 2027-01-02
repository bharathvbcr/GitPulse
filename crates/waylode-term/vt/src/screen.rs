// SPDX-FileCopyrightText: 2026 Stencil Labs, Inc.
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT

//! What the terminal holds, and the small operations everything else is made of.
//!
//! Rows are named three ways. A *line* counts from the top of the screen, negative in history.
//! An *index* counts from the oldest row kept. An *absolute* row never changes while its
//! row is kept: it is the index plus the number of rows ever dropped.

use std::cell::Cell as Slot;
use std::collections::VecDeque;

use waylode_term_core::grid::{CursorShape, PALETTE_SLOTS, RgbColor};

use crate::anchors::Anchors;
use crate::api::{Event, Mouse, MouseEvent};
use crate::cell::{Cell, Line, Style};
use crate::charset::Charset;
use crate::history::History;
use crate::links::Links;
use crate::prompt::Prompt;
use crate::search::Search;
use crate::selection::Selection;

/// Columns between default tab stops.
const TAB: usize = 8;
/// Most events kept between two drains; more are dropped, which takes a host that never drains.
const MAX_EVENTS: usize = 1 << 16;
/// Most bytes those events hold.
const MAX_EVENT_BYTES: usize = 32 << 20;
/// Work after which feeding pauses, some 4 ms.
const MAX_WORK: usize = 1 << 20;

/// DECSC, one per buffer.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Saved {
    pub(crate) x: usize,
    /// Counted from the oldest row kept, as in xterm: a row that scrolled since is followed.
    pub(crate) index: usize,
    pub(crate) pen: Style,
    pub(crate) charsets: Charsets,
    pub(crate) shift: usize,
    pub(crate) origin: bool,
    pub(crate) autowrap: bool,
}

/// G0 to G3 as far as the program designated them since a reset. Like xterm, DECRC puts back only
/// the sets up to the last one designated when DECSC came.
pub(crate) type Charsets = [Option<Charset>; 4];

impl Default for Saved {
    fn default() -> Self {
        Self {
            x: 0,
            index: 0,
            pen: Style::DEFAULT,
            charsets: [None; 4],
            shift: 0,
            origin: false,
            autowrap: true,
        }
    }
}

/// Most entries kept on each buffer's Kitty keyboard protocol stack.
const KITTY_STACK_MAX: usize = 16;
/// Valid 5-bit mask for Kitty progressive flags (1 | 2 | 4 | 8 | 16).
pub(crate) const KITTY_FLAGS_MASK: u8 = 0x1f;

/// One screen buffer. `x` is the column the next character goes to, or `cols` when the row is
/// full and that character will wrap.
#[derive(Debug, Default)]
pub(crate) struct Buffer {
    pub(crate) rows: VecDeque<Line>,
    pub(crate) x: usize,
    pub(crate) y: usize,
    /// Scroll region, both rows inside.
    pub(crate) top: usize,
    pub(crate) bottom: usize,
    pub(crate) saved: Saved,
    /// Stops keep their place when the screen gets narrower, so this may be longer than a row.
    pub(crate) tabs: Vec<bool>,
    /// Per-buffer Kitty keyboard protocol progressive enhancement stack (capped at 16 entries).
    pub(crate) kitty_stack: Vec<u8>,
}

impl Buffer {
    pub(crate) fn new(cols: usize, rows: usize) -> Self {
        let mut buffer = Self::default();
        buffer.blank(cols, rows, Cell::BLANK);
        buffer.add_tabs(0, cols);
        buffer
    }

    /// Empties the buffer and puts everything but the saved cursor and tab stops back to its start.
    pub(crate) fn blank(&mut self, cols: usize, rows: usize, blank: Cell) {
        self.rows.resize_with(rows, Line::default);
        self.rows
            .iter_mut()
            .for_each(|line| line.reset(cols, blank));
        (self.x, self.y, self.top, self.bottom) = (0, 0, 0, rows - 1);
    }

    /// Sets the default stops from column `from` on.
    pub(crate) fn add_tabs(&mut self, from: usize, cols: usize) {
        for col in (from..cols).step_by(TAB) {
            self.set_tab(col);
        }
    }

    pub(crate) fn set_tab(&mut self, col: usize) {
        if self.tabs.len() <= col {
            self.tabs.resize(col + 1, false);
        }
        self.tabs[col] = true;
    }

    pub(crate) fn is_tab(&self, col: usize) -> bool {
        self.tabs.get(col).copied().unwrap_or(false)
    }
}

/// Modes a program sets.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Flags {
    pub(crate) app_cursor: bool,
    pub(crate) app_keypad: bool,
    pub(crate) autowrap: bool,
    pub(crate) bracketed_paste: bool,
    pub(crate) color_reports: bool,
    pub(crate) focus_reports: bool,
    pub(crate) grapheme_clustering: bool,
    pub(crate) insert: bool,
    pub(crate) origin: bool,
    pub(crate) reverse_wrap: bool,
    /// DECSCUSR; `None` is the default, a blinking block.
    pub(crate) cursor: Option<(CursorShape, bool)>,
    /// xterm `modifyOtherKeys` mode (0 = off, 1 = non-legacy only, 2 = all modified keys).
    pub(crate) modify_other_keys: u8,
}

impl Default for Flags {
    fn default() -> Self {
        Self {
            app_cursor: false,
            app_keypad: false,
            autowrap: true,
            bracketed_paste: false,
            color_reports: false,
            focus_reports: false,
            grapheme_clustering: true,
            insert: false,
            origin: false,
            reverse_wrap: false,
            cursor: None,
            modify_other_keys: 0,
        }
    }
}

/// How mouse events are written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum MouseEncoding {
    #[default]
    Bytes,
    Sgr,
    SgrPixels,
}

#[derive(Debug)]
enum Queued {
    Reply(Vec<u8>),
    Osc {
        code: u16,
        payload: Vec<u8>,
        anchor: u32,
        row: u64,
    },
    Title(String),
    Bell,
}

impl Queued {
    fn bytes(&self) -> usize {
        match self {
            Self::Reply(bytes) | Self::Osc { payload: bytes, .. } => bytes.len(),
            Self::Title(title) => title.len(),
            Self::Bell => 0,
        }
    }
}

pub(crate) struct Screen {
    pub(crate) cols: usize,
    pub(crate) rows: usize,
    /// The buffer on screen, and the one that is not.
    pub(crate) buf: Buffer,
    pub(crate) other: Buffer,
    pub(crate) alt: bool,
    /// Rows above the normal buffer.
    pub(crate) history: History,
    /// Rows ever dropped from history.
    pub(crate) evicted: u64,
    pub(crate) pen: Style,
    pub(crate) link: u32,
    /// Width of the character just printed, which the next combining mark joins; 0 after
    /// anything else.
    pub(crate) join: u8,
    pub(crate) charsets: Charsets,
    pub(crate) shift: usize,
    pub(crate) flags: Flags,
    /// SM 20: a line feed also returns the carriage.
    pub(crate) newline: bool,
    pub(crate) cursor_hidden: bool,
    /// Whether the host's window has the keyboard, as far as it said.
    pub(crate) focused: Slot<bool>,
    pub(crate) mouse: Mouse,
    pub(crate) mouse_encoding: MouseEncoding,
    /// The mouse event the program was told last.
    pub(crate) mouse_told: Slot<Option<MouseEvent>>,
    /// DEC 2026: the number of the open update.
    pub(crate) update: Option<u64>,
    /// That update was opened by the last sequence handled: the rows are still the finished picture before it.
    pub(crate) update_untouched: bool,
    pub(crate) updates: u64,
    /// Cells written since the last [`rest`](crate::Terminal::rest) by sequences that write many,
    /// about 3 ns each.
    pub(crate) work: usize,
    pub(crate) links: Links,
    pub(crate) anchors: Anchors,
    pub(crate) prompt: Prompt,
    pub(crate) palette: Box<[Option<RgbColor>; PALETTE_SLOTS]>,
    pub(crate) base: Option<Box<[RgbColor; PALETTE_SLOTS]>>,
    pub(crate) selection: Option<Selection>,
    pub(crate) search: Search,
    events: Vec<Queued>,
    event_bytes: usize,
    pub(crate) stamps: Slot<u64>,
    pub(crate) revision: u64,
    pub(crate) epoch: u64,
    pub(crate) switches: u64,
    pub(crate) numbering: u32,
    /// Counts the times a row came back out of history, where it may then change.
    pub(crate) reopened: u64,
}

impl Screen {
    pub(crate) fn new(cols: usize, rows: usize, history: usize) -> Self {
        Self {
            cols,
            rows,
            buf: Buffer::new(cols, rows),
            other: Buffer::new(cols, rows),
            alt: false,
            history: History::new(history),
            evicted: 0,
            pen: Style::DEFAULT,
            link: 0,
            join: 0,
            charsets: [None; 4],
            shift: 0,
            flags: Flags::default(),
            newline: false,
            cursor_hidden: false,
            focused: Slot::new(false),
            mouse: Mouse::Off,
            mouse_encoding: MouseEncoding::Bytes,
            mouse_told: Slot::new(None),
            update: None,
            update_untouched: false,
            updates: 0,
            work: 0,
            links: Links::default(),
            anchors: Anchors::default(),
            prompt: Prompt::default(),
            palette: Box::new([None; PALETTE_SLOTS]),
            base: None,
            selection: None,
            search: Search::default(),
            events: Vec::new(),
            event_bytes: 0,
            stamps: Slot::new(0),
            revision: 0,
            epoch: 0,
            switches: 0,
            numbering: 0,
            reopened: 0,
        }
    }

    /// Rows in front of line 0 of the active buffer.
    pub(crate) fn history_rows(&self) -> usize {
        if self.alt { 0 } else { self.history.len() }
    }

    /// Absolute number of line 0 of the active buffer.
    pub(crate) fn origin(&self) -> u64 {
        self.evicted + self.history_rows() as u64
    }

    /// Row `index` of the active buffer.
    pub(crate) fn row(&self, index: usize) -> Option<RowRef<'_>> {
        self.row_of(index, self.alt)
    }

    /// Row `index` of the alternate or the normal buffer, whichever is on screen.
    pub(crate) fn row_of(&self, index: usize, alt: bool) -> Option<RowRef<'_>> {
        let buffer = if alt == self.alt {
            &self.buf
        } else {
            &self.other
        };
        let above = if alt { 0 } else { self.history.len() };
        if index < above {
            Some(RowRef::History(self.history.read(index)))
        } else {
            buffer.rows.get(index - above).map(RowRef::Live)
        }
    }

    /// Whether row `index` of the active buffer continues the one above it.
    pub(crate) fn is_wrapped(&self, index: usize) -> bool {
        let above = self.history_rows();
        if index < above {
            crate::pack::is_wrapped(self.history.packed(index))
        } else {
            self.buf
                .rows
                .get(index - above)
                .is_some_and(|line| line.wrapped)
        }
    }

    pub(crate) fn total_rows(&self) -> usize {
        self.history_rows() + self.rows
    }

    pub(crate) fn line(&mut self) -> &mut Line {
        &mut self.buf.rows[self.buf.y]
    }

    /// What an erased cell holds.
    pub(crate) fn blank(&self) -> Cell {
        Cell::null(self.pen.erased(), 0)
    }

    /// The indexes no longer name the rows they did.
    pub(crate) fn renumbered(&mut self) {
        self.epoch += 1;
        self.numbering = self.numbering.wrapping_add(1);
        self.selection = None;
        self.search.clear();
    }

    pub(crate) fn dropped(&mut self, rows: usize) {
        if rows > 0 {
            self.evicted += rows as u64;
            self.numbering = self.numbering.wrapping_add(1);
        }
    }

    /// Drops history. The rows left keep their absolute numbers, so a selection on them stays.
    pub(crate) fn clear_history(&mut self) {
        self.dropped(self.history.len());
        self.history.clear();
        self.epoch += 1;
    }

    fn push_event(&mut self, event: Queued) {
        let bytes = self.event_bytes + event.bytes();
        if self.events.len() < MAX_EVENTS && bytes <= MAX_EVENT_BYTES {
            self.event_bytes = bytes;
            self.events.push(event);
        }
    }

    pub(crate) fn reply(&mut self, bytes: &[u8]) {
        match self.events.last_mut() {
            Some(Queued::Reply(reply)) if reply.len() < MAX_EVENTS => {
                reply.extend_from_slice(bytes);
                self.event_bytes += bytes.len();
            }
            _ => self.push_event(Queued::Reply(bytes.to_vec())),
        }
    }

    pub(crate) fn bell(&mut self) {
        if !matches!(self.events.last(), Some(Queued::Bell)) {
            self.push_event(Queued::Bell);
        }
    }

    pub(crate) fn title(&mut self, title: &str) {
        if matches!(self.events.last(), Some(Queued::Title(_))) {
            self.event_bytes -= self.events.pop().map_or(0, |title| title.bytes());
        }
        self.push_event(Queued::Title(title.to_owned()));
    }

    pub(crate) fn osc_event(&mut self, code: u16, payload: &[u8]) {
        if code == 133 {
            self.shell_mark(payload);
        }
        let row = self.origin() + self.buf.y as u64;
        let anchor = if code == 133 && !self.alt {
            self.anchors.add(row)
        } else {
            0
        };
        self.push_event(Queued::Osc {
            code,
            payload: payload.to_vec(),
            anchor,
            row,
        });
    }

    pub(crate) fn drain_events(&mut self, mut each: impl FnMut(Event<'_>)) {
        self.event_bytes = 0;
        for event in self.events.drain(..) {
            each(match &event {
                Queued::Reply(bytes) => Event::Reply(bytes),
                Queued::Osc {
                    code,
                    payload,
                    anchor,
                    row,
                } => Event::Osc {
                    code: *code,
                    payload,
                    anchor: *anchor,
                    row: *row,
                },
                Queued::Title(title) => Event::Title(title),
                Queued::Bell => Event::Bell,
            });
        }
        self.anchors
            .report(self.evicted, |id, row| each(Event::Anchor { id, row }));
    }

    pub(crate) fn is_tired(&self) -> bool {
        self.work > MAX_WORK
    }

    /// Active Kitty keyboard protocol progressive flags for the current buffer.
    pub(crate) fn kitty_flags(&self) -> u8 {
        self.buf.kitty_stack.last().copied().unwrap_or(0)
    }

    /// `CSI > flags u`: pushes progressive flags onto the active buffer's stack, evicting the
    /// oldest entry when the stack already holds `KITTY_STACK_MAX` entries.
    pub(crate) fn kitty_push(&mut self, flags: u8) {
        let masked = flags & KITTY_FLAGS_MASK;
        if self.buf.kitty_stack.len() >= KITTY_STACK_MAX {
            self.buf.kitty_stack.remove(0);
        }
        self.buf.kitty_stack.push(masked);
    }

    /// `CSI < number u`: pops `count` entries from the active buffer's Kitty stack.
    pub(crate) fn kitty_pop(&mut self, count: usize) {
        let keep = self.buf.kitty_stack.len().saturating_sub(count);
        self.buf.kitty_stack.truncate(keep);
    }

    /// `CSI = flags ; mode u`: replaces (1), ORs (2), or clears (3) the active buffer's top flags.
    pub(crate) fn kitty_set(&mut self, flags: u8, mode: i32) {
        let masked = flags & KITTY_FLAGS_MASK;
        let current = self.kitty_flags();
        let next = match mode {
            1 => masked,
            2 => current | masked,
            3 => current & !masked,
            _ => return,
        };
        if let Some(top) = self.buf.kitty_stack.last_mut() {
            *top = next;
        } else {
            self.buf.kitty_stack.push(next);
        }
    }

    /// Clears everything but the history limit, the theme's colours and those the program set.
    pub(crate) fn reset(&mut self) {
        let blank = Self::new(self.cols, self.rows, 0);
        self.clear_history();
        // No row number from before may name a row from after.
        self.evicted += self.rows as u64;
        self.anchors.clear();
        self.links = Links::default();
        *self = Self {
            history: std::mem::take(&mut self.history),
            evicted: self.evicted,
            updates: self.updates,
            work: self.work + self.cols * self.rows,
            anchors: std::mem::take(&mut self.anchors),
            palette: std::mem::replace(&mut self.palette, Box::new([None; PALETTE_SLOTS])),
            base: self.base.take(),
            events: std::mem::take(&mut self.events),
            event_bytes: self.event_bytes,
            stamps: self.stamps.clone(),
            focused: self.focused.clone(),
            revision: self.revision + 1,
            epoch: self.epoch,
            switches: self.switches,
            numbering: self.numbering,
            reopened: self.reopened + 1,
            ..blank
        };
    }
}

/// A row read for its content.
pub(crate) enum RowRef<'a> {
    Live(&'a Line),
    History(Line),
}

impl std::ops::Deref for RowRef<'_> {
    type Target = Line;

    fn deref(&self) -> &Line {
        match self {
            Self::Live(line) => line,
            Self::History(line) => line,
        }
    }
}
