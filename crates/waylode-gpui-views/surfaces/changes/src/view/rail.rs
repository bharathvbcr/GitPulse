// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The list of files beside a diff, with the history and the turns in its
//! other tabs. Ported from `DiffFileRail.svelte`.

use std::collections::HashMap;

use gpui::{
    div, prelude::*, px, uniform_list, AnyElement, Context, FontWeight, KeyDownEvent, MouseButton,
    MouseDownEvent, Role, ScrollStrategy, SharedString, Stateful, Window,
};
use waylode_gpui_views::kit::format::plural;
use waylode_gpui_views::kit::theme::{CODE_FONT, TEXT_META, TEXT_MICRO};
use waylode_gpui_views::kit::widgets::{
    caption, empty, icon_button, list_row, loading, segment, segments, tip, toggle_chip, Tone,
};
use waylode_gpui_views::kit::{icon, Icon, Theme};

use super::ChangesView;
use crate::model::file_rail::{churn_label, commit_rail, worktree_rail, RailEntry, RailSource};
use crate::model::history_rail::{compare_label, RailState, RailTab};
use crate::model::rail_rows::{build_rail_rows, RailMode, RailRow};
use crate::model::selection::Selection;

pub(super) const WIDTH: f32 = 248.;
const MIN_WIDTH: f32 = 180.;
const MAX_WIDTH: f32 = 520.;

fn status_tone(code: &str) -> Tone {
    match code.chars().next() {
        Some('A') => Tone::Ok,
        Some('D') => Tone::Danger,
        Some('R' | 'C') => Tone::Info,
        Some('M') => Tone::Warn,
        _ => Tone::Muted,
    }
}

impl ChangesView {
    /// Lays out the files again after the change, the filter or the marks did.
    pub(super) fn lay_out_rail(&mut self, cx: &mut Context<Self>) {
        let source = match &self.selection {
            Selection::Nothing | Selection::File { .. } => RailSource::Worktree,
            Selection::Commit { .. } => RailSource::Commit,
            Selection::Compare { .. } => RailSource::Compare,
            Selection::Range { .. } => RailSource::Range,
            Selection::Stash { .. } => RailSource::Stash,
        };
        self.rail = if source == RailSource::Worktree {
            worktree_rail(self.statuses.value().map_or(&[], Vec::as_slice))
        } else {
            let files = self.files.value();
            commit_rail(
                source,
                files.map(|files| files.files.as_slice()),
                files.is_some_and(|files| files.truncated),
                files.map_or(0, |files| files.total),
            )
        };
        let query = self.rail_filter.read(cx).text().to_string();
        let viewed = self.viewed_paths();
        let hides = self.collapse_viewed;
        let entries: Vec<RailEntry> = self
            .rail
            .entries
            .iter()
            .filter(|entry| !(hides && viewed.contains(&entry.path)))
            .cloned()
            .collect();
        self.rail_rows = build_rail_rows(&entries, self.rail_mode, &query, &self.rail_collapsed);
        let active = self.active_row();
        if active != self.rail_cursor {
            self.rail_cursor = active;
            if let Some(row) = active {
                self.rail_scroll
                    .scroll_to_item(row, ScrollStrategy::Nearest);
            }
        }
        let (shown, base) = match &self.selection {
            Selection::Commit { oid, .. } | Selection::Stash { oid, .. } => {
                (Some(oid.clone()), None)
            }
            Selection::Compare { base, target, .. } => (Some(target.clone()), Some(base.clone())),
            _ => (None, None),
        };
        self.history
            .update(cx, |history, cx| history.set_selection(shown, base, cx));
        self.read_blast(cx);
        cx.notify();
    }

    fn active_row(&self) -> Option<usize> {
        let worktree = self.rail.source == RailSource::Worktree;
        self.rail_rows
            .active(self.selection.path(), self.selection.is_staged(), worktree)
    }

    pub(super) fn viewed_paths(&self) -> std::collections::HashSet<String> {
        self.viewed.viewed(&self.selection.viewed_scope(&self.repo))
    }

    /// Opens a file of the change on screen.
    pub(super) fn open_entry(&mut self, entry: &RailEntry, cx: &mut Context<Self>) {
        let selection = match self.selection {
            Selection::Nothing | Selection::File { .. } => Selection::File {
                path: entry.path.clone(),
                staged: entry.is_staged,
            },
            _ => self.selection.with_path(Some(entry.path.clone())),
        };
        self.set_selection(selection, cx);
    }

    pub(super) fn set_rail_width(&mut self, width: f32, cx: &mut Context<Self>) {
        self.rail_width = width.round().clamp(MIN_WIDTH, MAX_WIDTH);
        let width = self.rail_width;
        self.history
            .update(cx, |history, cx| history.set_width(width, cx));
        cx.notify();
    }

    fn press_row(&mut self, row: usize, cx: &mut Context<Self>) {
        match self.rail_rows.rows.get(row).cloned() {
            Some(RailRow::File(file)) => self.open_entry(&file.entry, cx),
            Some(RailRow::Dir(dir)) => {
                if !self.rail_collapsed.remove(&dir.path) {
                    self.rail_collapsed.insert(dir.path);
                }
                self.lay_out_rail(cx);
                // The cursor stays on the directory, not on the open file.
                self.rail_cursor = Some(row);
            }
            None => {}
        }
    }

    fn on_rail_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        let last = self.rail_rows.rows.len().saturating_sub(1);
        let at = self.rail_cursor.unwrap_or(0).min(last);
        let to = match event.keystroke.key.as_str() {
            "down" => self.rail_cursor.map_or(0, |at| (at + 1).min(last)),
            "up" => at.saturating_sub(1),
            "pagedown" => (at + 12).min(last),
            "pageup" => at.saturating_sub(12),
            "home" => 0,
            "end" => last,
            "enter" | "space" => {
                cx.stop_propagation();
                return self.press_row(at, cx);
            }
            "left" | "right" => {
                let open = event.keystroke.key == "right";
                if let Some(RailRow::Dir(dir)) = self.rail_rows.rows.get(at) {
                    if self.rail_collapsed.contains(&dir.path) == open {
                        self.press_row(at, cx);
                    }
                }
                cx.stop_propagation();
                return;
            }
            _ => return,
        };
        cx.stop_propagation();
        self.rail_cursor = Some(to);
        self.rail_scroll.scroll_to_item(to, ScrollStrategy::Nearest);
        cx.notify();
    }

    pub(super) fn render_handle(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = theme.accent;
        div()
            .id("rail-resize")
            .debug_selector(|| "rail-resize".into())
            .role(Role::Splitter)
            .aria_label("Resize the file list")
            .aria_numeric_value(self.rail_width.into())
            .aria_min_numeric_value(MIN_WIDTH.into())
            .aria_max_numeric_value(MAX_WIDTH.into())
            .focusable()
            .tab_stop(true)
            .flex_none()
            .w(px(5.))
            .h_full()
            .border_r_1()
            .border_color(theme.border)
            .cursor_col_resize()
            .hover(move |style| style.bg(accent.opacity(0.25)))
            .focus_visible(move |style| style.bg(accent))
            .when(self.resizing.is_some(), |this| this.bg(accent.opacity(0.4)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, _| {
                    this.resizing = Some((f32::from(event.position.x), this.rail_width));
                }),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                let step = if event.keystroke.modifiers.shift {
                    40.
                } else {
                    12.
                };
                let width = match event.keystroke.key.as_str() {
                    "left" => this.rail_width - step,
                    "right" => this.rail_width + step,
                    "home" => MIN_WIDTH,
                    "end" => MAX_WIDTH,
                    _ => return,
                };
                cx.stop_propagation();
                this.set_rail_width(width, cx);
            }))
    }

    pub(super) fn render_rail(
        &mut self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tab = self.rail_state.tab;
        let tabs = [
            (
                "rail-files",
                "Files",
                RailTab::Files,
                "Files in this change",
            ),
            (
                "rail-history",
                "History",
                RailTab::History,
                "Commit history — pick or compare commits (Alt+H)",
            ),
            (
                "rail-turns",
                "Turns",
                RailTab::Turns,
                "Agent turn checkpoints (Alt+T)",
            ),
        ];
        let count = self.rail.entries.len();
        let mut bar = segments("rail-tabs", "File rail", theme);
        for (id, name, to, hint) in tabs {
            let label: SharedString = if to == RailTab::Files {
                format!("{name} {count}").into()
            } else {
                name.into()
            };
            bar = bar.child(
                segment(id, label, tab == to, theme)
                    .px(px(7.))
                    .text_size(TEXT_MICRO)
                    .tooltip(tip(hint))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let state = RailState {
                            open: true,
                            tab: to,
                        };
                        this.show_tab(state, window, cx);
                    })),
            );
        }
        let head = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .p(px(6.))
            .child(bar)
            .child(
                icon_button(
                    "rail-hide",
                    Icon::PanelLeftClose,
                    "Hide the file list",
                    theme,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.rail_state.open = false;
                    cx.notify();
                })),
            );
        let body: AnyElement = match tab {
            RailTab::History => self.history.clone().into_any_element(),
            RailTab::Turns => match &self.turns {
                Some(turns) => turns.clone().into_any_element(),
                None => div().into_any_element(),
            },
            RailTab::Files => self.render_files(theme, window, cx).into_any_element(),
        };
        div()
            .id("rail")
            .debug_selector(|| "rail".into())
            .role(Role::Complementary)
            .aria_label("Files in this diff")
            .flex()
            .flex_col()
            .flex_none()
            .min_h_0()
            .w(px(self.rail_width))
            .bg(theme.surface)
            .child(head)
            .child(self.render_change_line(theme, cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(body),
            )
    }

    fn render_change_line(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let comparing = match &self.selection {
            Selection::Compare { base, target, .. } => Some(compare_label(base, target)),
            _ => None,
        };
        let label = match &comparing {
            Some(pair) => format!("Comparing {pair}"),
            None => self.change_label(),
        };
        let shape = if comparing.is_some() {
            Icon::GitCompareArrows
        } else {
            Icon::GitCommitHorizontal
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .px(px(10.))
            .pb(px(4.))
            .text_size(TEXT_META)
            .child(icon(shape, px(11.), theme.accent))
            .child(
                div()
                    .id("rail-change")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(theme.muted)
                    .tooltip(tip(label.clone()))
                    .child(label),
            )
            .when(comparing.is_some(), |this| {
                this.child(
                    icon_button(
                        "rail-exit-compare",
                        Icon::X,
                        "Stop comparing and show the newer commit alone",
                        theme,
                    )
                    .size(px(18.))
                    .on_click(cx.listener(|this, _, _, cx| this.exit_compare(cx))),
                )
            })
    }

    fn render_files(
        &mut self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let heading = match self.rail.source {
            RailSource::Commit => "Commit files",
            RailSource::Compare => "Compared files",
            RailSource::Range => "Range files",
            RailSource::Stash => "Stashed files",
            RailSource::Worktree | RailSource::None => "Changed files",
        };
        let viewed = self.viewed_paths();
        let viewed_count = self
            .rail
            .entries
            .iter()
            .filter(|entry| viewed.contains(&entry.path))
            .count();
        let query = self.rail_filter.read(cx).text().to_string();
        let layout = |id: &'static str, shape: Icon, mode: RailMode, name: &'static str| {
            let on = self.rail_mode == mode;
            icon_button(id, shape, name, theme)
                .size(px(20.))
                .aria_selected(on)
                .when(on, |this| this.bg(theme.selection))
        };
        let tools = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .px(px(10.))
            .py(px(3.))
            .child(
                div()
                    .flex_1()
                    .text_size(TEXT_META)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(heading),
            )
            .when(viewed_count > 0 || self.collapse_viewed, |this| {
                let on = self.collapse_viewed;
                let label = if on {
                    format!("Show viewed ({viewed_count})")
                } else {
                    "Collapse all viewed".to_string()
                };
                this.child(
                    toggle_chip("rail-collapse-viewed", label, on, theme).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.collapse_viewed = !this.collapse_viewed;
                            this.lay_out_rail(cx);
                        },
                    )),
                )
            })
            .child(
                layout("rail-list", Icon::Rows3, RailMode::List, "Flat list view").on_click(
                    cx.listener(|this, _, _, cx| {
                        this.rail_mode = RailMode::List;
                        this.lay_out_rail(cx);
                    }),
                ),
            )
            .child(
                layout(
                    "rail-tree",
                    Icon::ListTree,
                    RailMode::Tree,
                    "Directory tree view",
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.rail_mode = RailMode::Tree;
                    this.lay_out_rail(cx);
                })),
            );
        let filter = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(4.))
            .px(px(8.))
            .py(px(3.))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                let filter = this.rail_filter.clone();
                if event.keystroke.key == "escape" && !filter.read(cx).is_empty() {
                    cx.stop_propagation();
                    filter.update(cx, |filter, cx| filter.set_text("", cx));
                    this.lay_out_rail(cx);
                }
            }))
            .child(div().flex_1().min_w_0().child(self.rail_filter.clone()))
            .when(!query.is_empty(), |this| {
                this.child(
                    icon_button("rail-clear-filter", Icon::X, "Clear the filter", theme).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.rail_filter
                                .update(cx, |filter, cx| filter.set_text("", cx));
                            this.lay_out_rail(cx);
                        }),
                    ),
                )
            });
        let notes = [
            (self.rail.truncation_note(), theme.warn),
            (self.rail_rows.filter_note(&query), theme.muted),
        ];
        let busy = match self.selection {
            Selection::Nothing | Selection::File { .. } => self.statuses.is_loading(),
            _ => self.files.is_loading(),
        };
        let list = if !self.rail_rows.rows.is_empty() {
            self.render_list(theme, window, cx).into_any_element()
        } else if self.rail.entries.is_empty() && busy {
            loading("rail-loading", "Reading the files…", theme, cx).into_any_element()
        } else if self.rail.entries.is_empty() && self.files_error().is_some() {
            // The notice above says why there is no list.
            div().into_any_element()
        } else if self.rail.entries.is_empty() {
            empty("rail-empty", "No files in this change.", "", theme).into_any_element()
        } else {
            let text = if query.trim().is_empty() {
                "Every file is marked viewed."
            } else {
                "No file matches the filter."
            };
            caption(text, theme).p(px(10.)).into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(tools)
            .child(filter)
            .children(
                notes
                    .into_iter()
                    .filter(|(note, _)| !note.is_empty())
                    .map(|(note, ink)| {
                        div()
                            .flex_none()
                            .px(px(10.))
                            .py(px(3.))
                            .text_size(TEXT_META)
                            .text_color(ink)
                            .child(note)
                    }),
            )
            .child(list)
    }

    fn render_list(
        &mut self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let accent = theme.accent;
        let rows = self.rail_rows.rows.len();
        let focused = self.rail_focus.is_focused(window);
        div()
            .id("rail-list-box")
            .debug_selector(|| "rail-list-box".into())
            .role(Role::ListBox)
            .aria_label("Files")
            .track_focus(&self.rail_focus)
            .flex_1()
            .min_h_0()
            .border_1()
            .border_color(gpui::transparent_black())
            .focus_visible(move |style| style.border_color(accent))
            .on_key_down(cx.listener(Self::on_rail_key))
            .child(
                uniform_list(
                    "rail-rows",
                    rows,
                    cx.processor(move |this, range: std::ops::Range<usize>, window, cx| {
                        let theme = Theme::of(window, cx);
                        let viewed = this.viewed_paths();
                        let scope = this.selection.comment_scope(&this.repo);
                        let mut counts: HashMap<String, usize> = HashMap::new();
                        for comment in this.comments.in_scope(&scope) {
                            *counts.entry(comment.file_path.clone()).or_default() += 1;
                        }
                        let active = this.active_row();
                        range
                            .filter(|row| *row < this.rail_rows.rows.len())
                            .map(|row| {
                                let marks = RowMarks {
                                    active: active == Some(row),
                                    cursor: focused && this.rail_cursor == Some(row),
                                    viewed: &viewed,
                                    comments: &counts,
                                };
                                this.render_rail_row(row, &marks, &theme, cx)
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.rail_scroll)
                .size_full(),
            )
    }

    fn render_rail_row(
        &self,
        at: usize,
        marks: &RowMarks,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<gpui::Div> {
        let row = &self.rail_rows.rows[at];
        let (depth, label) = match row {
            RailRow::Dir(dir) => (
                dir.depth,
                format!("{}, {}", dir.path, plural(dir.file_count, "file", "files")),
            ),
            RailRow::File(file) => {
                let entry = &file.entry;
                let mut label = format!("{} {}", entry.status_code, file.title);
                if marks.viewed.contains(&entry.path) {
                    label.push_str(", viewed");
                }
                if self.rail.source == RailSource::Worktree && entry.is_staged {
                    label.push_str(", staged");
                }
                if let Some(count) = marks.comments.get(&entry.path) {
                    label.push_str(&format!(
                        ", {}",
                        plural(*count, "review comment", "review comments")
                    ));
                }
                (file.depth, label)
            }
        };
        let base = list_row(format!("rail-row-{at}"), label, marks.active, theme)
            .w_full()
            .h(theme.row_height() - px(2.))
            .pl(px(8. + depth as f32 * 10.))
            .text_size(TEXT_META)
            .border_1()
            .border_color(if marks.cursor {
                theme.accent
            } else {
                gpui::transparent_black()
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                window.focus(&this.rail_focus, cx);
                this.rail_cursor = Some(at);
                this.press_row(at, cx);
            }));
        match row {
            RailRow::Dir(dir) => {
                let open = !self.rail_collapsed.contains(&dir.path);
                let shape = if open {
                    Icon::ChevronDown
                } else {
                    Icon::ChevronRight
                };
                base.aria_expanded(open)
                    .tooltip(tip(dir.path.clone()))
                    .child(icon(shape, px(11.), theme.muted))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(dir.name.clone()),
                    )
                    .child(caption(dir.file_count.to_string(), theme))
            }
            RailRow::File(file) => {
                let entry = &file.entry;
                let letter = entry.status_code.chars().next().unwrap_or('?');
                let churn = churn_label(entry.additions, entry.deletions);
                let count = marks.comments.get(&entry.path).copied().unwrap_or(0);
                base.tooltip(tip(file.title.clone()))
                    .child(
                        div()
                            .w(px(10.))
                            .flex_none()
                            .font_family(CODE_FONT)
                            .text_size(TEXT_MICRO)
                            .text_color(status_tone(&entry.status_code).ink(theme))
                            .child(letter.to_string()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .when(!file.dir.is_empty(), |this| {
                                this.child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(theme.muted)
                                        .child(format!("{}/", file.dir)),
                                )
                            })
                            .child(div().flex_none().child(file.name.clone())),
                    )
                    .when(marks.viewed.contains(&entry.path), |this| {
                        this.child(icon(Icon::Check, px(11.), theme.ok))
                    })
                    .when(count > 0, |this| {
                        this.child(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap(px(2.))
                                .text_size(TEXT_MICRO)
                                .text_color(theme.accent)
                                .child(icon(Icon::MessageSquare, px(9.), theme.accent))
                                .child(count.to_string()),
                        )
                    })
                    .when(
                        self.rail.source == RailSource::Worktree && entry.is_staged,
                        |this| {
                            this.child(
                                div()
                                    .flex_none()
                                    .text_size(TEXT_MICRO)
                                    .text_color(theme.ok)
                                    .child("staged"),
                            )
                        },
                    )
                    .when(!churn.is_empty(), |this| {
                        this.child(
                            div()
                                .flex_none()
                                .font_family(CODE_FONT)
                                .text_size(TEXT_MICRO)
                                .text_color(theme.muted)
                                .child(churn),
                        )
                    })
            }
        }
    }
}

struct RowMarks<'a> {
    active: bool,
    cursor: bool,
    viewed: &'a std::collections::HashSet<String>,
    comments: &'a HashMap<String, usize>,
}
