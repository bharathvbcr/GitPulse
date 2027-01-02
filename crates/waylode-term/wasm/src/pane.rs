// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! One terminal: its grid, where it is scrolled to, and what a person does to it. No clock,
//! no I/O and no `unsafe`; the exports in `lib.rs` add those.

#![forbid(unsafe_code)]

use waylode_term_core::frame::{CursorLook, FrameBuilder, FrameStatus, Mark, MarkKind, Metrics};
use waylode_term_core::grid::{RgbColor, TermGrid};
use waylode_term_core::theme::{Rgba, Theme};
use waylode_term_core::view::View;
use waylode_term_vt::{
    Event, Found, KeyEvent, KeyEventType, Mods, Mouse, MouseEvent, MouseKind, Terminal, Unit,
};

/// Half a blink, as xterm.js blinks.
const BLINK_MS: f64 = 600.0;
/// A cursor nobody has used for this long stops blinking, so an idle window draws nothing.
const BLINK_IDLE_MS: f64 = 5.0 * 60_000.0;
/// How long the scrollbar stays after a scroll, and how long it takes to fade.
const THUMB_HOLD_MS: f64 = 900.0;
const THUMB_FADE_MS: f64 = 200.0;
const THUMB_ALPHA: f64 = 0.4;
/// The strip at the right edge that grabs the scrollbar, in cells.
const THUMB_GRAB_CELLS: f64 = 1.0;
/// A trackpad gesture is over after this pause.
const SCROLL_REST_MS: f64 = 80.0;
/// A drag past the edge scrolls up to this many rows a second, reached this many cells out.
const DRAG_ROWS_PER_SECOND: f64 = 300.0;
const DRAG_FULL_SPEED_CELLS: f64 = 4.0;

/// `[row, col, row, col]`: rows by index from the oldest one kept, the end column exclusive.
pub type Range = [i32; 4];

/// What the page is told, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    /// Bytes for the program.
    Data(Vec<u8>),
    /// Bytes for the program that are not text (legacy mouse reports).
    Binary(Vec<u8>),
    Osc {
        code: u16,
        anchor: u32,
        row: i32,
        payload: Vec<u8>,
    },
    Title(String),
    Bell,
    /// An anchor's absolute row after a reflow, or -1 once it is gone.
    Anchor {
        id: u32,
        row: i32,
    },
    Selection {
        text: String,
        range: Option<Range>,
    },
    Found {
        index: i32,
        count: u32,
        range: Option<Range>,
        invalid: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pointer {
    Down,
    Move,
    Up,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollTo {
    Bottom,
    /// This row at the top, by index from the oldest.
    Line(i32),
    By(i32),
}

/// What the held button is doing.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Drag {
    None,
    /// Selecting; the pointer's last place, for scrolling past the edges.
    Select {
        x: f64,
        y: f64,
    },
    /// Moving the scrollbar: how far below the thumb's top it was grabbed.
    Thumb {
        grip: f64,
    },
    /// The program has it.
    Program {
        button: u8,
    },
}

#[derive(Debug, Clone, Copy)]
pub struct Options {
    pub meta_is_alt: bool,
    pub smooth: bool,
    pub mac: bool,
    pub ligatures: bool,
}

/// The page's mirror of a pane, as `src/lib/terminal/rust/engine.ts` reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct State(pub [i32; 11]);

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Thumb {
    pub top: f32,
    pub height: f32,
    pub rgba: u32,
}

pub struct Pane {
    pub term: Terminal,
    pub view: View,
    frame: Option<FrameBuilder>,
    cell: (f64, f64),
    options: Options,
    focused: bool,
    drag: Drag,
    /// The absolute row at the top after a resize, and the cells of its line in front of what is read.
    reading: Option<(i64, usize)>,
    link: Option<(i32, i32, i32, i32)>,
    notices: Vec<Notice>,
    had_selection: bool,
    /// Part of a row the wheel has turned but no program was told about yet.
    wheel_rows: f64,
    /// Last key, output or focus: the cursor is solid for half a blink after it.
    active_at: f64,
    scrolled_at: f64,
    /// A trackpad gesture is under way; it rests once `scrolled_at` is old enough.
    gesturing: bool,
    ticked_at: f64,
    thumb: Thumb,
    out: Vec<u8>,
    /// Output from the opening of a synchronized update whose end has not arrived. Kept out of
    /// `term`, so that the picture before it can still be drawn.
    held: Vec<u8>,
    /// Output fed but not taken yet, because taking it is long work, and how much of it is.
    rest: (Vec<u8>, usize),
    /// `rest` ends an update that was held for too long: nothing in it is held again.
    rest_overdue: bool,
}

/// Most output held back; an update larger than this is taken as it comes.
const HELD_MAX: usize = 128 * 1024;
/// How a program ends a synchronized update. One written another way ends at the view's time limit.
const UPDATE_END: &[u8] = b"\x1b[?2026l";

impl Pane {
    pub fn new(cols: usize, rows: usize, history: usize) -> Self {
        Self {
            term: Terminal::new(cols, rows, history),
            view: View::new(1.0),
            frame: None,
            cell: (1.0, 1.0),
            options: Options {
                meta_is_alt: false,
                smooth: true,
                mac: false,
                ligatures: false,
            },
            focused: false,
            drag: Drag::None,
            reading: None,
            link: None,
            notices: Vec::new(),
            had_selection: false,
            wheel_rows: 0.0,
            active_at: 0.0,
            scrolled_at: f64::NEG_INFINITY,
            gesturing: false,
            ticked_at: 0.0,
            thumb: Thumb::default(),
            out: Vec::new(),
            held: Vec::new(),
            rest: Default::default(),
            rest_overdue: false,
        }
    }

    // ---- Setup ----------------------------------------------------------------

    /// New cells or a new font: every glyph is asked for again. `false` when no glyph fits.
    pub fn set_metrics(&mut self, cell_w: u32, cell_h: u32, atlas_px: u32) -> bool {
        let Ok(mut frame) = FrameBuilder::new(
            Metrics {
                cell_w,
                cell_h,
                atlas_px,
            },
            Some(waylode_term_glyphs::mask),
        ) else {
            return false;
        };
        frame.set_ligatures(self.options.ligatures);
        self.frame = Some(frame);
        self.cell = (f64::from(cell_w), f64::from(cell_h));
        self.view.set_cell_height(f64::from(cell_h));
        true
    }

    /// 16 ANSI colours, then foreground, background, cursor, cursor text, selection, match
    /// and active match, as RGBA8 words. A short list is ignored.
    pub fn set_theme(&mut self, words: &[u32]) {
        let [
            ansi @ ..,
            fg,
            bg,
            cursor,
            cursor_text,
            selection,
            found,
            active,
        ] = words
        else {
            return;
        };
        let Ok(ansi) = <&[u32; 16]>::try_from(ansi) else {
            return;
        };
        let rgba = |word: &u32| {
            let [r, g, b, a] = word.to_le_bytes();
            Rgba::new(r, g, b, a)
        };
        let rgb = |word: &u32| {
            let [r, g, b, _] = word.to_le_bytes();
            RgbColor::new(r, g, b)
        };
        let theme = Theme {
            ansi: ansi.map(|word| rgb(&word)),
            foreground: rgb(fg),
            background: rgba(bg),
            cursor: rgb(cursor),
            cursor_text: Some(rgb(cursor_text)),
            selection: rgba(selection),
            selection_text: None,
            search_match: rgba(found),
            active_search_match: rgba(active),
            bold_is_bright: true,
        };
        self.term.set_base_colors(&theme.colors());
        self.view.set_theme(theme);
    }

    pub fn set_options(&mut self, options: Options, history: usize) {
        self.options = options;
        if let Some(frame) = &mut self.frame {
            frame.set_ligatures(options.ligatures);
        }
        self.term.set_history(history);
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        self.release();
        self.view.follow(&self.term);
        let above = self.view.place().rows;
        let row = self.term.origin() - above as i64;
        // Still the same row: nobody has scrolled since.
        let read = self.reading.take().filter(|(at, _)| *at == row);
        if above == 0 {
            self.term.resize(cols, rows);
        } else {
            // Someone reads further up: the same text stays at the top, or the oldest there is.
            let read = read.map(|(_, cells)| cells);
            match self.term.resize_from(cols, rows, -(above as i32), read) {
                Some((line @ ..0, cells)) => {
                    self.view
                        .move_to_row(&self.term, line.unsigned_abs() as usize);
                    self.reading = Some((self.term.origin() + i64::from(line), cells));
                }
                Some(_) => self.view.jump_to_row(&self.term, 0),
                None => self.view.jump_to_row(&self.term, usize::MAX),
            }
        }
        self.collect();
    }

    pub fn set_focus(&mut self, focused: bool, now: f64) {
        self.focused = focused;
        self.active_at = now;
        self.out.clear();
        self.term.focus(focused, &mut self.out);
        self.send();
    }

    /// The drawing layer lost what it held.
    pub fn invalidate(&mut self) {
        if let Some(frame) = &mut self.frame {
            frame.invalidate();
        }
    }

    // ---- From the program ------------------------------------------------------

    /// A program that redraws all the time opens the next update as it ends the last, and its
    /// output is cut anywhere. Taken as it comes, the grid would be part-way through an update at
    /// every frame, and nothing would ever be drawn.
    /// Takes output. When that is long work it stops part way, and [`is_busy`](Self::is_busy) until
    /// [`go_on`](Self::go_on) has done the rest.
    pub fn feed(&mut self, bytes: &[u8], now: f64) {
        self.active_at = now;
        if self.is_busy() {
            self.rest.0.extend_from_slice(bytes);
            return;
        }
        if self.held.is_empty() {
            let used = self.take(bytes, 0, true);
            if used < bytes.len() {
                self.rest = (bytes[used..].to_vec(), 0);
            }
        } else {
            // The end of the update may be cut in two as well.
            let seen = self.held.len().saturating_sub(UPDATE_END.len() - 1);
            let mut held = std::mem::take(&mut self.held);
            held.extend_from_slice(bytes);
            let used = self.take(&held, seen, true);
            if used < held.len() {
                self.rest = (held, used);
            }
        }
        self.rest_overdue = false;
        self.collect();
    }

    /// Whether output that was fed still waits for [`go_on`](Self::go_on).
    pub fn is_busy(&self) -> bool {
        !self.rest.0.is_empty()
    }

    /// Takes the next part of what [`feed`](Self::feed) left.
    pub fn go_on(&mut self) {
        let (rest, at) = std::mem::take(&mut self.rest);
        let used = at + self.take(&rest[at..], 0, !self.rest_overdue);
        if used < rest.len() {
            self.rest = (rest, used);
        }
        self.collect();
    }

    /// Feeds `bytes`, except for the start of an update that does not end in them, which is held if
    /// `hold` says so. The first `seen` are known not to hold the end of the update that is open now.
    /// Returns how many are dealt with: not all when the work is long.
    fn take(&mut self, bytes: &[u8], mut seen: usize, hold: bool) -> usize {
        let mut at = 0;
        // Where an update ends next. Looked for again only once that is behind: output can open
        // thousands of updates before the one end it has.
        let mut end = None;
        self.term.rest();
        while at < bytes.len() {
            let left = &bytes[at..];
            let opened = hold && self.term.open_update().is_some() && !self.term.is_torn();
            if opened && left.len() <= HELD_MAX {
                if end.is_none_or(|end| end < at) {
                    end = find(&left[seen..], UPDATE_END).map(|found| at + seen + found);
                }
                if end.is_none() {
                    self.held.extend_from_slice(left);
                    break;
                }
            }
            seen = 0;
            at += self.term.feed_to_update(left);
            if self.term.is_tired() {
                return at;
            }
        }
        bytes.len()
    }

    /// Lets go of what is held back, as it stands. Then [`is_busy`](Self::is_busy) may say so.
    pub fn settle(&mut self) {
        if self.held.is_empty() {
            return;
        }
        self.rest = (std::mem::take(&mut self.held), 0);
        self.rest_overdue = true;
        self.go_on();
    }

    /// The screen and history as output that brings them back.
    pub fn serialize(&mut self) -> Vec<u8> {
        self.release();
        self.term.serialize()
    }

    /// Takes what is held back as it stands.
    fn release(&mut self) {
        self.settle();
        while self.is_busy() {
            self.go_on();
        }
    }

    pub fn clear(&mut self) {
        self.release();
        self.term.clear();
        self.collect();
    }

    pub fn reset(&mut self) {
        self.held.clear();
        self.rest = Default::default();
        self.term.reset();
        self.link = None;
        self.collect();
    }

    fn collect(&mut self) {
        let notices = &mut self.notices;
        self.term.drain_events(|event| {
            notices.push(match event {
                Event::Reply(bytes) => Notice::Data(bytes.to_vec()),
                Event::Osc {
                    code,
                    payload,
                    anchor,
                    row,
                } => Notice::Osc {
                    code,
                    anchor,
                    row: row as i32,
                    payload: payload.to_vec(),
                },
                Event::Title(title) => Notice::Title(title.to_owned()),
                Event::Bell => Notice::Bell,
                Event::Anchor { id, row } => Notice::Anchor {
                    id,
                    row: row.map_or(-1, |row| row as i32),
                },
            });
        });
        // A reset, or the rows leaving history, ends a selection without the person.
        if self.had_selection && !self.term.has_selection() {
            self.report_selection();
        }
    }

    // ---- From the keyboard -----------------------------------------------------

    /// Queues `out` for the program.
    fn send(&mut self) -> bool {
        if self.out.is_empty() {
            return false;
        }
        let bytes = std::mem::take(&mut self.out);
        // Only a legacy mouse report can hold bytes that are not UTF-8.
        self.notices.push(if std::str::from_utf8(&bytes).is_ok() {
            Notice::Data(bytes)
        } else {
            Notice::Binary(bytes)
        });
        true
    }

    /// Typing shows the prompt again and drops the selection.
    fn typed(&mut self, now: f64) {
        self.active_at = now;
        self.view.jump_to_row(&self.term, 0);
        self.gesturing = false;
        self.select_none();
    }

    pub fn key(&mut self, key: &str, code: &str, mods: Mods, now: f64) -> bool {
        self.key_event(KeyEvent::press(key, code, mods), now)
    }

    pub fn key_event(&mut self, event: KeyEvent<'_>, now: f64) -> bool {
        self.out.clear();
        let taken = self
            .term
            .key_event(event, self.options.meta_is_alt, &mut self.out);
        if taken {
            if event.event_type != KeyEventType::Release {
                self.typed(now);
            }
            self.send();
        }
        taken
    }

    pub fn input(&mut self, text: &str, typed: bool, now: f64) {
        if typed {
            self.typed(now);
        }
        self.out.clear();
        self.out.extend_from_slice(text.as_bytes());
        self.send();
    }

    /// Pastes for a page that thinks the program takes pastes in brackets, or not: what it asked the
    /// person depends on that. `false`: it is the other way round by now, and nothing was sent.
    pub fn paste(&mut self, text: &str, bracketed: bool, now: f64) -> bool {
        if self.term.modes().bracketed_paste != bracketed {
            return false;
        }
        self.typed(now);
        self.out.clear();
        self.term.paste(text, &mut self.out);
        self.send();
        true
    }

    // ---- Scrolling -------------------------------------------------------------

    fn history(&self) -> i32 {
        if self.term.alt_screen() {
            0
        } else {
            self.term.history_rows() as i32
        }
    }

    /// `dy` in pixels, positive towards newer output.
    /// `dy` is what a program is told by; `by` how far the history moves, which the platform may scale.
    pub fn wheel(
        &mut self,
        (dy, by): (f64, f64),
        notched: bool,
        (x, y): (f64, f64),
        mods: Mods,
        now: f64,
    ) {
        if !dy.is_finite() || !by.is_finite() || dy == 0.0 {
            return;
        }
        let modes = self.term.modes();
        let reported = modes.mouse != Mouse::Off && !self.forces_selection(mods);
        if reported || self.term.alt_screen() {
            // One report for an event that completes a row, as xterm.js sends: programs scroll
            // several lines for each.
            if self.wheel_rows * dy < 0.0 {
                self.wheel_rows = 0.0;
            }
            self.wheel_rows += dy / self.cell.1;
            if self.wheel_rows.abs() < 1.0 {
                return;
            }
            self.wheel_rows %= 1.0;
            self.out.clear();
            if reported {
                let kind = if dy < 0.0 {
                    MouseKind::WheelUp
                } else {
                    MouseKind::WheelDown
                };
                let event = self.mouse_event(kind, 0, x, y, mods);
                self.term.mouse(event, &mut self.out);
            } else if modes.alternate_scroll {
                let arrow = if dy < 0.0 { "ArrowUp" } else { "ArrowDown" };
                self.term
                    .key(arrow, arrow, Mods::default(), false, &mut self.out);
            }
            self.send();
            return;
        }
        self.scrolled_at = now;
        if notched && self.options.smooth {
            self.view.wheel(&self.term, -by, now);
        } else if notched {
            self.scroll_rows((by / self.cell.1).round() as i32);
        } else {
            self.view.scroll_by_px(&self.term, -by);
            self.gesturing = true;
        }
    }

    /// Down by whole rows, up when negative.
    fn scroll_rows(&mut self, by: i32) {
        let rows = self.view.position().rows as i64 - i64::from(by);
        self.view.jump_to_row(&self.term, rows.max(0) as usize);
    }

    pub fn scroll(&mut self, to: ScrollTo, now: f64) {
        self.scrolled_at = now;
        self.gesturing = false;
        match to {
            ScrollTo::Bottom if self.options.smooth => self.view.glide_to_bottom(&self.term, now),
            ScrollTo::Bottom => self.view.jump_to_row(&self.term, 0),
            ScrollTo::Line(line) => {
                let above = self.history().saturating_sub(line).max(0);
                self.view.jump_to_row(&self.term, above as usize);
            }
            ScrollTo::By(rows) => self.scroll_rows(rows),
        }
    }

    // ---- Pointer ---------------------------------------------------------------

    /// Shift always selects; on a Mac Option does too, as the app sets xterm.js up.
    fn forces_selection(&self, mods: Mods) -> bool {
        mods.shift() || (self.options.mac && mods.alt())
    }

    fn mouse_event(&self, kind: MouseKind, button: u8, x: f64, y: f64, mods: Mods) -> MouseEvent {
        let (w, h) = self.cell;
        let (cols, rows) = (self.term.columns(), self.term.screen_rows());
        // A cast from f64 saturates, so a point left of or above the pane is column or row 0.
        MouseEvent {
            kind,
            button,
            col: ((x / w) as usize).min(cols.saturating_sub(1)),
            row: ((y / h) as usize).min(rows.saturating_sub(1)),
            x: (x.max(0.0) as u32).min((cols as f64 * w) as u32),
            y: (y.max(0.0) as u32).min((rows as f64 * h) as u32),
            mods,
        }
    }

    /// The grid line, column and half of the cell under a point; past an edge, the edge.
    fn cell_at(&self, x: f64, y: f64) -> (i32, usize, bool) {
        let height = self.term.screen_rows() as f64 * self.cell.1;
        let line = self
            .view
            .line_at(&self.term, y.clamp(0.0, (height - 1.0).max(0.0)));
        let col = (x / self.cell.0).clamp(0.0, self.term.columns() as f64);
        let whole = (col.floor() as usize).min(self.term.columns().saturating_sub(1));
        (line, whole, col - whole as f64 >= 0.5)
    }

    pub fn pointer(
        &mut self,
        kind: Pointer,
        button: u8,
        (x, y): (f64, f64),
        mods: Mods,
        clicks: u32,
        now: f64,
    ) {
        let mouse = self.term.modes().mouse;
        match kind {
            Pointer::Down => {
                if mouse != Mouse::Off && !self.forces_selection(mods) {
                    self.drag = Drag::Program { button };
                    self.report(MouseKind::Down, button, x, y, mods);
                } else if button == 0 {
                    self.press(x, y, mods, clicks, now);
                } else if button == 2 && self.options.mac {
                    self.select_word_at(x, y);
                }
            }
            Pointer::Move => match self.drag {
                Drag::Select { .. } => {
                    self.drag = Drag::Select { x, y };
                    let (line, col, right) = self.cell_at(x, y);
                    self.term.select_extend(line, col, right);
                }
                Drag::Thumb { grip } => self.drag_thumb(y - grip, now),
                Drag::Program { button } if matches!(mouse, Mouse::Drag | Mouse::Motion) => {
                    self.report(MouseKind::Move, button, x, y, mods);
                }
                // 3 is "no button" in every mouse encoding.
                Drag::None if mouse == Mouse::Motion => self.report(MouseKind::Move, 3, x, y, mods),
                _ => {}
            },
            Pointer::Up => match std::mem::replace(&mut self.drag, Drag::None) {
                Drag::Select { .. } => self.report_selection(),
                Drag::Program { button } => self.report(MouseKind::Up, button, x, y, mods),
                _ => {}
            },
        }
    }

    fn report(&mut self, kind: MouseKind, button: u8, x: f64, y: f64, mods: Mods) {
        self.out.clear();
        let event = self.mouse_event(kind, button, x, y, mods);
        self.term.mouse(event, &mut self.out);
        self.send();
    }

    fn press(&mut self, x: f64, y: f64, mods: Mods, clicks: u32, now: f64) {
        let grab = (self.term.columns() as f64 - THUMB_GRAB_CELLS) * self.cell.0;
        if let Some((top, height)) = self.view.scrollbar(&self.term)
            && x >= grab
            && now - self.scrolled_at < THUMB_HOLD_MS + THUMB_FADE_MS
            && (top..top + height).contains(&y)
        {
            self.drag = Drag::Thumb { grip: y - top };
            return;
        }
        let (line, col, right) = self.cell_at(x, y);
        if mods.shift() && self.term.has_selection() {
            self.term.select_extend(line, col, right);
        } else {
            let unit = match clicks {
                0 | 1 if mods.alt() => Unit::Block,
                0 | 1 => Unit::Cell,
                2 => Unit::Word,
                _ => Unit::Line,
            };
            self.term.select_begin(line, col, right, unit);
        }
        self.drag = Drag::Select { x, y };
    }

    /// A right click on a Mac selects the word under it, unless it is on the selection.
    fn select_word_at(&mut self, x: f64, y: f64) {
        let (line, col, right) = self.cell_at(x, y);
        if self
            .term
            .selected_cols(line)
            .is_some_and(|(from, to)| (from..to).contains(&col))
        {
            return;
        }
        self.term.select_begin(line, col, right, Unit::Word);
        self.report_selection();
    }

    fn drag_thumb(&mut self, top: f64, now: f64) {
        let Some((_, height)) = self.view.scrollbar(&self.term) else {
            return;
        };
        let track = self.term.screen_rows() as f64 * self.cell.1 - height;
        if track <= 0.0 {
            return;
        }
        let reach = f64::from(self.history()) * self.cell.1;
        let wanted = (1.0 - (top / track).clamp(0.0, 1.0)) * reach;
        let at = self.view.position().px(self.cell.1);
        self.view.scroll_by_px(&self.term, wanted - at);
        self.scrolled_at = now;
        self.gesturing = true;
    }

    /// A drag held past the top or bottom keeps scrolling and selecting.
    fn drag_past_edge(&mut self, elapsed_ms: f64, now: f64) {
        let Drag::Select { x, y } = self.drag else {
            return;
        };
        let height = self.term.screen_rows() as f64 * self.cell.1;
        let past = if y < 0.0 { y } else { (y - height).max(0.0) };
        if past == 0.0 || self.history() == 0 {
            return;
        }
        let speed = (past / (DRAG_FULL_SPEED_CELLS * self.cell.1)).clamp(-1.0, 1.0)
            * DRAG_ROWS_PER_SECOND
            * self.cell.1;
        self.view
            .scroll_by_px(&self.term, -speed * elapsed_ms / 1000.0);
        self.scrolled_at = now;
        self.gesturing = true;
        let (line, col, right) = self.cell_at(x, y);
        self.term.select_extend(line, col, right);
    }

    fn drags_past_edge(&self) -> bool {
        let height = self.term.screen_rows() as f64 * self.cell.1;
        matches!(self.drag, Drag::Select { y, .. } if y < 0.0 || y > height) && self.history() > 0
    }

    // ---- Selection, search, links ----------------------------------------------

    fn report_selection(&mut self) {
        self.had_selection = self.term.has_selection();
        let text = if self.had_selection {
            self.term.selection_text()
        } else {
            String::new()
        };
        self.notices.push(Notice::Selection {
            text,
            range: self.term.selection_range().map(range),
        });
    }

    pub fn select_none(&mut self) {
        if self.term.has_selection() || self.had_selection {
            self.term.select_none();
            self.report_selection();
        }
    }

    pub fn select_all(&mut self) {
        self.term.select_all();
        self.report_selection();
    }

    pub fn select_rows(&mut self, from: usize, to: usize) {
        self.term.select_rows(from, to);
        self.report_selection();
    }

    pub fn find(
        &mut self,
        query: &str,
        case_sensitive: bool,
        backwards: bool,
        incremental: bool,
        regex: bool,
        whole_word: bool,
        now: f64,
    ) {
        let Found {
            index,
            count,
            range: found,
            invalid,
        } = self.term.find(
            query,
            case_sensitive,
            backwards,
            incremental,
            regex,
            whole_word,
        );
        if let Some((row, ..)) = found {
            self.view
                .reveal_line(&self.term, row as i32 - self.history());
            self.scrolled_at = now;
        }
        self.notices.push(Notice::Found {
            index,
            count,
            range: found.map(range),
            invalid,
        });
    }

    /// Underlines the link under the pointer: rows by index, columns half-open. A negative
    /// row takes it away.
    pub fn underline(&mut self, row: i32, from: i32, end_row: i32, to: i32) {
        self.link = (row >= 0).then_some((row, from, end_row, to));
    }

    // ---- Drawing ---------------------------------------------------------------

    /// Whether the cursor's bright half is showing, and when that changes.
    fn blink(&self, now: f64) -> (bool, Option<f64>) {
        let idle = now - self.active_at;
        if !self.focused || !self.term.cursor_blinks() || !(0.0..BLINK_IDLE_MS).contains(&idle) {
            return (true, None);
        }
        let half = (idle / BLINK_MS).floor();
        (half % 2.0 == 0.0, Some((half + 1.0) * BLINK_MS - idle))
    }

    fn fade(&self, now: f64) -> f64 {
        if matches!(self.drag, Drag::Thumb { .. }) {
            return 1.0;
        }
        (1.0 - (now - self.scrolled_at - THUMB_HOLD_MS) / THUMB_FADE_MS).clamp(0.0, 1.0)
    }

    /// Moves the view to `now`, and ends an update that has been open for too long.
    fn tick(&mut self, now: f64) {
        self.view.tick(&mut self.term, now);
        if self.term.open_update().is_none() {
            self.settle();
        }
    }

    /// Time passes for a pane nobody sees. Milliseconds until it has to again.
    pub fn idle(&mut self, now: f64) -> Option<f64> {
        self.tick(now);
        self.view.next_tick(&self.term, now)
    }

    /// Moves time to `now` and brings the frame up to date. `true`: there is something to draw.
    pub fn draw(&mut self, now: f64) -> bool {
        let elapsed = (now - self.ticked_at).clamp(0.0, 100.0);
        self.ticked_at = now;
        self.drag_past_edge(elapsed, now);
        if self.gesturing && now - self.scrolled_at >= SCROLL_REST_MS {
            self.gesturing = false;
            self.view.end_scroll(&self.term);
        }
        self.tick(now);
        let look = CursorLook {
            focused: self.focused,
            visible: self.blink(now).0,
        };
        let history = self.history();
        let Some(frame) = &mut self.frame else {
            return false;
        };
        let (term, link) = (&self.term, self.link);
        let status = frame.build(term, &mut self.view, look, |line, marks| {
            let mut mark = |start: usize, end: usize, kind| {
                marks.push(Mark {
                    start: start as u32,
                    end: end as u32,
                    kind,
                });
            };
            term.matches_on(line, |start, end, active| {
                mark(
                    start,
                    end,
                    if active {
                        MarkKind::ActiveSearchMatch
                    } else {
                        MarkKind::SearchMatch
                    },
                );
            });
            if let Some((start, end)) = term.selected_cols(line) {
                mark(start, end, MarkKind::Selection);
            }
            if let Some((row, from, end_row, to)) = link {
                let at = line + history;
                if (row..=end_row).contains(&at) {
                    let start = if at == row { from.max(0) as usize } else { 0 };
                    let end = if at == end_row {
                        to.max(0) as usize
                    } else {
                        term.columns()
                    };
                    mark(start, end, MarkKind::Link);
                }
            }
        });
        if status == FrameStatus::Held {
            return false;
        }
        let thumb = self.place_thumb(now);
        let moved = std::mem::replace(&mut self.thumb, thumb) != thumb;
        status == FrameStatus::Changed || moved
    }

    fn place_thumb(&self, now: f64) -> Thumb {
        let fade = self.fade(now);
        match self.view.scrollbar(&self.term) {
            Some((top, height)) if fade > 0.0 => {
                let RgbColor { r, g, b } = self.view.theme().foreground;
                let a = (fade * THUMB_ALPHA * 255.0) as u8;
                Thumb {
                    top: top as f32,
                    height: height as f32,
                    rgba: Rgba::new(r, g, b, a).packed(),
                }
            }
            _ => Thumb::default(),
        }
    }

    /// Milliseconds until time alone changes the picture: 0 is the next frame, `None` never.
    pub fn wake(&self, now: f64) -> Option<f64> {
        if self.drags_past_edge() {
            return Some(0.0);
        }
        let tick = self.view.next_tick(&self.term, now);
        let since = now - self.scrolled_at;
        let fading = (self.view.scrollbar(&self.term).is_some()
            && since < THUMB_HOLD_MS + THUMB_FADE_MS)
            .then(|| (THUMB_HOLD_MS - since).max(0.0));
        let resting = self.gesturing.then(|| (SCROLL_REST_MS - since).max(0.0));
        [tick, self.blink(now).1, fading, resting]
            .into_iter()
            .flatten()
            .reduce(f64::min)
    }

    pub fn frame(&self) -> Option<&FrameBuilder> {
        self.frame.as_ref()
    }

    pub fn frame_mut(&mut self) -> Option<&mut FrameBuilder> {
        self.frame.as_mut()
    }

    pub fn thumb(&self) -> Thumb {
        self.thumb
    }

    pub fn take_notices(&mut self) -> Vec<Notice> {
        std::mem::take(&mut self.notices)
    }

    pub fn state(&mut self) -> State {
        self.view.follow(&self.term);
        let modes = self.term.modes();
        let cursor = self.term.cursor();
        let base = self.history();
        let position = self.view.position();
        let partly = position.sub_px > 0.0;
        let offset = if partly {
            position.sub_px - self.cell.1
        } else {
            0.0
        };
        let flags = i32::from(self.term.alt_screen())
            | i32::from(modes.bracketed_paste) << 1
            | i32::from(modes.app_cursor) << 2
            | i32::from(modes.kitty_keyboard & 0x1f) << 3
            | i32::from(modes.modify_other_keys & 0x03) << 8;
        State([
            self.term.columns() as i32,
            self.term.screen_rows() as i32,
            base,
            base - position.rows as i32 - i32::from(partly),
            cursor.col as i32,
            cursor.line as i32,
            flags,
            modes.mouse as i32,
            // The page only compares it, so the low bits do.
            self.term.revision() as i32,
            self.term.evicted() as i32,
            offset.round() as i32,
        ])
    }
}

fn find(bytes: &[u8], what: &[u8]) -> Option<usize> {
    let found = bytes.windows(what.len()).position(|at| at == what);
    #[cfg(test)]
    SEARCHED.with(|all| all.set(all.get() + found.unwrap_or(bytes.len())));
    found
}

#[cfg(test)]
thread_local! {
    /// Bytes gone through in search of the end of an update.
    pub(crate) static SEARCHED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn range((row, col, end_row, end_col): (usize, usize, usize, usize)) -> Range {
    [row, col, end_row, end_col].map(|n| n as i32)
}
