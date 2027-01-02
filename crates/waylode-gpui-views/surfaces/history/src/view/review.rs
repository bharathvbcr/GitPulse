// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Asking a model about a commit: an explanation, or a review with findings.

use gpui::{div, prelude::*, px, AnyElement, Context, Window};
use waylode_gpui_views::kit::load::{Load, Turn};
use waylode_gpui_views::kit::theme::{CODE_FONT, TEXT_META, TEXT_MICRO};
use waylode_gpui_views::kit::widgets::{
    button, caption, chip, disabled_button, link, notice, row_id, spinner, tip, Tone,
};
use waylode_gpui_views::kit::{icon, DialogSpec, Icon, Theme};

use super::HistoryView;
use crate::model::failure;
use crate::model::review::{self, AiTarget};
use crate::wire::{AiGeneration, AiReview, AiReviewAnchor, ReviewTarget};

/// How many skipped files are named before the rest is counted.
const SKIPPED: usize = 5;

#[derive(Default)]
pub(super) struct Asked {
    pub explanation: Load<AiGeneration>,
    explaining: Turn,
    pub review: Load<AiReview>,
    reviewing: Turn,
}

impl HistoryView {
    fn explain(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(commit) = self.current.clone() else {
            return;
        };
        if self.details.asked.explanation.is_loading() || !self.readiness.ready {
            return;
        }
        // An answer that failed to come back leaves no old one on show.
        self.details.asked.explanation = Load::Idle;
        self.details.asked.explanation.start();
        let turn = self.details.asked.explaining.next();
        let (choice, asked) = (self.ai.clone(), commit.clone());
        self.read(
            window,
            cx,
            move |backend, repo| {
                backend.ai_explain_commit(
                    repo,
                    &asked,
                    choice.base_url.as_deref(),
                    choice.model.as_deref(),
                )
            },
            move |this, answer, _, cx| {
                let now = this.current.as_ref() == Some(&commit);
                if now && this.details.asked.explaining.is_current(turn) {
                    this.details.asked.explanation.finish(answer);
                    cx.notify();
                }
            },
        );
        cx.notify();
    }

    fn start_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(commit) = self.current.clone() else {
            return;
        };
        if self.details.asked.review.is_loading() || !self.readiness.ready {
            return;
        }
        if self.readiness.target != AiTarget::Cloud {
            return self.review(commit, None, window, cx);
        }
        let model = self.readiness.model.clone();
        let spec = DialogSpec::confirm(
            "Send this diff to Claude?",
            self.readiness.cloud_question(),
            "Send and review",
        );
        self.ask(
            spec,
            window,
            cx,
            Box::new(move |this, _, window, cx| {
                // The question named this commit's diff and this model.
                if this.current.as_ref() == Some(&commit) {
                    this.review(commit, Some(model), window, cx);
                }
            }),
        );
    }

    fn review(
        &mut self,
        commit: String,
        confirmed: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.details.asked.review.start();
        let turn = self.details.asked.reviewing.next();
        let choice = self.ai.clone();
        let target = ReviewTarget::Commit {
            commit_id: commit.clone(),
        };
        self.read(
            window,
            cx,
            move |backend, repo| {
                backend.ai_review(
                    repo,
                    &target,
                    confirmed.as_deref(),
                    choice.base_url.as_deref(),
                    choice.model.as_deref(),
                )
            },
            move |this, answer, _, cx| {
                let now = this.current.as_ref() == Some(&commit);
                if now && this.details.asked.reviewing.is_current(turn) {
                    this.details.asked.review.finish(answer);
                    cx.notify();
                }
            },
        );
        cx.notify();
    }

    pub(super) fn render_asked(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let asked = &self.details.asked;
        let why = &self.readiness.reason;
        let press = |id: &'static str, label: &'static str, title: String, running: bool| {
            if !self.readiness.ready {
                let why = match (why.is_empty(), id) {
                    (false, _) => why.clone(),
                    (true, "commit-explain") => {
                        "No model is available to explain this commit.".into()
                    }
                    (true, _) => "No model is available to review this commit.".into(),
                };
                return disabled_button(id, label, why, theme);
            }
            button(id, label, Tone::Neutral, theme)
                .tooltip(tip(title))
                .when(running, |this| {
                    this.child(spinner(format!("{id}-ring"), px(11.), theme, cx))
                })
        };
        let by = self.readiness.describe();
        let explaining = asked.explanation.is_loading();
        let explain = press(
            "commit-explain",
            if explaining {
                "Reading the diff…"
            } else {
                "Explain this commit"
            },
            format!("Explain this commit with {by}"),
            explaining,
        );
        let reviewing = asked.review.is_loading();
        let review = press(
            "ai-review-start",
            if reviewing {
                "Reviewing…"
            } else if asked.review.value().is_some() {
                "Review again"
            } else {
                "Review with AI"
            },
            format!("Review this commit with {by}"),
            reviewing,
        );
        let explain = explain.when(self.readiness.ready, |this| {
            this.on_click(cx.listener(|this, _, window, cx| this.explain(window, cx)))
        });
        let review = review.when(self.readiness.ready, |this| {
            this.on_click(cx.listener(|this, _, window, cx| this.start_review(window, cx)))
        });
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .child(explain)
                    .child(review),
            )
            .when_some(asked.explanation.error(), |this, problem| {
                this.child(notice(
                    "commit-explain-failed",
                    failure::failure_line("Couldn't explain this commit", problem),
                    Tone::Danger,
                    theme,
                ))
            })
            .children(
                asked
                    .explanation
                    .value()
                    .map(|said| explanation(said, theme)),
            )
            .when_some(asked.review.error(), |this, problem| {
                this.child(notice(
                    "ai-review-failed",
                    failure::failure_line("Couldn't review this commit", problem),
                    Tone::Danger,
                    theme,
                ))
            })
            .children(
                asked
                    .review
                    .value()
                    .map(|made| self.render_review(made, theme, cx)),
            )
            .into_any_element()
    }

    fn render_review(
        &self,
        made: &AiReview,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let findings = made.findings.iter().enumerate().map(|(at, finding)| {
            let (word, tone) = review::severity(finding.severity);
            let place = review::place(finding);
            let place = if finding.anchor == AiReviewAnchor::General {
                caption(place, theme).into_any_element()
            } else {
                let path = finding.file_path.clone();
                link(row_id("ai-finding", at), place, theme)
                    .tooltip(tip("Show this place in the diff"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.show_file(Some(path.clone()), window, cx);
                    }))
                    .into_any_element()
            };
            div()
                .flex()
                .flex_col()
                .gap(px(3.))
                .p(px(8.))
                .rounded(px(8.))
                .border_1()
                .border_color(theme.border)
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(5.))
                        .child(chip(word, tone, theme))
                        .when(!finding.category.is_empty(), |this| {
                            this.child(chip(finding.category.clone(), Tone::Neutral, theme))
                        })
                        .child(div().min_w_0().child(finding.title.clone())),
                )
                .child(div().flex().child(place))
                .when(!finding.body.is_empty(), |this| {
                    this.child(lines(&finding.body).text_size(TEXT_META))
                })
                .children(finding.suggestion.as_ref().map(|text| {
                    lines(text)
                        .p(px(6.))
                        .rounded(px(6.))
                        .bg(theme.hover)
                        .font_family(CODE_FONT)
                        .text_size(TEXT_META)
                }))
        });
        div()
            .id("ai-review-result")
            .debug_selector(|| "ai-review-result".into())
            .flex()
            .flex_col()
            .gap(px(6.))
            .map(|this| {
                if made.unparsed {
                    this.child(notice(
                        "ai-review-unparsed",
                        "Couldn't read the model's answer as findings, so this says nothing about the change.",
                        Tone::Info,
                        theme,
                    ))
                    .when(!made.generation.text.is_empty(), |this| {
                        this.child(
                            lines(&made.generation.text)
                                .font_family(CODE_FONT)
                                .text_size(TEXT_META),
                        )
                    })
                } else {
                    this.when(!made.summary.is_empty(), |this| {
                        this.child(lines(&made.summary))
                    })
                    .when(made.findings.is_empty(), |this| {
                        this.child("The model reported no problems.")
                    })
                    .children(findings)
                }
            })
            .children(warnings(&made.generation, theme))
            .children(review::skipped(made, SKIPPED).map(|said| caption(said, theme)))
            .child(caption(
                format!(
                    "{} · AI output. It can be wrong or miss problems. Nothing was approved or posted.",
                    made.generation.model
                ),
                theme,
            ))
    }
}

/// Words from a model keep their lines and are never read as anything else.
fn lines(text: &str) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .children(text.lines().map(|line| {
            let line = if line.is_empty() { "\u{a0}" } else { line };
            div().child(line.to_string())
        }))
}

fn warnings(said: &AiGeneration, theme: &Theme) -> Vec<gpui::Div> {
    said.warnings
        .iter()
        .map(|warning| {
            div()
                .flex()
                .gap(px(4.))
                .text_size(TEXT_MICRO)
                .text_color(theme.warn)
                .child(icon(Icon::AlertTriangle, px(11.), theme.warn))
                .child(div().min_w_0().child(warning.clone()))
        })
        .collect()
}

fn explanation(said: &AiGeneration, theme: &Theme) -> impl IntoElement {
    div()
        .id("commit-explanation")
        .debug_selector(|| "commit-explanation".into())
        .flex()
        .flex_col()
        .gap(px(5.))
        .p(px(10.))
        .rounded(px(10.))
        .bg(theme.surface)
        .child(lines(&said.text))
        .child(caption(
            format!("{} · {}", said.model, said.context_source),
            theme,
        ))
        .children(warnings(said, theme))
}
