// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a model says about a change. Ported from `AiReviewPanel.svelte`.

use std::sync::Arc;

use gpui::{
    div, prelude::*, px, App, Context, Entity, EventEmitter, FocusHandle, Focusable, SharedString,
    Window,
};
use waylode_gpui_views::kit::load::Turn;
use waylode_gpui_views::kit::theme::{CODE_FONT, TEXT_META};
use waylode_gpui_views::kit::widgets::{
    button, caption, card, chip, disabled_button, link, loading, notice, Tone,
};
use waylode_gpui_views::kit::{Dialog, Load, Theme};

use super::parts::ask;
use crate::backend::ChangesBackend;
use crate::model::ai_review::{
    cloud_question, describe_target, finding_place, severity_label, skipped_note,
};
use crate::wire::{
    AiReadiness, AiReview, AiReviewAnchor, AiReviewFinding, AiReviewSeverity, ReviewTarget,
};

#[derive(Clone, Debug, PartialEq)]
pub enum ReviewEvent {
    Jump(AiReviewFinding),
    Close,
}

pub struct AiReviewPanel {
    backend: Arc<dyn ChangesBackend>,
    repo: String,
    target: ReviewTarget,
    /// What the target is called in a sentence.
    subject: &'static str,
    ready: Load<AiReadiness>,
    review: Load<AiReview>,
    turn: Turn,
    dialog: Option<Entity<Dialog>>,
    focus: FocusHandle,
}

impl EventEmitter<ReviewEvent> for AiReviewPanel {}

fn tone(severity: AiReviewSeverity) -> Tone {
    match severity {
        AiReviewSeverity::Critical | AiReviewSeverity::High => Tone::Danger,
        AiReviewSeverity::Medium => Tone::Warn,
        AiReviewSeverity::Low => Tone::Neutral,
    }
}

impl AiReviewPanel {
    /// Opens the panel and asks at once.
    pub fn new(
        backend: Arc<dyn ChangesBackend>,
        repo: String,
        target: ReviewTarget,
        subject: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            backend,
            repo,
            target,
            subject,
            ready: Load::Idle,
            review: Load::Idle,
            turn: Turn::default(),
            dialog: None,
            focus: cx.focus_handle(),
        };
        this.start(window, cx);
        this
    }

    /// Asks which model would answer, and asks the person when the diff would
    /// leave this computer. That is asked every time.
    pub fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.review.is_loading() || self.ready.is_loading() || self.dialog.is_some() {
            return;
        }
        self.ready.start();
        let turn = self.turn.next();
        let (backend, repo) = (self.backend.clone(), self.repo.clone());
        let read = cx.background_spawn(async move { backend.ai_status(&repo) });
        cx.spawn_in(window, async move |this, cx| {
            let answer = read.await;
            this.update_in(cx, |this, window, cx| {
                if !this.turn.is_current(turn) {
                    return;
                }
                this.ready.finish(answer);
                if let Load::Ready(ready) = &this.ready {
                    if ready.ready && ready.cloud {
                        let model = ready.model.clone();
                        let question = cloud_question(ready);
                        let close = |this: &mut Self| this.dialog = None;
                        this.dialog = Some(ask(question, window, cx, close, move |this, _, cx| {
                            this.run(Some(model), cx);
                        }));
                    } else if ready.ready {
                        this.run(None, cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn run(&mut self, confirmed: Option<String>, cx: &mut Context<Self>) {
        self.review.start();
        let turn = self.turn.next();
        let (backend, repo, target) =
            (self.backend.clone(), self.repo.clone(), self.target.clone());
        let read =
            cx.background_spawn(
                async move { backend.ai_review(&repo, &target, confirmed.as_deref()) },
            );
        cx.spawn(async move |this, cx| {
            let answer = read.await;
            this.update(cx, |this, cx| {
                if this.turn.is_current(turn) {
                    this.review.finish(answer);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn finding(
        &self,
        at: usize,
        finding: &AiReviewFinding,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let place = finding_place(finding);
        let words = |text: &str| div().child(SharedString::from(text.to_string()));
        card(theme)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.))
                    .child(chip(
                        severity_label(finding.severity),
                        tone(finding.severity),
                        theme,
                    ))
                    .when(!finding.category.is_empty(), |this| {
                        this.child(chip(finding.category.clone(), Tone::Neutral, theme))
                    })
                    .child(words(&finding.title)),
            )
            .child(if finding.anchor == AiReviewAnchor::General {
                caption(place, theme).into_any_element()
            } else {
                let to = finding.clone();
                link(format!("review-place-{at}"), place, theme)
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(ReviewEvent::Jump(to.clone()));
                    }))
                    .into_any_element()
            })
            .when(!finding.body.is_empty(), |this| {
                this.child(words(&finding.body).text_color(theme.muted))
            })
            .children(finding.suggestion.as_deref().map(|code| {
                words(code)
                    .font_family(CODE_FONT)
                    .text_size(TEXT_META)
                    .p(px(6.))
                    .rounded(px(4.))
                    .bg(theme.bg)
            }))
    }

    fn result(&self, review: &AiReview, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let skipped = skipped_note(review, 4);
        let words = |text: &str| div().child(SharedString::from(text.to_string()));
        let body = div().flex().flex_col().gap(px(6.));
        let body = if review.unparsed {
            body.child(notice(
                "review-unparsed",
                "Couldn't read the model's answer as findings, so this says nothing about the change.",
                Tone::Warn,
                theme,
            ))
            .when(!review.generation.text.is_empty(), |this| {
                this.child(words(&review.generation.text).text_color(theme.muted))
            })
        } else {
            body.when(!review.summary.is_empty(), |this| {
                this.child(words(&review.summary))
            })
            .when(review.findings.is_empty(), |this| {
                this.child(caption("The model reported no problems.", theme))
            })
            .children(
                review
                    .findings
                    .iter()
                    .enumerate()
                    .map(|(at, finding)| self.finding(at, finding, theme, cx).into_any_element())
                    .collect::<Vec<_>>(),
            )
        };
        let warnings = review.generation.warnings.iter().cloned();
        body.children(
            warnings
                .chain((!skipped.is_empty()).then_some(skipped))
                .enumerate()
                .map(|(at, warning)| {
                    notice(format!("review-warning-{at}"), warning, Tone::Warn, theme)
                }),
        )
        .child(caption(
            format!(
                "{} · AI output. It can be wrong or miss problems. Nothing was approved or posted.",
                review.generation.model
            ),
            theme,
        ))
    }
}

impl Focusable for AiReviewPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for AiReviewPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let busy = self.review.is_loading() || self.ready.is_loading();
        let unready = self.ready.value().filter(|ready| !ready.ready);
        let why = unready.map(|ready| match ready.reason.as_str() {
            "" => format!("No model is available to review {}.", self.subject),
            reason => reason.to_string(),
        });
        let again = if self.review.value().is_some() {
            "Review again"
        } else {
            "Review with AI"
        };
        let start = if busy {
            disabled_button(
                "review-start",
                "Reviewing…",
                "an answer is on its way",
                &theme,
            )
        } else {
            let tip = self
                .ready
                .value()
                .map(|ready| format!("Review {} with {}", self.subject, describe_target(ready)));
            button("review-start", again, Tone::Neutral, &theme)
                .when_some(tip, |this, text| {
                    this.tooltip(waylode_gpui_views::kit::widgets::tip(text))
                })
                .on_click(cx.listener(|this, _, window, cx| this.start(window, cx)))
        };
        let failed = self.ready.error().map(ToString::to_string).or(why);
        let failed = failed.or_else(|| {
            self.review
                .error()
                .map(|why| format!("Couldn't review {}. {why}", self.subject))
        });
        div()
            .id("ai-review")
            .debug_selector(|| "ai-review".into())
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .gap(px(6.))
            .p(px(10.))
            .max_h(px(320.))
            .overflow_y_scroll()
            .border_b_1()
            .border_color(theme.border)
            .child(
                div().flex().gap(px(6.)).child(start).child(
                    button("review-close", "Close review", Tone::Neutral, &theme)
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(ReviewEvent::Close))),
                ),
            )
            .children(failed.map(|why| notice("review-failed", why, Tone::Danger, &theme)))
            .when(
                self.review.is_loading() && self.review.value().is_none(),
                |this| this.child(loading("review-loading", "Reviewing…", &theme, cx)),
            )
            .children(
                self.review
                    .value()
                    .cloned()
                    .map(|review| self.result(&review, &theme, cx).into_any_element()),
            )
            .children(self.dialog.clone())
    }
}
