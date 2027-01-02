// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The rows of a diff, the map beside them, and moving through both.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use gpui::{
    canvas, div, font, list, outline, point, prelude::*, px, relative, size, uniform_list,
    AnyElement, App, BorderStyle, Bounds, Context, Div, FontWeight, ListHorizontalSizingBehavior,
    ListOffset, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Role, ScrollStrategy, Window,
};
use waylode_gpui_views::diff::minimap::{row_at, viewport_band};
use waylode_gpui_views::diff::parse::LineKind;
use waylode_gpui_views::diff::row_model::{next_change_row, Step, Tone as RowTone};
use waylode_gpui_views::diff::word_diff::SegmentKind;
use waylode_gpui_views::kit::format::grouped;
use waylode_gpui_views::kit::theme::{CODE_FONT, TEXT_BODY, TEXT_META, TEXT_MICRO};
use waylode_gpui_views::kit::widgets::{
    button, checkbox, chip, disabled_button, empty, failure, icon_button, loading, tip, Tone,
};
use waylode_gpui_views::kit::{Icon, Theme};

use super::parts::{code_text, Marks};
use super::patch::churn;
use super::reading::shown_text;
use super::{ChangesView, ROWS};
use crate::model::context::CONTEXT_EXPAND_STEP;
use crate::model::document::{empty_copy, is_code, Document};
use crate::model::history_rail::{RailState, RailTab};
use crate::model::selection::Selection;
use crate::model::symbols::identifier_at;

const MAP_WIDTH: f32 = 12.;
const COMMENT_WIDTH: f32 = 18.;
const BOX_WIDTH: f32 = 18.;
const SIGN_WIDTH: f32 = 14.;

/// What every row of one frame is drawn with.
struct Frame {
    theme: Theme,
    /// Width of one column of code.
    column: f32,
    /// How far the rows are scrolled sideways, for what stays in place.
    shifted: Pixels,
    viewed: std::collections::HashSet<String>,
    can_stage: bool,
    /// Comments by path and side: first and last line of each.
    comments: HashMap<String, Vec<(crate::model::review_comments::Side, u32, u32)>>,
    focused: bool,
    /// The hunk that the keys act on.
    hunk: Option<usize>,
}

impl ChangesView {
    fn row_count(&self) -> usize {
        self.document()
            .map_or(0, |doc| doc.rows(self.split).tones.len())
    }

    /// The first row on screen, and how many fit.
    fn viewport(&self) -> (usize, usize) {
        if self.wrap {
            let bounds = self.wrapped.viewport_bounds();
            let rows = f32::from(bounds.size.height) / self.row_height;
            return (self.wrapped.logical_scroll_top().item_ix, rows as usize);
        }
        let state = self.scroll.0.borrow();
        let top = f32::from(-state.base_handle.offset().y) / self.row_height;
        let rows = f32::from(state.base_handle.bounds().size.height) / self.row_height;
        (top.round().max(0.) as usize, rows as usize)
    }

    pub(super) fn top_row(&self) -> usize {
        self.viewport().0
    }

    pub(super) fn restore_top(&mut self, row: usize) {
        if self.wrap {
            self.wrapped.scroll_to(ListOffset {
                item_ix: row,
                offset_in_item: px(0.),
            });
        } else {
            self.scroll.scroll_to_item_strict(row, ScrollStrategy::Top);
        }
    }

    fn live_cursor(&self) -> Option<usize> {
        let pending = !self.wrap && self.scroll.0.borrow().deferred_scroll_to_item.is_some();
        let (top, rows) = self.viewport();
        self.cursor
            .filter(|row| pending || (top..=top + rows).contains(row))
    }

    /// The line the keys act on: that of the cursor, else the first on screen.
    pub(super) fn current_line(&self) -> usize {
        let row = self.live_cursor().unwrap_or_else(|| self.top_row());
        self.document()
            .map_or(0, |doc| doc.line_of(row, self.split))
    }

    /// The header line of the hunk the keys act on.
    pub(super) fn current_hunk(&self) -> Option<usize> {
        let doc = self.document()?;
        let line = self.current_line();
        let hunk = doc.hunk_at(line);
        // Above the first hunk, the one that is next on screen.
        let hunk = hunk.or_else(|| doc.section_at(line)?.hunks.first());
        hunk.map(|hunk| hunk.index)
    }

    fn go_to_row(&mut self, row: usize, cx: &mut Context<Self>) {
        let row = row.min(self.row_count().saturating_sub(1));
        self.cursor = Some(row);
        if self.wrap {
            let above = self.viewport().1 / 3;
            self.wrapped.scroll_to(ListOffset {
                item_ix: row.saturating_sub(above),
                offset_in_item: px(0.),
            });
        } else {
            self.scroll
                .scroll_to_item_strict(row, ScrollStrategy::Center);
        }
        cx.notify();
    }

    pub(super) fn go_to_line(&mut self, line: usize, cx: &mut Context<Self>) {
        if let Some(doc) = self.document() {
            let row = doc.row_for(line, self.split);
            self.go_to_row(row, cx);
        }
    }

    pub(super) fn step_change(&mut self, step: Step, cx: &mut Context<Self>) {
        let Some(doc) = self.document().cloned() else {
            return;
        };
        let top = self.top_row();
        let from = match (self.live_cursor(), step) {
            (Some(cursor), _) => Some(cursor),
            // The first row itself can be the next change.
            (None, Step::Forward) => top.checked_sub(1),
            (None, Step::Back) => Some(top),
        };
        if let Some(row) = next_change_row(&doc.rows(self.split).tones, from, step) {
            self.go_to_row(row, cx);
        }
    }

    /// Changes the layout and keeps the same code in view.
    pub(super) fn set_split(&mut self, split: bool, cx: &mut Context<Self>) {
        if split == self.split {
            return;
        }
        let top = self.top_row();
        let doc = self.document().cloned();
        let line = |row: usize| doc.as_ref().map_or(0, |doc| doc.line_of(row, !split));
        let (top, cursor) = (line(top), self.live_cursor().map(line));
        self.split = split;
        self.reset_wrapped();
        let row = |line: usize| doc.as_ref().map_or(0, |doc| doc.row_for(line, split));
        self.cursor = cursor.map(row);
        self.restore_top(row(top));
        cx.notify();
    }

    pub(super) fn set_wrap(&mut self, wrap: bool, cx: &mut Context<Self>) {
        let top = self.top_row();
        self.wrap = wrap;
        self.reset_wrapped();
        self.restore_top(top);
        cx.notify();
    }

    pub(super) fn step_match(&mut self, delta: isize, cx: &mut Context<Self>) {
        if let Some(next) = self.search.result.step(self.search.current, delta) {
            self.search.current = next;
            self.show_match(cx);
        }
    }

    pub(super) fn show_match(&mut self, cx: &mut Context<Self>) {
        let found = self.search.result.matches.get(self.search.current);
        if let Some(line) = found.map(|found| found.line) {
            self.go_to_line(line, cx);
        }
    }

    /// Moves the cursor, and with `extend` selects what it passes.
    pub(super) fn move_cursor(&mut self, by: isize, extend: bool, cx: &mut Context<Self>) {
        let Some(doc) = self.document().cloned() else {
            return;
        };
        let (top, rows) = self.viewport();
        let last = self.row_count().saturating_sub(1);
        let from = self.live_cursor();
        let to = match from {
            Some(row) => row.saturating_add_signed(by).min(last),
            None if by.unsigned_abs() > 1 => top.saturating_add_signed(by).min(last),
            None => top,
        };
        self.cursor = Some(to);
        if extend && self.can_select_lines() {
            let start = from.unwrap_or(to);
            let anchor = *self
                .anchor
                .get_or_insert_with(|| doc.line_of(start, self.split));
            self.select_range(anchor, doc.line_of(to, self.split));
        } else {
            self.anchor = None;
        }
        if self.wrap {
            self.wrapped.scroll_to_reveal_item(to);
        } else if to < top || to + 1 >= top + rows {
            self.scroll.scroll_to_item(to, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    pub(super) fn page(&self) -> isize {
        self.viewport().1.saturating_sub(1).max(2) as isize
    }

    /// Lines can be picked only where a pick can be staged.
    pub(super) fn can_select_lines(&self) -> bool {
        self.is_working_tree_file() && !self.ignore_whitespace
    }

    fn select_range(&mut self, from: usize, to: usize) {
        let Some(doc) = self.document().cloned() else {
            return;
        };
        self.selected = (from.min(to)..=from.max(to))
            .filter(|line| doc.can_select(*line))
            .collect();
    }

    pub(super) fn toggle_line(&mut self, line: usize, cx: &mut Context<Self>) {
        let selectable = self.document().is_some_and(|doc| doc.can_select(line));
        if self.can_select_lines() && selectable {
            if !self.selected.remove(&line) {
                self.selected.insert(line);
            }
            cx.notify();
        }
    }

    /// The change line the cursor is on; in the split layout the new side.
    pub(super) fn cursor_line(&self) -> Option<usize> {
        let doc = self.document()?;
        let [left, right] = doc.lines_of(self.live_cursor()?, self.split);
        let changed = |line: &usize| doc.can_select(*line);
        right
            .filter(changed)
            .or(left.filter(changed))
            .or(left)
            .or(right)
    }

    fn on_map(&mut self, y: Pixels, cx: &mut Context<Self>) {
        let bounds = self.map_bounds.get();
        let offset = f64::from(y - bounds.origin.y);
        let height = f64::from(bounds.size.height);
        if let Some(row) = row_at(offset, height, self.row_count()) {
            self.go_to_row(row, cx);
        }
    }

    fn render_map(&self, doc: &Arc<Document>, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let rows = doc.rows(self.split);
        let (scroll, wrapped, wraps) = (self.scroll.clone(), self.wrapped.clone(), self.wrap);
        let (row_height, count) = (f64::from(self.row_height), rows.tones.len());
        let (ink, strip) = (theme.text, self.map_bounds.clone());
        // Read while painting: a scroll asked for in this frame is applied
        // only when the list is laid out.
        let band = canvas(
            move |bounds, _, _| strip.set(bounds),
            move |strip, (), window, _| {
                let (top, height) = if wraps {
                    let height = f64::from(wrapped.viewport_bounds().size.height);
                    (
                        wrapped.logical_scroll_top().item_ix as f64 * row_height,
                        height,
                    )
                } else {
                    let handle = &scroll.0.borrow().base_handle;
                    let height = f64::from(handle.bounds().size.height);
                    (f64::from(-handle.offset().y), height)
                };
                let Some((top, height)) = viewport_band(top, height, count as f64 * row_height)
                else {
                    return;
                };
                let share = |value: f64| strip.size.height * (value as f32 / 100.);
                let band = Bounds::new(
                    point(strip.origin.x, strip.origin.y + share(top)),
                    size(strip.size.width, share(height)),
                );
                window.paint_quad(outline(band, ink.opacity(0.6), BorderStyle::Solid));
            },
        );
        let percent = |value: f64| relative(value as f32 / 100.);
        let found = &self.search.result;
        let row_of = |line| doc.row_for(line, self.split);
        div()
            .child(
                div()
                    .id("diff-map")
                    .debug_selector(|| "diff-map".into())
                    // For the pointer only: the keys step through changes, files
                    // and matches.
                    .relative()
                    .w(px(MAP_WIDTH))
                    .h_full()
                    .flex_none()
                    .bg(theme.surface)
                    .tooltip(tip("Diff map — click or drag to navigate"))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.on_map(event.position.y, cx);
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                        if event.pressed_button == Some(MouseButton::Left)
                            && this.resizing.is_none()
                            && !this.dragging
                        {
                            this.on_map(event.position.y, cx);
                        }
                    }))
                    .children(rows.ticks.iter().filter_map(|tick| {
                        let ink = match tick.tone {
                            RowTone::Add => theme.ok,
                            RowTone::Del => theme.danger,
                            RowTone::Mod => theme.warn,
                            RowTone::File => theme.accent.opacity(0.7),
                            RowTone::Hunk => theme.accent.opacity(0.4),
                            RowTone::None | RowTone::Context => return None,
                        };
                        Some(
                            div()
                                .absolute()
                                .left_0()
                                .w_full()
                                .top(percent(tick.top_pct))
                                .h(percent(tick.height_pct))
                                .bg(ink),
                        )
                    }))
                    .children(rows.marks.iter().map(|mark| {
                        div()
                            .absolute()
                            .left_0()
                            .w_full()
                            .h(px(1.))
                            .top(percent(*mark))
                            .bg(theme.text.opacity(0.35))
                    }))
                    .children(
                        found
                            .ticks(rows.tones.len(), row_of, self.search.current)
                            .into_iter()
                            .map(|(top, current)| {
                                div()
                                    .absolute()
                                    .right_0()
                                    .w(px(if current { MAP_WIDTH } else { 5. }))
                                    .h(px(2.))
                                    .top(relative(top / 100.))
                                    .bg(theme.warn)
                            }),
                    )
                    .child(band.absolute().size_full()),
            )
            .h_full()
            .flex_none()
    }

    pub(super) fn render_body(
        &mut self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if let (Some(why), None) = (self.diff.error(), self.document()) {
            let retry = button("diff-retry", "Try again", Tone::Neutral, theme)
                .on_click(cx.listener(|this, _, _, cx| this.read_diff(cx)));
            return failure("diff-failed", "Couldn't read this diff", why, retry, theme)
                .m(px(12.))
                .into_any_element();
        }
        if self.diff.value().is_none() {
            return loading("diff-loading", "Reading the diff…", theme, cx).into_any_element();
        }
        // A read again that failed: the old rows stay, said to be old.
        let stale = self.diff.error().map(|why| {
            let retry = button("diff-retry", "Try again", Tone::Neutral, theme)
                .on_click(cx.listener(|this, _, _, cx| this.read_diff(cx)));
            let what = "Couldn't read this diff again, so this is the last one read";
            failure("diff-failed", what, why, retry, theme).m(px(8.))
        });
        let body = self.render_content(theme, window, cx);
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .children(stale)
            .child(body)
            .into_any_element()
    }

    fn render_content(
        &mut self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.shows_image() {
            return div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .children(self.render_lfs_bar(theme, cx))
                .child(div().flex().flex_1().min_h_0().child(self.images.clone()))
                .into_any_element();
        }
        if self.shows_lfs_card() {
            return self.render_lfs_card(theme, cx).into_any_element();
        }
        let Some(doc) = self.document().filter(|doc| !doc.is_empty()).cloned() else {
            return self.render_empty(theme, cx);
        };
        let frame_width = self.column_width(cx);
        // Asked before the rows are laid out: the list cannot be asked then.
        let hunk = self.current_hunk();
        let accent = theme.accent;
        let count = doc.rows(self.split).tones.len();
        let rows = if self.wrap {
            list(
                self.wrapped.clone(),
                cx.processor(move |this, row: usize, window, cx| {
                    let frame = this.frame(frame_width, hunk, window, cx);
                    this.render_row(row, &frame, cx)
                }),
            )
            .size_full()
            .into_any_element()
        } else {
            uniform_list(
                "diff-rows",
                count,
                cx.processor(move |this, range: Range<usize>, window, cx| {
                    let frame = this.frame(frame_width, hunk, window, cx);
                    let count = this.row_count();
                    range
                        .filter(|row| *row < count)
                        .map(|row| this.render_row(row, &frame, cx))
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(&self.scroll)
            .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
            .size_full()
            .into_any_element()
        };
        let _ = window;
        div()
            .flex()
            .flex_1()
            .min_h_0()
            // Here and not on the list: gpui measures its first row in the
            // font that is inherited from outside it.
            .font_family(CODE_FONT)
            .text_size(TEXT_BODY)
            .child(
                div()
                    .id("diff-pane")
                    .debug_selector(|| "diff-pane".into())
                    .role(Role::List)
                    .aria_label(format!("Diff of {}", self.title()))
                    .key_context(ROWS)
                    .track_focus(&self.rows_focus)
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .border_1()
                    .border_color(gpui::transparent_black())
                    .focus_visible(move |style| style.border_color(accent))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            window.focus(&this.rows_focus, cx);
                        }),
                    )
                    .child(rows),
            )
            .child(self.render_map(&doc, theme, cx))
            .into_any_element()
    }

    fn render_empty(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let merge = matches!(self.selection, Selection::Commit { .. })
            && self
                .files
                .value()
                .is_some_and(|files| files.parents.len() > 1);
        let (title, hint) = empty_copy(merge);
        let showing = self.rail_state.open && self.rail_state.tab == RailTab::History;
        empty("diff-empty", title, hint, theme)
            .when(!showing, |this| {
                this.child(
                    button("diff-browse", "Browse commit history", Tone::Neutral, theme)
                        .mt(px(8.))
                        .on_click(cx.listener(|this, _, window, cx| {
                            let state = RailState {
                                open: true,
                                tab: RailTab::History,
                            };
                            this.show_tab(state, window, cx);
                        })),
                )
            })
            .into_any_element()
    }

    fn column_width(&self, cx: &App) -> f32 {
        let text = cx.text_system();
        let face = text.resolve_font(&font(CODE_FONT));
        text.ch_advance(face, TEXT_BODY).map_or(7.3, f32::from)
    }

    fn frame(&self, column: f32, hunk: Option<usize>, window: &Window, cx: &App) -> Frame {
        let scope = self.selection.comment_scope(&self.repo);
        let mut comments: HashMap<String, Vec<_>> = HashMap::new();
        for comment in self.comments.in_scope(&scope) {
            let place = (comment.side, comment.start_line, comment.end_line);
            comments
                .entry(comment.file_path.clone())
                .or_default()
                .push(place);
        }
        Frame {
            theme: Theme::of(window, cx),
            column,
            hunk,
            shifted: if self.wrap {
                px(0.)
            } else {
                -self.scroll.0.borrow().base_handle.offset().x
            },
            viewed: self.viewed_paths(),
            can_stage: self.is_working_tree_file(),
            comments,
            focused: self.rows_focus.is_focused(window),
        }
    }

    fn number_width(&self, doc: &Document, column: f32) -> f32 {
        doc.digits as f32 * column + 8.
    }

    fn render_row(&mut self, row: usize, frame: &Frame, cx: &mut Context<Self>) -> AnyElement {
        let Some(doc) = self.document().cloned() else {
            return div().into_any_element();
        };
        let theme = &frame.theme;
        let [left, right] = doc.lines_of(row, self.split);
        let here = frame.focused && self.cursor == Some(row);
        let numbers = self.number_width(&doc, frame.column);
        let boxes = if frame.can_stage { BOX_WIDTH } else { 0. };
        let sides = if self.split { 1. } else { 2. };
        let gutter = boxes + COMMENT_WIDTH + numbers * sides + SIGN_WIDTH;
        let code = doc.columns as f32 * frame.column + 8.;
        let whole = if self.split {
            (gutter + code) * 2.
        } else {
            gutter + code
        };
        let base = div()
            .id(row)
            .debug_selector(move || format!("diff-row-{row}"))
            .role(Role::ListItem)
            .aria_label(self.row_label(&doc, left, right))
            .aria_selected(here)
            .flex()
            .w_full()
            .min_h(px(self.row_height))
            .border_l_2()
            .border_color(if here {
                theme.accent
            } else {
                gpui::transparent_black()
            })
            .when(!self.wrap, |this| {
                this.h(px(self.row_height))
                    .whitespace_nowrap()
                    .min_w(px(whole))
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.cursor = Some(row);
                    cx.notify();
                }),
            );
        let span = left.filter(|line| !is_code(doc.diff.lines[*line].kind));
        if let Some(line) = span {
            return base
                .child(self.render_span(&doc, line, frame, cx))
                .into_any_element();
        }
        if !self.split {
            let cell = self.render_cell(&doc, left, None, gutter, numbers, frame, cx);
            return base.child(cell.flex_1()).into_any_element();
        }
        let old = self.render_cell(&doc, left, Some(true), gutter, numbers, frame, cx);
        let new = self.render_cell(&doc, right, Some(false), gutter, numbers, frame, cx);
        let half = |cell: Div| cell.w(relative(0.5)).flex_none().overflow_hidden();
        base.child(half(old))
            .child(half(new).border_l_1().border_color(theme.border))
            .into_any_element()
    }

    /// What a screen reader says for a row.
    fn row_label(&self, doc: &Document, left: Option<usize>, right: Option<usize>) -> String {
        let one = |line: usize| {
            let row = &doc.diff.lines[line];
            let number = row.new_no.or(row.old_no).unwrap_or(0);
            let text = shown_text(doc, line);
            let text: String = text.chars().take(400).collect();
            match row.kind {
                LineKind::Add => format!("added, line {number}: {text}"),
                LineKind::Del => format!("removed, line {number}: {text}"),
                LineKind::Context => format!("line {number}: {text}"),
                _ => text,
            }
        };
        match (left, right) {
            (Some(left), Some(right)) if left != right => {
                format!("{}; {}", one(left), one(right))
            }
            (Some(line), _) | (None, Some(line)) => one(line),
            _ => String::new(),
        }
    }

    /// A row across both sides: where a file or a hunk begins, or what Git
    /// says about a file.
    fn render_span(
        &self,
        doc: &Arc<Document>,
        line: usize,
        frame: &Frame,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = &frame.theme;
        // It stays in view when the code is scrolled sideways.
        let pane = self.scroll.0.borrow().base_handle.bounds().size.width;
        let bar = div()
            .relative()
            .left(frame.shifted)
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(8.))
            .h_full()
            .w_full()
            .when(!self.wrap && pane > px(0.), |this| this.w(pane - px(2.)))
            .text_size(TEXT_META);
        let section = doc
            .section_at(line)
            .filter(|section| section.index == line && !section.path.is_empty());
        if let Some(section) = section {
            let path = section.path.clone();
            let on = frame.viewed.contains(&path);
            return bar
                .bg(theme.surface)
                .border_t_1()
                .border_color(theme.border)
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(path.clone()),
                )
                .children(section.old_path.as_ref().map(|old| {
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(theme.muted)
                        .child(format!("← {old}"))
                }))
                .children(section.binary.then(|| chip("Binary", Tone::Neutral, theme)))
                .child(div().flex_1())
                .child(
                    checkbox(format!("diff-viewed-{line}"), "Viewed", Some(on), theme)
                        .aria_label(format!("Mark {path} as viewed"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_viewed(path.clone(), !on, cx);
                        })),
                )
                .child(churn(section.additions, section.deletions, theme));
        }
        if let Some(hunk) = doc.hunks.get(&line) {
            return self.render_hunk(doc, line, hunk, bar, frame, cx);
        }
        let text = doc.diff.content(line).to_string();
        bar.text_color(theme.muted).italic().child(text)
    }

    fn render_hunk(
        &self,
        doc: &Arc<Document>,
        line: usize,
        hunk: &crate::model::context::HunkMeta,
        bar: Div,
        frame: &Frame,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = &frame.theme;
        let grows = !doc.is_partial() && self.selection.new_side().is_some();
        let busy = self.around.reading.is_some();
        let small = |id: String, label: String, title: String, above: bool| {
            let key = hunk.key.clone();
            if busy {
                return disabled_button(id, label, "reading the file", theme).h(px(17.));
            }
            button(id, label, Tone::Neutral, theme)
                .h(px(17.))
                .px(px(6.))
                .text_size(TEXT_MICRO)
                .aria_label(title.clone())
                .tooltip(tip(title))
                .on_click(cx.listener(move |this, _, _, cx| this.expand(key.clone(), above, cx)))
        };
        let above = (grows && hunk.above > 0).then(|| {
            let count = hunk.above.min(CONTEXT_EXPAND_STEP);
            small(
                format!("hunk-above-{line}"),
                format!("↑ +{count}"),
                format!("Expand {count} context lines above"),
                true,
            )
        });
        let below = hunk.below.filter(|_| grows).map(|left| {
            let count = left.map_or(CONTEXT_EXPAND_STEP, |left| left.min(CONTEXT_EXPAND_STEP));
            small(
                format!("hunk-below-{line}"),
                format!("↓ +{count}"),
                "Expand context lines below".into(),
                false,
            )
        });
        let staged = self.selection.is_staged();
        let blocked = self.staging_blocked();
        let stage = frame.can_stage.then(|| {
            let label = if staged { "Unstage hunk" } else { "Stage hunk" };
            let id = format!("hunk-stage-{line}");
            match blocked {
                Some(why) => disabled_button(id, label, why, theme),
                None => button(id, label, Tone::Neutral, theme)
                    .on_click(cx.listener(move |this, _, _, cx| this.stage_hunk(line, cx))),
            }
            .h(px(17.))
            .text_size(TEXT_MICRO)
        });
        let can_discard =
            frame.can_stage && !staged && blocked.is_none() && doc.worktree_id().is_some();
        let discard = can_discard.then(|| {
            button(
                format!("hunk-discard-{line}"),
                "Discard hunk",
                Tone::Danger,
                theme,
            )
            .h(px(17.))
            .text_size(TEXT_MICRO)
            .tooltip(tip("Take this hunk out of the file; you can undo it"))
            .on_click(cx.listener(move |this, _, _, cx| this.discard_hunk(line, cx)))
        });
        let current = frame.hunk == Some(line);
        bar.bg(theme.accent.opacity(if current { 0.16 } else { 0.08 }))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(theme.info)
                    .child(doc.diff.content(line).to_string()),
            )
            .children(above)
            .children(below)
            .child(div().flex_1())
            .children(discard)
            .children(stage)
    }

    /// One line of code. `old` names the side of the split layout.
    #[allow(clippy::too_many_arguments)]
    fn render_cell(
        &mut self,
        doc: &Arc<Document>,
        line: Option<usize>,
        old: Option<bool>,
        gutter: f32,
        number_width: f32,
        frame: &Frame,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = &frame.theme;
        let cell = div().flex().items_stretch().min_w_0().h_full();
        let Some(line) = line else {
            return cell.bg(theme.hover.opacity(0.5));
        };
        self.words.annotate_around(&doc.diff, line);
        let row = &doc.diff.lines[line];
        let (sign, ground, ink) = match row.kind {
            LineKind::Add => ("+", theme.added, theme.ok),
            LineKind::Del => ("−", theme.removed, theme.danger),
            _ => ("", gpui::transparent_black(), theme.muted),
        };
        let picked = self.selected.contains(&line);
        let ground = if picked { theme.selection } else { ground };
        let body = doc.diff.body(line);
        let found = self.search.result.in_line(line);
        let found_at = self.search.result.matches.get(self.search.current);
        let none: &[_] = &[];
        let marks = Marks {
            colours: self.colours.get(&line).map_or(none, |colours| &colours[..]),
            words: self
                .words
                .get(line)
                .unwrap_or_default()
                .iter()
                .filter(|part| part.kind == SegmentKind::Changed)
                .map(|part| part.range.clone())
                .collect(),
            added: row.kind == LineKind::Add,
            matches: found
                .iter()
                .map(|hit| (hit.range.clone(), Some(hit) == found_at))
                .collect(),
            ..Marks::default()
        };
        let (text, drawn) = code_text(body, &marks, theme);
        let layout = text.layout().clone();
        let owned = body.to_string();
        let number = |number: Option<u64>| {
            div()
                .w(px(number_width))
                .flex_none()
                .pr(px(6.))
                .text_right()
                .text_color(theme.muted)
                .children(number.map(|number| number.to_string()))
        };
        let numbers = match old {
            None => vec![number(row.old_no), number(row.new_no)],
            Some(true) => vec![number(row.old_no)],
            Some(false) => vec![number(row.new_no)],
        };
        let name = gpui::SharedString::from(match old {
            Some(true) => format!("diff-old-{line}"),
            _ => format!("diff-line-{line}"),
        });
        let selectable = frame.can_stage && doc.can_select(line);
        let pinned =
            div()
                .id(gpui::SharedString::from(format!("{name}-gutter")))
                .debug_selector({
                    let name = name.clone();
                    move || format!("{name}-gutter")
                })
                .relative()
                .left(frame.shifted)
                .flex()
                .flex_none()
                .w(px(gutter))
                .h_full()
                .bg(theme.bg)
                .child(
                    div()
                        .flex()
                        .size_full()
                        .bg(ground)
                        .when(frame.can_stage, |this| {
                            this.child(div().w(px(BOX_WIDTH)).flex_none().children(
                                selectable.then(|| self.render_box(line, picked, theme, cx)),
                            ))
                        })
                        .child(self.render_mark(doc, line, &name, frame, cx))
                        .children(numbers)
                        .child(
                            div()
                                .w(px(SIGN_WIDTH))
                                .flex_none()
                                .text_center()
                                .text_color(ink)
                                .child(sign),
                        ),
                )
                .when(selectable, |this| {
                    this.cursor_pointer().on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                            if this.can_select_lines() {
                                this.anchor = Some(line);
                                this.dragging = true;
                                this.selected = [line].into();
                                cx.notify();
                            }
                        }),
                    )
                });
        cell.child(
            div()
                .id(name.clone())
                .debug_selector(move || name.to_string())
                .group("diff-line")
                .flex()
                .items_stretch()
                .flex_1()
                .min_w_0()
                .h_full()
                .bg(ground)
                .on_mouse_move(cx.listener(move |this, _: &MouseMoveEvent, _, cx| {
                    if let Some(anchor) = this.anchor.filter(|_| this.dragging) {
                        let change = this.document().is_some_and(|doc| doc.can_select(line));
                        if change {
                            this.select_range(anchor, line);
                            cx.notify();
                        }
                    }
                }))
                .child(pinned)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .pl(px(2.))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                if !event.modifiers.secondary(cx) {
                                    return;
                                }
                                let at = match layout.index_for_position(event.position) {
                                    Ok(at) => at,
                                    Err(_) => return,
                                };
                                let at = drawn.from_drawn(at);
                                if let Some(name) = identifier_at(&owned, at) {
                                    this.go_to_definition(name.to_string(), cx);
                                }
                            }),
                        )
                        .child(text),
                ),
        )
    }

    fn render_box(
        &self,
        line: usize,
        picked: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let id = format!("diff-pick-{line}");
        let blank = self.ignore_whitespace;
        let what = if picked {
            "Deselect line"
        } else {
            "Select line for patch staging"
        };
        let side = px(12.);
        div()
            .id(gpui::SharedString::from(id.clone()))
            .debug_selector(move || id)
            .role(Role::CheckBox)
            .aria_label(what)
            .aria_toggled(if picked {
                gpui::Toggled::True
            } else {
                gpui::Toggled::False
            })
            .mt(px(3.))
            .ml(px(4.))
            .size(side)
            .rounded(px(3.))
            .border_1()
            .border_color(if picked { theme.accent } else { theme.border })
            .when(picked, |this| {
                this.bg(theme.accent).child(waylode_gpui_views::kit::icon(
                    Icon::Check,
                    px(10.),
                    theme.on_accent,
                ))
            })
            .when(blank, |this| {
                this.opacity(0.4)
                    .tooltip(tip(super::actions::BLANKS_HIDDEN))
            })
            .when(!blank, |this| this.tooltip(tip(what)))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_line(line, cx)))
    }

    /// The comments on a line, or the way to write one.
    fn render_mark(
        &self,
        doc: &Document,
        line: usize,
        name: &str,
        frame: &Frame,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = &frame.theme;
        let slot = div().w(px(COMMENT_WIDTH)).flex_none();
        let Some(at) = doc.anchor(line, self.selection.path()) else {
            return slot;
        };
        let count = frame.comments.get(&at.path).map_or(0, |places| {
            places
                .iter()
                .filter(|(side, from, to)| {
                    side.is_with(at.side) && (*from..=*to).contains(&at.line)
                })
                .count()
        });
        let id = name.replacen("diff-", "diff-comment-", 1);
        let title = if count > 0 {
            format!(
                "{} anchored comment(s) — click to add another",
                grouped(count as u64)
            )
        } else {
            "Add review comment on this line".to_string()
        };
        let press = cx.listener(move |this, _, window, cx| this.comment_on(line, window, cx));
        let pressed = |_: &MouseDownEvent, _: &mut Window, cx: &mut App| cx.stop_propagation();
        if count > 0 {
            return slot.child(
                div()
                    .id(gpui::SharedString::from(id.clone()))
                    .debug_selector(move || id)
                    .role(Role::Button)
                    .aria_label(title.clone())
                    .tooltip(tip(title))
                    .mt(px(2.))
                    .h(px(14.))
                    .min_w(px(14.))
                    .rounded(px(3.))
                    .text_center()
                    .text_size(TEXT_MICRO)
                    .bg(theme.accent.opacity(0.2))
                    .text_color(theme.accent)
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, pressed)
                    .on_click(press)
                    .child(grouped(count as u64)),
            );
        }
        slot.child(
            icon_button(id, Icon::MessageSquarePlus, title, theme)
                .tab_stop(false)
                .size(px(16.))
                .opacity(0.)
                .group_hover("diff-line", |style| style.opacity(1.))
                .on_mouse_down(MouseButton::Left, pressed)
                .on_click(press),
        )
    }
}
