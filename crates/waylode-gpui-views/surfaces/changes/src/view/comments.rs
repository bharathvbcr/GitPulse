// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Review comments: writing one on a line or on selected lines, the list of
//! all, and handing them to an agent.

use gpui::{div, prelude::*, px, Context, Div, Focusable, FontWeight, KeyDownEvent, Role, Window};
use waylode_gpui_views::kit::format::plural;
use waylode_gpui_views::kit::theme::{CODE_FONT, TEXT_META};
use waylode_gpui_views::kit::widgets::{button, disabled_button, icon_button, tip, Tone};
use waylode_gpui_views::kit::{icon, Icon, Theme, ToastKind};

use super::{ChangesView, Placed};
use crate::backend::OriginThread;
use crate::model::drafts::draft_key;
use crate::model::review_batches::{next_dispatch, Dispatch, AGENT_MESSAGE_MAX_BYTES};
use crate::model::review_comments::{NewComment, ReviewComment, Side};
use crate::model::selection::Selection;
use crate::model::unified_patch::format_line_range;
use crate::model::Question;
use crate::wire::AiReviewFinding;

/// Where a batch of comments goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Receiver {
    /// The agent at work in this checkout.
    Terminal,
    /// A message box, that of a thread or a new one.
    MessageBox(Option<OriginThread>),
}

impl ChangesView {
    pub(super) fn comment_scope(&self) -> String {
        self.selection.comment_scope(&self.repo)
    }

    pub(super) fn comment_list(&self) -> &[ReviewComment] {
        self.comments.in_scope(&self.comment_scope())
    }

    pub(super) fn comment_on(&mut self, line: usize, window: &mut Window, cx: &mut Context<Self>) {
        let at = self
            .document()
            .and_then(|doc| doc.anchor(line, self.selection.path()));
        let Some(at) = at else { return };
        let new = NewComment {
            scope_key: self.comment_scope(),
            file_path: at.path,
            start_line: at.line,
            end_line: at.line,
            side: at.side,
            snippet: self.signed(line),
            note: String::new(),
        };
        self.open_composer(new, window, cx);
    }

    /// One comment for all selected lines of the first one's file.
    pub(super) fn comment_on_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = self.document() else { return };
        let fallback = self.selection.path();
        let anchors: Vec<_> = self
            .selected
            .iter()
            .filter_map(|line| Some((*line, doc.anchor(*line, fallback)?)))
            .collect();
        let Some((_, first)) = anchors.first() else {
            return;
        };
        let here = || anchors.iter().filter(|(_, at)| at.path == first.path);
        let numbers = || here().map(|(_, at)| at.line);
        let snippet: Vec<String> = here().map(|(line, _)| self.signed(*line)).collect();
        let new = NewComment {
            scope_key: self.comment_scope(),
            file_path: first.path.clone(),
            start_line: numbers().min().unwrap_or(first.line),
            end_line: numbers().max().unwrap_or(first.line),
            side: first.side,
            snippet: snippet.join("\n"),
            note: String::new(),
        };
        self.open_composer(new, window, cx);
    }

    fn open_composer(&mut self, new: NewComment, window: &mut Window, cx: &mut Context<Self>) {
        let same = self
            .composer
            .as_ref()
            .is_some_and(|open| draft_key(open) == draft_key(&new));
        if same {
            return window.focus(&self.note.focus_handle(cx), cx);
        }
        let written = self.composer.is_some() && !self.note.read(cx).text().trim().is_empty();
        if !written {
            return self.show_composer(new, window, cx);
        }
        let question = Question {
            title: "Switch review comment?".into(),
            message: "Discard your unsaved comment on the current line to comment on another line?"
                .into(),
            confirm: "Discard and switch".into(),
            destructive: true,
        };
        self.ask(question, window, cx, move |this, window, cx| {
            this.forget_draft(cx);
            this.show_composer(new, window, cx);
        });
    }

    fn show_composer(&mut self, new: NewComment, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.drafts.get(&draft_key(&new)).to_string();
        self.composer = Some(new);
        self.note.update(cx, |note, cx| note.set_text(&text, cx));
        window.focus(&self.note.focus_handle(cx), cx);
        cx.notify();
    }

    pub(super) fn keep_draft(&mut self, cx: &mut Context<Self>) {
        if let Some(open) = &self.composer {
            let text = self.note.read(cx).text().to_string();
            let kept = self.drafts.set(&draft_key(open), &text);
            self.warn(kept.err(), cx);
        }
        cx.notify();
    }

    fn forget_draft(&mut self, cx: &mut Context<Self>) {
        if let Some(open) = self.composer.take() {
            let gone = self.drafts.set(&draft_key(&open), "");
            self.warn(gone.err(), cx);
        }
        self.note.update(cx, |note, cx| note.set_text("", cx));
    }

    /// Closes the composer as another diff comes. What was written is kept and
    /// comes back with the line.
    pub(super) fn close_composer_now(&mut self, cx: &mut Context<Self>) {
        if self.composer.take().is_some() {
            self.note.update(cx, |note, cx| note.set_text("", cx));
        }
    }

    fn close_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        fn close(this: &mut ChangesView, window: &mut Window, cx: &mut Context<ChangesView>) {
            this.forget_draft(cx);
            window.focus(&this.rows_focus, cx);
            cx.notify();
        }
        if self.note.read(cx).text().trim().is_empty() {
            return close(self, window, cx);
        }
        let question = Question {
            title: "Discard review comment?".into(),
            message: "Your unsaved review comment will be discarded.".into(),
            confirm: "Discard comment".into(),
            destructive: true,
        };
        self.ask(question, window, cx, close);
    }

    pub(super) fn submit_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let note = self.note.read(cx).text().trim().to_string();
        let Some(new) = self.composer.clone().filter(|_| !note.is_empty()) else {
            return;
        };
        let added = self.comments.add(NewComment { note, ..new });
        let Some(warning) = added else {
            let text = "This comment couldn't be added. Your text is still here.";
            return self.emit_toast(ToastKind::Error, text, cx);
        };
        self.warn(warning, cx);
        self.forget_draft(cx);
        window.focus(&self.rows_focus, cx);
        cx.notify();
    }

    fn remove_comment(&mut self, id: &str, cx: &mut Context<Self>) {
        let scope = self.comment_scope();
        let warning = self.comments.remove(&scope, id);
        self.warn(warning, cx);
        self.drawer &= !self.comment_list().is_empty();
        cx.notify();
    }

    fn ask_clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let scope = self.comment_scope();
        let count = plural(
            self.comment_list().len(),
            "review comment",
            "review comments",
        );
        let question = Question {
            title: "Clear all review comments?".into(),
            message: format!("{count} on this diff will be removed. This cannot be undone."),
            confirm: "Clear all".into(),
            destructive: true,
        };
        self.ask(question, window, cx, move |this, _, cx| {
            let warning = this.comments.clear(&scope);
            this.warn(warning, cx);
            this.drawer = false;
            cx.notify();
        });
    }

    fn next_batch(&self) -> Option<Dispatch> {
        let none = Default::default();
        let progress = self.progress.get(&self.comment_scope()).unwrap_or(&none);
        next_dispatch(
            self.comment_list(),
            progress,
            &self.change_label(),
            AGENT_MESSAGE_MAX_BYTES,
        )
    }

    /// What the send button says: the next batch when there are more.
    fn send_label(&self) -> String {
        let count = self.comment_list().len();
        match self.next_batch() {
            Some(next) if next.batch.count > 1 => format!(
                "Send batch {} of {} ({} of {} unsent review comments) to agent",
                next.batch.index + 1,
                next.batch.count,
                next.batch.comments.len(),
                next.batch.comments.len() + next.remaining
            ),
            _ => format!(
                "Send {} to agent",
                plural(count, "review comment", "review comments")
            ),
        }
    }

    pub(super) fn send_comments(&mut self, to: Receiver, cx: &mut Context<Self>) {
        let (Some(outlet), false) = (self.outlet.clone(), self.sending) else {
            return;
        };
        let Some(next) = self.next_batch() else {
            return;
        };
        self.sending = true;
        let (scope, checkout) = (self.comment_scope(), self.repo.clone());
        let text = next.batch.text.clone();
        let receiver = to.clone();
        let send = cx.background_spawn(async move {
            match receiver {
                Receiver::Terminal => outlet.send_to_terminal(&checkout, &text),
                Receiver::MessageBox(thread) => {
                    let key = thread.as_ref().map(|thread| thread.key.as_str());
                    outlet.place_in_message_box(key, &text)
                }
            }
        });
        cx.spawn(async move |this, cx| {
            let answer = send.await;
            this.update(cx, |this, cx| {
                this.sending = false;
                let (kind, text) = match (answer, to) {
                    (Err(why), _) => (ToastKind::Error, why),
                    (Ok(()), Receiver::Terminal) => {
                        let note = next.sent_note();
                        this.progress.entry(scope).or_default().record(&next.batch);
                        note
                    }
                    (Ok(()), Receiver::MessageBox(thread)) => {
                        let note = next.placed_note(thread.as_ref().map(|t| t.title.as_str()));
                        this.placed.retain(|placed| placed.scope != scope);
                        let batch = next.batch;
                        this.placed.push(Placed { scope, batch });
                        note
                    }
                };
                this.emit_toast(kind, text, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// A message went to an agent. When it holds a batch that was put in a
    /// message box, that batch counts as sent.
    pub fn message_sent(&mut self, text: &str, cx: &mut Context<Self>) {
        let at = self
            .placed
            .iter()
            .position(|placed| text.contains(&placed.batch.text));
        if let Some(at) = at {
            let Placed { scope, batch } = self.placed.remove(at);
            self.progress.entry(scope).or_default().record(&batch);
            cx.notify();
        }
    }

    /// Shows the line a finding is about, in this diff or in that of its file.
    pub(super) fn jump_to_finding(&mut self, finding: &AiReviewFinding, cx: &mut Context<Self>) {
        let old = finding.side == "old";
        let side = if old { Side::Old } else { Side::New };
        let line = finding.start_line.and_then(|number| {
            let doc = self.document()?;
            (0..doc.diff.lines.len()).find(|line| {
                doc.anchor(*line, self.selection.path()).is_some_and(|at| {
                    at.path == finding.file_path
                        && at.line == number
                        && (at.side == Side::Old) == (side == Side::Old)
                })
            })
        });
        if let Some(line) = line {
            self.go_to_line(line, cx);
        } else if self.selection.path() != Some(finding.file_path.as_str()) {
            let selection = Selection::File {
                path: finding.file_path.clone(),
                staged: false,
            };
            self.set_selection(selection, cx);
        }
    }

    pub(super) fn render_composer(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        let open = self.composer.as_ref()?;
        let place = format_line_range(&open.file_path, open.start_line, open.end_line);
        let ready = !self.note.read(cx).text().trim().is_empty();
        let mono = div()
            .id("comment-snippet")
            .max_h(px(80.))
            .overflow_y_scroll()
            .px(px(8.))
            .py(px(4.))
            .rounded(px(4.))
            .bg(theme.bg)
            .font_family(CODE_FONT)
            .text_size(TEXT_META)
            .text_color(theme.muted)
            .children(
                open.snippet
                    .lines()
                    .map(|line| div().truncate().child(line.to_string())),
            );
        let body = div()
            .id("comment-composer")
            .debug_selector(|| "comment-composer".into())
            .role(Role::Group)
            .aria_label(format!("Review comment for {place}"))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.close_composer(window, cx);
                }
            }))
            .flex()
            .flex_col()
            .gap(px(6.))
            .p(px(10.))
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.surface)
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("Review comment · {place}")),
                    )
                    .child(
                        button("comment-cancel", "Cancel", Tone::Neutral, theme).on_click(
                            cx.listener(|this, _, window, cx| this.close_composer(window, cx)),
                        ),
                    ),
            )
            .child(mono)
            .child(self.note.clone())
            .child(div().flex().justify_end().child(if ready {
                button("comment-add", "Add comment", Tone::Primary, theme)
                    .on_click(cx.listener(|this, _, window, cx| this.submit_comment(window, cx)))
            } else {
                disabled_button("comment-add", "Add comment", "write something first", theme)
            }));
        Some(div().flex_none().child(body))
    }

    /// The button that hands the next comments to the agent of this checkout.
    pub(super) fn render_send(
        &self,
        id: &'static str,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<Div>> {
        self.outlet.as_ref()?;
        let label = self.send_label();
        if self.sending {
            return Some(disabled_button(id, label, "sending", theme));
        }
        Some(
            button(id, label, Tone::Primary, theme)
                .tooltip(tip(
                    "Format anchored review comments and send to the active agent",
                ))
                .on_click(cx.listener(|this, _, _, cx| this.send_comments(Receiver::Terminal, cx))),
        )
    }

    pub(super) fn render_drawer(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        let list = self.comment_list();
        if !self.drawer || list.is_empty() {
            return None;
        }
        let origin = self
            .outlet
            .as_ref()
            .filter(|_| matches!(self.selection, Selection::File { .. }))
            .and_then(|outlet| outlet.origin_thread(&self.repo));
        let idle = self.outlet.is_some() && !self.sending;
        let thread = origin.filter(|_| idle).map(|thread| {
            let hint = format!("Put these comments in the message box of “{}”, the thread you last opened a change in this checkout from", thread.title);
            button(
                "comments-to-thread",
                "Send to its thread",
                Tone::Neutral,
                theme,
            )
            .tooltip(tip(hint))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.send_comments(Receiver::MessageBox(Some(thread.clone())), cx);
            }))
        });
        let manvi = idle.then(|| {
            button("comments-to-manvi", "Send to Manvi", Tone::Neutral, theme).on_click(
                cx.listener(|this, _, _, cx| this.send_comments(Receiver::MessageBox(None), cx)),
            )
        });
        let rows = list
            .iter()
            .enumerate()
            .map(|(at, comment)| {
                let place =
                    format_line_range(&comment.file_path, comment.start_line, comment.end_line);
                let id = comment.id.clone();
                div()
                    .id(gpui::SharedString::from(format!("comment-row-{at}")))
                    .debug_selector(move || format!("comment-row-{at}"))
                    .role(Role::ListItem)
                    .aria_label(format!("{place}: {}", comment.note))
                    .flex()
                    .gap(px(8.))
                    .py(px(4.))
                    .border_t_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .font_family(CODE_FONT)
                                    .text_size(TEXT_META)
                                    .text_color(theme.accent)
                                    .truncate()
                                    .child(place.clone()),
                            )
                            .child(comment.note.clone()),
                    )
                    .child(
                        icon_button(
                            format!("comment-remove-{at}"),
                            Icon::Trash2,
                            format!("Remove comment on {place}"),
                            theme,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| this.remove_comment(&id, cx))),
                    )
            })
            .collect::<Vec<_>>();
        let body = div()
            .id("comments-drawer")
            .debug_selector(|| "comments-drawer".into())
            .role(Role::List)
            .aria_label("Anchored review comments")
            .max_h(px(260.))
            .overflow_y_scroll()
            .p(px(10.))
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.surface)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.))
                    .pb(px(6.))
                    .child(icon(Icon::MessageSquare, px(13.), theme.accent))
                    .child(
                        div()
                            .flex_1()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("Anchored review comments ({})", list.len())),
                    )
                    .children(self.render_send("comments-send", theme, cx))
                    .children(thread)
                    .children(manvi)
                    .child(
                        button("comments-clear", "Clear all", Tone::Neutral, theme).on_click(
                            cx.listener(|this, _, window, cx| this.ask_clear(window, cx)),
                        ),
                    ),
            )
            .children(rows);
        Some(div().flex_none().child(body))
    }
}
