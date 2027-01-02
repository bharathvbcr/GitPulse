// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Pull requests of every repository that concern the person.

use std::collections::HashMap;
use std::path::PathBuf;

use gpui::{div, prelude::*, px, Context, Div, EventEmitter, Window};
use waylode_gpui_views::kit::event::{Destination, SurfaceEvent};
use waylode_gpui_views::kit::format::now_seconds;
use waylode_gpui_views::kit::load::Turn;
use waylode_gpui_views::kit::widgets::{
    button, caption, chip, empty, loading, notice, segment, segments, Tone,
};
use waylode_gpui_views::kit::{Load, Theme};

use super::desk::{Desk, Link, Seat, Word};
use super::parts::{column, fact_chip, line, page_button, panel};
use super::GitHubEvent;
use crate::model::checkouts::by_repository;
use crate::model::facts::{author_name, state_fact};
use crate::model::lists::relative_age;
use crate::model::text::failure;
use crate::wire::{CrossRepoInboxScope, CrossRepoPrInbox, CrossRepoPrItem};

const LIMIT: usize = 30;
const SCOPES: [(CrossRepoInboxScope, &str, &str); 3] = [
    (
        CrossRepoInboxScope::Authored,
        "inbox-authored",
        "Authored by me",
    ),
    (
        CrossRepoInboxScope::ReviewRequested,
        "inbox-review",
        "Review requested",
    ),
    (
        CrossRepoInboxScope::Involves,
        "inbox-involves",
        "Involving me",
    ),
];

pub struct Inbox {
    desk: Desk<Self>,
    scope: CrossRepoInboxScope,
    found: Load<CrossRepoPrInbox>,
    turn: Turn,
    /// The repositories that are open in the app, this one first.
    open: Vec<String>,
    /// Which of them holds a repository, by its name in lower case.
    checkouts: HashMap<String, String>,
}

impl EventEmitter<Word> for Inbox {}

impl Seat for Inbox {
    fn desk(&mut self) -> &mut Desk<Self> {
        &mut self.desk
    }
}

impl Inbox {
    pub fn new(link: Link) -> Self {
        Self {
            open: vec![link.repo.clone()],
            desk: Desk::new(link),
            scope: CrossRepoInboxScope::default(),
            found: Load::Idle,
            turn: Turn::default(),
            checkouts: HashMap::new(),
        }
    }

    pub fn set_open(&mut self, paths: Vec<String>) {
        let here = self.desk.link.repo.clone();
        let others = paths.into_iter().filter(|path| *path != here);
        self.open = std::iter::once(here.clone()).chain(others).collect();
    }

    pub fn is_loading(&self) -> bool {
        self.found.is_loading()
    }

    /// Reads it the first time it is shown.
    pub fn show(&mut self, cx: &mut Context<Self>) {
        if self.found.value().is_none() && !self.is_loading() {
            self.reload(cx);
        }
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let (turn, scope) = (self.turn.next(), self.scope);
        self.found.start();
        self.read(
            cx,
            move |link| {
                let found = link.backend.inbox(scope, LIMIT);
                found.map_err(|why| failure("load", "the cross-repo pull request inbox", &why))
            },
            move |this, answer, cx| {
                if !this.turn.is_current(turn) {
                    return;
                }
                this.found.finish(answer);
                let paths = this.open.clone();
                this.read(
                    cx,
                    move |link| {
                        // A folder's name says nothing of its repository.
                        let read = paths.into_iter().map(|path| {
                            let target = link.backend.write_target(&path).ok();
                            (path, target.map(|target| target.repository))
                        });
                        by_repository(&read.collect::<Vec<_>>())
                    },
                    |this, checkouts, _| this.checkouts = checkouts,
                );
            },
        );
        cx.notify();
    }

    fn pick_scope(&mut self, scope: CrossRepoInboxScope, cx: &mut Context<Self>) {
        if self.scope != scope {
            self.scope = scope;
            self.found = Load::Idle;
        }
        self.reload(cx);
    }

    fn open_here(&mut self, path: &str, number: u64, cx: &mut Context<Self>) {
        if path == self.desk.link.repo {
            cx.emit(Word::Select(number));
            return;
        }
        cx.emit(Word::Out(GitHubEvent::Surface(SurfaceEvent::Go(
            Destination::PullRequest {
                repo: PathBuf::from(path),
                number,
            },
        ))));
    }

    fn row(&self, at: usize, item: &CrossRepoPrItem, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let (slug, number) = (&item.repo_slug, item.number);
        let mut facts = Vec::new();
        if !item.author.is_empty() {
            facts.push(format!("by {}", author_name(&item.author)));
        }
        let age = relative_age(&item.updated_at, now_seconds());
        if !age.is_empty() {
            facts.push(format!("updated {age}"));
        }
        let local = self.checkouts.get(&slug.to_lowercase()).cloned();
        let local = local.map(|path| {
            button(
                format!("inbox-open-{at}"),
                "Open in repository",
                Tone::Neutral,
                theme,
            )
            .aria_label(format!("Open {slug} #{number} in Waylode"))
            .on_click(cx.listener(move |this, _, _, cx| this.open_here(&path, number, cx)))
        });
        panel(theme)
            .flex_row()
            .items_start()
            .child(
                column()
                    .gap(px(2.))
                    .flex_1()
                    .child(
                        line()
                            .child(chip(slug.clone(), Tone::Neutral, theme))
                            .child(format!("#{number} {}", item.title))
                            .child(fact_chip(&state_fact(&item.state, item.is_draft), theme)),
                    )
                    .child(caption(facts.join(" · "), theme)),
            )
            .children(local)
            .children(page_button(
                format!("inbox-page-{at}"),
                format!("Open {slug} #{number} on GitHub"),
                &item.url,
                theme,
                cx,
            ))
    }
}

impl Render for Inbox {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let theme = &theme;
        let found = self.found.value().cloned();
        let scopes = SCOPES.map(|(scope, id, label)| {
            segment(id, label, self.scope == scope, theme)
                .on_click(cx.listener(move |this, _, _, cx| this.pick_scope(scope, cx)))
        });
        let count = found.as_ref().map(|found| {
            let (count, more) = (found.items.len(), if found.truncated { "+" } else { "" });
            let s = if count == 1 { "" } else { "s" };
            caption(format!("{count} PR{s}{more}"), theme)
        });
        let why = self.found.error().map(str::to_string);
        let out = column()
            .debug_selector(|| "inbox".into())
            .child(
                line()
                    .child(
                        segments("inbox-scopes", "Cross-repository inbox scope", theme)
                            .children(scopes),
                    )
                    .children(count),
            )
            .children(why.map(|why| notice("inbox-failed", why, Tone::Danger, theme)));
        let Some(found) = found else {
            return out.when(self.found.is_loading(), |this| {
                this.child(loading(
                    "inbox-loading",
                    "Reading your pull requests…",
                    theme,
                    cx,
                ))
            });
        };
        if found.items.is_empty() {
            return out.child(empty(
                "inbox-empty",
                "No pull requests in this cross-repository view",
                "",
                theme,
            ));
        }
        let rows = found.items.iter().enumerate();
        let rows: Vec<Div> = rows
            .map(|(at, item)| self.row(at, item, theme, cx))
            .collect();
        out.children(rows).when(found.truncated, |this| {
            this.child(
                div()
                    .text_color(theme.warn)
                    .child("More pull requests exist than are shown here."),
            )
        })
    }
}
