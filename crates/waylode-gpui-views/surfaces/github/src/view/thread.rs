// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! One review thread: its place in the diff, its comments, a reply, and the
//! changes a reviewer suggested.

use std::collections::HashMap;

use gpui::{div, prelude::*, px, AnyElement, Context, Entity, EventEmitter, Subscription, Window};
use waylode_gpui_views::kit::format::{plural, short_hash};
use waylode_gpui_views::kit::theme::{CODE_FONT, TEXT_META};
use waylode_gpui_views::kit::widgets::{button, caption, chip, disclosure, notice, Tone};
use waylode_gpui_views::kit::{TextField, Theme, ToastKind};

use super::desk::{
    field_text, hear, press, problem_notice, Desk, Link, Outcome, Problem, Seat, Word,
};
use super::parts::{byline, column, line};
use super::AgentTarget;
use crate::model::drafts::{reply_key, Drafts};
use crate::model::facts::author_name;
use crate::model::handoff::thread_prompt;
use crate::model::runs::Question;
use crate::model::text::{safe_text, written_out};
use crate::model::threads::{
    apply_to_text, is_safe_relative_path, lines_above, original_lines, parse_suggestions,
    suggestion_refusal, thread_hunk, HunkKind, Segment, SuggestionTarget,
};
use crate::wire::{PrAction, PullRequestDetail, PullRequestReviewThread};

#[derive(Clone, PartialEq)]
enum Applying {
    Running,
    Done,
    Failed(String),
}

pub struct ThreadCard {
    desk: Desk<Self>,
    pub thread: PullRequestReviewThread,
    pr: PullRequestDetail,
    /// The commit the threads were read at.
    head: String,
    slug: String,
    reply: Entity<TextField>,
    replying: bool,
    unfolded: Option<bool>,
    /// Why nothing can be changed now, from the view around this one.
    off: Option<&'static str>,
    busy: bool,
    problem: Option<Problem>,
    applying: HashMap<(usize, usize), Applying>,
    _reply: Subscription,
}

impl EventEmitter<Word> for ThreadCard {}

impl Seat for ThreadCard {
    fn desk(&mut self) -> &mut Desk<Self> {
        &mut self.desk
    }
}

fn place(thread: &PullRequestReviewThread) -> String {
    let path = safe_text(&thread.path);
    match (thread.line, thread.original_line, thread.start_line) {
        (Some(line), _, Some(start)) if start < line => format!("{path}:{start}-{line}"),
        (Some(line), ..) | (None, Some(line), _) => format!("{path}:{line}"),
        _ => path,
    }
}

/// Where a suggestion of this thread goes, if its lines are known.
fn target(thread: &PullRequestReviewThread, replacement: &[String]) -> Option<SuggestionTarget> {
    let end = thread.line?;
    let start = thread
        .start_line
        .filter(|start| *start <= end)
        .unwrap_or(end);
    let hunk_end = thread.original_line.unwrap_or(end);
    let hunk_start = hunk_end.checked_sub(end - start)?;
    let (hunk, side) = (&thread.diff_hunk, &thread.diff_side);
    Some(SuggestionTarget {
        path: thread.path.clone(),
        start,
        end,
        expected: original_lines(hunk, Some(hunk_start), Some(hunk_end), side),
        above: lines_above(hunk, Some(hunk_start), side),
        replacement: replacement.to_vec(),
    })
}

/// Writes a suggestion into the checkout, if the file still has those lines.
fn apply(link: &Link, target: &SuggestionTarget) -> Result<String, String> {
    let path = &target.path;
    if !is_safe_relative_path(path) {
        return Err("Refused to write outside the repository checkout.".into());
    }
    let blob = link
        .backend
        .file_blob(&link.repo, path)
        .map_err(|why| format!("Couldn't read {path} in local checkout. {why}"))?;
    let base = blob.disk_base.unwrap_or_default();
    if blob.is_binary {
        return Err(format!(
            "Cannot apply a text suggestion to binary file {path}."
        ));
    }
    let Some(text) = blob.text.filter(|_| base != "absent") else {
        return Err(format!("{path} does not exist in the local checkout."));
    };
    if blob.invalid_utf8_bytes > 0 {
        return Err(format!(
            "{path} is not valid UTF-8; apply this suggestion manually."
        ));
    }
    let patched = apply_to_text(&text, target)?;
    link.backend
        .write_outside_text(&link.repo, path, &patched, &base)
        .map_err(|why| format!("Couldn't save {path}. {why}"))?;
    Ok(format!("Applied suggestion to {}.", target.place()))
}

impl ThreadCard {
    pub fn new(
        link: Link,
        thread: PullRequestReviewThread,
        pr: PullRequestDetail,
        head: String,
        slug: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let key = reply_key(&link.repo, pr.number, &thread.id);
        let drafts = Drafts(link.prefs.clone());
        let kept = drafts.words(&key);
        let label = format!("Reply to the review thread on {}", place(&thread));
        let reply = cx.new(|cx| {
            TextField::new(format!("reply-{}", thread.id), label, cx)
                .placeholder("Reply (Markdown supported)")
                .multiline(2, 10)
                .with_text(&kept)
        });
        let heard = hear(
            &reply,
            window,
            cx,
            move |this: &mut Self, text, _| {
                if let Some(warning) = drafts.set_body(&key, "pr-reply", &text) {
                    this.problem = Some(warning.into());
                }
            },
            |this, window, cx| this.post_reply(window, cx),
        );
        Self {
            desk: Desk::new(link),
            thread,
            pr,
            head,
            slug,
            replying: !kept.is_empty(),
            reply,
            unfolded: None,
            off: None,
            busy: false,
            problem: None,
            applying: HashMap::new(),
            _reply: heard,
        }
    }

    /// The same thread as it was just read.
    pub fn set(
        &mut self,
        thread: &PullRequestReviewThread,
        pr: &PullRequestDetail,
        head: &str,
        cx: &mut Context<Self>,
    ) {
        if self.thread != *thread {
            self.thread = thread.clone();
            self.applying.clear();
        }
        self.pr = pr.clone();
        self.head = head.into();
        cx.notify();
    }

    pub fn set_off(&mut self, off: Option<&'static str>, cx: &mut Context<Self>) {
        if self.off != off {
            self.off = off;
            cx.notify();
        }
    }

    fn blocked(&self) -> Option<&'static str> {
        if self.busy {
            return Some("A change to this thread is being sent");
        }
        self.off
    }

    fn change(
        &mut self,
        action: PrAction,
        done: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
    ) {
        if self.blocked().is_some() {
            return;
        }
        self.busy = true;
        self.problem = None;
        let (pr, repository) = (self.pr.clone(), self.pr.repository.clone());
        self.act(
            action,
            &repository,
            Some(&pr),
            done,
            window,
            cx,
            |this, outcome, _, cx| {
                this.busy = false;
                match outcome {
                    Outcome::Cancelled => {}
                    Outcome::Done(said) => {
                        then(this, cx);
                        cx.emit(Word::Changed(said));
                    }
                    Outcome::Failed(problem) => this.problem = Some(problem),
                }
            },
        );
    }

    fn post_reply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let body = field_text(&self.reply, cx).trim().to_string();
        if body.is_empty() {
            return;
        }
        let action = PrAction::ReplyThread {
            number: self.pr.number,
            thread_id: self.thread.id.clone(),
            body: body.clone(),
        };
        self.change(action, "Reply posted.", window, cx, move |this, cx| {
            // Words typed while it was sent stay.
            if field_text(&this.reply, cx).trim() == body {
                this.clear_reply(cx);
            }
        });
    }

    fn clear_reply(&mut self, cx: &mut Context<Self>) {
        self.replying = false;
        self.reply.update(cx, |field, cx| field.set_text("", cx));
        let key = reply_key(&self.desk.link.repo, self.pr.number, &self.thread.id);
        Drafts(self.desk.link.prefs.clone()).set_body(&key, "pr-reply", "");
    }

    fn close_reply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dirty = !field_text(&self.reply, cx).trim().is_empty();
        self.discard(
            dirty,
            "Discard reply?",
            "Your unsent reply will be discarded.",
            "Discard reply",
            window,
            cx,
            |this, _, cx| this.clear_reply(cx),
        );
    }

    fn resolve(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let resolved = !self.thread.is_resolved;
        let action = PrAction::ResolveThread {
            number: self.pr.number,
            thread_id: self.thread.id.clone(),
            resolved,
        };
        let done = if resolved {
            "Review thread resolved."
        } else {
            "Review thread unresolved."
        };
        self.change(action, done, window, cx, |_, _| {});
    }

    /// Writes a suggestion into the checkout. Asks first when the checkout is
    /// not at the commit the suggestion was made for.
    fn apply_suggestion(
        &mut self,
        at: (usize, usize),
        target: SuggestionTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.applying.get(&at) == Some(&Applying::Running) {
            return;
        }
        self.applying.insert(at, Applying::Running);
        cx.notify();
        let wanted = self.pr.head_oid.clone();
        self.read_in(
            window,
            cx,
            |link| link.backend.head_id(&link.repo).unwrap_or_default(),
            move |this, head, window, cx| {
                if !wanted.is_empty() && head == wanted {
                    this.write(at, target, cx);
                    return;
                }
                let here = if head.is_empty() {
                    "a commit that could not be read"
                } else {
                    short_hash(&head)
                };
                let there = if wanted.is_empty() {
                    "an unknown commit"
                } else {
                    short_hash(&wanted)
                };
                let question = Question {
                    title: "Apply this suggestion here?".into(),
                    message: format!(
                        "This checkout is at {here}, and the pull request is at {there}. The change to {} would be made in this checkout as it is.",
                        safe_text(&target.path)
                    ),
                    confirm: "Apply here".into(),
                    destructive: false,
                };
                this.confirm(question, window, cx, move |this, yes, _, cx| {
                    if yes {
                        this.write(at, target, cx);
                    } else {
                        let why = "The suggestion was not applied.".to_string();
                        this.applying.insert(at, Applying::Failed(why));
                    }
                });
            },
        );
    }

    fn write(&mut self, at: (usize, usize), target: SuggestionTarget, cx: &mut Context<Self>) {
        self.read(
            cx,
            move |link| apply(link, &target),
            move |this, answer, cx| {
                let now = match answer {
                    Ok(said) => {
                        this.say(ToastKind::Success, said, cx);
                        Applying::Done
                    }
                    Err(why) => Applying::Failed(why),
                };
                this.applying.insert(at, now);
            },
        );
    }

    fn suggestion(
        &self,
        at: (usize, usize),
        replacement: &[String],
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let target = target(&self.thread, replacement);
        let can = target.as_ref().is_some_and(|t| t.expected.is_some())
            && !self.thread.is_outdated
            && self.thread.diff_side == "RIGHT";
        let refusal = can.then(|| suggestion_refusal(replacement)).flatten();
        let name = match &target {
            Some(t) if t.start < t.end => format!("Suggested change (lines {}–{})", t.start, t.end),
            Some(t) => format!("Suggested change (line {})", t.end),
            None => "Suggested change".into(),
        };
        let state = self.applying.get(&at);
        let id = format!("suggestion-{}-{}-{}", self.thread.id, at.0, at.1);
        let old = target.iter().flat_map(|t| t.expected.iter().flatten());
        let lines: Vec<_> = old
            .map(|text| ('-', text, theme.danger))
            .chain(replacement.iter().map(|text| ('+', text, theme.ok)))
            .map(|(mark, text, color)| {
                div()
                    .px(px(6.))
                    .bg(theme.tint(color))
                    .child(format!("{mark} {}", written_out(text)))
            })
            .collect();
        let empty = lines.is_empty();
        let action = match (state, target) {
            (Some(Applying::Done), _) => {
                Some(chip("Applied locally", Tone::Ok, theme).into_any_element())
            }
            (state, Some(target)) if can && refusal.is_none() => {
                let running = state == Some(&Applying::Running);
                let label = if running {
                    "Applying…"
                } else {
                    "Apply suggestion"
                };
                let off = if running {
                    Some("It is being applied")
                } else {
                    self.blocked()
                };
                let run = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                    this.apply_suggestion(at, target.clone(), window, cx)
                };
                Some(
                    press(id.clone(), label, Tone::Neutral, off, theme, cx, run).into_any_element(),
                )
            }
            _ => None,
        };
        column()
            .rounded(px(8.))
            .border_1()
            .border_color(theme.border)
            .p(px(6.))
            .child(line().child(caption(name, theme).flex_1()).children(action))
            .child(
                div()
                    .font_family(CODE_FONT)
                    .text_size(TEXT_META)
                    .children(lines)
                    .when(empty, |this| {
                        this.child(caption("(Deletes targeted lines)", theme))
                    }),
            )
            .children(refusal.map(|why| notice(format!("{id}-refused"), why, Tone::Warn, theme)))
            .children(match state {
                Some(Applying::Failed(why)) => Some(notice(
                    format!("{id}-failed"),
                    why.clone(),
                    Tone::Danger,
                    theme,
                )),
                _ => None,
            })
            .into_any_element()
    }

    fn comments(&mut self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = Vec::new();
        let comments = self.thread.comments.clone();
        for (at, comment) in comments.iter().enumerate() {
            let key = format!("{}-{at}", self.thread.id);
            let (author, when, url) = (&comment.author, &comment.created_at, &comment.url);
            let mut body = column().child(byline(
                &key,
                author,
                when,
                url,
                "comment",
                vec![],
                theme,
                cx,
            ));
            let segments = parse_suggestions(&comment.body);
            let last = segments.len().saturating_sub(1);
            for (part, segment) in segments.iter().enumerate() {
                let cut = comment.body_truncated && part == last;
                body = match segment {
                    Segment::Markdown(text) => {
                        let key = format!("{key}-{part}");
                        body.child(self.prose(&key, text, cut, "comment", theme, cx))
                    }
                    Segment::Suggestion(lines) => body
                        .child(self.suggestion((at, part), lines, theme, cx))
                        .when(cut, |this| {
                            this.child(caption("The comment is longer than shown here; open it on GitHub for the rest.", theme))
                        }),
                };
            }
            out.push(body.into_any_element());
        }
        out
    }
}

impl Render for ThreadCard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let thread = self.thread.clone();
        let id = thread.id.clone();
        let open = self.unfolded.unwrap_or(!thread.is_resolved);
        let state = if thread.is_resolved {
            match author_name(&thread.resolved_by) {
                "" => "Resolved".to_string(),
                name => format!("Resolved by {name}"),
            }
        } else {
            "Unresolved".to_string()
        };
        let many = thread.comments_truncated || thread.comments.len() != 1;
        let more = if thread.comments_truncated { "+" } else { "" };
        let count = format!(
            "{}{more} {}",
            thread.comments.len(),
            if many { "comments" } else { "comment" }
        );
        let off = self.blocked();
        let first = thread.comments.first();
        let preview = first.filter(|_| !open).map(|comment| {
            let start: String = comment.body.trim().chars().take(200).collect();
            let words: Vec<&str> = start.split_whitespace().collect();
            let author = match author_name(&comment.author) {
                "" => "ghost",
                name => name,
            };
            format!("{author}: {}", words.join(" "))
        });
        let head = line()
            .child(
                disclosure(format!("thread-{id}"), place(&thread), open, &theme)
                    .aria_label(format!("{}, {state}, {count}", place(&thread)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.unfolded = Some(!open);
                        cx.notify();
                    })),
            )
            .child(chip(
                state,
                if thread.is_resolved {
                    Tone::Ok
                } else {
                    Tone::Warn
                },
                &theme,
            ))
            .when(thread.is_outdated, |this| {
                this.child(chip("Outdated", Tone::Muted, &theme))
            })
            .children(preview.map(|text| caption(text, &theme).flex_1().truncate()))
            .child(caption(count, &theme))
            .child(press(
                format!("thread-send-{id}"),
                "Send to agent",
                Tone::Neutral,
                thread
                    .comments
                    .is_empty()
                    .then_some("The thread has no comments here"),
                &theme,
                cx,
                |this: &mut Self, _, cx| {
                    let pr = PullRequestDetail {
                        head_oid: this.head.clone(),
                        ..this.pr.clone()
                    };
                    let text = thread_prompt(&pr, &this.slug, &this.thread);
                    this.hand_over(text, AgentTarget::Terminal, cx);
                },
            ))
            .child(press(
                format!("thread-resolve-{id}"),
                if thread.is_resolved {
                    "Unresolve…"
                } else {
                    "Resolve…"
                },
                Tone::Neutral,
                off,
                &theme,
                cx,
                |this: &mut Self, window, cx| this.resolve(window, cx),
            ));
        let mut card = column()
            .rounded(px(8.))
            .border_1()
            .border_color(theme.border)
            .p(px(8.))
            .child(head);
        if open {
            let hunk: Vec<_> = thread_hunk(&thread)
                .into_iter()
                .map(|(kind, text)| {
                    let color = match kind {
                        HunkKind::Add => Some(theme.ok),
                        HunkKind::Del => Some(theme.danger),
                        HunkKind::Context => None,
                    };
                    div()
                        .px(px(6.))
                        .when_some(color, |this, color| this.bg(theme.tint(color)))
                        .child(if text.is_empty() {
                            "\u{a0}".to_string()
                        } else {
                            text.to_string()
                        })
                })
                .collect();
            card = card
                .when(!hunk.is_empty(), |this| {
                    this.child(
                        div()
                            .font_family(CODE_FONT)
                            .text_size(TEXT_META)
                            .text_color(theme.muted)
                            .children(hunk),
                    )
                })
                .children(self.comments(&theme, cx));
            if thread.comments_truncated {
                let url = first.map(|c| c.url.clone()).unwrap_or_default();
                let text = format!(
                    "Only the first {} are shown.",
                    plural(thread.comments.len(), "comment", "comments")
                );
                card = card.child(
                    line().child(caption(text, &theme)).child(press(
                        format!("thread-rest-{id}"),
                        "Read the rest on GitHub",
                        Tone::Neutral,
                        crate::model::text::web_address(&url)
                            .is_none()
                            .then_some("GitHub gave no address"),
                        &theme,
                        cx,
                        move |this: &mut Self, _, cx| this.open_url(&url, cx),
                    )),
                );
            } else if thread.comments.is_empty() {
                card = card.child(caption(
                    "The comments in this thread couldn't be read.",
                    &theme,
                ));
            }
            if self.replying {
                let empty = field_text(&self.reply, cx).trim().is_empty();
                let off = off.or(empty.then_some("The reply is empty"));
                card = card.child(self.reply.clone()).child(
                    line()
                        .justify_end()
                        .child(
                            button(
                                format!("reply-cancel-{id}"),
                                "Cancel",
                                Tone::Neutral,
                                &theme,
                            )
                            .on_click(
                                cx.listener(|this, _, window, cx| this.close_reply(window, cx)),
                            ),
                        )
                        .child(press(
                            format!("reply-post-{id}"),
                            "Post reply…",
                            Tone::Primary,
                            off,
                            &theme,
                            cx,
                            |this: &mut Self, window, cx| this.post_reply(window, cx),
                        )),
                );
            } else {
                card = card.child(line().child(press(
                    format!("reply-open-{id}"),
                    "Reply",
                    Tone::Neutral,
                    off,
                    &theme,
                    cx,
                    |this: &mut Self, window, cx| {
                        this.replying = true;
                        let focus = gpui::Focusable::focus_handle(&this.reply, cx);
                        window.focus(&focus, cx);
                        cx.notify();
                    },
                )));
            }
        }
        card.children(
            self.problem
                .clone()
                .map(|problem| problem_notice("thread-problem", &problem, &theme, cx)),
        )
        .children(self.desk.draw())
    }
}
