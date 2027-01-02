// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Pull requests anywhere on GitHub that wait for the person's review. It
//! belongs to no repository, so a host can show it by itself.

use std::sync::Arc;

use gpui::{
    div, prelude::*, px, Context, Div, Entity, EventEmitter, FocusHandle, Focusable, Subscription,
    Window,
};
use waylode_gpui_views::kit::format::now_seconds;
use waylode_gpui_views::kit::load::Turn;
use waylode_gpui_views::kit::theme::CODE_FONT;
use waylode_gpui_views::kit::widgets::{
    button, caption, chip, disabled_button, empty, heading, loading, notice, Tone,
};
use waylode_gpui_views::kit::{Load, Prefs, TextField, Theme};

use super::desk::{field_text, hear, Desk, Link, Seat, Word};
use super::parts::{column, line, page_button, panel};
use super::GitHubEvent;
use crate::backend::GitHubBackend;
use crate::model::lists::{filter_review_requests, group_review_requests, relative_age};
use crate::model::text::failure;
use crate::wire::{ReviewRequest, ReviewRequestInbox};

pub struct ReviewRequestsView {
    desk: Desk<Self>,
    found: Load<ReviewRequestInbox>,
    turn: Turn,
    filter: Entity<TextField>,
    focus: FocusHandle,
    read_at: i64,
    _heard: Vec<Subscription>,
}

impl EventEmitter<Word> for ReviewRequestsView {}
impl EventEmitter<GitHubEvent> for ReviewRequestsView {}

impl Seat for ReviewRequestsView {
    fn desk(&mut self) -> &mut Desk<Self> {
        &mut self.desk
    }
}

impl Focusable for ReviewRequestsView {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl ReviewRequestsView {
    pub fn new(
        backend: Arc<dyn GitHubBackend>,
        prefs: Arc<dyn Prefs>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let words = "Filter by repository, #number, title or author";
        let filter = cx.new(|cx| {
            TextField::new("reviews-filter", "Filter review requests", cx).placeholder(words)
        });
        let heard = vec![
            hear(&filter, window, cx, |_: &mut Self, _, _| {}, |_, _, _| {}),
            cx.subscribe_self(|_, word: &Word, cx| {
                if let Word::Out(event) = word {
                    cx.emit(event.clone());
                }
            }),
        ];
        let repo = String::new();
        let mut view = Self {
            desk: Desk::new(Link {
                backend,
                prefs,
                repo,
            }),
            found: Load::Idle,
            turn: Turn::default(),
            filter,
            focus: cx.focus_handle(),
            read_at: 0,
            _heard: heard,
        };
        view.reload(cx);
        view
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let turn = self.turn.next();
        self.found.start();
        self.read(
            cx,
            |link| {
                let found = link.backend.review_requests();
                found.map_err(|why| failure("read", "your review requests", &why))
            },
            move |this, answer, _| {
                if this.turn.is_current(turn) {
                    if answer.is_ok() {
                        this.read_at = now_seconds();
                    }
                    this.found.finish(answer);
                }
            },
        );
        cx.notify();
    }

    fn clear(&mut self, cx: &mut Context<Self>) {
        self.filter.update(cx, |field, cx| field.set_text("", cx));
        cx.notify();
    }

    fn row(&self, at: usize, row: &ReviewRequest, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let author = if row.author.is_empty() {
            "unknown author".into()
        } else {
            format!("@{}", row.author)
        };
        let ink = match row.ci_status.as_str() {
            "success" => theme.ok,
            "failure" => theme.danger,
            "pending" => theme.warn,
            _ => theme.muted,
        };
        let ages = [("opened", &row.created_at), ("updated", &row.updated_at)];
        let ages = ages.map(|(what, when)| (what, relative_age(when, self.read_at)));
        let ages = ages.into_iter().filter(|(_, age)| !age.is_empty());
        panel(theme)
            .flex_row()
            .items_center()
            .child(
                column()
                    .gap(px(2.))
                    .flex_1()
                    .child(
                        line()
                            .child(format!("#{} {}", row.number, row.title))
                            .when(row.is_draft, |this| {
                                this.child(chip("draft", Tone::Neutral, theme))
                            }),
                    )
                    .child(
                        line()
                            .child(caption(author, theme))
                            .child(caption(format!("CI {}", row.ci_status), theme).text_color(ink))
                            .children(
                                ages.map(|(what, age)| caption(format!("{what} {age}"), theme)),
                            ),
                    ),
            )
            .children(page_button(
                format!("reviews-page-{at}"),
                format!("Open {} #{} on GitHub", row.repo_slug, row.number),
                &row.url,
                theme,
                cx,
            ))
    }

    fn body(&self, found: &ReviewRequestInbox, theme: &Theme, cx: &mut Context<Self>) -> Div {
        if found.pull_requests.is_empty() {
            let title = if found.warning.is_some() {
                "No review requests in what GitHub returned"
            } else {
                "No pull request is waiting for your review"
            };
            return column().child(empty(
                "reviews-empty",
                title,
                "Requests made to you, or to a team you are in, on any repository appear here.",
                theme,
            ));
        }
        let kept = filter_review_requests(&found.pull_requests, &field_text(&self.filter, cx));
        if kept.is_empty() {
            return column()
                .child(empty(
                    "reviews-none",
                    "No review request matches this filter",
                    "",
                    theme,
                ))
                .child(
                    button("reviews-clear", "Clear filter", Tone::Neutral, theme)
                        .on_click(cx.listener(|this, _, _, cx| this.clear(cx))),
                );
        }
        let mut out = column();
        let mut at = 0;
        for (slug, rows) in group_review_requests(&kept) {
            out = out.child(heading(slug, 4, theme).font_family(CODE_FONT));
            for row in &rows {
                out = out.child(self.row(at, row, theme, cx));
                at += 1;
            }
        }
        let shown = found.pull_requests.len();
        out.when(found.total_count > shown as u64, |this| {
            this.child(
                caption(
                    format!(
                        "Showing the {shown} most recently updated of {}.",
                        found.total_count
                    ),
                    theme,
                )
                .debug_selector(|| "reviews-cut".into()),
            )
        })
    }
}

impl Render for ReviewRequestsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let theme = &theme;
        let found = self.found.value().cloned();
        let busy = self.found.is_loading();
        let refresh = if busy {
            disabled_button(
                "reviews-refresh",
                "Refresh",
                "Reading your review requests",
                theme,
            )
        } else {
            button("reviews-refresh", "Refresh", Tone::Neutral, theme)
                .on_click(cx.listener(|this, _, _, cx| this.reload(cx)))
        };
        let count = found.as_ref().map(|found| found.total_count.to_string());
        let any = found.as_ref().is_some_and(|f| !f.pull_requests.is_empty());
        let why = self.found.error().map(|why| {
            let old = if found.is_some() {
                " The list below is from the last read."
            } else {
                ""
            };
            format!("{why}{old}")
        });
        let warning = found.as_ref().and_then(|found| found.warning.as_ref());
        let warning = warning.map(|more| {
            format!("GitHub left something out, so this list may be incomplete. {more}")
        });
        let body = match &found {
            Some(found) => self.body(found, theme, cx),
            None => column().when(busy, |this| {
                this.child(loading(
                    "reviews-loading",
                    "Reading your review requests…",
                    theme,
                    cx,
                ))
            }),
        };
        div()
            .id("reviews")
            .debug_selector(|| "reviews".into())
            .track_focus(&self.focus)
            .role(gpui::Role::Region)
            .aria_label("Review requests")
            .size_full()
            .overflow_y_scroll()
            .p(px(12.))
            .bg(theme.bg)
            .text_color(theme.text)
            .child(
                column()
                    .child(
                        line()
                            .child(heading("Waiting for your review", 3, theme))
                            .children(count.map(|count| chip(count, Tone::Neutral, theme)))
                            .when(any, |this| {
                                this.child(div().flex_1().min_w_0().child(self.filter.clone()))
                            })
                            .child(refresh),
                    )
                    .children(why.map(|why| notice("reviews-failed", why, Tone::Danger, theme)))
                    .children(
                        warning.map(|more| notice("reviews-warning", more, Tone::Warn, theme)),
                    )
                    .child(body),
            )
            .children(self.desk.draw())
    }
}
