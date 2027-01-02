// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Search inside files: the form, and the hits under it.

use std::sync::atomic::{AtomicU64, Ordering};

use gpui::{
    div, list, prelude::*, px, AnyElement, App, Context, Entity, EventEmitter, FocusHandle,
    Focusable, HighlightStyle, ListAlignment, ListState, Role, StyledText, Window,
};
use waylode_gpui_views::kit::load::Turn;
use waylode_gpui_views::kit::theme::{CODE_FONT, TEXT_META};
use waylode_gpui_views::kit::widgets::{
    button, caption, checkbox, disabled_button, empty, failure, loading, row_id, Tone,
};
use waylode_gpui_views::kit::{Load, TextField, TextFieldEvent, Theme};

use super::actions::Host;
use super::{ask, pressable};
use crate::model::search::{describe_report, group_by_file, SearchForm};
use crate::wire::{ContentMatch, ContentSearchReport};

const FILTER_HINT: &str =
    "Separate with commas. A name matches anywhere; a path with a slash starts at the repository root.";

/// A hit was pressed. `line` is missing for a file, and for a hit in another
/// revision, whose lines are not those of the file on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenHit {
    pub path: String,
    pub line: Option<usize>,
    pub column: Option<usize>,
}

enum Row {
    File { path: String, count: usize },
    Hit(usize),
}

pub struct SearchPanel {
    host: Host,
    focus: FocusHandle,
    form: SearchForm,
    revision: Entity<TextField>,
    only_in: Entity<TextField>,
    not_in: Entity<TextField>,
    report: Load<(SearchForm, ContentSearchReport)>,
    rows: Vec<Row>,
    list: ListState,
    turn: Turn,
    /// Names the search that is running, to cancel it.
    token: Option<String>,
}

impl EventEmitter<OpenHit> for SearchPanel {}

impl Focusable for SearchPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl SearchPanel {
    pub fn new(host: Host, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let field = |id, label, hint: &'static str, cx: &mut Context<Self>| {
            let field = cx.new(|cx| TextField::new(id, label, cx).placeholder(hint));
            cx.subscribe_in(&field, window, |this, _, event, _, cx| {
                if *event == TextFieldEvent::Submitted {
                    this.run(cx);
                }
            })
            .detach();
            field
        };
        Self {
            revision: field(
                "search-revision",
                "Revision to search",
                "Revision (optional)",
                cx,
            ),
            only_in: field("search-only", "Paths to include", "Only in (src, *.ts)", cx),
            not_in: field("search-not", "Paths to exclude", "Not in", cx),
            host,
            focus: cx.focus_handle(),
            form: SearchForm::default(),
            report: Load::Idle,
            rows: Vec::new(),
            list: ListState::new(0, ListAlignment::Top, px(300.)),
            turn: Turn::default(),
            token: None,
        }
    }

    pub fn pattern(&self) -> &str {
        &self.form.pattern
    }

    pub fn set_pattern(&mut self, pattern: &str, cx: &mut Context<Self>) {
        if self.form.pattern != pattern {
            self.form.pattern = pattern.into();
            cx.notify();
        }
    }

    pub fn report(&self) -> Option<&ContentSearchReport> {
        self.report.value().map(|it| &it.1)
    }

    /// Searches with what is typed now. A search that runs is stopped first.
    pub fn run(&mut self, cx: &mut Context<Self>) {
        if self.form.pattern.is_empty() {
            return;
        }
        self.cancel(cx);
        self.form.revision = self.revision.read(cx).text();
        self.form.only_in = self.only_in.read(cx).text();
        self.form.not_in = self.not_in.read(cx).text();
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let token = format!("files-search-{}", NEXT.fetch_add(1, Ordering::Relaxed));
        self.token = Some(token.clone());
        let turn = self.turn.next();
        self.report.start();
        let (host, form) = (self.host.clone(), self.form.clone());
        ask(
            cx,
            move || {
                let found = host.files.search_content(
                    &host.root_text(),
                    &form.pattern,
                    &form.options(),
                    &token,
                );
                found.map(|it| (form, it))
            },
            move |this, answer, cx| {
                if !this.turn.is_current(turn) {
                    return;
                }
                this.token = None;
                let failed = answer.is_err();
                this.report.finish(answer);
                if failed {
                    // Old hits under a failure would read as its answer.
                    let why = this.report.error().unwrap_or_default().to_string();
                    this.report = Load::default();
                    this.report.finish(Err(why));
                }
                this.lay_out();
                cx.notify();
            },
        );
        cx.notify();
    }

    fn lay_out(&mut self) {
        self.rows.clear();
        if let Some((_, report)) = self.report.value() {
            for group in group_by_file(report) {
                self.rows.push(Row::File {
                    path: group.path,
                    count: group.matches.len(),
                });
                self.rows.extend(group.matches.into_iter().map(Row::Hit));
            }
        }
        self.list.reset(self.rows.len());
    }

    /// Asks the host to stop. What it found so far still comes back.
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        if let Some(token) = self.token.take() {
            let host = self.host.clone();
            ask(cx, move || host.files.cancel(&token), |_, _, _| {});
        }
    }

    fn open(&self, path: String, hit: Option<&ContentMatch>, cx: &mut Context<Self>) {
        let other = self.report().is_some_and(|it| it.revision.is_some());
        let hit = hit.filter(|_| !other);
        cx.emit(OpenHit {
            path,
            line: hit.map(|it| it.line as usize),
            column: hit.map(|it| it.column as usize),
        });
    }

    fn draw_row(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(window, cx);
        let Some((form, report)) = self.report.value() else {
            return div().into_any_element();
        };
        match &self.rows[at] {
            Row::File { path, count } => {
                let open = path.clone();
                pressable(row_id("search-file", path), format!("Open {path}"), &theme)
                    .mt(px(6.))
                    .text_color(theme.accent)
                    .child(div().min_w_0().truncate().child(path.clone()))
                    .child(caption(format!("({count})"), &theme))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open(open.clone(), None, cx);
                    }))
                    .into_any_element()
            }
            Row::Hit(index) => {
                let hit = report.matches[*index].clone();
                let style = HighlightStyle {
                    background_color: Some(theme.warn.opacity(0.3)),
                    ..Default::default()
                };
                let marks = form.marks(&hit.text).into_iter().map(|it| (it, style));
                let text: String = hit
                    .text
                    .chars()
                    .map(|it| if it == '\t' { ' ' } else { it })
                    .collect();
                let text = format!("{text}{}", if hit.text_clipped { " …" } else { "" });
                pressable(
                    row_id("search-hit", index),
                    format!("{} line {}", hit.path, hit.line),
                    &theme,
                )
                .font_family(CODE_FONT)
                .text_size(TEXT_META)
                .child(
                    div()
                        .w(px(38.))
                        .flex_none()
                        .text_right()
                        .text_color(theme.muted)
                        .child(hit.line.to_string()),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .child(StyledText::new(text).with_highlights(marks.collect::<Vec<_>>())),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.open(hit.path.clone(), Some(&hit), cx);
                }))
                .into_any_element()
            }
        }
    }

    fn draw_form(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let choice = |id, label, on: bool, cx: &mut Context<Self>, set: fn(&mut SearchForm)| {
            checkbox(id, label, Some(on), theme).on_click(cx.listener(move |this, _, _, cx| {
                set(&mut this.form);
                cx.notify();
            }))
        };
        let run = if self.token.is_some() {
            button("search-cancel", "Cancel", Tone::Neutral, theme)
                .on_click(cx.listener(|this, _, _, cx| this.cancel_shown(cx)))
        } else if self.form.pattern.is_empty() {
            disabled_button(
                "search-run",
                "Search",
                "there is nothing to search for",
                theme,
            )
        } else {
            button("search-run", "Search", Tone::Primary, theme)
                .on_click(cx.listener(|this, _, _, cx| this.run(cx)))
        };
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(6.))
            .p(px(8.))
            .child(
                div()
                    .flex()
                    .gap(px(6.))
                    .child(div().flex_1().min_w_0().child(self.revision.clone()))
                    .child(run),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(10.))
                    .child(choice("search-regex", "regex", self.form.regex, cx, |it| {
                        it.regex = !it.regex;
                    }))
                    .child(choice(
                        "search-case",
                        "match case",
                        self.form.match_case,
                        cx,
                        |it| {
                            it.match_case = !it.match_case;
                        },
                    ))
                    .child(choice(
                        "search-word",
                        "whole word",
                        self.form.whole_word,
                        cx,
                        |it| {
                            it.whole_word = !it.whole_word;
                        },
                    )),
            )
            .child(
                div()
                    .id("search-paths")
                    .tooltip(waylode_gpui_views::kit::widgets::tip(FILTER_HINT))
                    .flex()
                    .gap(px(6.))
                    .child(div().flex_1().min_w_0().child(self.only_in.clone()))
                    .child(div().flex_1().min_w_0().child(self.not_in.clone())),
            )
    }

    /// Cancel keeps the search on screen: the host answers with what it has.
    fn cancel_shown(&mut self, cx: &mut Context<Self>) {
        if let Some(token) = self.token.clone() {
            let host = self.host.clone();
            ask(cx, move || host.files.cancel(&token), |_, _, _| {});
        }
    }
}

impl Render for SearchPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let running = self.report.is_loading();
        let report = self.report();
        let summary = report.map(|it| {
            let text = describe_report(it);
            div()
                .id("search-summary")
                .debug_selector(|| "search-summary".into())
                .role(Role::Status)
                .aria_label(text.clone())
                .px(px(8.))
                .child(caption(text, &theme))
        });
        let note = report.and_then(|it| {
            let revision = it.revision.as_ref().filter(|_| !it.matches.is_empty())?;
            let short = waylode_gpui_views::kit::format::short_hash(revision);
            Some(format!(
                "Searched at {short}. Opening a hit shows the working-tree file."
            ))
        });
        let body = match (self.report.error(), report) {
            (Some(why), _) => failure(
                "search-failed",
                "Couldn't search the files",
                why,
                button("search-retry", "Try again", Tone::Neutral, &theme)
                    .on_click(cx.listener(|this, _, _, cx| this.run(cx))),
                &theme,
            )
            .into_any_element(),
            (None, None) if running => {
                loading("search-running", "Searching…", &theme, cx).into_any_element()
            }
            (None, None) => empty(
                "search-idle",
                "Search this repository",
                "Searches tracked and untracked files (never ignored ones), or a revision's tree.",
                &theme,
            )
            .into_any_element(),
            (None, Some(report)) if report.matches.is_empty() => {
                let title = if report.truncated {
                    "No matches before the search stopped"
                } else {
                    "No matches"
                };
                empty("search-none", title, describe_report(report), &theme).into_any_element()
            }
            _ => list(self.list.clone(), cx.processor(Self::draw_row))
                .flex_1()
                .px(px(4.))
                .into_any_element(),
        };
        div()
            .id("search-panel")
            .track_focus(&self.focus)
            .role(Role::Search)
            .aria_label("Search inside files")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(self.draw_form(&theme, cx))
            .children(summary)
            .when(running && report.is_some(), |this| {
                this.child(caption("Searching… showing the previous results.", &theme).px(px(8.)))
            })
            .children(note.map(|it| caption(it, &theme).px(px(8.))))
            .child(div().flex().flex_col().flex_1().min_h_0().child(body))
    }
}
