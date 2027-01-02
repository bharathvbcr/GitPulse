// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Reviews of a pull request that a model writes: one by the chosen model, and
//! one by Manvi where the person turned it on. Both are advice and post nothing.

use gpui::{div, prelude::*, px, AnyElement, Context, EventEmitter, Window};
use waylode_gpui_views::kit::load::Turn;
use waylode_gpui_views::kit::theme::{CODE_FONT, TEXT_META};
use waylode_gpui_views::kit::widgets::{button, caption, chip, disclosure, link, notice, Tone};
use waylode_gpui_views::kit::{Load, Theme};

use super::desk::{press, Desk, Link, Seat, Word};
use super::parts::{column, line, text_box};
use crate::model::review::{
    cloud_question, coverage_note, describe_ai_target, finding_place, manvi_place, manvi_question,
    manvi_target, recommendation, severity_label, skipped_note,
};
use crate::model::text::failure;
use crate::wire::{
    AiReadiness, AiReview, AiReviewSeverity, DiffJumpTarget, ManviReview, ReviewTarget,
};

const SKIPPED_SHOWN: usize = 5;

pub struct AiReviews {
    desk: Desk<Self>,
    number: u64,
    head: String,
    /// The files on screen are of this commit, so a finding can be shown there.
    can_jump: bool,
    readiness: Option<AiReadiness>,
    manvi_on: bool,
    review: Load<AiReview>,
    manvi: Load<ManviReview>,
    /// Rises with the commit, so a review of an older one is dropped.
    turn: Turn,
    now: u64,
}

impl EventEmitter<Word> for AiReviews {}

impl Seat for AiReviews {
    fn desk(&mut self) -> &mut Desk<Self> {
        &mut self.desk
    }
}

impl AiReviews {
    pub fn new(link: Link, number: u64, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            desk: Desk::new(link),
            number,
            head: String::new(),
            can_jump: false,
            readiness: None,
            manvi_on: false,
            review: Load::Idle,
            manvi: Load::Idle,
            turn: Turn::default(),
            now: 0,
        };
        view.read_readiness(cx);
        view.read(
            cx,
            |link| link.backend.manvi_review_enabled(),
            // Unread is off: nothing is sent to a model nobody turned on.
            |this, on, _| this.manvi_on = on.unwrap_or(false),
        );
        view
    }

    fn read_readiness(&mut self, cx: &mut Context<Self>) {
        self.read(
            cx,
            |link| link.backend.ai_readiness(),
            |this, answer, _| {
                this.readiness = Some(answer.unwrap_or_else(|why| AiReadiness {
                    reason: why,
                    ..AiReadiness::default()
                }));
            },
        );
    }

    pub fn show(&mut self, head: &str, can_jump: bool, cx: &mut Context<Self>) {
        if self.head != head {
            self.head = head.into();
            self.review = Load::Idle;
            self.manvi = Load::Idle;
            self.now = self.turn.next();
            cx.notify();
        }
        if self.can_jump != can_jump {
            self.can_jump = can_jump;
            cx.notify();
        }
    }

    fn start_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(readiness) = self.readiness.clone().filter(|r| r.ready) else {
            return;
        };
        if self.review.is_loading() {
            return;
        }
        let model = readiness.cloud.then(|| readiness.model.clone());
        match cloud_question(&readiness) {
            Some(question) => {
                let asked = self.now;
                self.confirm(question, window, cx, move |this, yes, _, cx| {
                    if yes && this.now == asked {
                        this.send_review(model, cx);
                    }
                });
            }
            None => self.send_review(model, cx),
        }
    }

    fn send_review(&mut self, model: Option<String>, cx: &mut Context<Self>) {
        let target = ReviewTarget::PullRequest {
            number: self.number,
            head_oid: self.head.clone(),
        };
        let (number, turn) = (self.number, self.now);
        self.review.start();
        self.read(
            cx,
            move |link| {
                link.backend
                    .ai_review(&link.repo, &target, model.as_deref())
                    .map_err(|why| failure("review", &format!("#{number}"), &why))
            },
            move |this, answer, _| {
                if this.now == turn {
                    this.review.finish(answer);
                }
            },
        );
    }

    fn start_manvi(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(readiness) = self.readiness.clone() else {
            return;
        };
        let Some(target) = manvi_target(&readiness).filter(|_| !self.manvi.is_loading()) else {
            return;
        };
        let (number, head, turn) = (self.number, self.head.clone(), self.now);
        let question = manvi_question(number, &readiness);
        self.confirm(question, window, cx, move |this, yes, _, cx| {
            if !yes || this.now != turn {
                return;
            }
            this.manvi.start();
            this.read(
                cx,
                move |link| {
                    link.backend
                        .manvi_review(&link.repo, number, &head, &target)
                        .map_err(|why| failure("review", &format!("#{number} with Manvi"), &why))
                },
                move |this, answer, cx| {
                    if answer.is_err() {
                        // The model may have gone away.
                        this.read_readiness(cx);
                    }
                    if this.now == turn {
                        this.manvi.finish(answer);
                    }
                },
            );
        });
    }

    fn review_card(&self, review: &AiReview, theme: &Theme) -> gpui::Div {
        let mut card = column();
        if review.unparsed {
            card = card.child(notice(
                "ai-unparsed",
                "Couldn't read the model's answer as findings, so this says nothing about the change.",
                Tone::Info,
                theme,
            ));
        } else {
            card = card
                .when(!review.summary.is_empty(), |this| {
                    this.child(review.summary.clone())
                })
                .when(review.findings.is_empty(), |this| {
                    this.child("The model reported no problems.")
                });
            for (at, finding) in review.findings.iter().enumerate() {
                card = card.child(finding_card(
                    format!("ai-finding-{at}"),
                    finding.severity,
                    &finding.category,
                    &finding.title,
                    caption(finding_place(finding), theme).into_any_element(),
                    &finding.body,
                    finding.suggestion.as_deref().unwrap_or_default(),
                    theme,
                ));
            }
        }
        let skipped = skipped_note(review, SKIPPED_SHOWN);
        card.children(warnings(&review.generation.warnings, "ai-warning", theme))
            .when(!skipped.is_empty(), |this| {
                this.child(caption(skipped, theme))
            })
            .child(caption(
                format!("{} · AI output. It can be wrong or miss problems. Nothing was approved or posted.", review.generation.model),
                theme,
            ))
    }

    fn manvi_card(&self, review: &ManviReview, theme: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let (label, tone) = recommendation(review.recommendation.as_deref());
        let mut card = column()
            .child(
                line()
                    .child(chip(label, tone, theme))
                    .children(review.withheld.clone()),
            )
            .when(!review.summary.is_empty(), |this| {
                this.child(review.summary.clone())
            })
            .when(review.findings.is_empty(), |this| {
                this.child("Manvi reported no findings.")
            });
        for (at, finding) in review.findings.iter().enumerate() {
            let place = match manvi_place(finding).filter(|_| self.can_jump) {
                Some((path, line)) => {
                    let target = DiffJumpTarget {
                        path: path.into(),
                        line,
                    };
                    let named = format!("{path}:{line}");
                    link(format!("manvi-place-{at}"), named.clone(), theme)
                        .aria_label(format!("{named}, show in the diff"))
                        .on_click(
                            cx.listener(move |_, _, _, cx| cx.emit(Word::Jump(target.clone()))),
                        )
                        .into_any_element()
                }
                None => {
                    let named = match finding.line {
                        _ if finding.path.is_empty() => "No place in this change".to_string(),
                        Some(line) => format!("{}:{line}", finding.path),
                        None => finding.path.clone(),
                    };
                    caption(named, theme).into_any_element()
                }
            };
            card = card.child(finding_card(
                format!("manvi-finding-{at}"),
                finding.severity,
                &finding.persona,
                &finding.summary,
                place,
                &finding.note,
                &finding.quote,
                theme,
            ));
        }
        card = card.children(warnings(&review.warnings, "manvi-warning", theme));
        if !review.files_omitted.is_empty() {
            let open = self.desk.is_open("omitted");
            card = card.child(
                disclosure(
                    "manvi-omitted",
                    format!("Files Manvi left out: {}", review.files_omitted.len()),
                    open,
                    theme,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.desk.toggle("omitted");
                    cx.notify();
                })),
            );
            if open {
                card = card.children(review.files_omitted.iter().map(|file| {
                    caption(
                        format!("{} ({})", file.path, file.reason.replace('_', " ")),
                        theme,
                    )
                }));
            }
        }
        card.child(caption(
            format!("{} Reported by Manvi; not independently verified. Advice only. It does not approve, comment or merge.", coverage_note(review)),
            theme,
        ))
    }
}

fn warnings(warnings: &[String], id: &str, theme: &Theme) -> Vec<AnyElement> {
    warnings
        .iter()
        .enumerate()
        .map(|(at, text)| {
            notice(format!("{id}-{at}"), text.clone(), Tone::Warn, theme).into_any_element()
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn finding_card(
    id: String,
    severity: AiReviewSeverity,
    kind: &str,
    title: &str,
    place: AnyElement,
    body: &str,
    quote: &str,
    theme: &Theme,
) -> gpui::Div {
    let (label, tone) = severity_label(severity);
    column()
        .p(px(8.))
        .rounded(px(8.))
        .border_1()
        .border_color(theme.border)
        .child(
            line()
                .child(chip(label, tone, theme))
                .when(!kind.is_empty(), |this| {
                    this.child(chip(kind.to_string(), Tone::Muted, theme))
                })
                .child(
                    div()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .child(title.to_string()),
                ),
        )
        .child(place)
        .when(!body.is_empty(), |this| this.child(body.to_string()))
        .when(!quote.is_empty(), |this| {
            this.child(
                text_box(format!("{id}-quote"), "Code", quote, theme)
                    .font_family(CODE_FONT)
                    .text_size(TEXT_META),
            )
        })
}

impl Render for AiReviews {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let readiness = self.readiness.clone().unwrap_or_default();
        let number = self.number;
        let why_not = |fallback: String| {
            if self.readiness.is_none() {
                "Looking for a model".to_string()
            } else if readiness.reason.is_empty() {
                fallback
            } else {
                readiness.reason.clone()
            }
        };
        let reviewing = self.review.is_loading();
        let made = self.review.value().is_some();
        let off = if reviewing {
            Some("The model is still reviewing".to_string())
        } else {
            (!readiness.ready)
                .then(|| why_not(format!("No model is available to review #{number}.")))
        };
        let label = match (reviewing, made) {
            (true, _) => "Reviewing…",
            (_, true) => "Review again",
            _ => "Review with AI",
        };
        let mut bar = line().child(
            press(
                "ai-review",
                label,
                Tone::Neutral,
                off.as_deref(),
                &theme,
                cx,
                |this: &mut Self, window, cx| this.start_review(window, cx),
            )
            .when(off.is_none(), |this| {
                let target = describe_ai_target(&readiness);
                this.tooltip(waylode_gpui_views::kit::widgets::tip(format!(
                    "Review #{number} with {target}"
                )))
            }),
        );
        if made && !reviewing {
            bar = bar.child(
                button("ai-close", "Close review", Tone::Neutral, &theme).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.review = Load::Idle;
                        cx.notify();
                    },
                )),
            );
        }
        if self.manvi_on {
            let running = self.manvi.is_loading();
            let off = if running {
                Some("Manvi is still reviewing".to_string())
            } else {
                manvi_target(&readiness)
                    .is_none()
                    .then(|| why_not("Manvi has no model to review this pull request with.".into()))
            };
            let label = match (running, self.manvi.value().is_some()) {
                (true, _) => "Manvi is reviewing…",
                (_, true) => "Review with Manvi again",
                _ => "Review with Manvi",
            };
            bar = bar.child(press(
                "manvi-review",
                label,
                Tone::Neutral,
                off.as_deref(),
                &theme,
                cx,
                |this: &mut Self, window, cx| this.start_manvi(window, cx),
            ));
        }
        let error = |id: &'static str, why: Option<&str>| {
            why.map(|why| notice(id, why.to_string(), Tone::Danger, &theme))
        };
        let review = self.review.value().map(|r| self.review_card(r, &theme));
        let manvi = self.manvi.value().cloned();
        let manvi = manvi
            .filter(|_| self.manvi_on)
            .map(|r| self.manvi_card(&r, &theme, cx));
        column()
            .child(bar)
            .children(error("ai-error", self.review.error()))
            .children(review)
            .children(error("manvi-error", self.manvi.error()))
            .children(manvi)
            .children(self.desk.draw())
    }
}
