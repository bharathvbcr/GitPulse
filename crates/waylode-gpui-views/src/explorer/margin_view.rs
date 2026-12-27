// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What an editor draws beside its code: the strip on the left with its card,
//! the whole-file overview on the right, and the language findings below.
//!
//! The strip is painted with the line numbers, so it always follows them. One
//! element over it takes the mouse and the keyboard: it is a single stop for
//! Tab, named after the mark it is on.

use std::ops::Range;
use std::time::Duration;

use gpui::{
    anchored, canvas, deferred, div, fill, point, prelude::*, px, rgba, size, AnchoredPositionMode,
    App, Bounds, Context, EventEmitter, Focusable, FontWeight, Hsla, MouseButton, MouseDownEvent,
    MouseMoveEvent, PathBuilder, Pixels, Point, Role, ScrollEvent, ScrollStrategy, ShapedLine,
    SharedString, Window,
};
use waylode_explorer::buffer::{Position, TextBuffer};
use waylode_explorer::guards::{self, GuardFinding};
use waylode_explorer::margin::{
    age_band, change_at, date_time, describe_change, describe_run, guard_summary, previous_lines,
    problem_ticks, row_for_ratio, run_at, short_age, step_change, viewport_band, AgeBand,
    ChangeKind, Severity,
};

use super::code_line::LINE_HEIGHT;
use super::editor::CodeEditor;
use super::settings::MarginSide;
use super::text::{plural, CODE_FONT, UI_FONT};
use super::theme::Palette;
use super::ui::{banner, button};

const SMALL: Pixels = px(11.);
const CHANGES_WIDTH: Pixels = px(10.);
const NAMES_WIDTH: Pixels = px(176.);
const OVERVIEW_WIDTH: Pixels = px(12.);
/// Long enough to cross the strip without a card, short enough to feel direct.
const OPEN_DELAY: Duration = Duration::from_millis(150);
/// Time to move the pointer from a mark onto its card.
const CLOSE_DELAY: Duration = Duration::from_millis(250);

/// What an editor tells the explorer around it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditorEvent {
    /// Something to say in the status bar, and to a screen reader.
    Announce(String),
    /// Show the file as it was before a commit changed it.
    OpenRevision { commit: String, path: String },
}

impl EventEmitter<EditorEvent> for CodeEditor {}

/// What a key does on the strip.
#[derive(Clone, Copy, Debug, PartialEq, gpui::Action)]
#[action(namespace = waylode_explorer, no_json)]
pub enum MarginCommand {
    Next,
    Previous,
    First,
    Last,
    Open,
    Close,
}

/// The open card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Card {
    /// The mark it is about, by its place in the list of marks.
    pub mark: usize,
    /// Clicked or opened by key, so it stays when the pointer leaves.
    pub pinned: bool,
}

/// What an editor remembers about its strip.
#[derive(Default)]
pub struct StripState {
    /// The mark the keyboard is on.
    mark: usize,
    card: Option<Card>,
    /// The mark under the pointer.
    hovered: Option<usize>,
    timer: Option<gpui::Task<()>>,
}

#[derive(Clone)]
struct OverviewDrag(gpui::EntityId);

/// Follows the pointer during a drag of the overview, and is not to be seen.
struct Nothing;

impl Render for Nothing {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

// ------------------------------------------------------------------- one line

/// One line's part of the strip.
pub enum StripCell {
    Change {
        bar: Option<ChangeKind>,
        /// Lines went missing above this one.
        above: bool,
        /// Lines went missing below it, at the end of the file.
        below: bool,
    },
    Blame {
        /// `None` when the line has no commit or no usable date.
        band: Option<AgeBand>,
        committed: bool,
        /// The first line of its run.
        first: bool,
        /// Author and age.
        name: Option<Box<(ShapedLine, Option<ShapedLine>)>>,
    },
}

fn band_colour(band: AgeBand) -> Hsla {
    // The app's blame colours, from `AGE_BANDS`.
    rgba(match band {
        AgeBand::Fresh => 0xef4444b3,
        AgeBand::Recent => 0xf59e0bb3,
        AgeBand::Settled => 0x3b82f6b3,
        AgeBand::Old => 0x6b72808c,
    })
    .into()
}

fn change_colour(kind: ChangeKind, palette: &Palette) -> Hsla {
    match kind {
        ChangeKind::Added => palette.ok,
        ChangeKind::Modified => palette.warn,
        ChangeKind::Deleted => palette.danger,
    }
}

/// A bar in pieces, so that it differs from a whole one without its colour.
fn paint_broken(area: Bounds<Pixels>, on: Pixels, off: Pixels, colour: Hsla, window: &mut Window) {
    let mut top = area.top();
    while top < area.bottom() {
        let height = on.min(area.bottom() - top);
        window.paint_quad(fill(
            Bounds::new(point(area.left(), top), size(area.size.width, height)),
            colour,
        ));
        top += on + off;
    }
}

/// A wedge pointing at the place lines went from.
fn paint_wedge(tip: Point<Pixels>, width: Pixels, half: Pixels, colour: Hsla, window: &mut Window) {
    let mut path = PathBuilder::fill();
    path.move_to(point(tip.x - width, tip.y - half));
    path.line_to(tip);
    path.line_to(point(tip.x - width, tip.y + half));
    path.close();
    if let Ok(path) = path.build() {
        window.paint_path(path, colour);
    }
}

impl StripCell {
    pub fn paint(
        &self,
        area: Bounds<Pixels>,
        palette: &Palette,
        window: &mut Window,
        cx: &mut App,
    ) {
        match self {
            Self::Change { bar, above, below } => {
                let place = Bounds::new(
                    area.origin + point(px(3.), Pixels::ZERO),
                    size(px(4.), area.size.height),
                );
                match bar {
                    Some(ChangeKind::Added) => window.paint_quad(fill(place, palette.ok)),
                    Some(_) => paint_broken(place, px(4.), px(3.), palette.warn, window),
                    None => {}
                }
                for (shown, y) in [(*above, area.top()), (*below, area.bottom())] {
                    if shown {
                        let tip = point(area.left() + px(10.), y);
                        paint_wedge(tip, px(7.), px(5.), palette.danger, window);
                    }
                }
            }
            Self::Blame {
                band,
                committed,
                first,
                name,
            } => {
                let width = band.map_or(px(6.), |band| px(f32::from(band.strip_width())));
                let place = Bounds::new(area.origin, size(width, area.size.height));
                match band {
                    Some(band) => window.paint_quad(fill(place, band_colour(*band))),
                    None if *committed => {}
                    None => paint_broken(place, px(2.), px(3.), palette.muted, window),
                }
                if *first {
                    window.paint_quad(fill(
                        Bounds::new(area.origin, size(CHANGES_WIDTH, px(1.))),
                        palette.muted,
                    ));
                }
                let Some((author, age)) = name.as_deref() else {
                    return;
                };
                let mut draw = |line: &ShapedLine, x: Pixels, window: &mut Window| {
                    let at = point(x, area.top());
                    let _ = line.paint(at, LINE_HEIGHT, gpui::TextAlign::Left, None, window, cx);
                };
                draw(author, area.left() + px(12.), window);
                if let Some(age) = age {
                    draw(age, area.right() - px(8.) - age.width(), window);
                }
            }
        }
    }
}

fn small_text(
    text: impl Into<SharedString>,
    italic: bool,
    colour: Hsla,
    window: &Window,
) -> ShapedLine {
    let text = text.into();
    let mut font = gpui::font(UI_FONT);
    if italic {
        font = font.italic();
    }
    let run = gpui::TextRun {
        len: text.len(),
        font,
        color: colour,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window.text_system().shape_line(text, SMALL, &[run], None)
}

/// One line of a name, cut to a width.
fn fitted_text(
    text: &str,
    width: Pixels,
    italic: bool,
    colour: Hsla,
    window: &Window,
) -> ShapedLine {
    // A line break in a name would end the program inside the text system.
    let text: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let line = small_text(text.clone(), italic, colour, window);
    if line.width() <= width {
        return line;
    }
    let mut end = line.closest_index_for_x(width - px(10.));
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    small_text(format!("{}\u{2026}", &text[..end]), italic, colour, window)
}

/// The shape and name of a finding's mark beside the line number.
pub fn severity_glyph(severity: Severity) -> &'static str {
    match severity {
        Severity::Error => "\u{2715}",
        Severity::Warning => "!",
        Severity::Style => "~",
    }
}

pub fn severity_colour(severity: Severity, palette: &Palette) -> Hsla {
    match severity {
        Severity::Error => palette.danger,
        Severity::Warning => palette.warn,
        Severity::Style => palette.muted,
    }
}

// ----------------------------------------------------------------- the strip

impl CodeEditor {
    fn side(&self, cx: &App) -> MarginSide {
        self.settings.read(cx).side
    }

    /// Width of the strip, zero while there is none.
    pub(super) fn strip_width(&self, cx: &App) -> Pixels {
        if !self.margin.read(cx).has_side(cx) {
            return Pixels::ZERO;
        }
        match self.side(cx) {
            MarginSide::BlameNames => NAMES_WIDTH,
            _ => CHANGES_WIDTH,
        }
    }

    fn line_count(&self, cx: &App) -> usize {
        self.read_buffer(cx, TextBuffer::line_count).unwrap_or(0)
    }

    /// One cell per line of `lines`, or none at all.
    pub(super) fn strip_cells(
        &self,
        lines: Range<usize>,
        palette: &Palette,
        window: &Window,
        cx: &App,
    ) -> Vec<Option<StripCell>> {
        let margin = self.margin.read(cx);
        let side = self.side(cx);
        if self.strip_width(cx) == Pixels::ZERO {
            return Vec::new();
        }
        if side == MarginSide::Changes {
            let Some(drawn) = margin.changes() else {
                return Vec::new();
            };
            let count = self.line_count(cx);
            let marks = &drawn.marks;
            let from = marks.partition_point(|mark| mark.lines.end < lines.start);
            let near = &marks[from..];
            return lines
                .map(|line| {
                    let near = near.iter().take_while(|mark| mark.lines.start <= line + 1);
                    let (mut bar, mut above, mut below) = (None, false, false);
                    for mark in near {
                        if mark.kind == ChangeKind::Deleted {
                            above |= mark.lines.start == line;
                            below |= line + 1 == count && mark.lines.start >= count;
                        } else if mark.lines.contains(&line) {
                            bar = Some(mark.kind);
                        }
                    }
                    (bar.is_some() || above || below).then_some(StripCell::Change {
                        bar,
                        above,
                        below,
                    })
                })
                .collect();
        }
        let Some(drawn) = margin.blame() else {
            return Vec::new();
        };
        let (names, now) = (side == MarginSide::BlameNames, margin.now());
        let top = lines.start;
        lines
            .map(|line| {
                let run = &drawn.marks[run_at(&drawn.marks, line)?];
                let blame = run.source.and_then(|at| drawn.source.get(at));
                let first = run.lines.start == line;
                // The run cut off by the top of the window is named there.
                let name = (names && (first || line == top)).then(|| {
                    let colour = palette.muted;
                    let age = blame.map(|blame| {
                        small_text(short_age(blame.timestamp, now), false, colour, window)
                    });
                    let taken = age
                        .as_ref()
                        .map_or(Pixels::ZERO, |age| age.width() + px(8.));
                    let author = blame.map_or("Not committed", |blame| blame.author.as_str());
                    let room = NAMES_WIDTH - px(20.) - taken;
                    let author = fitted_text(author, room, blame.is_none(), colour, window);
                    Box::new((author, age))
                });
                Some(StripCell::Blame {
                    band: blame.and_then(|blame| age_band(blame.timestamp, now)),
                    committed: blame.is_some(),
                    first,
                    name,
                })
            })
            .collect()
    }

    fn mark_count(&self, cx: &App) -> usize {
        let margin = self.margin.read(cx);
        if self.side(cx).is_blame() {
            margin.blame().map_or(0, |drawn| drawn.marks.len())
        } else {
            margin.changes().map_or(0, |drawn| drawn.marks.len())
        }
    }

    fn mark_lines(&self, mark: usize, cx: &App) -> Option<Range<usize>> {
        let margin = self.margin.read(cx);
        if self.side(cx).is_blame() {
            Some(margin.blame()?.marks.get(mark)?.lines.clone())
        } else {
            Some(margin.changes()?.marks.get(mark)?.lines.clone())
        }
    }

    fn describe_mark(&self, mark: usize, cx: &App) -> Option<String> {
        let margin = self.margin.read(cx);
        if self.side(cx).is_blame() {
            let drawn = margin.blame()?;
            let run = drawn.marks.get(mark)?;
            Some(describe_run(run, &drawn.source, margin.now()))
        } else {
            Some(describe_change(margin.changes()?.marks.get(mark)?))
        }
    }

    /// The mark at a height in the window.
    fn mark_at(&self, y: Pixels, cx: &App) -> Option<usize> {
        let (top, offset) = {
            let state = self.scroll.0.borrow();
            let handle = &state.base_handle;
            (handle.bounds().top(), handle.offset().y)
        };
        let line = ((y - top - offset).max(Pixels::ZERO) / LINE_HEIGHT) as usize;
        let margin = self.margin.read(cx);
        if self.side(cx).is_blame() {
            run_at(&margin.blame()?.marks, line)
        } else {
            change_at(&margin.changes()?.marks, line, self.line_count(cx))
        }
    }

    /// The marks moved or belong to other text: an open card would describe
    /// the wrong one.
    pub(super) fn marks_changed(&mut self) {
        self.strip = StripState {
            mark: self.strip.mark,
            ..StripState::default()
        };
    }

    pub fn card(&self) -> Option<Card> {
        self.strip.card
    }

    fn open_card(&mut self, mark: usize, pinned: bool, cx: &mut Context<Self>) {
        self.strip.timer = None;
        self.strip.mark = mark;
        self.strip.card = Some(Card { mark, pinned });
        let commit = self.side(cx).is_blame().then(|| {
            let drawn = self.margin.read(cx).blame()?;
            let source = drawn.marks.get(mark)?.source?;
            Some(drawn.source.get(source)?.commit.clone())
        });
        if let Some(Some(commit)) = commit {
            self.margin
                .update(cx, |margin, cx| margin.ask_summary(&commit, cx));
        }
        cx.notify();
    }

    /// Closes the card; false when none was open.
    pub fn close_card(&mut self, cx: &mut Context<Self>) -> bool {
        self.strip.timer = None;
        self.strip.hovered = None;
        let was_open = self.strip.card.take().is_some();
        if was_open {
            cx.notify();
        }
        was_open
    }

    fn is_over_strip(&self, at: Point<Pixels>, cx: &App) -> bool {
        let mut strip = self.scroll.0.borrow().base_handle.bounds();
        strip.size.width = self.strip_width(cx);
        strip.contains(&at)
    }

    fn later(
        &mut self,
        delay: Duration,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
    ) {
        self.strip.timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, f);
        }));
    }

    fn on_strip_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.strip.card.is_some_and(|card| card.pinned) {
            return;
        }
        let mark = self.mark_at(event.position.y, cx);
        if mark == self.strip.hovered {
            return;
        }
        self.strip.hovered = mark;
        match mark {
            Some(mark) => self.later(OPEN_DELAY, cx, move |this, cx| {
                this.open_card(mark, false, cx);
            }),
            None => self.close_soon(cx),
        }
    }

    fn close_soon(&mut self, cx: &mut Context<Self>) {
        self.strip.hovered = None;
        if !self.strip.card.is_some_and(|card| card.pinned) {
            self.later(CLOSE_DELAY, cx, |this, cx| {
                this.close_card(cx);
            });
        }
    }

    fn on_strip_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The cursor and the keyboard stay in the text.
        window.prevent_default();
        cx.stop_propagation();
        match self.mark_at(event.position.y, cx) {
            Some(mark) if self.strip.card != Some(Card { mark, pinned: true }) => {
                self.open_card(mark, true, cx);
            }
            _ => {
                self.close_card(cx);
            }
        }
    }

    pub fn run_margin(
        &mut self,
        command: &MarginCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count = self.mark_count(cx);
        let at = self.strip.mark.min(count.saturating_sub(1));
        let to = match command {
            MarginCommand::Next => at + 1,
            MarginCommand::Previous => at.saturating_sub(1),
            MarginCommand::First => 0,
            MarginCommand::Last => count.saturating_sub(1),
            MarginCommand::Open => {
                if at < count {
                    self.open_card(at, true, cx);
                    let focus = self.card_focus.clone();
                    window.focus(&focus, cx);
                }
                return;
            }
            MarginCommand::Close => {
                let back = if self.strip.card.is_some() {
                    self.margin_focus.clone()
                } else {
                    self.focus_handle(cx)
                };
                self.close_card(cx);
                window.focus(&back, cx);
                return;
            }
        };
        self.close_card(cx);
        if to < count {
            self.strip.mark = to;
            if let Some(lines) = self.mark_lines(to, cx) {
                self.scroll
                    .scroll_to_item(lines.start, ScrollStrategy::Center);
            }
        }
        cx.notify();
    }

    /// Goes to the strip, on the mark nearest the cursor.
    pub fn focus_margin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.mark_count(cx);
        if count == 0 {
            let margin = self.margin.read(cx);
            let why = margin.notes().first().map_or_else(
                || "Nothing is marked beside this file.".to_string(),
                |note| (*note).to_string(),
            );
            cx.emit(EditorEvent::Announce(why));
            return;
        }
        let line = self.selection(cx).head.line;
        let near = (0..count).find(|&mark| {
            self.mark_lines(mark, cx)
                .is_some_and(|lines| lines.end > line || lines.start >= line)
        });
        self.strip.mark = near.unwrap_or(count - 1);
        let focus = self.margin_focus.clone();
        window.focus(&focus, cx);
        cx.notify();
    }

    /// Moves the cursor to the next or previous change.
    pub fn step_change(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let line = self.selection(cx).head.line;
        self.step_change_from(line, forward, window, cx);
    }

    fn step_change_from(
        &mut self,
        line: usize,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count = self.line_count(cx).max(1);
        let margin = self.margin.read(cx);
        let marks = margin.changes().map_or(&[][..], |drawn| &drawn.marks);
        let Some(at) = step_change(marks, line, forward, count) else {
            let why = margin
                .changes_note()
                .unwrap_or(if margin.follows_changes() {
                    "This file has no changes to step through."
                } else {
                    "Turn on Changes or the overview beside the code to step through changes."
                });
            let why = why.to_string();
            cx.emit(EditorEvent::Announce(why));
            return;
        };
        let said = format!(
            "{}. Change {} of {}.",
            describe_change(&marks[at]),
            at + 1,
            marks.len()
        );
        let to = Position::new(marks[at].lines.start.min(count - 1), 0);
        self.close_card(cx);
        self.select(to, to, window, cx);
        self.scroll.scroll_to_item(to.line, ScrollStrategy::Center);
        cx.emit(EditorEvent::Announce(said));
    }

    pub(super) fn render_strip(
        &self,
        palette: &Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let width = self.strip_width(cx);
        if width == Pixels::ZERO {
            return None;
        }
        let count = self.mark_count(cx);
        let mark = self.strip.mark.min(count.saturating_sub(1));
        let what = if self.side(cx).is_blame() {
            "Who last changed these lines"
        } else {
            "Changes beside the code"
        };
        let label = match self.describe_mark(mark, cx) {
            Some(text) => format!("{what}: {text}. {} of {count}.", mark + 1),
            None => format!("{what}: none."),
        };
        let focused = self.margin_focus.is_focused(window);
        // Where the keyboard is, drawn over the mark it is on.
        let ring = focused
            .then(|| self.mark_lines(mark, cx))
            .flatten()
            .map(|lines| {
                let top = LINE_HEIGHT * lines.start as f32
                    + self.scroll.0.borrow().base_handle.offset().y;
                let height = LINE_HEIGHT * lines.len().max(1) as f32;
                div()
                    .absolute()
                    .left_0()
                    .top(top)
                    .w_full()
                    .h(height)
                    .border_1()
                    .border_color(palette.accent)
                    .bg(palette.selection)
            });
        Some(
            div()
                .id("margin-strip")
                .debug_selector(|| "margin-strip".to_string())
                .key_context("ExplorerMargin")
                .track_focus(&self.margin_focus)
                .role(Role::Button)
                .aria_label(label)
                .aria_description("Up and Down move between marks, Enter says more.")
                .aria_expanded(self.strip.card.is_some())
                .on_action(cx.listener(Self::run_margin))
                .absolute()
                .left_0()
                .top_0()
                .h_full()
                .w(width)
                .overflow_hidden()
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, cx.listener(Self::on_strip_down))
                .on_mouse_move(cx.listener(Self::on_strip_move))
                .on_hover(cx.listener(|this, over: &bool, _, cx| {
                    if !over {
                        this.close_soon(cx);
                    }
                }))
                .children(ring),
        )
    }

    pub(super) fn render_card(
        &self,
        strip: Pixels,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let card = self.strip.card?;
        let lines = self.mark_lines(card.mark, cx)?;
        let title = self.describe_mark(card.mark, cx)?;
        let body = if self.side(cx).is_blame() {
            self.render_blame_card(card.mark, palette, cx)?
        } else {
            self.render_change_card(card.mark, palette, cx)?
        };
        // Measured from the pane, so that it moves with it.
        let place = {
            let state = self.scroll.0.borrow();
            let handle = &state.base_handle;
            let below = handle.offset().y + LINE_HEIGHT * (lines.start + 1) as f32;
            point(
                strip + px(6.),
                below.clamp(Pixels::ZERO, handle.bounds().size.height.max(Pixels::ZERO)),
            )
        };
        let focus = self.card_focus.clone();
        let card = deferred(
            anchored()
                .position_mode(AnchoredPositionMode::Local)
                .position(place)
                .snap_to_window()
                .child(
                    div()
                        .id("margin-card")
                        .debug_selector(|| "margin-card".to_string())
                        .role(Role::Dialog)
                        .aria_label(title)
                        // Its own keys: Enter has to reach the buttons.
                        .key_context("ExplorerCard")
                        .on_action(cx.listener(Self::run_margin))
                        .track_focus(&focus)
                        .occlude()
                        .min_w(px(224.))
                        .max_w(px(512.))
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .p(px(10.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(palette.border)
                        .bg(palette.surface)
                        .text_color(palette.text)
                        .font_family(UI_FONT)
                        .text_size(px(12.))
                        .cursor_default()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_mouse_down_out(cx.listener(|this, event: &MouseDownEvent, _, cx| {
                            // A press on the strip opens or closes a card itself.
                            if !this.is_over_strip(event.position, cx) {
                                this.close_card(cx);
                            }
                        }))
                        .on_hover(cx.listener(|this, over: &bool, _, cx| {
                            if *over {
                                this.strip.timer = None;
                            } else {
                                this.close_soon(cx);
                            }
                        }))
                        .child(body),
                ),
        );
        Some(div().absolute().top_0().left_0().child(card))
    }

    fn render_change_card(
        &self,
        mark: usize,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        let drawn = self.margin.read(cx).changes()?;
        let mark = drawn.marks.get(mark)?;
        let (before, more) = previous_lines(&drawn.source, mark);
        let heading = if mark.kind == ChangeKind::Deleted {
            "Deleted lines"
        } else {
            "Before"
        };
        let before: Vec<String> = before
            .into_iter()
            // Text with a line break in it must not reach the text system.
            .map(|line| line.replace(|c: char| c.is_control() && c != '\t', "\u{fffd}"))
            .collect();
        // From this mark, wherever the cursor is.
        let from = mark.lines.start;
        let card = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(describe_change(mark)),
            )
            .when(!before.is_empty(), |this| {
                this.child(div().text_color(palette.muted).child(heading))
                    .child(
                        div()
                            .id("margin-previous")
                            .role(Role::Group)
                            .aria_label(format!("{heading}: {}", before.join("\n")))
                            .max_h(px(192.))
                            .overflow_scroll()
                            .rounded(px(4.))
                            .px(px(8.))
                            .py(px(4.))
                            .bg(palette.removed)
                            .font_family(CODE_FONT)
                            .children(before.into_iter().map(|line| {
                                let line = line.replace('\t', "    ");
                                div().h(px(17.)).whitespace_nowrap().child(line)
                            })),
                    )
            })
            .when(more > 0, |this| {
                let more = plural(more, "more line", "more lines");
                this.child(
                    div()
                        .text_color(palette.muted)
                        .child(format!("And {more}.")),
                )
            });
        Some(
            card.child(
                div()
                    .flex()
                    .gap(px(6.))
                    .child(
                        button("margin-previous-change", "Previous change", palette).on_click(
                            cx.listener(move |this, _, window, cx| {
                                this.step_change_from(from, false, window, cx);
                            }),
                        ),
                    )
                    .child(
                        button("margin-next-change", "Next change", palette).on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.step_change_from(from, true, window, cx)
                            },
                        )),
                    ),
            ),
        )
    }

    fn render_blame_card(
        &self,
        mark: usize,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        let margin = self.margin.read(cx);
        let drawn = margin.blame()?;
        let run = drawn.marks.get(mark)?;
        let card = div().flex().flex_col().gap(px(6.));
        let bold = || div().font_weight(FontWeight::SEMIBOLD);
        let Some(line) = run.source.and_then(|at| drawn.source.get(at)) else {
            return Some(
                card.child(bold().child("Not committed yet")).child(
                    div()
                        .text_color(palette.muted)
                        .child("These lines differ from the last commit."),
                ),
            );
        };
        let (summary, colour) = match margin.summary(&line.commit) {
            None => (
                "Reading the commit message\u{2026}".to_string(),
                palette.muted,
            ),
            Some(Err(message)) => (
                format!("Couldn't read the commit message: {message}"),
                palette.warn,
            ),
            Some(Ok(summary)) if summary.is_empty() => ("(no message)".to_string(), palette.text),
            Some(Ok(summary)) => (summary.clone(), palette.text),
        };
        let when = format!(
            "{} \u{b7} {}",
            short_age(line.timestamp, margin.now()),
            date_time(line.timestamp)
        );
        let id: String = line.commit.chars().take(10).collect();
        Some(
            card.child(
                div()
                    .flex()
                    .justify_between()
                    .gap(px(16.))
                    .child(bold().child(line.author.clone()))
                    .child(div().flex_none().text_color(palette.muted).child(when)),
            )
            .child(
                div()
                    .id("margin-summary")
                    .role(Role::Status)
                    .aria_label(summary.clone())
                    .text_color(colour)
                    .child(summary),
            )
            .child(
                div()
                    .text_color(palette.muted)
                    .font_family(CODE_FONT)
                    .child(id),
            )
            .children(line.previous.clone().map(|(commit, path)| {
                div().flex().child(
                    button(
                        "margin-open-before",
                        "Show file before this change",
                        palette,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.close_card(cx);
                        cx.emit(EditorEvent::OpenRevision {
                            commit: commit.clone(),
                            path: path.clone(),
                        });
                    })),
                )
            })),
        )
    }

    // The overview

    fn scroll_rows(&self) -> (f32, f32) {
        let state = self.scroll.0.borrow();
        let handle = &state.base_handle;
        (
            -(handle.offset().y / LINE_HEIGHT),
            handle.bounds().size.height / LINE_HEIGHT,
        )
    }

    /// The first line in view.
    pub fn top_line(&self) -> usize {
        self.scroll_rows().0.max(0.) as usize
    }

    fn scroll_to_row(&mut self, row: f32, cx: &mut Context<Self>) {
        let (_, in_view) = self.scroll_rows();
        let most = (self.line_count(cx) as f32 - in_view).max(0.);
        let handle = self.scroll.0.borrow().base_handle.clone();
        let mut offset = handle.offset();
        offset.y = -(LINE_HEIGHT * row.clamp(0., most));
        handle.set_offset(offset);
        cx.notify();
    }

    fn follow_overview(&mut self, y: Pixels, area: Bounds<Pixels>, cx: &mut Context<Self>) {
        let ratio = (y - area.top()) / area.size.height.max(px(1.));
        let row = row_for_ratio(ratio, self.scroll_rows().1, self.line_count(cx));
        self.scroll_to_row(row, cx);
    }

    /// Mouse only, and said to be decoration: a keyboard scrolls the code,
    /// steps through the changes and opens each finding from its list.
    pub(super) fn render_overview(
        &self,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        if !self.settings.read(cx).overview {
            return None;
        }
        let rows = self.line_count(cx);
        let ticks = self.margin.read(cx).ticks().to_vec();
        let problems = self
            .guards
            .as_ref()
            .map(|guards| problem_ticks(&guards.read(cx).lines(cx), rows))
            .unwrap_or_default();
        let (palette, scroll) = (*palette, self.scroll.clone());
        let id = cx.entity_id();
        Some(
            div()
                .id("overview")
                .debug_selector(|| "overview".to_string())
                .relative()
                .flex_none()
                .w(OVERVIEW_WIDTH)
                .h_full()
                .cursor_pointer()
                .bg(palette.surface)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, event: &MouseDownEvent, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                        // It stands beside the list and is as tall.
                        let area = this.scroll.0.borrow().base_handle.bounds();
                        this.follow_overview(event.position.y, area, cx);
                    }),
                )
                .on_drag(OverviewDrag(id), |_, _, _, cx| cx.new(|_| Nothing))
                .on_drag_move::<OverviewDrag>(cx.listener(
                    move |this, event: &gpui::DragMoveEvent<OverviewDrag>, _, cx| {
                        if event.drag(cx).0 == id {
                            this.follow_overview(event.event.position.y, event.bounds, cx);
                        }
                    },
                ))
                .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                    let delta = event.delta.pixel_delta(LINE_HEIGHT).y;
                    let row = this.scroll_rows().0 - delta / LINE_HEIGHT;
                    this.scroll_to_row(row, cx);
                }))
                .child(
                    canvas(
                        |_, _, _| {},
                        move |area, (), window, _| {
                            let y = |part: f32| area.top() + area.size.height * part;
                            // Read while painting, when the list has settled.
                            let (top, in_view) = {
                                let state = scroll.0.borrow();
                                let handle = &state.base_handle;
                                (
                                    -(handle.offset().y / LINE_HEIGHT),
                                    handle.bounds().size.height / LINE_HEIGHT,
                                )
                            };
                            if let Some((top, height)) = viewport_band(top, in_view, rows) {
                                let band = Bounds::from_corners(
                                    point(area.left(), y(top)),
                                    point(area.right(), y(top + height)),
                                );
                                window.paint_quad(
                                    fill(band, palette.selection)
                                        .border_widths(px(1.))
                                        .border_color(palette.accent),
                                );
                            }
                            // Changes keep to the left, findings to the right.
                            for tick in &ticks {
                                let place = Bounds::from_corners(
                                    point(area.left() + px(1.), y(tick.top)),
                                    point(area.left() + px(7.), y(tick.top + tick.height)),
                                );
                                let colour = change_colour(tick.kind, &palette);
                                match tick.kind {
                                    ChangeKind::Added => window.paint_quad(fill(place, colour)),
                                    ChangeKind::Modified => {
                                        paint_broken(place, px(2.), px(1.), colour, window);
                                    }
                                    ChangeKind::Deleted => paint_wedge(
                                        point(place.right(), place.center().y),
                                        px(6.),
                                        (place.size.height / 2.).max(px(3.)),
                                        colour,
                                        window,
                                    ),
                                }
                            }
                            for tick in &problems {
                                let place = Bounds::new(
                                    point(area.right() - px(5.), y(tick.top)),
                                    size(px(4.), px(4.)),
                                );
                                let round = if tick.kind == Severity::Error {
                                    px(0.)
                                } else {
                                    px(2.)
                                };
                                let colour = severity_colour(tick.kind, &palette);
                                window.paint_quad(fill(place, colour).corner_radii(round));
                            }
                        },
                    )
                    .absolute()
                    .size_full(),
                ),
        )
    }

    // Language findings

    /// Selects a finding and goes to it, if the text still is what was checked.
    pub fn reveal_finding(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some((start, end)) = self.current_finding(at, cx, |_, f| (f.start, f.end)) else {
            return;
        };
        self.navigate(window, cx, |buffer| {
            let (start, end) = (
                buffer.utf16_to_position(start),
                buffer.utf16_to_position(end),
            );
            buffer.set_selection(start, end);
        });
        let focus = self.focus_handle(cx);
        window.focus(&focus, cx);
    }

    fn current_finding<R>(
        &self,
        at: usize,
        cx: &App,
        f: impl FnOnce(&str, &GuardFinding) -> R,
    ) -> Option<R> {
        let checked = self.guards.as_ref()?.read(cx).current(cx)?;
        Some(f(checked.text(), checked.findings.get(at)?))
    }

    /// Makes a finding's fix as one step that can be undone.
    pub fn fix_finding(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let found = self.current_finding(at, cx, |text, f| (text.to_string(), f.clone()));
        let Some((text, finding)) = found else {
            return;
        };
        let Some(start) = finding.fix.as_ref().map(|fix| fix.start) else {
            return;
        };
        // The colours of lines follow an edit from the cursor's line down.
        self.navigate(window, cx, |buffer| {
            let start = buffer.utf16_to_position(start);
            buffer.set_cursor(start);
        });
        self.change(window, cx, |buffer| {
            guards::apply_fix(buffer, &text, &finding);
        });
        let focus = self.focus_handle(cx);
        window.focus(&focus, cx);
    }

    pub(super) fn render_findings(
        &self,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let entity = self.guards.clone()?;
        let guards = entity.read(cx);
        if !guards.applies(cx) {
            return None;
        }
        let on = guards.is_on(cx);
        let checked = guards.checked();
        let is_current = guards.current(cx).is_some();
        let findings = checked.map_or(&[][..], |checked| &checked.findings);
        let (summary, colour) = match checked {
            _ if !on => ("Language checks are off".to_string(), palette.muted),
            None => ("Checking\u{2026}".to_string(), palette.muted),
            Some(checked) => {
                if let Some(failed) = &checked.failed {
                    let text = format!("Couldn't run the language checks: {failed}");
                    (text, palette.warn)
                } else if let Some(skipped) = &checked.skipped {
                    (skipped.clone(), palette.muted)
                } else if let Some(worst) = findings.iter().map(Severity::of).max() {
                    let mut text = guard_summary(findings);
                    if checked.truncated {
                        text.push_str(" (only the first are listed)");
                    }
                    (text, severity_colour(worst, palette))
                } else {
                    ("No layout problems found".to_string(), palette.muted)
                }
            }
        };
        let any = !findings.is_empty();
        let open = self.findings_open && any;
        let rows: Vec<_> = if open {
            findings
                .to_vec()
                .iter()
                .enumerate()
                .map(|(at, finding)| Self::render_finding(at, finding, is_current, palette, cx))
                .collect()
        } else {
            Vec::new()
        };
        let toggle = if on {
            "Turn checks off"
        } else {
            "Turn checks on"
        };
        Some(
            div()
                .id("language-guards")
                .debug_selector(|| "language-guards".to_string())
                .role(Role::Group)
                .aria_label("Language checks")
                .flex_none()
                .font_family(UI_FONT)
                .text_size(px(12.))
                .border_t_1()
                .border_color(palette.border)
                .child(
                    banner("guards-bar", palette.muted, palette)
                        .child(
                            div()
                                .id("guards-summary")
                                .role(Role::Status)
                                .aria_label(summary.clone())
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(colour)
                                .child(summary),
                        )
                        .when(any, |this| {
                            let label = if open { "Hide" } else { "Show" };
                            this.child(
                                button("guards-list-toggle", label, palette)
                                    .aria_expanded(open)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.findings_open = !this.findings_open;
                                        cx.notify();
                                    })),
                            )
                        })
                        .child(button("guards-switch", toggle, palette).on_click(
                            move |_, _, cx| {
                                entity.update(cx, |guards, cx| guards.set_on(!on, cx));
                            },
                        )),
                )
                .when(open, |this| {
                    this.child(
                        div()
                            .id("guards-list")
                            .debug_selector(|| "guards-list".to_string())
                            .role(Role::List)
                            .aria_label("Findings")
                            .max_h(px(160.))
                            .overflow_y_scroll()
                            .bg(palette.surface)
                            .px(px(10.))
                            .pb(px(6.))
                            .children(rows),
                    )
                }),
        )
    }

    fn render_finding(
        at: usize,
        finding: &GuardFinding,
        is_current: bool,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let severity = Severity::of(finding);
        let label = severity.label();
        let (hover, accent) = (palette.hover, palette.accent);
        let said = format!("{label}, line {}: {}", finding.line, finding.message);
        div()
            .id(("finding", at))
            .role(Role::ListItem)
            .aria_label(said.clone())
            .flex()
            .items_start()
            .gap(px(8.))
            .py(px(3.))
            .child(
                div()
                    .id("finding-jump")
                    .debug_selector(move || format!("finding-{at}"))
                    .role(Role::Button)
                    .aria_label(said)
                    .focusable()
                    .tab_stop(true)
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(8.))
                    .rounded(px(3.))
                    .border_1()
                    .border_color(gpui::transparent_black())
                    .focus(move |style| style.border_color(accent))
                    // Its line is about older text until the next check.
                    .when(!is_current, |this| this.opacity(0.6))
                    .when(is_current, |this| {
                        this.cursor_pointer()
                            .hover(move |style| style.bg(hover))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.reveal_finding(at, window, cx);
                            }))
                    })
                    .child(
                        div()
                            .flex_none()
                            .w(px(62.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(severity_colour(severity, palette))
                            .child(format!("{} {label}", severity_glyph(severity))),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_color(palette.muted)
                            .child(format!("Line {}", finding.line)),
                    )
                    .child(div().flex_1().min_w_0().child(finding.message.clone())),
            )
            .children(finding.fix.as_ref().map(|fix| {
                button("finding-fix", fix.label.clone(), palette)
                    .debug_selector(move || format!("finding-fix-{at}"))
                    .when(!is_current, |this| this.opacity(0.6))
                    .when(is_current, |this| {
                        this.on_click(cx.listener(move |this, _, window, cx| {
                            this.fix_finding(at, window, cx);
                        }))
                    })
            }))
    }

    /// Puts `line` at the top, for a version opened at the place of another.
    pub fn show_from(&mut self, line: usize, cx: &mut Context<Self>) {
        self.scroll.scroll_to_item_strict(line, ScrollStrategy::Top);
        cx.notify();
    }

    /// The width taken left of the text by marks and numbers.
    pub(super) fn marks_width(&self, cx: &App) -> Pixels {
        let findings = self
            .guards
            .as_ref()
            .is_some_and(|guards| guards.read(cx).applies(cx));
        self.strip_width(cx) + if findings { px(12.) } else { Pixels::ZERO }
    }
}
