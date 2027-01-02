// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The banner over a parked operation, ported from `OperationBanner.svelte`.

use gpui::{div, prelude::*, px, Context, EventEmitter, FontWeight, Window};
use waylode_gpui_views::kit::theme::TEXT_META;
use waylode_gpui_views::kit::widgets::{caption, card, code, notice, row_id, tip, Tone};
use waylode_gpui_views::kit::{icon, Icon, SurfaceEvent, Theme, ToastKind};

use super::model::{
    action_consequence, action_label, headline, is_destructive, next_step, ordered_actions,
    OperationState,
};
use crate::backend::Host;
use crate::text::{failure, head};
use crate::ui::{button_if, lines, policy_note, run};
use crate::wire::{OperationAction, TerminalRunResult};

/// What an armed action was armed for: with any of it changed, the press that
/// confirms would fire at something the person never looked at.
type Seen = (crate::wire::OperationKind, Option<usize>, usize);

pub struct OperationBanner {
    host: Host,
    state: OperationState,
    /// The action pressed once; the second press runs it.
    armed: Option<(OperationAction, Seen)>,
    busy: Option<String>,
    failure: Option<String>,
    /// What Git said about the last bisect step.
    told: Option<String>,
    /// The view around it is saving: nothing here may run.
    held: bool,
}

impl EventEmitter<SurfaceEvent> for OperationBanner {}

impl OperationBanner {
    pub fn new(host: Host) -> Self {
        Self {
            host,
            state: OperationState::default(),
            armed: None,
            busy: None,
            failure: None,
            told: None,
            held: false,
        }
    }

    pub fn state(&self) -> &OperationState {
        &self.state
    }

    pub fn is_shown(&self) -> bool {
        self.state.probe_failed || self.state.operation.is_some()
    }

    pub fn set_state(&mut self, state: OperationState, cx: &mut Context<Self>) {
        if state != self.state {
            self.state = state;
            let seen = self.seen();
            self.armed = self.armed.take().filter(|(_, was)| Some(*was) == seen);
            cx.notify();
        }
    }

    pub fn hold(&mut self, held: bool, cx: &mut Context<Self>) {
        self.held = held;
        cx.notify();
    }

    fn seen(&self) -> Option<Seen> {
        let op = self.state.operation.as_ref()?;
        Some((op.kind, op.current_step, op.conflicted_total))
    }

    fn blocked(&self) -> Option<&'static str> {
        if self.busy.is_some() {
            Some("Git is still at work on this.")
        } else {
            self.held.then_some("A file is being saved.")
        }
    }

    fn failed(&mut self, text: String, cx: &mut Context<Self>) {
        cx.emit(SurfaceEvent::error(text.clone()));
        self.failure = Some(text);
    }

    fn press(&mut self, action: OperationAction, window: &mut Window, cx: &mut Context<Self>) {
        let Some(seen) = self.seen().filter(|_| self.blocked().is_none()) else {
            return;
        };
        if is_destructive(action) && self.armed != Some((action, seen)) {
            self.armed = Some((action, seen));
            return cx.notify();
        }
        self.armed = None;
        self.busy = Some(format!("{action:?}"));
        self.failure = None;
        let repo = self.host.repo.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| backend.repo_operation_action(&repo, action),
            |view, done, _, cx| {
                view.busy = None;
                match done {
                    Ok(done) => {
                        if let Some(note) = policy_note(&done.policy) {
                            cx.emit(SurfaceEvent::toast(ToastKind::Warning, note));
                        }
                    }
                    Err(error) => view.failed(failure("finish", "the operation", &error), cx),
                }
                // A refused step can have moved the repository all the same.
                cx.emit(SurfaceEvent::RepositoryChanged(
                    view.host.repo.clone().into(),
                ));
            },
        );
        cx.notify();
    }

    fn mark(&mut self, verdict: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        if self.blocked().is_some() {
            return;
        }
        self.armed = None;
        self.busy = Some(verdict.into());
        self.failure = None;
        self.told = None;
        let repo = self.host.repo.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| {
                let args = ["git", "bisect", verdict].map(str::to_string);
                backend
                    .terminal_run(&repo, &args, None)
                    .and_then(|ran| told(ran, verdict))
            },
            move |view, done, _, cx| {
                view.busy = None;
                match done {
                    Ok(text) => {
                        if let Some(first) = text.lines().next() {
                            cx.emit(SurfaceEvent::toast(ToastKind::Info, head(first, 300)));
                            view.told = Some(text);
                        }
                        cx.emit(SurfaceEvent::RepositoryChanged(
                            view.host.repo.clone().into(),
                        ));
                    }
                    Err(error) => {
                        view.failed(failure("step", &format!("bisect ({verdict})"), &error), cx);
                    }
                }
            },
        );
        cx.notify();
    }
}

fn told(ran: TerminalRunResult, verdict: &str) -> Result<String, String> {
    let passed = ran.exit_code == Some(0) && !ran.timed_out && !ran.cancelled;
    let (out, err) = (ran.stdout_tail.trim(), ran.stderr_tail.trim());
    let pick = |first: &str, then: &str| {
        let text = if first.is_empty() { then } else { first };
        text.to_string()
    };
    if passed {
        return Ok(pick(out, err));
    }
    let why = pick(err, out);
    Err(if why.is_empty() {
        format!("git bisect {verdict} failed")
    } else {
        why
    })
}

impl Render for OperationBanner {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        if self.state.probe_failed {
            let text = "Repository state unknown. Waylode couldn't check whether a merge, rebase or cherry-pick is in progress here. Run git status in the Terminal view before making changes.";
            return notice("operation-unknown", text, Tone::Warn, &theme).into_any_element();
        }
        let Some(op) = &self.state.operation else {
            return div().into_any_element();
        };
        let blocked = self.blocked();
        let mut row = div().flex().flex_wrap().items_center().gap(px(6.));
        if op.kind == crate::wire::OperationKind::Bisect {
            for (verdict, label, why, tone) in [
                (
                    "good",
                    "Good",
                    "Mark current commit as good (git bisect good)",
                    Tone::Primary,
                ),
                (
                    "bad",
                    "Bad",
                    "Mark current commit as bad (git bisect bad)",
                    Tone::Danger,
                ),
                (
                    "skip",
                    "Skip",
                    "Skip untestable commit (git bisect skip)",
                    Tone::Neutral,
                ),
            ] {
                let press =
                    cx.listener(move |view: &mut Self, _: &gpui::ClickEvent, window, cx| {
                        view.mark(verdict, window, cx);
                    });
                let mark = button_if(
                    row_id("bisect", verdict),
                    label,
                    tone,
                    blocked,
                    &theme,
                    press,
                );
                row = row.child(mark.when(blocked.is_none(), |this| this.tooltip(tip(why))));
            }
        }
        for action in ordered_actions(op) {
            let armed = self.armed.is_some_and(|(a, _)| a == action);
            let label = action_label(op.kind, action);
            let label = if armed {
                format!("Confirm: {label}")
            } else {
                label
            };
            let tone = match action {
                OperationAction::Continue => Tone::Primary,
                _ if armed => Tone::Danger,
                _ => Tone::Neutral,
            };
            let id = row_id("operation", format!("{action:?}").to_lowercase());
            let press = cx.listener(move |view: &mut Self, _: &gpui::ClickEvent, window, cx| {
                view.press(action, window, cx);
            });
            let why = action_consequence(op.kind, action);
            row = row.child(
                button_if(id, label, tone, blocked, &theme, press)
                    .when(blocked.is_none(), |this| this.tooltip(tip(why))),
            );
        }
        if self.armed.is_some() {
            row = row.child(button_if(
                "operation-disarm",
                "Cancel",
                Tone::Neutral,
                None,
                &theme,
                cx.listener(|view, _, _, cx| {
                    view.armed = None;
                    cx.notify();
                }),
            ));
        }
        let consequence = self
            .armed
            .map(|(action, _)| action_consequence(op.kind, action));
        let warnings = op.warnings.iter().enumerate();
        card(&theme)
            .id("operation")
            .debug_selector(|| "operation".into())
            .role(gpui::Role::Status)
            .aria_label(headline(op))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(icon(Icon::GitMerge, px(15.), theme.accent))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(headline(op))),
            )
            .child(caption(next_step(op), &theme))
            .children(
                op.incoming_ref
                    .as_ref()
                    .map(|name| caption(format!("Applying {name}"), &theme)),
            )
            .children(warnings.map(|(at, text)| {
                notice(
                    row_id("operation-warning", at),
                    text.clone(),
                    Tone::Warn,
                    &theme,
                )
            }))
            .children(self.told.as_ref().map(|text| {
                let text = code("").child(lines(text)).text_size(TEXT_META);
                div()
                    .id("bisect-output")
                    .debug_selector(|| "bisect-output".into())
                    .max_h(px(96.))
                    .overflow_y_scroll()
                    .child(text)
            }))
            .children(
                self.failure
                    .as_ref()
                    .map(|text| notice("operation-failure", text.clone(), Tone::Danger, &theme)),
            )
            .child(row)
            .children(
                consequence.map(|text| notice("operation-consequence", text, Tone::Danger, &theme)),
            )
            .into_any_element()
    }
}
