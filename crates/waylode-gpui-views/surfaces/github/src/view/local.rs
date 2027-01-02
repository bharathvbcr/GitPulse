// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What can be checked on this computer before a push: the CI pipeline, and
//! the messages of the commits that are not pushed yet.

use gpui::{div, prelude::*, px, Context, Div, EventEmitter, Window};
use waylode_gpui_views::kit::format::short_hash;
use waylode_gpui_views::kit::widgets::{
    caption, chip, disclosure, icon_button, loading, notice, Tone,
};
use waylode_gpui_views::kit::{Icon, Load, Theme};

use super::desk::{press, Desk, Link, Seat, Word};
use super::parts::{column, line, panel, section_title, text_box};
use crate::model::releases::summarize_review;
use crate::model::runs::ci_local_verdict;
use crate::model::text::failure;
use crate::wire::{BranchInfo, CiLocalReport, CommitReviewReport, ReviewSeverity};

/// The commits that are not pushed, as far as the branch list tells.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outgoing {
    Unknown(String),
    None,
    Ahead { count: u64, upstream: String },
}

pub fn outgoing(branches: &Load<Vec<BranchInfo>>) -> Outgoing {
    let listed = branches.value().into_iter().flatten();
    let current = { listed }.find(|branch| branch.is_current && !branch.is_remote);
    let Some(branch) = current else {
        let why = if branches.error().is_some() {
            "The branch list couldn't be read."
        } else if branches.value().is_none() {
            "Still reading the branch list."
        } else {
            "No branch is checked out."
        };
        return Outgoing::Unknown(why.into());
    };
    let upstream = branch.upstream.as_deref().unwrap_or_default().trim();
    if upstream.is_empty() {
        return Outgoing::Unknown("This branch has no upstream, so unpushed commits can't be counted. A review compares against the default branch.".into());
    }
    if branch.is_gone {
        return Outgoing::Unknown(format!(
            "The upstream {upstream} no longer exists, so unpushed commits can't be counted."
        ));
    }
    match branch.ahead_count {
        0 => Outgoing::None,
        count => Outgoing::Ahead {
            count,
            upstream: upstream.into(),
        },
    }
}

fn seconds(ms: u64) -> String {
    format!("{:.1}s", ms as f64 / 1000.)
}

pub struct LocalChecks {
    desk: Desk<Self>,
    ci: Load<CiLocalReport>,
    ci_folded: bool,
    outgoing: Outgoing,
    review: Load<CommitReviewReport>,
}

impl EventEmitter<Word> for LocalChecks {}

impl Seat for LocalChecks {
    fn desk(&mut self) -> &mut Desk<Self> {
        &mut self.desk
    }
}

impl LocalChecks {
    pub fn new(link: Link) -> Self {
        Self {
            desk: Desk::new(link),
            ci: Load::Idle,
            ci_folded: false,
            outgoing: Outgoing::None,
            review: Load::Idle,
        }
    }

    pub fn set_outgoing(&mut self, outgoing: Outgoing, cx: &mut Context<Self>) {
        if self.outgoing != outgoing {
            self.outgoing = outgoing;
            cx.notify();
        }
    }

    pub fn is_running(&self) -> bool {
        self.ci.is_loading()
    }

    pub fn run(&mut self, cx: &mut Context<Self>) {
        if self.is_running() {
            return;
        }
        self.ci = Load::Idle;
        self.ci.start();
        self.read(
            cx,
            |link| {
                let run = link.backend.ci_local(&link.repo);
                run.map_err(|why| failure("start", "CI:local", &why))
            },
            |this, answer, _| this.ci.finish(answer),
        );
        cx.notify();
    }

    fn review(&mut self, cx: &mut Context<Self>) {
        if self.review.is_loading() {
            return;
        }
        self.review.start();
        self.read(
            cx,
            |link| {
                let read = link.backend.review_outgoing(&link.repo);
                read.map_err(|why| failure("review", "outgoing commits", &why))
            },
            |this, answer, _| this.review.finish(answer),
        );
        cx.notify();
    }

    fn ci_card(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        if self.is_running() {
            return Some(panel(theme).child(loading("ci-running", "Running this repository's CI pipeline locally (type-check, tests, build, fmt, clippy, cargo test)…", theme, cx)));
        }
        if let Some(why) = self.ci.error() {
            let why = notice("ci-failed", why.to_string(), Tone::Danger, theme);
            return Some(column().child(why));
        }
        let report = self.ci.value()?;
        let open = !self.ci_folded;
        let (ink, scope) = (
            if report.failed > 0 {
                theme.danger
            } else {
                theme.ok
            },
            &report.test_scope,
        );
        let mut card = panel(theme).child(
            line()
                .child(
                    disclosure(
                        "ci-steps",
                        format!("CI:local {}", ci_local_verdict(report)),
                        open,
                        theme,
                    )
                    .text_color(ink)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.ci_folded = !this.ci_folded;
                        cx.notify();
                    })),
                )
                .child(caption(
                    format!("{} total", seconds(report.total_duration_ms)),
                    theme,
                ))
                .child(div().flex_1())
                .child(
                    icon_button("ci-dismiss", Icon::X, "Dismiss the CI:local report", theme)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.ci = Load::Idle;
                            cx.notify();
                        })),
                ),
        );
        if !scope.reason.is_empty() {
            let reason = &scope.reason;
            let text = if scope.fail_closed {
                format!("full suite — {reason}")
            } else {
                let from = match scope.seeds.len() {
                    0 => String::new(),
                    count => format!(" from {count} changed path(s)"),
                };
                format!("affected: {} test file(s){from}", scope.test_files.len())
            };
            let tone = if scope.fail_closed {
                theme.warn
            } else {
                theme.muted
            };
            card = card.child(div().text_color(tone).child(text));
        }
        for (at, step) in report.steps.iter().enumerate().filter(|_| open) {
            let key = format!("ci-step-{at}");
            let shown = self.desk.is_open(&key);
            let tone = match step.status.as_str() {
                "passed" => Tone::Ok,
                "failed" => Tone::Danger,
                _ => Tone::Muted,
            };
            let row = line()
                .child(chip(step.status.clone(), tone, theme))
                .child(
                    disclosure(key.clone(), step.name.clone(), shown, theme).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.desk.toggle(&key);
                            cx.notify();
                        },
                    )),
                )
                .child(caption(step.command.clone(), theme).truncate())
                .child(div().flex_1())
                .child(caption(seconds(step.duration_ms), theme));
            card = card.child(row).when(shown, |this| {
                let text = if step.detail.is_empty() {
                    "This step printed nothing."
                } else {
                    &step.detail
                };
                let name = format!("Output of {}", step.name);
                this.child(text_box(format!("ci-output-{at}"), name, text, theme))
            });
        }
        let recorded = if report.recorded_commit.is_empty() {
            let why = match report.not_recorded_reason.as_str() {
                "" => "no reason was given",
                why => why,
            };
            caption(format!("not recorded — {why}"), theme)
        } else {
            let commit = short_hash(&report.recorded_commit);
            div()
                .text_color(theme.ok)
                .child(format!("recorded on {commit}"))
        };
        Some(
            card.child(recorded)
                .when(!report.signal_error.is_empty(), |this| {
                    let why = report.signal_error.clone();
                    this.child(notice("ci-signal", why, Tone::Warn, theme))
                }),
        )
    }

    fn outgoing_card(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        if self.outgoing == Outgoing::None {
            return None;
        }
        let review = self.review.value();
        let ahead = match &self.outgoing {
            Outgoing::Ahead { count, upstream } => {
                let text = format!("{count} unpushed");
                Some(
                    chip(text, Tone::Neutral, theme)
                        .id("outgoing-count")
                        .tooltip(waylode_gpui_views::kit::widgets::tip(format!(
                            "Ahead of {upstream}"
                        ))),
                )
            }
            _ => None,
        };
        let found = review.map(|review| {
            let count = review.findings.len();
            let word = if count == 1 { "finding" } else { "findings" };
            let tone = if count == 0 { Tone::Ok } else { Tone::Warn };
            chip(format!("{count} {word}"), tone, theme)
        });
        let busy = self.review.is_loading();
        let mut card = panel(theme)
            .child(
                line()
                    .child(section_title("Outgoing commits"))
                    .children(ahead)
                    .children(found)
                    .child(div().flex_1())
                    .child(press(
                        "outgoing-review",
                        "Review messages",
                        Tone::Neutral,
                        busy.then_some("The messages are being reviewed"),
                        theme,
                        cx,
                        |this: &mut Self, _, cx| this.review(cx),
                    )),
            )
            .child(caption("Conventional format, duplicate subjects, issue links and length, checked before you push.", theme));
        if let Outgoing::Unknown(why) = &self.outgoing {
            let text = format!("Couldn't check for unpushed commits. {why}");
            card = card.child(notice("outgoing-unknown", text, Tone::Muted, theme));
        }
        if let Some(why) = self.review.error() {
            let why = why.to_string();
            card = card.child(notice("outgoing-failed", why, Tone::Danger, theme));
        }
        if busy {
            return Some(card.child(loading(
                "outgoing-reading",
                "Reviewing commit headers",
                theme,
                cx,
            )));
        }
        let Some(review) = review else {
            return Some(card);
        };
        card = card.child(caption(
            format!("{} {}", summarize_review(review), review.range),
            theme,
        ));
        if review.findings.is_empty() {
            return Some(card.child(caption("No commit-message findings.", theme)));
        }
        let findings = review.findings.iter().map(|finding| {
            let ink = match finding.severity {
                ReviewSeverity::Error => theme.danger,
                ReviewSeverity::Warning => theme.warn,
                ReviewSeverity::Info => theme.muted,
            };
            column()
                .gap(px(1.))
                .child(
                    line()
                        .child(
                            div()
                                .text_color(theme.accent)
                                .child(finding.short_id.clone()),
                        )
                        .child(div().text_color(ink).child(finding.code.clone())),
                )
                .child(div().truncate().child(finding.subject.clone()))
                .child(caption(finding.detail.clone(), theme))
        });
        Some(
            card.child(
                column()
                    .id("outgoing-findings")
                    .max_h(px(224.))
                    .overflow_y_scroll()
                    .children(findings),
            ),
        )
    }
}

impl Render for LocalChecks {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        column()
            .gap(px(10.))
            .children(self.ci_card(&theme, cx))
            .children(self.outgoing_card(&theme, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn branch(upstream: Option<&str>, is_gone: bool, ahead_count: u64) -> Load<Vec<BranchInfo>> {
        Load::Ready(vec![BranchInfo {
            name: "feat/x".into(),
            is_current: true,
            upstream: upstream.map(String::from),
            is_gone,
            ahead_count,
            ..BranchInfo::default()
        }])
    }

    fn why(branches: Load<Vec<BranchInfo>>) -> String {
        match outgoing(&branches) {
            Outgoing::Unknown(why) => why,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn commits_are_counted_only_against_an_upstream() {
        let ahead = Outgoing::Ahead {
            count: 2,
            upstream: "origin/feat/x".into(),
        };
        assert_eq!(outgoing(&branch(Some("origin/feat/x"), false, 2)), ahead);
        assert_eq!(
            outgoing(&branch(Some("origin/feat/x"), false, 0)),
            Outgoing::None
        );
        assert!(why(branch(None, false, 2)).contains("no upstream"));
        assert!(why(branch(Some("origin/gone"), true, 2)).contains("no longer exists"));
    }

    #[test]
    fn an_unread_branch_list_is_not_a_clean_one() {
        assert!(why(Load::Idle).contains("Still reading"));
        let failed = Load::Failed {
            message: "x".into(),
            last: None,
        };
        assert!(why(failed).contains("couldn't be read"));
        assert!(why(Load::Ready(Vec::new())).contains("No branch is checked out"));
    }
}
