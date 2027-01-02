// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What is going on in the repository: what is uncommitted, and about the file
//! in front, its last commits.

use std::ops::Range;
use std::time::Duration;

use gpui::{
    div, prelude::*, px, uniform_list, AnyElement, Context, Entity, EventEmitter, Role, Task,
    Window,
};
use waylode_gpui_views::explorer::backend::HistoryPage;
use waylode_gpui_views::kit::format::{date_time, now_seconds, relative_time, short_hash};
use waylode_gpui_views::kit::load::Turn;
use waylode_gpui_views::kit::widgets::{
    button, caption, card, chip, disabled_button, empty, failure, icon_button, loading, notice,
    tip, Tone,
};
use waylode_gpui_views::kit::{icon, Destination, Icon, Load, SurfaceEvent, Theme};

use super::actions::Actions;
use super::{ask, file_icon, pressable};
use crate::model::agents::AgentEdits;
use crate::model::file_query::StatusScope;
use crate::model::file_status::{
    classify, has_unstaged_changes, is_untracked_code, matches_scope, summarize, understated_title,
    understated_total_title, ChangeKind,
};
use crate::model::grouped;
use crate::wire::{FileStatus, LanguageInfo};

const ROW_HEIGHT: f32 = 58.;
/// Cards drawn before the list gets its own scroll.
const MOST_ROWS: usize = 8;
const COMMITS: usize = 6;

#[derive(Clone, Debug, PartialEq)]
pub enum PulseEvent {
    Open(String),
    Blame(String),
    Hide,
    Surface(SurfaceEvent),
}

pub struct Pulse {
    actions: Entity<Actions>,
    path: Option<String>,
    language: Option<LanguageInfo>,
    history: Load<HistoryPage>,
    turn: Turn,
    /// When the statuses were last read, in seconds.
    read_at: i64,
    last: Option<std::rc::Rc<Vec<FileStatus>>>,
    pub(super) edits: AgentEdits,
    _tick: Task<()>,
}

impl EventEmitter<PulseEvent> for Pulse {}

impl Pulse {
    pub fn new(actions: Entity<Actions>, cx: &mut Context<Self>) -> Self {
        cx.observe(&actions, |this, actions, cx| {
            let now = actions.read(cx).statuses.value().cloned();
            let is_new = match (&now, &this.last) {
                (Some(now), Some(last)) => !std::rc::Rc::ptr_eq(now, last),
                (now, last) => now.is_some() != last.is_some(),
            };
            if is_new {
                this.last = now;
                this.read_at = now_seconds();
            }
            cx.notify();
        })
        .detach();
        // The age on screen goes on by itself.
        let tick = cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_secs(5)).await;
            if this.update(cx, |_, cx| cx.notify()).is_err() {
                return;
            }
        });
        Self {
            last: actions.read(cx).statuses.value().cloned(),
            actions,
            path: None,
            language: None,
            history: Load::Idle,
            turn: Turn::default(),
            read_at: now_seconds(),
            edits: AgentEdits::default(),
            _tick: tick,
        }
    }

    pub fn show(&mut self, path: Option<String>, cx: &mut Context<Self>) {
        if self.path != path {
            self.path = path;
            self.language = None;
            self.history = Load::Idle;
            self.read_file(cx);
        }
    }

    /// Reads about the file in front again; what is shown stays until then.
    pub fn read_file(&mut self, cx: &mut Context<Self>) {
        let turn = self.turn.next();
        cx.notify();
        let Some(path) = self.path.clone() else {
            return;
        };
        self.history.start();
        let host = self.actions.read(cx).host().clone();
        ask(
            cx,
            move || {
                let language = host.files.detect_language(&path).ok();
                (language, host.explorer.history(&path, None, 0, COMMITS))
            },
            move |this, (language, history), cx| {
                if this.turn.is_current(turn) {
                    this.language = language;
                    this.history.finish(history);
                    cx.notify();
                }
            },
        );
    }

    fn go(&self, to: Destination, cx: &mut Context<Self>) {
        cx.emit(PulseEvent::Surface(SurfaceEvent::Go(to)));
    }

    fn all(&self, cx: &Context<Self>) -> std::rc::Rc<Vec<FileStatus>> {
        let statuses = self.actions.read(cx).statuses.value().cloned();
        statuses.unwrap_or_default()
    }

    fn draw_rows(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let theme = Theme::of(window, cx);
        let all = self.all(cx);
        range
            .filter_map(|at| all.get(at))
            .map(|status| self.draw_change(status, &theme, cx))
            .collect()
    }

    fn draw_change(
        &self,
        status: &FileStatus,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let path = status.path.clone();
        let kind = classify(Some(status));
        let name = path.rsplit('/').next().unwrap_or(&path).to_string();
        let low = understated_title(status);
        let sign = if low.is_some() { "~" } else { "" };
        let churn = (status.additions + status.deletions > 0 || low.is_some())
            .then(|| format!("{sign}+{} -{}", status.additions, status.deletions));
        let busy = self.actions.read(cx).is_busy();
        let agent = self.edits.get(&path).map(|it| it.title());
        let (open, one) = (path.clone(), path.clone());
        let change = |stage: bool, label: &'static str, shape| {
            let (path, word) = (one.clone(), if stage { "stage" } else { "unstage" });
            icon_button(format!("pulse-{word}-{one}"), shape, label, theme).on_click(cx.listener(
                move |this, _, _, cx| {
                    let paths = Some(vec![path.clone()]);
                    this.actions
                        .update(cx, |it, cx| it.change_index(stage, paths, cx));
                },
            ))
        };
        let mut buttons = Vec::new();
        if status.is_staged {
            buttons.push(change(false, "Unstage", Icon::Undo2));
        } else {
            buttons.push(change(true, "Stage", Icon::Check));
            let path = one.clone();
            buttons.push(
                icon_button(
                    format!("pulse-discard-{one}"),
                    Icon::Trash2,
                    "Discard changes",
                    theme,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    let path = Some(path.clone());
                    this.actions
                        .update(cx, |it, cx| it.ask_discard(false, path, window, cx));
                })),
            );
        }
        let is_front = self.path.as_ref() == Some(&path);
        div()
            .h(px(ROW_HEIGHT))
            .flex()
            .items_center()
            .gap(px(4.))
            .rounded(px(7.))
            .when(is_front, |this| this.bg(theme.selection))
            .when(busy, |this| this.opacity(0.7))
            .child(
                pressable(
                    format!("pulse-open-{path}"),
                    format!("{path}, {}", kind.label()),
                    theme,
                )
                .flex_1()
                .flex_col()
                .items_start()
                .gap(px(1.))
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(PulseEvent::Open(open.clone()))))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .child(icon(file_icon(&path), px(12.), theme.muted))
                        .child(chip(kind.badge(), tone_of(kind), theme))
                        .child(div().min_w_0().truncate().child(name))
                        .children(agent.map(|title| {
                            div().id("agent").tooltip(tip(title)).child(chip(
                                "Agent",
                                Tone::Info,
                                theme,
                            ))
                        })),
                )
                .child(caption(path, theme).truncate()),
            )
            .children(churn.map(|it| {
                let it = caption(it, theme);
                div()
                    .id("churn")
                    .when_some(low, |this, low| this.tooltip(tip(low)))
                    .child(it)
            }))
            .children(buttons)
            .into_any_element()
    }

    fn draw_status(
        &self,
        all: &[FileStatus],
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let sum = summarize(all);
        let count = |scope| {
            all.iter()
                .filter(|it| matches_scope(Some(*it), scope))
                .count()
        };
        let untracked = all
            .iter()
            .filter(|it| is_untracked_code(&it.status_code))
            .count();
        let conflicted = all.iter().filter(|it| it.is_conflicted).count();
        let (staged, unstaged) = (count(StatusScope::Staged), count(StatusScope::Unstaged));
        let discardable = all.iter().filter(|it| has_unstaged_changes(it)).count();
        let low = understated_total_title(&sum);
        let sign = if low.is_some() { "~" } else { "" };
        let churn = (sum.additions + sum.deletions > 0 || low.is_some())
            .then(|| format!("{sign}+{} -{}", sum.additions, sum.deletions));
        let number = |id: &'static str, label: &'static str, count: usize, tone: Tone| {
            div()
                .id(id)
                .debug_selector(move || id.into())
                .role(Role::Status)
                .aria_label(format!("{label}: {count}"))
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .child(caption(label, theme))
                .child(
                    div()
                        .when(count > 0, |this| this.text_color(tone.ink(theme)))
                        .child(grouped(count)),
                )
        };
        let busy = self.actions.read(cx).is_busy();
        let act = |id: &'static str, label: &'static str, tone| {
            if busy {
                disabled_button(id, label, "Another change is running.", theme)
            } else {
                button(id, label, tone, theme)
            }
        };
        let index = |id, label, stage| {
            act(id, label, Tone::Neutral).when(!busy, |this| {
                this.on_click(cx.listener(move |this, _, _, cx| {
                    this.actions
                        .update(cx, |it, cx| it.change_index(stage, None, cx));
                }))
            })
        };
        let discard = |id, label, new_only| {
            act(id, label, Tone::Danger).when(!busy, |this| {
                this.on_click(cx.listener(move |this, _, window, cx| {
                    this.actions
                        .update(cx, |it, cx| it.ask_discard(new_only, None, window, cx));
                }))
            })
        };
        card(theme)
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(div().flex_1().child("Uncommitted status"))
                    .children(churn.map(|it| {
                        div()
                            .id("pulse-churn")
                            .debug_selector(|| "pulse-churn".into())
                            .when_some(low, |this, low| this.tooltip(tip(low)))
                            .child(caption(it, theme))
                    })),
            )
            .child(
                div()
                    .flex()
                    .child(number("pulse-staged", "Staged", staged, Tone::Ok))
                    .child(number("pulse-modified", "Modified", unstaged, Tone::Info))
                    .child(number(
                        "pulse-untracked",
                        "Untracked",
                        untracked,
                        Tone::Muted,
                    ))
                    .child(number(
                        "pulse-conflicted",
                        "Conflicted",
                        conflicted,
                        Tone::Danger,
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(5.))
                    .when(unstaged + untracked > 0, |this| {
                        this.child(index("pulse-stage-all", "Stage all", true))
                    })
                    .when(staged > 0, |this| {
                        this.child(index("pulse-unstage-all", "Unstage all", false))
                            .child(act("pulse-commit", "Commit", Tone::Primary).when(
                                !busy,
                                |this| {
                                    this.on_click(cx.listener(|this, _, _, cx| {
                                        let to = Destination::View {
                                            view: "changes",
                                            section: Some("commit"),
                                        };
                                        this.go(to, cx);
                                    }))
                                },
                            ))
                    })
                    .when(discardable > 0, |this| {
                        this.child(discard("pulse-discard-all", "Discard all", false))
                    })
                    .when(untracked > 0, |this| {
                        this.child(discard("pulse-delete-new", "Delete new files", true))
                    }),
            )
    }

    fn draw_inspector(&self, path: &str, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let status = self.actions.read(cx).status_of(path).cloned();
        let kind = classify(status.as_ref());
        let state = if kind == ChangeKind::Clean {
            chip("Clean (HEAD)", Tone::Muted, theme)
        } else {
            chip(kind.label(), tone_of(kind), theme)
        };
        let now = now_seconds();
        let commits = match &self.history {
            Load::Failed { message, .. } => notice(
                "pulse-history-failed",
                format!("Couldn't read this file's history: {message}"),
                Tone::Warn,
                theme,
            )
            .child(
                button("pulse-history-retry", "Try again", Tone::Neutral, theme)
                    .on_click(cx.listener(|this, _, _, cx| this.read_file(cx))),
            )
            .into_any_element(),
            history => match history.value() {
                None => loading("pulse-history-loading", "Loading file history…", theme, cx)
                    .into_any_element(),
                Some(page) if page.entries.is_empty() => {
                    caption("No prior commits recorded for this path", theme).into_any_element()
                }
                Some(page) => div()
                    .flex()
                    .flex_col()
                    .children(page.entries.iter().take(COMMITS).map(|it| {
                        let oid = it.commit.clone();
                        let short = short_hash(&it.commit).to_string();
                        let when = relative_time(it.timestamp, now);
                        let about = format!("{}, {} by {}", short, it.summary, it.author);
                        pressable(format!("pulse-commit-{short}"), about, theme)
                            .flex_col()
                            .items_start()
                            .gap(px(1.))
                            .tooltip(tip(date_time(it.timestamp)))
                            .child(
                                div()
                                    .flex()
                                    .gap(px(6.))
                                    .child(caption(short, theme))
                                    .child(caption(when, theme)),
                            )
                            .child(div().w_full().truncate().child(it.summary.clone()))
                            .child(caption(format!("by {}", it.author), theme))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let repo = this.actions.read(cx).host().root.clone();
                                let oid = oid.clone();
                                this.go(Destination::Commit { repo, oid }, cx);
                            }))
                    }))
                    .into_any_element(),
            },
        };
        let (for_diff, for_blame) = (path.to_string(), path.to_string());
        card(theme)
            .id("pulse-inspector")
            .debug_selector(|| "pulse-inspector".into())
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(div().flex_1().child("File inspector"))
                    .children(
                        self.language
                            .as_ref()
                            .map(|it| chip(it.name.clone(), Tone::Muted, theme)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .child(path.to_string())
                    .child(state),
            )
            .child(
                div()
                    .flex()
                    .gap(px(5.))
                    .child(button("pulse-diff", "Diff", Tone::Neutral, theme).on_click(
                        cx.listener(move |this, _, _, cx| {
                            let to = Destination::Diff {
                                repo: this.actions.read(cx).host().root.clone(),
                                commit: None,
                                path: Some(for_diff.clone()),
                                staged: false,
                            };
                            this.go(to, cx);
                        }),
                    ))
                    .child(
                        button("pulse-blame", "Blame", Tone::Neutral, theme).on_click(cx.listener(
                            move |_, _, _, cx| {
                                cx.emit(PulseEvent::Blame(for_blame.clone()));
                            },
                        )),
                    ),
            )
            .child(caption("Recent file history", theme))
            .child(commits)
            .into_any_element()
    }
}

fn tone_of(kind: ChangeKind) -> Tone {
    match kind {
        ChangeKind::Staged => Tone::Ok,
        ChangeKind::Partial | ChangeKind::Unstaged => Tone::Info,
        ChangeKind::Conflict => Tone::Danger,
        ChangeKind::Untracked | ChangeKind::Clean => Tone::Muted,
    }
}

impl Render for Pulse {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let actions = self.actions.read(cx);
        let failed = actions.statuses.error().map(str::to_string);
        let has_read = actions.statuses.value().is_some();
        let all = self.all(cx);
        let age = relative_time(self.read_at, now_seconds());
        let changes = if all.is_empty() {
            empty(
                "pulse-clean",
                "Working tree clean",
                "No pending or uncommitted modifications",
                &theme,
            )
            .into_any_element()
        } else {
            let rows = all.len().min(MOST_ROWS) as f32;
            uniform_list("pulse-changes", all.len(), cx.processor(Self::draw_rows))
                .h(px(rows * ROW_HEIGHT))
                .into_any_element()
        };
        let retry = button("pulse-retry", "Try again", Tone::Neutral, &theme).on_click(
            cx.listener(|this, _, _, cx| {
                this.actions.update(cx, Actions::refresh);
            }),
        );
        let path = self.path.clone();
        div()
            .id("pulse")
            .debug_selector(|| "pulse".into())
            .role(Role::Complementary)
            .aria_label("Live pulse")
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(5.))
                    .p(px(8.))
                    .child(icon(
                        Icon::Activity,
                        px(13.),
                        if all.is_empty() { theme.ok } else { theme.warn },
                    ))
                    .child("Live pulse")
                    .child(caption(format!("({age})"), &theme))
                    .child(div().flex_1())
                    .child(
                        icon_button("pulse-refresh", Icon::RefreshCw, "Refresh status", &theme)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.actions.update(cx, Actions::refresh);
                                this.read_file(cx);
                            })),
                    )
                    .child(
                        icon_button(
                            "pulse-hide",
                            Icon::PanelRightClose,
                            "Hide Live pulse",
                            &theme,
                        )
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(PulseEvent::Hide))),
                    ),
            )
            .child(
                div()
                    .id("pulse-body")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .gap(px(8.))
                    .p(px(8.))
                    .overflow_y_scroll()
                    .map(|this| match failed {
                        // Not known is not the same as nothing changed.
                        Some(why) => this.child(failure(
                            "pulse-failed",
                            "Couldn't read the status",
                            why,
                            retry,
                            &theme,
                        )),
                        None if !has_read => {
                            this.child(loading("pulse-loading", "Reading the status…", &theme, cx))
                        }
                        None => this
                            .child(self.draw_status(&all, &theme, cx))
                            .child(caption(
                                format!("Active changes ({})", grouped(all.len())),
                                &theme,
                            ))
                            .child(changes),
                    })
                    .children(path.map(|it| self.draw_inspector(&it, &theme, cx))),
            )
    }
}
