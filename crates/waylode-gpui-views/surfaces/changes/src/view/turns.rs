// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The working tree as it was after each turn of an agent. Ported from
//! `TurnCheckpointsPanel.svelte`.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    div, prelude::*, px, AnyElement, App, Context, Div, Entity, EventEmitter, FocusHandle,
    Focusable, KeyDownEvent, Role, SharedString, Window,
};
use waylode_gpui_views::kit::format::{grouped, now_seconds, plural, short_hash};
use waylode_gpui_views::kit::load::Turn;
use waylode_gpui_views::kit::theme::TEXT_META;
use waylode_gpui_views::kit::widgets::{
    button, caption, card, chip, disabled_button, empty, failure, icon_button, list_row, loading,
    notice, segment, segments, tip, Tone,
};
use waylode_gpui_views::kit::{
    Destination, Icon, Load, Prefs, SurfaceEvent, TextField, TextFieldEvent, Theme,
};

use super::patch::{churn, Patch, PatchView};
use crate::backend::ChangesBackend;
use crate::model::turn_checkpoints::{
    filter_turns, omission_summary, relative_turn_time, total_omitted, turn_name,
};
use crate::wire::{
    RestoreAnswer, TurnCheckpointDiff, TurnCheckpointList, TurnCheckpointRestore,
    TurnCheckpointSettingsView, TurnCheckpointSummary,
};

const MOST: usize = 60;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum Restore {
    #[default]
    Idle,
    Confirm,
    /// There are uncommitted changes, which restoring would replace.
    Overwrite,
    Running,
}

pub struct Turns {
    backend: Arc<dyn ChangesBackend>,
    repo: String,
    list: Load<TurnCheckpointList>,
    settings: Option<TurnCheckpointSettingsView>,
    saving: bool,
    settings_error: Option<String>,
    filter: Entity<TextField>,
    chosen: Option<TurnCheckpointSummary>,
    previous: bool,
    diff: Load<TurnCheckpointDiff>,
    patch: Entity<PatchView>,
    restore: Restore,
    restore_error: Option<String>,
    restored: Option<TurnCheckpointRestore>,
    list_turn: Turn,
    diff_turn: Turn,
    chosen_turn: Turn,
    focus: FocusHandle,
}

impl EventEmitter<SurfaceEvent> for Turns {}

impl Turns {
    pub fn new(
        backend: Arc<dyn ChangesBackend>,
        prefs: Arc<dyn Prefs>,
        repo: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        super::parts::keep_focus(window, cx);
        let filter = cx.new(|cx| {
            TextField::new("turns-filter", "Filter turn checkpoints", cx)
                .placeholder("Filter turns…")
        });
        cx.subscribe_in(&filter, window, |_, _, event, _, cx| {
            if *event == TextFieldEvent::Changed {
                cx.notify();
            }
        })
        .detach();
        let patch = cx.new(|cx| PatchView::new(backend.clone(), prefs, window, cx));
        let mut this = Self {
            backend,
            repo,
            list: Load::Idle,
            settings: None,
            saving: false,
            settings_error: None,
            filter,
            chosen: None,
            previous: false,
            diff: Load::Idle,
            patch,
            restore: Restore::Idle,
            restore_error: None,
            restored: None,
            list_turn: Turn::default(),
            diff_turn: Turn::default(),
            chosen_turn: Turn::default(),
            focus: cx.focus_handle(),
        };
        this.refresh(cx);
        this
    }

    pub fn set_repository(&mut self, repo: String, cx: &mut Context<Self>) {
        if self.repo != repo {
            self.repo = repo;
            self.list = Load::Idle;
            self.back(cx);
            self.refresh(cx);
        }
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.list.start();
        let turn = self.list_turn.next();
        let (backend, repo) = (self.backend.clone(), self.repo.clone());
        let read = cx.background_spawn(async move {
            (
                backend.list_turn_checkpoints(&repo, MOST),
                backend.turn_checkpoint_settings().ok(),
            )
        });
        cx.spawn(async move |this, cx| {
            let (list, settings) = read.await;
            this.update(cx, |this, cx| {
                if !this.list_turn.is_current(turn) {
                    return;
                }
                this.list.finish(list);
                this.settings = settings.or(this.settings.take());
                let gone = this.chosen.as_ref().is_some_and(|chosen| {
                    matches!(&this.list, Load::Ready(list)
                        if !list.entries.iter().any(|entry| entry.id == chosen.id))
                });
                if gone && this.restore != Restore::Running {
                    this.back(cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn enable(&mut self, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        self.saving = true;
        self.settings_error = None;
        let backend = self.backend.clone();
        let save = cx.background_spawn(async move { backend.turn_checkpoint_settings_save(true) });
        cx.spawn(async move |this, cx| {
            let answer = save.await;
            this.update(cx, |this, cx| {
                this.saving = false;
                match answer {
                    Ok(settings) => this.settings = Some(settings),
                    Err(why) => this.settings_error = Some(why),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn previous_of(&self, id: &str) -> Option<String> {
        let entries = &self.list.value()?.entries;
        let at = entries.iter().position(|entry| entry.id == id)?;
        Some(entries.get(at + 1)?.id.clone())
    }

    fn forget_restore(&mut self) {
        self.restore = Restore::Idle;
        self.restore_error = None;
        self.restored = None;
    }

    fn choose(&mut self, turn: TurnCheckpointSummary, window: &mut Window, cx: &mut Context<Self>) {
        self.previous = self.previous_of(&turn.id).is_some();
        self.chosen = Some(turn);
        self.chosen_turn.next();
        self.forget_restore();
        // So that Escape leaves it even when a pointer opened it.
        window.focus(&self.focus, cx);
        self.read_diff(cx);
    }

    fn back(&mut self, cx: &mut Context<Self>) {
        self.chosen = None;
        self.chosen_turn.next();
        self.diff_turn.next();
        self.diff = Load::Idle;
        self.forget_restore();
        cx.notify();
    }

    fn read_diff(&mut self, cx: &mut Context<Self>) {
        let Some(chosen) = &self.chosen else { return };
        let turn = self.diff_turn.next();
        self.diff = Load::Idle;
        let against = self.previous_of(&chosen.id).filter(|_| self.previous);
        if against.is_some() || chosen.parent.is_some() {
            self.diff.start();
            let (backend, repo, id) = (self.backend.clone(), self.repo.clone(), chosen.id.clone());
            let read = cx.background_spawn(async move {
                backend.diff_turn_checkpoint(&repo, &id, against.as_deref())
            });
            cx.spawn(async move |this, cx| {
                let answer = read.await;
                this.update(cx, |this, cx| {
                    if !this.diff_turn.is_current(turn) {
                        return;
                    }
                    this.diff.finish(answer);
                    if let Load::Ready(diff) = &this.diff {
                        let patch = Patch {
                            text: diff.patch.clone(),
                            truncated: diff.truncated,
                            redacted: diff.redacted,
                            empty: "No textual diff recorded for this turn.",
                            open_up_to: 4,
                            ..Patch::default()
                        };
                        this.patch.update(cx, |view, cx| view.set_patch(patch, cx));
                    }
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
        cx.notify();
    }

    fn run_restore(&mut self, force: bool, cx: &mut Context<Self>) {
        let Some(chosen) = self
            .chosen
            .clone()
            .filter(|_| self.restore != Restore::Running)
        else {
            return;
        };
        self.restore = Restore::Running;
        self.restore_error = None;
        self.restored = None;
        let (backend, repo) = (self.backend.clone(), self.repo.clone());
        let at = repo.clone();
        let turn = self.chosen_turn.next();
        let run = cx.background_spawn(async move {
            backend.restore_turn_checkpoint(&at, None, &chosen.ref_name, force)
        });
        cx.spawn(async move |this, cx| {
            let answer = run.await;
            this.update(cx, |this, cx| {
                // Another turn may be open by now; the files changed anyway.
                let here = this.chosen_turn.is_current(turn);
                match answer {
                    Ok(RestoreAnswer::Restored(done)) => {
                        if here {
                            this.restore = Restore::Idle;
                            this.restored = Some(done);
                        } else {
                            let text = format!("Restored snapshot {}", short_hash(&done.commit));
                            cx.emit(SurfaceEvent::success(text));
                        }
                        cx.emit(SurfaceEvent::RepositoryChanged(PathBuf::from(&repo)));
                        if this.repo == repo {
                            this.refresh(cx);
                        }
                    }
                    Ok(RestoreAnswer::WouldOverwrite(_)) if here && !force => {
                        this.restore = Restore::Overwrite;
                    }
                    Ok(RestoreAnswer::WouldOverwrite(why)) | Err(why) => {
                        if here {
                            this.restore = Restore::Idle;
                            this.restore_error = Some(why);
                        } else {
                            let text = format!("Couldn't restore the turn checkpoint. {why}");
                            cx.emit(SurfaceEvent::error(text));
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key != "escape" || self.chosen.is_none() {
            return;
        }
        cx.stop_propagation();
        window.focus(&self.focus, cx);
        if matches!(self.restore, Restore::Confirm | Restore::Overwrite) {
            self.forget_restore();
            cx.notify();
        } else {
            self.back(cx);
        }
    }

    fn render_restore(&self, commit: &str, theme: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        let cancel = || {
            button("turn-restore-cancel", "Cancel", Tone::Neutral, theme).on_click(cx.listener(
                |this, _, _, cx| {
                    this.forget_restore();
                    cx.notify();
                },
            ))
        };
        let (title, text, go) = match self.restore {
            Restore::Confirm => (
                "Restore this turn checkpoint?",
                format!("Replaces tracked files in the working tree with snapshot {}. A pre-restore snapshot is recorded under refs/gitpulse/ops/ before any files change.", short_hash(commit)),
                button("turn-restore-confirm", "Confirm restore", Tone::Primary, theme)
                    .on_click(cx.listener(|this, _, _, cx| this.run_restore(false, cx))),
            ),
            Restore::Overwrite => (
                "Uncommitted changes detected",
                format!("Working tree has uncommitted changes. Confirm overwrite to replace them with snapshot {} (a pre-restore undo snapshot will still be recorded).", short_hash(commit)),
                button(
                    "turn-restore-overwrite",
                    "Overwrite uncommitted changes",
                    Tone::Danger,
                    theme,
                )
                .on_click(cx.listener(|this, _, _, cx| this.run_restore(true, cx))),
            ),
            _ => return None,
        };
        Some(
            card(theme)
                .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child(title))
                .child(caption(text, theme))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(6.))
                        .child(go)
                        .child(cancel()),
                ),
        )
    }

    fn render_chosen(
        &self,
        turn: &TurnCheckpointSummary,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let hashes = match &self.diff {
            Load::Ready(diff) => format!(
                "{} → {}",
                short_hash(&diff.base_commit),
                short_hash(&diff.commit)
            ),
            _ => short_hash(&turn.commit).to_string(),
        };
        let previous = self.previous_of(&turn.id).is_some();
        let omitted = total_omitted(&turn.omissions) > 0 || turn.omissions.wholesale.is_some();
        let session = turn.session_id.as_deref();
        let facts = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .text_size(TEXT_META)
            .text_color(theme.muted)
            .child(relative_turn_time(turn.created_at, now_seconds()))
            .children(turn.branch.clone())
            .children(turn.event.clone())
            .children(session.map(|id| {
                let short: String = id.chars().take(8).collect();
                div()
                    .id("turn-session")
                    .tooltip(tip(format!("Session {id}")))
                    .child(chip(short, Tone::Neutral, theme))
            }))
            .child(stats(turn, theme));
        let top = div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(6.))
            .p(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        button("turn-back", "Turns", Tone::Neutral, theme)
                            .aria_label("Back to the turns")
                            .on_click(cx.listener(|this, _, _, cx| this.back(cx))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(caption(hashes, theme)),
                    )
                    .child(if self.restore == Restore::Running {
                        disabled_button("turn-restore", "Restoring…", "it is running", theme)
                    } else {
                        button("turn-restore", "Restore", Tone::Neutral, theme).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.forget_restore();
                                this.restore = Restore::Confirm;
                                cx.notify();
                            }),
                        )
                    }),
            )
            .children(self.render_restore(&turn.commit, theme, cx))
            .children(
                self.restore_error
                    .clone()
                    .map(|why| notice("turn-restore-error", why, Tone::Danger, theme)),
            )
            .children(self.restored.as_ref().map(|done| {
                let text = format!(
                    "Restored snapshot {}. Undo reference: {}",
                    short_hash(&done.commit),
                    done.op_snapshot_ref
                );
                notice("turn-restored", text, Tone::Ok, theme)
            }))
            .child(div().child(SharedString::from(turn_name(turn).to_string())))
            .child(facts)
            .when(previous && turn.parent.is_some(), |this| {
                let choice = |id, label, on, previous| {
                    segment(id, label, on, theme).on_click(cx.listener(
                        move |this, _, _, cx: &mut Context<Self>| {
                            this.previous = previous;
                            this.read_diff(cx);
                        },
                    ))
                };
                this.child(
                    segments("turn-base", "Diff base", theme)
                        .child(choice(
                            "turn-base-previous",
                            "Previous turn",
                            self.previous,
                            true,
                        ))
                        .child(choice(
                            "turn-base-head",
                            "Since HEAD",
                            !self.previous,
                            false,
                        )),
                )
            })
            .when(omitted, |this| {
                let lines = omission_summary(&turn.omissions);
                let text = format!("Checkpoint omissions\n{}", lines.join("\n"));
                this.child(notice("turn-omissions", text, Tone::Warn, theme))
            });
        let body: AnyElement = match &self.diff {
            Load::Idle => div()
                .p(px(8.))
                .child(caption(
                    "Initial checkpoint has no parent commit or earlier turn to diff against.",
                    theme,
                ))
                .into_any_element(),
            Load::Loading { .. } => {
                loading("turn-diff-loading", "Loading turn diff…", theme, cx).into_any_element()
            }
            Load::Failed { message, .. } => failure(
                "turn-diff-failed",
                "Couldn't read the turn's diff",
                message,
                button("turn-diff-retry", "Try again", Tone::Neutral, theme)
                    .on_click(cx.listener(|this, _, _, cx| this.read_diff(cx))),
                theme,
            )
            .into_any_element(),
            Load::Ready(_) => self.patch.clone().into_any_element(),
        };
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .child(top)
            .child(div().flex_1().min_h_0().px(px(8.)).child(body))
    }

    fn render_off(
        &self,
        settings: &TurnCheckpointSettingsView,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let text = if settings.supported {
            let mut text = "Enable capture to snapshot the working tree under refs/gitpulse/turns/ at agent turn boundaries.".to_string();
            if settings.direct {
                text += " On this system the agent's hook writes the checkpoint itself. A repository too slow to snapshot in 3 seconds is skipped.";
            }
            text
        } else {
            "Automatic turn checkpoint capture is available on macOS, Linux and Windows only. Existing checkpoints still appear here when present.".into()
        };
        let enable = if self.saving {
            disabled_button("turns-enable", "Enabling…", "it is being saved", theme)
        } else if settings.supported {
            button(
                "turns-enable",
                "Enable turn checkpoints",
                Tone::Primary,
                theme,
            )
            .on_click(cx.listener(|this, _, _, cx| this.enable(cx)))
        } else {
            let why = "it is not available on this system";
            disabled_button("turns-enable", "Enable turn checkpoints", why, theme)
        };
        div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(8.))
            .child(empty(
                "turns-off",
                "Turn checkpoint capture is off by default.",
                text,
                theme,
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_center()
                    .gap(px(6.))
                    .child(enable)
                    .child(
                        button("turns-settings", "Open Settings", Tone::Neutral, theme).on_click(
                            cx.listener(|_, _, _, cx| {
                                cx.emit(SurfaceEvent::Go(Destination::Settings {
                                    section: Some("agents".into()),
                                }));
                            }),
                        ),
                    ),
            )
            .children(
                self.settings_error
                    .clone()
                    .map(|why| notice("turns-enable-failed", why, Tone::Danger, theme)),
            )
    }

    fn render_list(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let head = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(4.))
            .p(px(6.))
            .child(div().flex_1().min_w_0().child(self.filter.clone()))
            .child(
                icon_button(
                    "turns-refresh",
                    Icon::RotateCcw,
                    "Refresh turn checkpoints",
                    theme,
                )
                .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
            );
        let body = div()
            .id("turns-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(6.))
            .pb(px(6.))
            .flex()
            .flex_col()
            .gap(px(2.));
        let body = body.children(self.list.error().map(|why| {
            failure(
                "turns-failed",
                "Couldn't read the turn checkpoints",
                why,
                button("turns-retry", "Try again", Tone::Neutral, theme)
                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                theme,
            )
        }));
        let body = match self.list.value() {
            None if self.list.error().is_some() => body,
            None => body.child(loading(
                "turns-loading",
                "Loading turn checkpoints…",
                theme,
                cx,
            )),
            Some(list) => {
                let query = self.filter.read(cx).text();
                let found = filter_turns(&list.entries, &query);
                let now = now_seconds();
                let off = self.settings.as_ref().filter(|settings| !settings.enabled);
                let body = match (found.is_empty(), list.entries.is_empty(), off) {
                    (false, ..) => body,
                    (true, false, _) => {
                        body.child(empty("turns-none", "No turns match filter.", "", theme))
                    }
                    (true, true, Some(settings)) => {
                        body.child(self.render_off(settings, theme, cx))
                    }
                    (true, true, None) => body.child(empty(
                        "turns-none",
                        "No turn checkpoints recorded yet.",
                        "Waiting for the next agent turn snapshot under refs/gitpulse/turns/.",
                        theme,
                    )),
                };
                body.children(
                    found
                        .into_iter()
                        .map(|at| render_row(at, &list.entries[at], now, theme, cx)),
                )
                .when(list.truncated, |this| {
                    this.child(caption(
                        format!(
                            "Showing {} of {} checkpoints.",
                            list.entries.len(),
                            grouped(list.total as u64)
                        ),
                        theme,
                    ))
                })
            }
        };
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .child(head)
            .child(body)
    }
}

fn stats(turn: &TurnCheckpointSummary, theme: &Theme) -> impl IntoElement {
    div()
        .id(SharedString::from(format!("turn-stats-{}", turn.id)))
        .flex()
        .flex_none()
        .when(!turn.stats_complete, |this| {
            this.tooltip(tip("Stats truncated at capture limit"))
                .child("~")
        })
        .child(churn(turn.additions, turn.deletions, theme))
}

fn render_row(
    at: usize,
    turn: &TurnCheckpointSummary,
    now: i64,
    theme: &Theme,
    cx: &mut Context<Turns>,
) -> impl IntoElement {
    let name = turn_name(turn).to_string();
    let when = relative_turn_time(turn.created_at, now);
    let omitted = total_omitted(&turn.omissions);
    let branch = turn.branch.as_ref().map(|branch| format!(" · {branch}"));
    let files = plural(turn.files, "file", "files") + &branch.unwrap_or_default();
    let chosen = turn.clone();
    let accent = theme.accent;
    list_row(
        format!("turn-row-{at}"),
        format!("{name}, {when}, {files}"),
        false,
        theme,
    )
    .role(Role::Button)
    .tab_stop(true)
    .focusable()
    .border_1()
    .border_color(gpui::transparent_black())
    .focus_visible(move |style| style.border_color(accent))
    .h_auto()
    .py(px(4.))
    .flex_col()
    .items_start()
    .gap(px(2.))
    .child(
        div()
            .flex()
            .w_full()
            .gap(px(6.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(SharedString::from(name)),
            )
            .child(caption(when, theme)),
    )
    .child(
        div()
            .flex()
            .w_full()
            .gap(px(6.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(caption(files, theme)),
            )
            .when(omitted > 0, |this| {
                this.child(
                    div()
                        .id(SharedString::from(format!("turn-omitted-{at}")))
                        .tooltip(tip(format!("{omitted} omitted files")))
                        .text_size(TEXT_META)
                        .text_color(theme.warn)
                        .child(format!("!{omitted}")),
                )
            })
            .child(stats(turn, theme)),
    )
    .on_click(cx.listener(move |this, _, window, cx| this.choose(chosen.clone(), window, cx)))
}

impl Focusable for Turns {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Turns {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let chosen = self.chosen.clone();
        div()
            .id("turns")
            .debug_selector(|| "turns".into())
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .size_full()
            .min_h_0()
            .child(match &chosen {
                Some(turn) => self.render_chosen(turn, &theme, cx),
                None => self.render_list(&theme, cx),
            })
    }
}
