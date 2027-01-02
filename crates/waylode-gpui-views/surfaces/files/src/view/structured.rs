// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What is inside an archive, and a notebook's cells.

use std::ops::Range;
use std::sync::Arc;

use gpui::{
    div, img, list, prelude::*, px, uniform_list, AnyElement, Context, Entity, Image, ImageFormat,
    ListAlignment, ListState, Role, Window,
};
use waylode_explorer::formats::{ArchivePreview, NotebookCell, NotebookPreview};
use waylode_gpui_views::kit::format::bytes;
use waylode_gpui_views::kit::theme::{CODE_FONT, TEXT_META};
use waylode_gpui_views::kit::widgets::{
    caption, chip, empty, notice, segment, segments, toolbar, Tone,
};
use waylode_gpui_views::kit::{markdown, TextField, TextFieldEvent, Theme};

use super::keys::ViewerEvent;
use crate::model::binary::{
    archive_totals, archive_view, output_image, plain_output, visible_path, ArchiveSort,
    ArchiveTotals,
};
use crate::model::grouped;
use crate::model::markdown::resolve_link;

pub struct ArchiveView {
    archive: Arc<ArchivePreview>,
    totals: ArchiveTotals,
    filter: Entity<TextField>,
    sort: ArchiveSort,
    view: Vec<usize>,
}

impl ArchiveView {
    pub fn new(archive: Arc<ArchivePreview>, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| {
            TextField::new("archive-filter", "Filter entries", cx).placeholder("Filter entries")
        });
        cx.subscribe(&filter, |this, _, event, cx| {
            if *event == TextFieldEvent::Changed {
                this.lay_out(cx);
            }
        })
        .detach();
        let mut this = Self {
            totals: archive_totals(&archive.entries),
            archive,
            filter,
            sort: ArchiveSort::default(),
            view: Vec::new(),
        };
        this.lay_out(cx);
        this
    }

    pub fn view(&self) -> &[usize] {
        &self.view
    }

    fn lay_out(&mut self, cx: &mut Context<Self>) {
        let filter = self.filter.read(cx).text();
        self.view = archive_view(&self.archive.entries, &filter, self.sort);
        cx.notify();
    }

    fn draw_rows(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let theme = Theme::of(window, cx);
        range
            .filter_map(|row| self.view.get(row).copied())
            .map(|index| {
                let entry = &self.archive.entries[index];
                let size = if entry.is_dir {
                    "Folder".to_string()
                } else {
                    bytes(entry.size)
                };
                div()
                    .id(("entry", index))
                    .debug_selector(move || format!("archive-entry-{index}"))
                    .role(Role::ListItem)
                    .aria_label(format!("{}, {size}", visible_path(&entry.path)))
                    .h(theme.row_height())
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(10.))
                    .whitespace_nowrap()
                    .child(
                        div()
                            .w(px(80.))
                            .flex_none()
                            .text_right()
                            .text_color(theme.muted)
                            .child(size),
                    )
                    .when(entry.unsafe_path, |this| {
                        this.child(chip("Unsafe path", Tone::Danger, &theme))
                    })
                    .child(div().flex_none().child(visible_path(&entry.path)))
                    .into_any_element()
            })
            .collect()
    }
}

impl Render for ArchiveView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let filtering = !self.filter.read(cx).text().trim().is_empty();
        let totals = &self.totals;
        let sorts = [
            ("archive-sort-none", ArchiveSort::Archive, "Archive order"),
            ("archive-sort-path", ArchiveSort::Path, "Path"),
            ("archive-sort-size", ArchiveSort::Size, "Size"),
        ]
        .map(|(id, sort, label)| {
            segment(id, label, self.sort == sort, &theme).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.sort = sort;
                    this.lay_out(cx);
                },
            ))
        });
        let matching = if filtering {
            format!(", {} matching", grouped(self.view.len()))
        } else {
            String::new()
        };
        let words = format!(
            "{}{matching}, {} {}, {} unpacked",
            self.archive.format,
            grouped(totals.files),
            if totals.files == 1 { "file" } else { "files" },
            bytes(totals.bytes)
        );
        let cut = self.archive.truncated.then(|| {
            let text = format!("Showing the first {} of at least {} entries. Sizes and counts cover only the entries shown.", grouped(self.archive.entries.len()), grouped(self.archive.total_entries));
            notice("archive-truncated", text, Tone::Warn, &theme)
        });
        let risky = (totals.unsafe_paths > 0).then(|| {
            let what = if totals.unsafe_paths == 1 {
                "entry names a path"
            } else {
                "entries name paths"
            };
            let text = format!("{} {what} outside the folder this would unpack into. Check them before you unpack this file.", grouped(totals.unsafe_paths));
            notice("archive-unsafe", text, Tone::Danger, &theme)
        });
        let body = if self.view.is_empty() {
            let text = if filtering {
                "No entries match this filter."
            } else {
                "This archive is empty."
            };
            empty("archive-empty", text, "", &theme).into_any_element()
        } else {
            uniform_list(
                "archive-rows",
                self.view.len(),
                cx.processor(Self::draw_rows),
            )
            .with_horizontal_sizing_behavior(gpui::ListHorizontalSizingBehavior::Unconstrained)
            .flex_1()
            .into_any_element()
        };
        div()
            .id("archive")
            .debug_selector(|| "archive".into())
            .role(Role::Region)
            .aria_label("Contents of the archive")
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .child(
                toolbar(&theme)
                    .flex_wrap()
                    .child(div().w(px(200.)).child(self.filter.clone()))
                    .child(segments("archive-sort", "Sort entries by", &theme).children(sorts))
                    .child(
                        div()
                            .id("archive-count")
                            .debug_selector(|| "archive-count".into())
                            .role(Role::Status)
                            .aria_label(words.clone())
                            .child(caption(words, &theme)),
                    ),
            )
            .children(cut)
            .children(risky)
            .child(body)
    }
}

enum Output {
    Picture(Arc<Image>),
    Text { text: String, is_error: bool },
    Omitted(String),
}

struct Cell {
    /// `None` for prose.
    label: Option<String>,
    source: String,
    prose: Vec<markdown::Block>,
    outputs: Vec<Output>,
}

fn cell(cell: &NotebookCell) -> Cell {
    let is_prose = cell.cell_type == "markdown";
    let label = match (cell.cell_type.as_str(), cell.execution_count) {
        ("code", Some(count)) => format!("[{count}]"),
        ("code", None) => "[ ]".into(),
        _ => "Raw".into(),
    };
    let outputs = cell.outputs.iter().map(|output| {
        let picture = output_image(output).and_then(|(mime, bytes)| {
            let format = ImageFormat::from_mime_type(&mime)?;
            Some(Arc::new(Image::from_bytes(format, bytes)))
        });
        match (picture, output.output_type.as_str()) {
            (Some(picture), _) => Output::Picture(picture),
            (None, kind @ ("text" | "error")) => Output::Text {
                text: plain_output(&output.data),
                is_error: kind == "error",
            },
            _ => {
                let why = if output.data.is_empty() || output.output_type == "image" {
                    "This output is not shown."
                } else {
                    &output.data
                };
                let mime = match output.mime.as_str() {
                    "" => String::new(),
                    mime => format!(" ({mime})"),
                };
                Output::Omitted(format!("{why}{mime}"))
            }
        }
    });
    Cell {
        label: (!is_prose).then_some(label),
        source: cell.source.clone(),
        prose: if is_prose {
            markdown::parse(&cell.source).0
        } else {
            Vec::new()
        },
        outputs: outputs.collect(),
    }
}

pub struct NotebookView {
    path: String,
    summary: String,
    note: Option<String>,
    cells: Vec<Cell>,
    list: ListState,
}

impl gpui::EventEmitter<ViewerEvent> for NotebookView {}

impl NotebookView {
    pub fn new(path: String, notebook: &NotebookPreview) -> Self {
        let (shown, total) = (notebook.cells.len(), notebook.total_cells);
        let note = notebook.truncated.then(|| {
            let what = if shown < total {
                format!(
                    "Showing the first {} of {} cells. Some content may be shortened.",
                    grouped(shown),
                    grouped(total)
                )
            } else {
                "This notebook is large, so some content is shortened.".to_string()
            };
            format!("{what} The source has all of it.")
        });
        let what = if total == 1 { "cell" } else { "cells" };
        let language = match notebook.language.as_str() {
            "" => String::new(),
            language => format!(", {language}"),
        };
        Self {
            path,
            summary: format!("{} {what}{language}", grouped(total)),
            note,
            cells: notebook.cells.iter().map(cell).collect(),
            list: ListState::new(shown, ListAlignment::Top, px(600.)),
        }
    }

    fn draw_cell(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(window, cx);
        let cell = &self.cells[at];
        let text = |id: String, text: &str| {
            div()
                .id(id)
                .max_h(px(420.))
                .overflow_scroll()
                .p(px(8.))
                .rounded(px(6.))
                .font_family(CODE_FONT)
                .text_size(TEXT_META)
                .whitespace_nowrap()
                .children(text.split('\n').map(|line| {
                    let line = line.trim_end_matches('\r').replace('\t', "    ");
                    div().min_h(px(16.)).child(line)
                }))
        };
        let source = match &cell.label {
            None => {
                let (weak, path) = (cx.weak_entity(), self.path.clone());
                markdown::render(
                    format!("cell-{at}"),
                    &cell.prose,
                    &theme,
                    move |href, _, cx| {
                        let action = resolve_link(href, Some(&path));
                        let _ = weak.update(cx, |_, cx| cx.emit(ViewerEvent::Follow(action)));
                    },
                )
                .into_any_element()
            }
            Some(label) => div()
                .flex()
                .gap(px(8.))
                .child(
                    div()
                        .w(px(44.))
                        .flex_none()
                        .pt(px(8.))
                        .text_color(theme.muted)
                        .text_size(TEXT_META)
                        .child(label.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(text(format!("source-{at}"), &cell.source).bg(theme.surface)),
                )
                .into_any_element(),
        };
        let outputs = cell
            .outputs
            .iter()
            .enumerate()
            .map(|(i, output)| match output {
                Output::Picture(picture) => img(picture.clone())
                    .id(("output", i))
                    .role(Role::Image)
                    .aria_label(format!("Output of cell {}", at + 1))
                    .max_w_full()
                    .into_any_element(),
                Output::Text { text: it, is_error } => text(format!("output-{at}-{i}"), it)
                    .when(*is_error, |this| this.text_color(theme.danger))
                    .into_any_element(),
                Output::Omitted(why) => caption(why.clone(), &theme).into_any_element(),
            });
        div()
            .id(("cell", at))
            .debug_selector(move || format!("notebook-cell-{at}"))
            .role(Role::Region)
            .aria_label(format!("Cell {}", at + 1))
            .flex()
            .flex_col()
            .gap(px(6.))
            .px(px(14.))
            .py(px(8.))
            .child(source)
            .children(outputs)
            .into_any_element()
    }
}

impl Render for NotebookView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        div()
            .id("notebook")
            .debug_selector(|| "notebook".into())
            .role(Role::Document)
            .aria_label("Notebook")
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .child(
                toolbar(&theme).child(
                    div()
                        .id("notebook-summary")
                        .debug_selector(|| "notebook-summary".into())
                        .role(Role::Status)
                        .aria_label(self.summary.clone())
                        .child(caption(self.summary.clone(), &theme)),
                ),
            )
            .children(
                self.note
                    .clone()
                    .map(|it| notice("notebook-truncated", it, Tone::Warn, &theme)),
            )
            .child(list(self.list.clone(), cx.processor(Self::draw_cell)).flex_1())
    }
}
