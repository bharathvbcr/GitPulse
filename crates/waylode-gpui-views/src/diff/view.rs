// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Native, read-only diff viewer: the core of `DiffViewer.svelte`.
//!
//! Only the rows on screen are built, and only they are word-diffed. Unified
//! and split draw the same parsed lines, so switching keeps the reader's
//! place. Staging, selection, search, syntax colours, context expansion and
//! image diffs are not ported.

use std::ops::Range;
use std::sync::Arc;

use gpui::{
    actions, canvas, div, outline, point, prelude::*, px, relative, rgb, size, uniform_list, App,
    BorderStyle, Bounds, Context, Div, FocusHandle, Focusable, HighlightStyle, KeyBinding,
    ListHorizontalSizingBehavior, MouseButton, MouseDownEvent, Pixels, Role, ScrollStrategy,
    SharedString, Stateful, StyledText, UniformListScrollHandle, Window,
};

use super::minimap::{build_ticks, row_at, viewport_band, Tick, MAX_TICKS};
use super::outline::DiffOutline;
use super::parse::{opens_file, ParsedDiff};
use super::presentation::{EmptyCopy, Palette, Presentation, PresentationError};
use super::row_model::{
    line_tones, next_change_row, split_tones, SplitModel, SplitRow, Step, Tone,
};
use super::word_diff::{Segment, SegmentKind, WordDiffs};

/// Rows kept from one diff, as in `DiffViewer.svelte`.
pub const MAX_RENDER_LINES: usize = 300_000;
/// Longest run of one line handed to text shaping. A minified bundle is one
/// line of megabytes, and shaping it would stall the frame.
pub const MAX_SHAPED_BYTES: usize = 4_096;
const TAB_STOP: usize = 4;
const ROW_HEIGHT: Pixels = px(20.0);
const KEY_CONTEXT: &str = "WaylodeDiff";

actions!(
    waylode_diff,
    [
        NextChange,
        PreviousChange,
        NextFile,
        PreviousFile,
        ToggleLayout,
        LineDown,
        LineUp,
        PageDown,
        PageUp,
        GoToStart,
        GoToEnd,
    ]
);

/// Registers the default keys for [`DiffView`].
pub fn bind_keys(cx: &mut App) {
    let context = Some(KEY_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("n", NextChange, context),
        KeyBinding::new("p", PreviousChange, context),
        KeyBinding::new("]", NextFile, context),
        KeyBinding::new("[", PreviousFile, context),
        KeyBinding::new("s", ToggleLayout, context),
        KeyBinding::new("down", LineDown, context),
        KeyBinding::new("up", LineUp, context),
        KeyBinding::new("pagedown", PageDown, context),
        KeyBinding::new("pageup", PageUp, context),
        KeyBinding::new("home", GoToStart, context),
        KeyBinding::new("end", GoToEnd, context),
    ]);
}

/// One diff to show, and what the host knows about it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiffInput {
    pub text: Arc<str>,
    /// Header text when the diff does not name one file itself.
    pub fallback_title: String,
    /// The commit is a merge, which changes what an empty diff means.
    pub is_merge: bool,
    /// The host already cut the text short.
    pub truncated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    Unified,
    Split,
}

/// Rows of one layout, with what is derived from them.
struct RowSet {
    tones: Vec<Tone>,
    ticks: Vec<Tick>,
    /// The widest row, which sets the horizontal scroll range.
    widest: usize,
}

impl RowSet {
    fn new(tones: Vec<Tone>, width: impl Fn(usize) -> usize) -> Self {
        Self {
            ticks: build_ticks(&tones, MAX_TICKS),
            widest: (0..tones.len())
                .max_by_key(|row| width(*row))
                .unwrap_or_default(),
            tones,
        }
    }
}

/// The compiled wording plus everything in it that never changes.
#[derive(Clone)]
pub struct DiffStyle {
    script: Presentation,
    palette: Palette,
    empty: EmptyCopy,
    empty_merge: EmptyCopy,
}

impl DiffStyle {
    /// Compiles the presentation script. Do this once and clone the result.
    pub fn load() -> Result<Self, PresentationError> {
        let script = Presentation::load()?;
        Ok(Self {
            palette: script.palette()?,
            empty: script.empty_copy(false)?,
            empty_merge: script.empty_copy(true)?,
            script,
        })
    }
}

/// Wording for the diff on screen.
#[derive(Default)]
struct Wording {
    title: SharedString,
    churn: SharedString,
    /// Set when the diff is not all here.
    notice: Option<SharedString>,
    /// Status letter of each outline section.
    statuses: Vec<SharedString>,
}

/// Native diff viewer.
pub struct DiffView {
    style: DiffStyle,
    input: DiffInput,
    diff: ParsedDiff,
    /// The diff ran past [`MAX_RENDER_LINES`].
    cut_by_viewer: bool,
    outline: DiffOutline,
    split: SplitModel,
    unified_rows: RowSet,
    split_rows: RowSet,
    words: WordDiffs,
    wording: Wording,
    error: Option<SharedString>,
    gutter: Pixels,
    layout: Layout,
    /// The row last stepped to, in the current layout.
    cursor: Option<usize>,
    scroll: UniformListScrollHandle,
    focus_handle: FocusHandle,
}

impl DiffView {
    pub fn new(style: DiffStyle, cx: &mut Context<Self>) -> Self {
        Self {
            style,
            input: DiffInput::default(),
            diff: ParsedDiff::default(),
            cut_by_viewer: false,
            outline: DiffOutline::default(),
            split: SplitModel::default(),
            unified_rows: RowSet::new(Vec::new(), |_| 0),
            split_rows: RowSet::new(Vec::new(), |_| 0),
            words: WordDiffs::default(),
            wording: Wording::default(),
            error: None,
            gutter: px(0.0),
            layout: Layout::Unified,
            cursor: None,
            scroll: UniformListScrollHandle::new(),
            focus_handle: cx.focus_handle(),
        }
    }

    /// Shows `input`. Handing over an unchanged diff keeps the scroll
    /// position, so a host may call this on every background refresh.
    pub fn set_diff(&mut self, input: DiffInput, cx: &mut Context<Self>) {
        if input == self.input {
            return;
        }
        let same_text = input.text == self.input.text;
        self.input = input;
        if !same_text {
            self.diff = ParsedDiff::parse(self.input.text.clone());
            self.cut_by_viewer = self.diff.truncate(MAX_RENDER_LINES);
            self.rebuild_rows();
        }
        self.reword();
        cx.notify();
    }

    fn rebuild_rows(&mut self) {
        let diff = &self.diff;
        self.outline = DiffOutline::build(diff);
        self.split = SplitModel::build(diff);
        self.split_rows = RowSet::new(split_tones(diff, &self.split), |_| 0);
        self.words = WordDiffs::default();
        let largest = diff
            .lines
            .iter()
            .filter_map(|l| l.old_no.max(l.new_no))
            .max()
            .unwrap_or_default();
        let digits = largest.to_string().len();
        self.gutter = px(12.0 + 8.0 * digits as f32);
        // Only code rows have the two gutters and the marker before the text.
        let prefix = 2 * (digits + 2) + 2;
        let tones = line_tones(diff);
        self.unified_rows = RowSet::new(tones.clone(), |line| {
            if is_code(tones[line]) {
                prefix + columns(diff.body(line))
            } else {
                match file_heading(diff, &self.outline, line) {
                    Some((_, path)) => 2 + columns(&path),
                    None => columns(diff.content(line)),
                }
            }
        });
        self.cursor = None;
        self.scroll = UniformListScrollHandle::new();
    }

    /// Asks the script for this diff's wording. If it fails, the diff still
    /// shows, under the host's own title and with the reason above it.
    fn reword(&mut self) {
        let cut_by_viewer = self.cut_by_viewer;
        let words = |script: &Presentation| -> Result<Wording, PresentationError> {
            let title = script.title(&self.outline, &self.input.fallback_title)?;
            let churn = script.churn(self.outline.additions, self.outline.deletions)?;
            let notice = (cut_by_viewer || self.input.truncated)
                .then(|| script.cut_notice(cut_by_viewer, MAX_RENDER_LINES))
                .transpose()?;
            let statuses = self
                .outline
                .files
                .iter()
                .map(|f| script.section_status(f).map(SharedString::from))
                .collect::<Result<_, _>>()?;
            Ok(Wording {
                title: title.into(),
                churn: churn.into(),
                notice: notice.map(Into::into),
                statuses,
            })
        };
        match words(&self.style.script) {
            Ok(wording) => {
                self.wording = wording;
                self.error = None;
            }
            Err(error) => {
                self.wording = Wording {
                    title: self.input.fallback_title.clone().into(),
                    ..Wording::default()
                };
                self.error = Some(error.to_string().into());
            }
        }
    }

    pub fn layout(&self) -> Layout {
        self.layout
    }

    pub fn title(&self) -> &str {
        &self.wording.title
    }

    /// Why the diff is not all here, when it is not.
    pub fn notice(&self) -> Option<&str> {
        self.wording.notice.as_deref()
    }

    /// Rows in the current layout.
    pub fn row_count(&self) -> usize {
        self.rows().tones.len()
    }

    /// The row last stepped to.
    pub fn cursor(&self) -> Option<usize> {
        self.cursor
    }

    /// The first row on screen.
    pub fn top_row(&self) -> usize {
        self.viewport().0
    }

    fn rows(&self) -> &RowSet {
        match self.layout {
            Layout::Unified => &self.unified_rows,
            Layout::Split => &self.split_rows,
        }
    }

    /// Where the list is scrolled to and how tall it is, in rows.
    fn viewport_rows(&self) -> (f32, f32) {
        let handle = &self.scroll.0.borrow().base_handle;
        (
            (-handle.offset().y / ROW_HEIGHT).max(0.0),
            handle.bounds().size.height / ROW_HEIGHT,
        )
    }

    /// First row on screen and how many fit whole, from the last frame.
    fn viewport(&self) -> (usize, usize) {
        let (top, height) = self.viewport_rows();
        (top.round() as usize, (height as usize).max(1))
    }

    /// The cursor while any of it is on screen, or on its way there. Once the
    /// reader has scrolled off it, stepping starts from what they look at.
    fn live_cursor(&self) -> Option<usize> {
        let pending = self.scroll.0.borrow().deferred_scroll_to_item.is_some();
        let (top, height) = self.viewport_rows();
        let visible = top.floor() as usize..(top + height).ceil() as usize;
        self.cursor.filter(|row| pending || visible.contains(row))
    }

    fn go_to(&mut self, row: usize, cx: &mut Context<Self>) {
        self.cursor = Some(row);
        self.scroll
            .scroll_to_item_strict(row, ScrollStrategy::Center);
        cx.notify();
    }

    fn step_change(&mut self, step: Step, cx: &mut Context<Self>) {
        let from = match (self.live_cursor(), step) {
            (Some(cursor), _) => Some(cursor),
            // The top row itself is a candidate when stepping forward.
            (None, Step::Forward) => self.viewport().0.checked_sub(1),
            (None, Step::Back) => Some(self.viewport().0),
        };
        if let Some(row) = next_change_row(&self.rows().tones, from, step) {
            self.go_to(row, cx);
        }
    }

    fn step_file(&mut self, step: Step, cx: &mut Context<Self>) {
        let here = self.live_cursor().unwrap_or(self.viewport().0);
        let mut starts = self.outline.files.iter().map(|f| self.row_of(f.index));
        let row = match step {
            Step::Forward => starts.find(|row| *row > here),
            Step::Back => starts.rfind(|row| *row < here),
        };
        if let Some(row) = row {
            self.go_to(row, cx);
        }
    }

    /// The current layout's row for a source line.
    fn row_of(&self, line: usize) -> usize {
        match self.layout {
            Layout::Unified => line,
            Layout::Split => self.split.line_to_row.get(line).copied().unwrap_or(0),
        }
    }

    /// The source line a row of the current layout stands on.
    fn line_of(&self, row: usize) -> usize {
        match self.layout {
            Layout::Unified => row,
            Layout::Split => self.split.line_for_row(row),
        }
    }

    /// Switches layout, keeping the same code in view.
    pub fn set_layout(&mut self, layout: Layout, cx: &mut Context<Self>) {
        if layout == self.layout {
            return;
        }
        let cursor = self.live_cursor().map(|row| self.line_of(row));
        let top = self.line_of(self.viewport().0);
        self.layout = layout;
        self.cursor = None;
        match cursor {
            Some(line) => self.go_to(self.row_of(line), cx),
            None => self
                .scroll
                .scroll_to_item_strict(self.row_of(top), ScrollStrategy::Top),
        }
        cx.notify();
    }

    fn toggle_layout(&mut self, cx: &mut Context<Self>) {
        let next = match self.layout {
            Layout::Unified => Layout::Split,
            Layout::Split => Layout::Unified,
        };
        self.set_layout(next, cx);
    }

    fn scroll_by(&mut self, rows: isize, cx: &mut Context<Self>) {
        let last = self.row_count().saturating_sub(1);
        let top = self.viewport().0.saturating_add_signed(rows).min(last);
        self.scroll.scroll_to_item_strict(top, ScrollStrategy::Top);
        cx.notify();
    }

    fn page(&self) -> isize {
        self.viewport().1.saturating_sub(1).max(1) as isize
    }

    fn on_minimap_down(&mut self, event: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        // The strip sits beside the list and is exactly as tall.
        let bounds = self.scroll.0.borrow().base_handle.bounds();
        let offset = f64::from(event.position.y - bounds.origin.y);
        let height = f64::from(bounds.size.height);
        if let Some(row) = row_at(offset, height, self.row_count()) {
            self.go_to(row, cx);
        }
    }

    fn render_rows(&mut self, range: Range<usize>) -> Vec<Stateful<Div>> {
        (range.start..range.end.min(self.row_count()))
            .map(|row| self.render_row(row))
            .collect()
    }

    fn render_row(&mut self, row: usize) -> Stateful<Div> {
        let tone = self.rows().tones[row];
        let base = div()
            .id(row)
            .role(Role::ListItem)
            .aria_label(self.row_label(row, tone))
            .debug_selector(|| format!("diff-row-{row}"))
            .w_full()
            .h(ROW_HEIGHT)
            .flex()
            .items_center()
            .whitespace_nowrap()
            .border_l_2()
            .border_color(rgb(if self.cursor == Some(row) {
                0x6ea8fe
            } else {
                self.style.palette.get(tone).background
            }));
        let code = match self.layout {
            Layout::Unified => SplitRow::Span(row),
            Layout::Split => self.split.rows[row],
        };
        match code {
            SplitRow::Span(line) if is_code(tone) => {
                let numbers = [self.diff.lines[line].old_no, self.diff.lines[line].new_no];
                base.child(
                    self.cell(Some(line), &numbers)
                        .flex_1()
                        .debug_selector(|| format!("diff-row-{row}-left")),
                )
            }
            SplitRow::Span(line) => {
                let style = self.style.palette.get(tone);
                let base = base
                    .px_2()
                    .gap_2()
                    .bg(rgb(style.background))
                    .text_color(rgb(style.text));
                match self.file_heading(line) {
                    Some((status, path)) => base.child(status).child(path),
                    None => base.child(display_text(self.diff.content(line), None).0),
                }
            }
            SplitRow::Code { left, right } => {
                let old = left.and_then(|l| self.diff.lines[l].old_no);
                let new = right.and_then(|r| self.diff.lines[r].new_no);
                let left = self.cell(left, &[old]);
                let right = self.cell(right, &[new]);
                base.child(
                    left.w(relative(0.5))
                        .debug_selector(|| format!("diff-row-{row}-left")),
                )
                .child(
                    right
                        .w(relative(0.5))
                        .debug_selector(|| format!("diff-row-{row}-right")),
                )
            }
        }
    }

    /// Status and path for the row that opens a file, when its path is known.
    fn file_heading(&self, line: usize) -> Option<(SharedString, SharedString)> {
        let (section, path) = file_heading(&self.diff, &self.outline, line)?;
        let status = self.wording.statuses.get(section).cloned();
        Some((status.unwrap_or_default(), path.into()))
    }

    /// One line's gutter numbers, marker and text; blank without a line.
    fn cell(&mut self, line: Option<usize>, numbers: &[Option<u64>]) -> Div {
        let base = div().h_full().flex().items_center().overflow_hidden();
        let Some(line) = line else {
            return base.bg(rgb(0x12141a));
        };
        self.words.annotate_around(&self.diff, line);
        let tone = self.unified_rows.tones[line];
        let style = self.style.palette.get(tone);
        let word = HighlightStyle {
            background_color: Some(rgb(style.word).into()),
            ..HighlightStyle::default()
        };
        let (text, changed) = display_text(self.diff.body(line), self.words.get(line));
        let gutter = self.gutter;
        base.bg(rgb(style.background))
            .text_color(rgb(style.text))
            .children(numbers.iter().map(|number| {
                div()
                    .w(gutter)
                    .flex_shrink_0()
                    .px_1()
                    .text_right()
                    .text_color(rgb(0x6b7183))
                    .children(number.map(|n| n.to_string()))
            }))
            .child(
                div()
                    .w(px(16.0))
                    .flex_shrink_0()
                    .text_center()
                    .child(style.marker.clone()),
            )
            .child(
                StyledText::new(text)
                    .with_highlights(changed.into_iter().map(|range| (range, word))),
            )
    }

    /// What a screen reader says for a row.
    fn row_label(&self, row: usize, tone: Tone) -> String {
        let heading = self.file_heading(self.line_of(row));
        // The `---`, `+++` and no-newline rows share the file tone, but only
        // the heading is a file.
        let label = match tone {
            Tone::File if heading.is_none() => "",
            _ => &self.style.palette.get(tone).label,
        };
        let line = |i: usize| display_text(self.diff.body(i), None).0;
        let text = match (self.layout, self.split.rows.get(row)) {
            (
                Layout::Split,
                Some(SplitRow::Code {
                    left: Some(l),
                    right: Some(r),
                }),
            ) if l != r => format!("{} → {}", line(*l), line(*r)),
            _ => match heading {
                Some((status, path)) => format!("{status} {path}"),
                None => line(self.line_of(row)),
            },
        };
        if label.is_empty() {
            text
        } else {
            format!("{label}: {text}")
        }
    }

    fn render_minimap(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let percent = |value: f64| relative(value as f32 / 100.0);
        // Read while painting: a scroll asked for this frame is only applied
        // when the list is laid out, after this function returns.
        let scroll = self.scroll.clone();
        let content = self.row_count() as f64 * f64::from(ROW_HEIGHT);
        let band = canvas(
            |_, _, _| (),
            move |strip, (), window, _| {
                if let Some((top, height)) = band_of(&scroll, content) {
                    let share = |value: f64| strip.size.height * (value as f32 / 100.0);
                    let band = Bounds::new(
                        point(strip.origin.x, strip.origin.y + share(top)),
                        size(strip.size.width, share(height)),
                    );
                    window.paint_quad(outline(band, rgb(0x9aa0b2), BorderStyle::Solid));
                }
            },
        );
        div()
            .id("diff-minimap")
            .debug_selector(|| "diff-minimap".into())
            .relative()
            .w(px(12.0))
            .h_full()
            .flex_shrink_0()
            .bg(rgb(0x12141a))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_minimap_down))
            .children(self.rows().ticks.iter().map(|tick| {
                div()
                    .absolute()
                    .left_0()
                    .w_full()
                    .top(percent(tick.top_pct))
                    .h(percent(tick.height_pct))
                    .bg(rgb(self.style.palette.get(tick.tone).mark))
            }))
            .child(band.absolute().size_full())
    }

    fn render_header(&self) -> impl IntoElement {
        div()
            .id("diff-title")
            .role(Role::Heading)
            .aria_level(2)
            .aria_label(self.wording.title.clone())
            .flex()
            .gap_2()
            .p_2()
            .bg(rgb(0x1f222b))
            .child(self.wording.title.clone())
            .child(
                div()
                    .text_color(rgb(0x9aa0b2))
                    .child(self.wording.churn.clone()),
            )
    }

    fn render_empty(&self) -> impl IntoElement {
        let copy = if self.input.is_merge {
            &self.style.empty_merge
        } else {
            &self.style.empty
        };
        div()
            .id("diff-empty")
            .role(Role::Status)
            .aria_label(format!("{}. {}", copy.title, copy.hint))
            .flex()
            .flex_col()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_1()
            .p_4()
            .child(copy.title.clone())
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(0x9aa0b2))
                    .child(copy.hint.clone()),
            )
    }

    fn render_body(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let list = uniform_list(
            "diff-rows",
            self.row_count(),
            cx.processor(|this, range, _, _| this.render_rows(range)),
        )
        .track_scroll(&self.scroll)
        .flex_1()
        .h_full();
        let list = match self.layout {
            Layout::Unified => list
                .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
                .with_width_from_item(Some(self.rows().widest)),
            // Each side clips: the two halves cannot scroll apart.
            Layout::Split => list,
        };
        div()
            .flex()
            .flex_1()
            .min_h_0()
            // Here, not on the list: gpui measures the widest row in the
            // font inherited from outside it.
            .font_family(MONOSPACE)
            .text_size(px(12.0))
            .child(list)
            .child(self.render_minimap(cx))
    }
}

/// The platform's stock monospace face.
const MONOSPACE: &str = if cfg!(target_os = "macos") {
    "Menlo"
} else if cfg!(windows) {
    "Consolas"
} else {
    "DejaVu Sans Mono"
};

/// The minimap band for where the list is scrolled to now.
fn band_of(scroll: &UniformListScrollHandle, content: f64) -> Option<(f64, f64)> {
    let handle = &scroll.0.borrow().base_handle;
    let top = f64::from(-handle.offset().y);
    viewport_band(top, f64::from(handle.bounds().size.height), content)
}

fn is_code(tone: Tone) -> bool {
    matches!(tone, Tone::Add | Tone::Del | Tone::Context)
}

/// The section a `diff --git` row opens and the path shown for it.
fn file_heading(diff: &ParsedDiff, outline: &DiffOutline, line: usize) -> Option<(usize, String)> {
    if !opens_file(diff.lines[line].kind, diff.content(line)) {
        return None;
    }
    let at = outline.section_at(line)?;
    let section = &outline.files[at];
    if section.path.is_empty() {
        return None;
    }
    let path = match &section.old_path {
        Some(old) => format!("{old} → {}", section.path),
        None => section.path.clone(),
    };
    Some((at, path))
}

/// About how many monospace columns `text` is drawn in, for finding the
/// widest row without shaping every one.
fn columns(text: &str) -> usize {
    if text.is_ascii() && !text.contains('\t') {
        return text.len().min(MAX_SHAPED_BYTES);
    }
    text.chars().take(MAX_SHAPED_BYTES).fold(0, |at, ch| {
        at + match ch {
            '\t' => TAB_STOP - at % TAB_STOP,
            // From Hangul Jamo on, scripts and emoji drawn two columns wide.
            '\u{1100}'.. => 2,
            _ => 1,
        }
    })
}

/// A line as drawn, with the byte ranges of its changed words.
///
/// Tabs become spaces up to the next stop, the `\r` of a CRLF file goes, and
/// a line past [`MAX_SHAPED_BYTES`] ends in `…`.
fn display_text(body: &str, segments: Option<&[Segment]>) -> (String, Vec<Range<usize>>) {
    let body = body.strip_suffix('\r').unwrap_or(body);
    let mut out = String::with_capacity(body.len().min(MAX_SHAPED_BYTES));
    let mut changed: Vec<Range<usize>> = Vec::new();
    let mut column = 0;
    let mut segments = segments.unwrap_or_default().iter().peekable();
    for (at, ch) in body.char_indices() {
        if out.len() >= MAX_SHAPED_BYTES {
            out.push('…');
            break;
        }
        let start = out.len();
        let width = if ch == '\t' {
            TAB_STOP - column % TAB_STOP
        } else {
            1
        };
        column += width;
        if ch == '\t' {
            out.extend(std::iter::repeat_n(' ', width));
        } else {
            out.push(ch);
        }
        while segments.next_if(|s| s.range.end <= at).is_some() {}
        if segments
            .peek()
            .is_some_and(|s| s.kind == SegmentKind::Changed)
        {
            match changed.last_mut() {
                Some(last) if last.end == start => last.end = out.len(),
                _ => changed.push(start..out.len()),
            }
        }
    }
    (out, changed)
}

impl Focusable for DiffView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for DiffView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = div()
            .id("diff-view")
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .role(Role::Region)
            .aria_label("Diff")
            .on_action(cx.listener(|this, _: &NextChange, _, cx| {
                this.step_change(Step::Forward, cx);
            }))
            .on_action(cx.listener(|this, _: &PreviousChange, _, cx| {
                this.step_change(Step::Back, cx);
            }))
            .on_action(cx.listener(|this, _: &NextFile, _, cx| this.step_file(Step::Forward, cx)))
            .on_action(cx.listener(|this, _: &PreviousFile, _, cx| this.step_file(Step::Back, cx)))
            .on_action(cx.listener(|this, _: &ToggleLayout, _, cx| this.toggle_layout(cx)))
            .on_action(cx.listener(|this, _: &LineDown, _, cx| this.scroll_by(1, cx)))
            .on_action(cx.listener(|this, _: &LineUp, _, cx| this.scroll_by(-1, cx)))
            .on_action(cx.listener(|this, _: &PageDown, _, cx| this.scroll_by(this.page(), cx)))
            .on_action(cx.listener(|this, _: &PageUp, _, cx| this.scroll_by(-this.page(), cx)))
            .on_action(cx.listener(|this, _: &GoToStart, _, cx| this.scroll_by(isize::MIN, cx)))
            .on_action(cx.listener(|this, _: &GoToEnd, _, cx| this.scroll_by(isize::MAX, cx)))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0x171921))
            .text_color(rgb(0xe6e9f2));
        let warnings = [self.error.clone(), self.wording.notice.clone()];
        let root = root.children(
            warnings
                .into_iter()
                .flatten()
                .enumerate()
                .map(|(i, message)| {
                    div()
                        .id(("diff-warning", i))
                        .role(Role::Alert)
                        .aria_label(message.clone())
                        .p_2()
                        .text_sm()
                        .text_color(rgb(0xe3b341))
                        .child(message)
                }),
        );
        if self.diff.lines.is_empty() {
            root.child(self.render_empty())
        } else {
            root.child(self.render_header()).child(self.render_body(cx))
        }
    }
}

#[cfg(test)]
mod tests;
