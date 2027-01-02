// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The conversation of a pull request: its review threads, its comments and
//! reviews, and a field for one more.

use std::collections::HashSet;

use gpui::IntoElement;

use super::*;
use crate::model::handoff::open_threads;
use crate::model::text::safe_text;
use crate::model::threads::{association_label, hidden_label};
use crate::view::parts::{byline, section_title};

/// How far down a comment that was just posted is looked for.
const POSTED_PAGES: usize = 6;

fn review_state(state: &str) -> (String, Tone) {
    let tone = match state {
        "APPROVED" => Tone::Ok,
        "CHANGES_REQUESTED" => Tone::Danger,
        _ => Tone::Muted,
    };
    let label = match state {
        "" => "reviewed".to_string(),
        state => state.to_lowercase().replace('_', " "),
    };
    (label, tone)
}

impl PullView {
    pub(super) fn read_timeline(
        &mut self,
        append: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let timeline = &mut self.timeline;
        let after = timeline.cursor.clone().filter(|_| append);
        if append && (after.is_none() || timeline.loading) {
            return;
        }
        let turn = timeline.turn.next();
        timeline.loading = true;
        timeline.error = None;
        timeline.appending = append;
        cx.notify();
        let number = self.number;
        self.read_in(
            window,
            cx,
            move |link| {
                link.backend
                    .pr_timeline(&link.repo, number, after.as_deref())
                    .map_err(|why| failure("load", &format!("#{number} conversation"), &why))
            },
            move |this, answer, _, _| {
                if this.timeline.turn.is_current(turn) {
                    this.timeline.finish(append, answer);
                }
            },
        );
    }

    /// Reads on until the comment that was just posted is there, or says that
    /// it is further down.
    pub(super) fn show_posted(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let turn = self.timeline.turn.next();
        self.timeline.loading = true;
        self.timeline.posted_below = false;
        let (number, from) = (self.number, self.timeline.cursor.clone());
        let append = from.is_some();
        self.read_in(
            window,
            cx,
            move |link| {
                let mut cursor = from;
                let mut whole: Option<PullRequestTimelinePage> = None;
                for _ in 0..POSTED_PAGES {
                    let page = link
                        .backend
                        .pr_timeline(&link.repo, number, cursor.as_deref())
                        .map_err(|why| failure("load", &format!("#{number} conversation"), &why))?;
                    let next = page.end_cursor.clone().or_else(|| cursor.clone());
                    let end = !page.has_next_page || next == cursor;
                    whole = Some(match whole {
                        None => page,
                        Some(mut so_far) => {
                            so_far.items.extend(page.items.clone());
                            PullRequestTimelinePage {
                                items: so_far.items,
                                ..page
                            }
                        }
                    });
                    cursor = next;
                    if end {
                        break;
                    }
                }
                whole.ok_or_else(String::new)
            },
            move |this, answer, _, _| {
                if this.timeline.turn.is_current(turn) {
                    this.timeline.finish(append, answer);
                    this.timeline.posted_below =
                        this.timeline.next && this.timeline.error.is_none();
                }
            },
        );
        cx.notify();
    }

    pub(super) fn want_threads(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let wanted = self.pr().map(|_| self.head());
        let fresh = self.threads_of.is_some() && self.threads_of == wanted;
        if !fresh && !self.threads.is_loading() && self.threads.error().is_none() {
            self.read_threads(window, cx);
        }
    }

    pub(super) fn read_threads(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let turn = self.threads_turn.next();
        let number = self.number;
        let head = self.pr().map(|_| self.head());
        self.threads.start();
        cx.notify();
        self.read_in(
            window,
            cx,
            move |link| {
                let read = link.backend.pr_threads(&link.repo, number);
                read.map_err(|why| failure("load", &format!("#{number} review threads"), &why))
            },
            move |this, answer, window, cx| {
                if !this.threads_turn.is_current(turn) {
                    return;
                }
                if answer.is_ok() {
                    this.threads_of = head;
                }
                this.threads.finish(answer);
                this.sync_cards(window, cx);
                // The pull request may have arrived meanwhile, at another head.
                if this.tab != DetailTab::Overview {
                    this.want_threads(window, cx);
                }
            },
        );
    }

    /// Keeps one card per thread, so a reply being typed outlives a refresh.
    pub(super) fn sync_cards(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(pr), Some(report)) = (self.pr().cloned(), self.threads.value().cloned()) else {
            return;
        };
        let known: HashSet<&String> = report.threads.iter().map(|thread| &thread.id).collect();
        self.cards.retain(|id, _| known.contains(id));
        for thread in &report.threads {
            if let Some((card, _)) = self.cards.get(&thread.id) {
                card.update(cx, |card, cx| card.set(thread, &pr, &report.head_oid, cx));
                continue;
            }
            let (link, slug) = (self.desk.link.clone(), self.around.slug.clone());
            let (head, pr) = (report.head_oid.clone(), pr.clone());
            let card =
                cx.new(|cx| ThreadCard::new(link, thread.clone(), pr, head, slug, window, cx));
            let heard = cx.subscribe_in(&card, window, |this, _, word: &Word, window, cx| {
                if let Word::Changed(said) = word {
                    cx.emit(Word::Changed(said.clone()));
                    if this.timeline.loaded {
                        this.read_timeline(false, window, cx);
                    }
                    this.read_threads(window, cx);
                } else {
                    pass_on(word, cx);
                }
            });
            self.cards.insert(thread.id.clone(), (card, heard));
        }
        self.lock_cards(cx);
    }

    /// While one change is being sent no other can start.
    pub(super) fn lock_cards(&mut self, cx: &mut Context<Self>) {
        let off = self.blocked();
        for (card, _) in self.cards.values() {
            card.update(cx, |card, cx| card.set_off(off, cx));
        }
    }

    pub(super) fn post_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let body = field_text(&self.comment, cx);
        if body.trim().is_empty() {
            return;
        }
        let action = PrAction::Comment {
            number: self.number,
            body,
        };
        self.run(action, "Comment posted.", window, cx);
    }

    pub(super) fn thread_cards(&self) -> Vec<Entity<ThreadCard>> {
        let report = self.threads.value();
        let threads = report.into_iter().flat_map(|report| &report.threads);
        threads
            .filter_map(|thread| self.cards.get(&thread.id).map(|(card, _)| card.clone()))
            .collect()
    }

    pub(super) fn threads_failed(
        &self,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let why = self.threads.error()?.to_string();
        Some(retry(
            "threads-failed",
            why,
            theme,
            cx,
            |this: &mut Self, window, cx| this.read_threads(window, cx),
        ))
    }

    fn entry(
        &mut self,
        at: usize,
        item: &PullRequestTimelineItem,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let key = if item.id.is_empty() {
            format!("entry-{at}")
        } else {
            item.id.clone()
        };
        let is_review = item.kind == "review";
        let what = if is_review { "review" } else { "comment" };
        let mut extra = Vec::new();
        if is_review {
            let (label, tone) = review_state(&item.state);
            extra.push(chip(label, tone, theme).into_any_element());
        } else {
            extra.push(caption("commented", theme).into_any_element());
            let association = association_label(&item.author_association);
            if !association.is_empty() {
                extra.push(chip(association, Tone::Muted, theme).into_any_element());
            }
            if item.edited {
                extra.push(caption("edited", theme).into_any_element());
            }
        }
        let (author, when, url) = (&item.author, &item.created_at, &item.url);
        let mut entry = column()
            .p(px(8.))
            .rounded(px(8.))
            .border_1()
            .border_color(theme.border)
            .child(byline(&key, author, when, url, what, extra, theme, cx));
        let fold = format!("shown-{key}");
        let shown = item.minimized_reason.is_empty() || self.desk.is_open(&fold);
        if !item.minimized_reason.is_empty() {
            let label = if shown {
                "Hide comment"
            } else {
                "Show comment"
            };
            entry = entry.child(
                line()
                    .child(caption(hidden_label(&item.minimized_reason), theme))
                    .child(
                        button(fold.clone(), label, Tone::Neutral, theme)
                            .aria_expanded(shown)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.desk.toggle(&fold);
                                cx.notify();
                            })),
                    ),
            );
        }
        if shown && (!item.body.trim().is_empty() || item.body_truncated) {
            let cut = item.body_truncated;
            entry = entry.child(self.prose(&key, &item.body, cut, what, theme, cx));
        }
        for (at, comment) in item.review_comments.iter().enumerate() {
            let key = format!("{key}-{at}");
            let path = safe_text(&comment.path);
            let place = match comment.line.filter(|line| *line > 0) {
                Some(line) => format!("{path}:{line}"),
                None => path,
            };
            let extra = vec![caption(place, theme).into_any_element()];
            let (author, when, url) = (&comment.author, &comment.created_at, &comment.url);
            let mut inner = column()
                .pl(px(12.))
                .child(byline(&key, author, when, url, "comment", extra, theme, cx));
            if !comment.body.trim().is_empty() || comment.body_truncated {
                let cut = comment.body_truncated;
                inner = inner.child(self.prose(&key, &comment.body, cut, "comment", theme, cx));
            }
            entry = entry.child(inner);
        }
        entry.when(item.review_comments_truncated, |this| {
            this.child(caption("More inline comments are on GitHub.", theme))
        })
    }

    pub(super) fn talk(&mut self, theme: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        if !self.talk_opened {
            return column();
        }
        let timeline = &self.timeline;
        let (loading_now, loaded) = (timeline.loading, timeline.loaded);
        let head = if loaded {
            let word = if timeline.total == 1 {
                "entry"
            } else {
                "entries"
            };
            format!(
                "Showing {} of {} {word}",
                timeline.items.len(),
                timeline.total
            )
        } else if loading_now {
            "Loading conversation…".into()
        } else {
            "Conversation".into()
        };
        let reading = loading_now.then_some("The conversation is being read");
        let mut out =
            column()
                .gap(px(10.))
                .child(line().child(caption(head, theme).flex_1()).child(press(
                    "talk-refresh",
                    "Refresh",
                    Tone::Neutral,
                    reading,
                    theme,
                    cx,
                    |this: &mut Self, window, cx| this.read_timeline(false, window, cx),
                )));
        if let Some(why) = timeline.error.clone() {
            out = out.child(retry(
                "talk-failed",
                why,
                theme,
                cx,
                |this: &mut Self, window, cx| {
                    let append = this.timeline.appending;
                    this.read_timeline(append, window, cx)
                },
            ));
        }
        out = out.children(self.threads_failed(theme, cx));
        if let Some(report) = self.threads.value().filter(|t| !t.threads.is_empty()) {
            let open = open_threads(&report.threads).len();
            let title = format!(
                "Review threads ({open} unresolved / {} total)",
                report.threads.len()
            );
            out = out
                .child(section_title(title))
                .when(report.truncated, |this| {
                    this.child(caption(
                        format!(
                            "Showing {} of {} threads; the rest are on GitHub.",
                            report.threads.len(),
                            report.total_count
                        ),
                        theme,
                    ))
                })
                .children(self.thread_cards());
        }
        if loaded && self.timeline.items.is_empty() {
            out = out.child(caption("No comments or reviews yet.", theme));
        }
        let items = self.timeline.items.clone();
        for (at, item) in items.iter().enumerate() {
            let entry = self.entry(at, item, theme, cx);
            out = out.child(entry);
        }
        if self.timeline.next && self.timeline.cursor.is_some() {
            let label = if loading_now {
                "Loading…"
            } else {
                "Load more"
            };
            out = out.child(line().child(press(
                "talk-more",
                label,
                Tone::Neutral,
                reading,
                theme,
                cx,
                |this: &mut Self, window, cx| this.read_timeline(true, window, cx),
            )));
        }
        let empty = field_text(&self.comment, cx).trim().is_empty();
        let off = self.blocked().or(empty.then_some("The comment is empty"));
        out.when(self.timeline.posted_below, |this| {
            this.child(notice(
                "talk-posted",
                "Your comment is posted. It comes after the entries loaded here.",
                Tone::Info,
                theme,
            ))
        })
        .child(self.comment.clone())
        .child(line().justify_end().child(press(
            "talk-post",
            "Comment…",
            Tone::Primary,
            off,
            theme,
            cx,
            |this: &mut Self, window, cx| this.post_comment(window, cx),
        )))
    }
}

impl Timeline {
    fn finish(&mut self, append: bool, answer: Result<PullRequestTimelinePage, String>) {
        self.loading = false;
        let page = match answer {
            Ok(page) => page,
            Err(why) => {
                self.error = Some(why);
                return;
            }
        };
        if append {
            let seen: HashSet<String> = self.items.iter().map(|item| item.id.clone()).collect();
            let new = page
                .items
                .into_iter()
                .filter(|item| item.id.is_empty() || !seen.contains(&item.id));
            self.items.extend(new);
            self.cursor = page.end_cursor.or(self.cursor.take());
        } else {
            self.items = page.items;
            self.cursor = page.end_cursor;
        }
        self.total = page.total_count;
        self.next = page.has_next_page;
        self.posted_below &= self.next;
        self.error = None;
        self.loaded = true;
    }
}
