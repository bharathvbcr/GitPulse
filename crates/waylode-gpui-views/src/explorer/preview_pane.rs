// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Tables, archives and notebooks drawn as what they are.

use std::ops::Range;
use std::sync::Arc;

use gpui::{
    div, img, list, prelude::*, px, uniform_list, AnyElement, Context, Image, ImageFormat,
    ListAlignment, ListHorizontalSizingBehavior, ListState, Pixels, Role, SharedString,
    UniformListScrollHandle, Window,
};
use waylode_explorer::formats::{ArchivePreview, FilePreview, NotebookPreview, TablePreview};

use super::code_line::{FONT_SIZE, LINE_HEIGHT};
use super::text::{decode_base64, grouped, human_size, plural, CODE_FONT};
use super::theme::Palette;
use super::ui::{banner, placeholder};

/// Characters of a cell that are drawn; the row says when some are cut.
const MAX_CELL_CHARS: usize = 60;

/// Table columns drawn. Each is an element in every visible row.
const MAX_COLUMNS: usize = 200;

pub struct PreviewPane {
    preview: Arc<FilePreview>,
    scroll: UniformListScrollHandle,
    /// Column widths of a table, from the rows it carries.
    widths: Vec<Pixels>,
    cells: ListState,
    /// Decoded notebook pictures, `[cell][output]`.
    pictures: Vec<Vec<Option<Arc<Image>>>>,
}

fn cell_width(text: &str) -> usize {
    text.chars().take(MAX_CELL_CHARS + 1).count()
}

fn table_widths(table: &TablePreview) -> Vec<Pixels> {
    let mut widths: Vec<usize> = Vec::new();
    for row in std::iter::once(&table.header).chain(&table.rows) {
        widths.resize(widths.len().max(row.len()).min(MAX_COLUMNS), 4);
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell_width(cell));
        }
    }
    widths
        .into_iter()
        .map(|chars| FONT_SIZE * 0.62 * chars as f32 + px(20.))
        .collect()
}

fn pictures(notebook: &NotebookPreview) -> Vec<Vec<Option<Arc<Image>>>> {
    notebook
        .cells
        .iter()
        .map(|cell| {
            cell.outputs
                .iter()
                .map(|output| {
                    if output.output_type != "image" {
                        return None;
                    }
                    let format = ImageFormat::from_mime_type(&output.mime)?;
                    let bytes = decode_base64(&output.data)?;
                    Some(Arc::new(Image::from_bytes(format, bytes)))
                })
                .collect()
        })
        .collect()
}

impl PreviewPane {
    pub fn new(preview: Arc<FilePreview>) -> Self {
        let mut this = Self {
            preview: preview.clone(),
            scroll: UniformListScrollHandle::new(),
            widths: Vec::new(),
            cells: ListState::new(0, ListAlignment::Top, px(400.)),
            pictures: Vec::new(),
        };
        this.show(preview);
        this
    }

    /// Shows another preview, unless it is the one already there.
    pub fn set(&mut self, preview: Arc<FilePreview>, cx: &mut Context<Self>) {
        if !Arc::ptr_eq(&self.preview, &preview) {
            self.show(preview);
            cx.notify();
        }
    }

    fn show(&mut self, preview: Arc<FilePreview>) {
        match &*preview {
            FilePreview::Table(table) => self.widths = table_widths(table),
            FilePreview::Notebook(notebook) => {
                self.pictures = pictures(notebook);
                self.cells.reset(notebook.cells.len());
            }
            _ => {}
        }
        self.preview = preview;
    }

    /// What the preview leaves out, in words.
    pub fn notes(&self) -> Vec<String> {
        let mut notes = Vec::new();
        match &*self.preview {
            FilePreview::Table(table) => {
                if table.truncated {
                    notes.push(format!(
                        "Showing the first {} of at least {} rows.",
                        grouped(table.rows.len()),
                        grouped(table.total_rows)
                    ));
                }
                if table.ragged_rows > 0 {
                    notes.push(format!(
                        "{} not have as many cells as the header.",
                        if table.ragged_rows == 1 {
                            "1 row does".to_string()
                        } else {
                            format!("{} rows do", grouped(table.ragged_rows))
                        }
                    ));
                }
                let columns = table
                    .rows
                    .iter()
                    .chain([&table.header])
                    .map(Vec::len)
                    .max()
                    .unwrap_or(0);
                if columns > MAX_COLUMNS {
                    notes.push(format!(
                        "Showing the first {MAX_COLUMNS} of {} columns.",
                        grouped(columns)
                    ));
                }
                if table
                    .rows
                    .iter()
                    .chain([&table.header])
                    .flatten()
                    .any(|cell| cell_width(cell) > MAX_CELL_CHARS)
                {
                    notes.push("Long cells are cut; the text view has them whole.".to_string());
                }
            }
            FilePreview::Archive(archive) => {
                if archive.truncated {
                    notes.push(format!(
                        "Showing the first {} of at least {} entries.",
                        grouped(archive.entries.len()),
                        grouped(archive.total_entries)
                    ));
                }
                let unsafe_paths = archive.entries.iter().filter(|e| e.unsafe_path).count();
                if unsafe_paths > 0 {
                    notes.push(format!(
                        "{} would unpack outside the folder it is unpacked in.",
                        plural(unsafe_paths, "entry", "entries")
                    ));
                }
            }
            FilePreview::Notebook(notebook) if notebook.truncated => notes.push(format!(
                "Showing the first {} of at least {} cells, or some outputs are cut.",
                grouped(notebook.cells.len()),
                grouped(notebook.total_cells)
            )),
            _ => {}
        }
        notes
    }

    fn table_row(
        &self,
        cells: &[String],
        header: bool,
        palette: &Palette,
        id: usize,
    ) -> gpui::Stateful<gpui::Div> {
        div()
            .id(id)
            .role(Role::Row)
            .h(LINE_HEIGHT + px(4.))
            .min_w_full()
            .flex()
            .border_b_1()
            .border_color(palette.border)
            .when(header, |this| {
                this.bg(palette.surface).font_weight(gpui::FontWeight::BOLD)
            })
            .children(self.widths.iter().enumerate().map(|(column, width)| {
                let cell = cells.get(column).map_or("", String::as_str);
                let mut text: String = cell
                    .chars()
                    .take(MAX_CELL_CHARS)
                    .map(|c| if c.is_control() { ' ' } else { c })
                    .collect();
                if cell_width(cell) > MAX_CELL_CHARS {
                    text.push('\u{2026}');
                }
                div()
                    .id(column)
                    .w(*width)
                    .flex_none()
                    .px(px(8.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .border_r_1()
                    .border_color(palette.border)
                    .role(if header {
                        Role::ColumnHeader
                    } else {
                        Role::Cell
                    })
                    .child(text)
            }))
    }

    fn draw_table(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        _: &mut Context<Self>,
    ) -> Vec<gpui::Stateful<gpui::Div>> {
        let palette = Palette::of(window);
        let preview = self.preview.clone();
        let FilePreview::Table(table) = &*preview else {
            return Vec::new();
        };
        range
            .map(|row| self.table_row(&table.rows[row], false, &palette, row + 1))
            .collect()
    }

    fn draw_archive(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        _: &mut Context<Self>,
    ) -> Vec<gpui::Div> {
        let palette = Palette::of(window);
        let FilePreview::Archive(ArchivePreview { entries, .. }) = &*self.preview else {
            return Vec::new();
        };
        range
            .map(|row| {
                let entry = &entries[row];
                div()
                    .h(LINE_HEIGHT)
                    .px(px(10.))
                    .flex()
                    .gap(px(12.))
                    .whitespace_nowrap()
                    .text_color(if entry.unsafe_path {
                        palette.danger
                    } else if entry.is_dir {
                        palette.muted
                    } else {
                        palette.text
                    })
                    .child(
                        div()
                            .w(px(80.))
                            .flex_none()
                            .text_color(palette.muted)
                            .child(if entry.is_dir {
                                String::new()
                            } else {
                                human_size(entry.size)
                            }),
                    )
                    .child(
                        entry
                            .path
                            .chars()
                            .map(|c| if c.is_control() { '\u{fffd}' } else { c })
                            .collect::<String>(),
                    )
            })
            .collect()
    }

    fn draw_cell(&mut self, at: usize, window: &mut Window, _: &mut Context<Self>) -> AnyElement {
        let palette = Palette::of(window);
        let FilePreview::Notebook(notebook) = &*self.preview else {
            return div().into_any_element();
        };
        let Some(cell) = notebook.cells.get(at) else {
            return div().into_any_element();
        };
        let label = match (cell.cell_type.as_str(), cell.execution_count) {
            ("code", Some(count)) => format!("In [{count}]"),
            ("code", None) => "In [ ]".to_string(),
            (kind, _) => kind.to_string(),
        };
        let lines = |text: &str| {
            text.lines()
                .map(|line| SharedString::from(super::text::DrawnLine::new(line).text))
                .map(|line| {
                    // An empty div has no height, and the blank line would go.
                    div().min_h(LINE_HEIGHT).child(line)
                })
                .collect::<Vec<_>>()
        };
        div()
            .w_full()
            .p(px(10.))
            .flex()
            .flex_col()
            .gap(px(6.))
            .border_b_1()
            .border_color(palette.border)
            .child(div().text_color(palette.muted).child(label))
            .child(
                div()
                    .p(px(8.))
                    .rounded(px(4.))
                    .when(cell.cell_type == "code", |this| this.bg(palette.surface))
                    .children(lines(&cell.source)),
            )
            .children(cell.outputs.iter().enumerate().map(|(index, output)| {
                let picture = self
                    .pictures
                    .get(at)
                    .and_then(|outputs| outputs.get(index))
                    .cloned()
                    .flatten();
                match (output.output_type.as_str(), picture) {
                    (_, Some(picture)) => div().child(img(picture).max_w_full()).into_any_element(),
                    ("image", None) => div()
                        .text_color(palette.muted)
                        .child(format!(
                            "A picture of type {} that cannot be drawn here.",
                            output.mime
                        ))
                        .into_any_element(),
                    (kind, None) => div()
                        .px(px(8.))
                        .text_color(match kind {
                            "error" => palette.danger,
                            "omitted" => palette.muted,
                            _ => palette.text,
                        })
                        .children(lines(&output.data))
                        .into_any_element(),
                }
            }))
            .into_any_element()
    }
}

impl Render for PreviewPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(window);
        let notes = self.notes();
        let preview = self.preview.clone();
        let (label, body) = match &*preview {
            FilePreview::Table(table) => {
                let header = self.table_row(&table.header, true, &palette, 0);
                let left = self.scroll.0.borrow().base_handle.offset().x;
                let width = self
                    .widths
                    .iter()
                    .fold(Pixels::ZERO, |sum, width| sum + *width);
                (
                    format!(
                        "Table, {} and {}",
                        plural(table.total_rows, "row", "rows"),
                        plural(self.widths.len(), "column", "columns")
                    ),
                    div()
                        .id("table")
                        .role(Role::Table)
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        // The header follows the rows sideways.
                        .child(div().flex_none().w(width).ml(left).child(header))
                        .child(
                            uniform_list(
                                "table-rows",
                                table.rows.len(),
                                cx.processor(Self::draw_table),
                            )
                            .track_scroll(&self.scroll)
                            .with_horizontal_sizing_behavior(
                                ListHorizontalSizingBehavior::Unconstrained,
                            )
                            .flex_1(),
                        )
                        .into_any_element(),
                )
            }
            FilePreview::Archive(archive) => (
                format!(
                    "{} archive, {}",
                    archive.format,
                    plural(archive.total_entries, "entry", "entries")
                ),
                uniform_list(
                    "archive-entries",
                    archive.entries.len(),
                    cx.processor(Self::draw_archive),
                )
                .track_scroll(&self.scroll)
                .flex_1()
                .into_any_element(),
            ),
            FilePreview::Notebook(notebook) => (
                format!(
                    "Notebook, {}, {}",
                    plural(notebook.total_cells, "cell", "cells"),
                    notebook.language
                ),
                list(self.cells.clone(), cx.processor(Self::draw_cell))
                    .flex_1()
                    .into_any_element(),
            ),
            FilePreview::Unreadable { reason } => (
                "No preview".to_string(),
                placeholder(format!("This file has no preview. {reason}"), &palette)
                    .into_any_element(),
            ),
            FilePreview::None => (
                "No preview".to_string(),
                placeholder("This file has no preview.", &palette).into_any_element(),
            ),
        };
        div()
            .id("preview-pane")
            .debug_selector(|| "preview-pane".to_string())
            .role(Role::Document)
            .aria_label(label.clone())
            .size_full()
            .flex()
            .flex_col()
            .font_family(CODE_FONT)
            .text_size(FONT_SIZE)
            .line_height(LINE_HEIGHT)
            .child(banner("preview-summary", palette.muted, &palette).child(label))
            .children((!notes.is_empty()).then(|| {
                banner("preview-notes", palette.warn, &palette)
                    .role(Role::Status)
                    .aria_label(notes.join(" "))
                    .children(notes)
            }))
            .child(body)
    }
}
