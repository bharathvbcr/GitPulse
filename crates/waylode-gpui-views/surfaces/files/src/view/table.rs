// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A CSV or TSV file as a grid: filter, sort, resize and copy.

use std::ops::Range;
use std::sync::Arc;

use gpui::{
    div, prelude::*, px, uniform_list, App, ClipboardItem, Context, DragMoveEvent, Entity,
    EventEmitter, FocusHandle, Focusable, Pixels, Role, ScrollEvent, ScrollStrategy,
    UniformListScrollHandle, Window,
};
use waylode_explorer::formats::TablePreview;
use waylode_gpui_views::kit::format::plural;
use waylode_gpui_views::kit::theme::{CODE_FONT, TEXT_META};
use waylode_gpui_views::kit::widgets::{
    button, caption, disabled_button, empty, notice, tip, toggle_chip, toolbar, Tone,
};
use waylode_gpui_views::kit::{icon, Icon, TextField, TextFieldEvent, Theme};

use super::keys::{ViewKey, ViewerEvent};
use crate::model::grouped;
use crate::model::table::{
    clamp_width, column_count, column_label, first_widths, joined_row, next_sort, record,
    record_count, view, Sort, MAX_CELL_CHARS,
};

const NUMBER_WIDTH: f32 = 64.;

#[derive(Clone, Copy, Debug, PartialEq, Eq, gpui::Action)]
#[action(namespace = waylode_files, no_json)]
pub enum WidthKey {
    Narrower,
    Wider,
}

pub(super) fn bind_keys(cx: &mut App) {
    let keys: Vec<(&str, Box<dyn gpui::Action>)> = vec![
        ("left", Box::new(WidthKey::Narrower)),
        ("right", Box::new(WidthKey::Wider)),
    ];
    waylode_gpui_views::kit::bind(cx, "FilesColumnEdge", keys);
}

struct DraggedEdge(usize);

/// What a drag shows under the pointer: nothing.
struct NoLabel;

impl Render for NoLabel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

pub struct TableView {
    name: String,
    table: Arc<TablePreview>,
    filter: Entity<TextField>,
    header: bool,
    sort: Option<Sort>,
    /// Records shown, in order.
    view: Vec<usize>,
    widths: Vec<f32>,
    /// The cell the cursor is on: a record and a column.
    cursor: Option<(usize, usize)>,
    /// How far the columns are scrolled sideways.
    shift: f32,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
}

impl EventEmitter<ViewerEvent> for TableView {}

impl Focusable for TableView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

fn drawn(cell: &str) -> String {
    let mut out: String = cell
        .chars()
        .take(MAX_CELL_CHARS)
        .map(|it| if it.is_control() { ' ' } else { it })
        .collect();
    if cell.chars().nth(MAX_CELL_CHARS).is_some() {
        out.push('…');
    }
    out
}

impl TableView {
    pub fn new(name: String, table: Arc<TablePreview>, cx: &mut Context<Self>) -> Self {
        let filter = cx
            .new(|cx| TextField::new("table-filter", "Filter rows", cx).placeholder("Filter rows"));
        cx.subscribe(&filter, |this, _, event, cx| {
            if *event == TextFieldEvent::Changed {
                this.lay_out(cx);
            }
        })
        .detach();
        let mut this = Self {
            name,
            widths: first_widths(&table),
            table,
            filter,
            header: true,
            sort: None,
            view: Vec::new(),
            cursor: None,
            shift: 0.,
            focus: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::new(),
        };
        this.lay_out(cx);
        this
    }

    pub fn view(&self) -> &[usize] {
        &self.view
    }

    pub fn widths(&self) -> &[f32] {
        &self.widths
    }

    fn lay_out(&mut self, cx: &mut Context<Self>) {
        let filter = self.filter.read(cx).text();
        self.view = view(&self.table, self.header, &filter, self.sort);
        self.cursor = self.cursor.filter(|(record, _)| self.view.contains(record));
        cx.notify();
    }

    fn offset_of(&self, column: usize) -> f32 {
        self.widths[..column].iter().sum()
    }

    fn room(&self) -> f32 {
        let width = self.scroll.0.borrow().base_handle.bounds().size.width;
        (f32::from(width) - NUMBER_WIDTH).max(100.)
    }

    fn shift_to(&mut self, shift: f32) {
        let most = (self.offset_of(self.widths.len()) - self.room()).max(0.);
        self.shift = shift.clamp(0., most);
    }

    /// The columns that are in sight.
    fn columns(&self) -> Range<usize> {
        let (left, right) = (self.shift, self.shift + self.room());
        let (mut first, mut last, mut at) = (self.widths.len(), 0, 0.);
        for (column, width) in self.widths.iter().enumerate() {
            if at + width > left && at < right {
                first = first.min(column);
                last = column + 1;
            }
            at += width;
        }
        first.min(last)..last
    }

    fn go_to(&mut self, row: usize, column: usize, cx: &mut Context<Self>) {
        let Some(&record) = self.view.get(row) else {
            return;
        };
        self.cursor = Some((record, column));
        self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        let (start, width) = (self.offset_of(column), self.widths[column]);
        if start < self.shift {
            self.shift_to(start);
        } else if start + width > self.shift + self.room() {
            self.shift_to((start + width - self.room()).min(start));
        }
        cx.notify();
    }

    fn key(&mut self, key: &ViewKey, window: &mut Window, cx: &mut Context<Self>) {
        if *key == ViewKey::Find {
            let focus = self.filter.focus_handle(cx);
            window.focus(&focus, cx);
            return;
        }
        let (Some(last_row), Some(last_column)) = (
            self.view.len().checked_sub(1),
            self.widths.len().checked_sub(1),
        ) else {
            return;
        };
        let Some((record, column)) = self.cursor else {
            self.go_to(0, 0, cx);
            return;
        };
        let row = self.view.iter().position(|&it| it == record).unwrap_or(0);
        let (row, column) = match key {
            ViewKey::Up => (row.saturating_sub(1), column),
            ViewKey::Down => ((row + 1).min(last_row), column),
            ViewKey::Left => (row, column.saturating_sub(1)),
            ViewKey::Right => (row, (column + 1).min(last_column)),
            ViewKey::PageUp => (row.saturating_sub(20), column),
            ViewKey::PageDown => ((row + 20).min(last_row), column),
            ViewKey::Home => (row, 0),
            ViewKey::End => (row, last_column),
            ViewKey::First => (0, 0),
            ViewKey::Last => (last_row, last_column),
            ViewKey::Copy => return self.copy(false, cx),
            _ => return,
        };
        self.go_to(row, column, cx);
    }

    fn current_text(&self) -> Option<&str> {
        let (at, column) = self.cursor?;
        let cells = record(&self.table, self.header, at);
        Some(cells.get(column).map_or("", String::as_str))
    }

    fn copy(&self, row: bool, cx: &mut Context<Self>) {
        let (Some((at, _)), Some(cell)) = (self.cursor, self.current_text()) else {
            return;
        };
        let text = if row {
            joined_row(record(&self.table, self.header, at), &self.table.delimiter)
        } else {
            cell.to_string()
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    fn resize(&mut self, column: usize, width: f32, cx: &mut Context<Self>) {
        self.widths[column] = clamp_width(width);
        self.shift_to(self.shift);
        cx.notify();
    }

    fn draw_head(&self, theme: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let cells = self.columns().map(|column| {
            let label = column_label(&self.table, column, self.header);
            let sort = self.sort.filter(|it| it.column == column);
            let (width, accent, hover) = (self.widths[column], theme.accent, theme.hover);
            let sorted = match sort {
                Some(it) if it.descending => ", sorted from high to low",
                Some(_) => ", sorted from low to high",
                None => "",
            };
            div()
                .absolute()
                .top_0()
                .left(px(NUMBER_WIDTH + self.offset_of(column) - self.shift))
                .w(px(width))
                .h_full()
                .flex()
                .child(
                    div()
                        .id(("column", column))
                        .debug_selector(move || format!("table-column-{column}"))
                        .role(Role::ColumnHeader)
                        .aria_label(format!("{label}{sorted}"))
                        .tooltip(tip(format!("Sort by {label}")))
                        .focusable()
                        .tab_stop(true)
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(3.))
                        .px(px(8.))
                        .border_1()
                        .border_color(gpui::transparent_black())
                        .cursor_pointer()
                        .hover(move |style| style.bg(hover))
                        .focus_visible(move |style| style.border_color(accent))
                        .child(div().min_w_0().truncate().child(drawn(&label)))
                        .children(sort.map(|it| {
                            let shape = if it.descending {
                                Icon::ArrowDown
                            } else {
                                Icon::ArrowUp
                            };
                            icon(shape, px(11.), theme.muted)
                        }))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.sort = next_sort(this.sort, column);
                            this.lay_out(cx);
                        })),
                )
                .child(
                    div()
                        .id(("edge", column))
                        .debug_selector(move || format!("table-edge-{column}"))
                        .key_context("FilesColumnEdge")
                        .role(Role::Splitter)
                        .aria_label(format!("Width of {label}"))
                        .aria_numeric_value(width as f64)
                        .focusable()
                        .tab_stop(true)
                        .w(px(6.))
                        .h_full()
                        .flex_none()
                        .cursor_col_resize()
                        .border_r_1()
                        .border_color(theme.border)
                        .focus_visible(move |style| style.bg(accent))
                        .on_action(cx.listener(move |this, key: &WidthKey, _, cx| {
                            let by = if *key == WidthKey::Wider { 16. } else { -16. };
                            this.resize(column, this.widths[column] + by, cx);
                        }))
                        .on_drag(DraggedEdge(column), |_, _, _, cx| cx.new(|_| NoLabel)),
                )
        });
        div()
            .relative()
            .flex_none()
            .h(px(28.))
            .overflow_hidden()
            .bg(theme.surface)
            .border_b_1()
            .border_color(theme.border)
            .children(cells)
            .child(
                div()
                    .absolute()
                    .left_0()
                    .w(px(NUMBER_WIDTH))
                    .h_full()
                    .flex()
                    .items_center()
                    .px(px(8.))
                    .bg(theme.surface)
                    .text_color(theme.muted)
                    .child("Row"),
            )
    }

    fn draw_rows(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::Stateful<gpui::Div>> {
        let theme = Theme::of(window, cx);
        let columns = self.columns();
        range
            .filter_map(|row| Some((row, *self.view.get(row)?)))
            .map(|(row, at)| {
                let cells = record(&self.table, self.header, at);
                div()
                    .id(("row", at))
                    .role(Role::Row)
                    .aria_label(format!("Row {}", at + 1))
                    .relative()
                    .h(theme.row_height())
                    .w_full()
                    .overflow_hidden()
                    .border_b_1()
                    .border_color(theme.border.opacity(0.5))
                    .children(columns.clone().map(|column| {
                        let here = self.cursor == Some((at, column));
                        let text = cells.get(column).map_or("", String::as_str);
                        div()
                            .id(("cell", column))
                            .debug_selector(move || format!("table-cell-{at}-{column}"))
                            .role(Role::Cell)
                            .aria_label(drawn(text))
                            .aria_selected(here)
                            .absolute()
                            .top_0()
                            .left(px(NUMBER_WIDTH + self.offset_of(column) - self.shift))
                            .w(px(self.widths[column]))
                            .h_full()
                            .flex()
                            .items_center()
                            .px(px(8.))
                            .when(here, |this| this.bg(theme.selection))
                            .child(div().truncate().child(drawn(text)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let focus = this.focus.clone();
                                window.focus(&focus, cx);
                                this.go_to(row, column, cx);
                            }))
                    }))
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .w(px(NUMBER_WIDTH))
                            .h_full()
                            .flex()
                            .items_center()
                            .px(px(8.))
                            .bg(theme.surface)
                            .text_color(theme.muted)
                            .child((at + 1).to_string()),
                    )
            })
            .collect()
    }
}

impl Render for TableView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let filtering = !self.filter.read(cx).text().trim().is_empty();
        let records = record_count(&self.table, self.header);
        let columns = column_count(&self.table);
        let many = |count: usize, one: &str, more: &str| {
            format!("{} {}", grouped(count), if count == 1 { one } else { more })
        };
        let count = format!(
            "{}{}, {}",
            if filtering {
                format!("{} of ", grouped(self.view.len()))
            } else {
                String::new()
            },
            many(records, "row", "rows"),
            many(columns, "column", "columns")
        );
        let copy = |id: &'static str, label: &'static str, row: bool, cx: &mut Context<Self>| {
            if self.cursor.is_none() {
                return disabled_button(id, label, "choose a cell first", &theme);
            }
            button(id, label, Tone::Neutral, &theme)
                .on_click(cx.listener(move |this, _, _, cx| this.copy(row, cx)))
        };
        let bar = toolbar(&theme)
            .flex_wrap()
            .child(div().w(px(200.)).child(self.filter.clone()))
            .child(
                toggle_chip("table-header", "Header row", self.header, &theme)
                    .tooltip(tip("Use the first row as column names"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.header = !this.header;
                        this.cursor = None;
                        this.lay_out(cx);
                    })),
            )
            .child(
                div()
                    .id("table-count")
                    .debug_selector(|| "table-count".into())
                    .role(Role::Status)
                    .aria_label(count.clone())
                    .child(caption(count, &theme)),
            )
            .when(self.table.ragged_rows > 0, |this| {
                let text = plural(self.table.ragged_rows, "uneven row", "uneven rows");
                this.child(caption(text, &theme).text_color(theme.warn))
            })
            .child(div().flex_1())
            .child(copy("table-copy-cell", "Copy cell", false, cx))
            .child(copy("table-copy-row", "Copy row", true, cx));
        let cut = self.table.truncated.then(|| {
            let mut text = String::new();
            if self.table.rows.len() < self.table.total_rows {
                let total = self.table.total_rows + records - self.table.rows.len();
                text = format!("Showing the first {} of at least {} rows. Filter and sort cover only the rows shown. ", grouped(records), grouped(total));
            }
            text.push_str("Very long cells and columns past the limit are cut. The source has all of it.");
            notice("table-truncated", text, Tone::Warn, &theme)
        });
        let value = self
            .cursor
            .zip(self.current_text())
            .map(|((at, column), text)| {
                let label = column_label(&self.table, column, self.header);
                let text = if text.is_empty() { "(empty)" } else { text };
                div()
                    .id("table-value")
                    .debug_selector(|| "table-value".into())
                    .flex_none()
                    .max_h(px(110.))
                    .overflow_y_scroll()
                    .p(px(8.))
                    .border_t_1()
                    .border_color(theme.border)
                    .child(caption(format!("Row {}, {label}:", at + 1), &theme))
                    .child(text.to_string())
            });
        let body = if self.view.is_empty() {
            let text = if filtering {
                "No rows match this filter."
            } else {
                "This file has no rows."
            };
            empty("table-empty", text, "", &theme).into_any_element()
        } else {
            uniform_list("table-rows", self.view.len(), cx.processor(Self::draw_rows))
                .track_scroll(&self.scroll)
                .flex_1()
                .into_any_element()
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .child(bar)
            .children(cut)
            .child(
                div()
                    .id("table-grid")
                    .debug_selector(|| "table-grid".into())
                    .key_context("FilesView")
                    .track_focus(&self.focus)
                    .on_action(cx.listener(Self::key))
                    .on_scroll(cx.listener(|this, event: &ScrollEvent, window, cx| {
                        let by: Pixels = event.delta.pixel_delta(window.line_height()).x;
                        if by != Pixels::ZERO {
                            this.shift_to(this.shift - f32::from(by));
                            cx.notify();
                        }
                    }))
                    .on_drag_move(
                        cx.listener(|this, event: &DragMoveEvent<DraggedEdge>, _, cx| {
                            let column = event.drag(cx).0;
                            let x = event.event.position.x - event.bounds.left();
                            let start = NUMBER_WIDTH + this.offset_of(column) - this.shift;
                            this.resize(column, f32::from(x) - start, cx);
                        }),
                    )
                    .role(Role::Grid)
                    .aria_label(format!("Rows of {}", self.name))
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .font_family(CODE_FONT)
                    .text_size(TEXT_META)
                    .child(self.draw_head(&theme, cx))
                    .child(body),
            )
            .children(value)
    }
}
