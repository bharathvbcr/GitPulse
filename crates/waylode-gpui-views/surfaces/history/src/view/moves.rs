// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Where HEAD or a branch has been, and the snapshots taken before Git writes
//! of agents, which can be put back.

use std::ops::Range;

use gpui::{
    div, prelude::*, px, uniform_list, AnyElement, Context, MouseButton, MouseDownEvent, Role,
    Window,
};
use waylode_gpui_views::kit::load::{Load, Turn};
use waylode_gpui_views::kit::theme::{CODE_FONT, TEXT_META, TEXT_MICRO};
use waylode_gpui_views::kit::widgets::{
    button, caption, checkbox, chip, disabled_button, empty, failure as failed, icon_button,
    list_row, loading, notice, row_id, segment, segments, tip, toolbar, Tone,
};
use waylode_gpui_views::kit::{format, Icon, MenuEntry, SurfaceEvent, Theme};

use super::{suspect_chip, HistoryView, Pick, Target};
use crate::model::lists::Pinned;
use crate::model::{failure, reflog, short};
use crate::wire::{OpRefEntry, OpSnapshotList, OpSnapshotSummary, ReflogEntry};

const MOST_MOVES: usize = 200;
const MOST_SNAPSHOTS: usize = 50;
const HEAD: &str = "HEAD";
const BRANCH: &str = "refs/heads/";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Mode {
    #[default]
    Moves,
    Agents,
}

/// An undo being considered.
struct Undo {
    seq: u64,
    discard: bool,
    running: bool,
    error: Option<String>,
}

pub(super) struct Moves {
    mode: Mode,
    reference: String,
    /// The tip the branch in `reference` had when its moves were read.
    tip: Option<String>,
    log: Load<Vec<ReflogEntry>>,
    log_turn: Turn,
    /// The entry last shown, by selector: one commit can have several.
    selector: Option<String>,
    snapshots: Load<OpSnapshotList>,
    snapshots_turn: Turn,
    undo: Option<Undo>,
    done: Option<String>,
}

impl Default for Moves {
    fn default() -> Self {
        Self {
            mode: Mode::default(),
            reference: HEAD.into(),
            tip: None,
            log: Load::default(),
            log_turn: Turn::default(),
            selector: None,
            snapshots: Load::default(),
            snapshots_turn: Turn::default(),
            undo: None,
            done: None,
        }
    }
}

impl HistoryView {
    /// Reads the list on show.
    pub(super) fn load_moves(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        if self.moves.mode == Mode::Agents {
            self.moves.snapshots.start();
            let turn = self.moves.snapshots_turn.next();
            return self.read(
                window,
                cx,
                |backend, repo| backend.list_op_snapshots(repo, MOST_SNAPSHOTS),
                move |this, answer, _, cx| {
                    if this.moves.snapshots_turn.is_current(turn) {
                        this.moves.snapshots.finish(answer);
                        cx.notify();
                    }
                },
            );
        }
        self.moves.log.start();
        let turn = self.moves.log_turn.next();
        let reference = self.moves.reference.clone();
        self.read(
            window,
            cx,
            move |backend, repo| backend.reflog(repo, MOST_MOVES, &reference),
            move |this, answer, _, cx| {
                if this.moves.log_turn.is_current(turn) {
                    this.moves.log.finish(answer);
                    cx.notify();
                }
            },
        );
    }

    pub(super) fn choose_reference(
        &mut self,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.moves.reference == name {
            return;
        }
        self.moves.tip = self.tip_of(&name);
        self.moves.reference = name;
        self.moves.selector = None;
        // The moves of one reference never stand in for another's.
        self.moves.log = Load::Idle;
        self.load_moves(window, cx);
    }

    fn tip_of(&self, reference: &str) -> Option<String> {
        let name = reference.strip_prefix(BRANCH)?;
        self.branches
            .iter()
            .find(|branch| !branch.is_remote && branch.name == name)
            .map(|branch| branch.tip_commit_id.clone())
    }

    /// The branches were read again: a shown branch may have moved or gone.
    pub(super) fn follow_branch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.moves.reference == HEAD {
            return;
        }
        let tip = self.tip_of(&self.moves.reference);
        if tip.is_none() && !self.branches.is_empty() {
            self.choose_reference(HEAD.into(), window, cx);
        } else if tip != self.moves.tip {
            self.moves.tip = tip;
            self.load_moves(window, cx);
        }
    }

    fn set_mode(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        if self.moves.mode != mode {
            self.moves.mode = mode;
            self.load_moves(window, cx);
        }
    }

    fn open_references(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = &self.moves.reference;
        let mut rows =
            vec![MenuEntry::new(HEAD, Pick::Reference(HEAD.into())).checked(now == HEAD)];
        rows.extend(
            self.branches
                .iter()
                .filter(|branch| !branch.is_remote)
                .map(|branch| {
                    let full = format!("{BRANCH}{}", branch.name);
                    let on = *now == full;
                    MenuEntry::new(branch.name.clone(), Pick::Reference(full)).checked(on)
                }),
        );
        let at = window.mouse_position();
        self.open_menu("Reflog reference", rows, at, window, cx);
    }

    fn show_entry(&mut self, entry: &ReflogEntry, window: &mut Window, cx: &mut Context<Self>) {
        self.moves.selector = Some(entry.selector.clone());
        self.inspect(
            Pinned {
                commit: entry.commit_id.clone(),
                label: Some(entry.selector.clone()),
                summary: format!("{}: {}", entry.action, entry.message),
            },
            window,
            cx,
        );
    }

    fn entry_menu(
        &mut self,
        entry: &ReflogEntry,
        at: gpui::Point<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = Target {
            id: entry.commit_id.clone(),
            summary: entry.message.clone(),
            author: String::new(),
            label: Some(entry.selector.clone()),
            batch: Vec::new(),
        };
        self.open_commit_menu(target, false, at, window, cx);
    }

    fn review_undo(&mut self, seq: u64, cx: &mut Context<Self>) {
        if self.moves.undo.as_ref().is_some_and(|undo| undo.running) {
            return;
        }
        let open = self.moves.undo.as_ref().is_some_and(|undo| undo.seq == seq);
        self.moves.undo = (!open).then_some(Undo {
            seq,
            discard: false,
            running: false,
            error: None,
        });
        if !open {
            self.moves.done = None;
        }
        cx.notify();
    }

    fn snapshot(&self, seq: u64) -> Option<&OpSnapshotSummary> {
        let list = self.moves.snapshots.value()?;
        list.entries.iter().find(|snapshot| snapshot.seq == seq)
    }

    fn confirm_undo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(undo) = &self.moves.undo else {
            return;
        };
        if undo.running || self.busy.is_some() {
            return;
        }
        let Some(snapshot) = self.snapshot(undo.seq) else {
            return;
        };
        let plan = reflog::undo_plan(snapshot, undo.discard);
        let Some(repo) = self.repo.clone() else {
            return;
        };
        if let Some(undo) = &mut self.moves.undo {
            undo.running = true;
            undo.error = None;
        }
        self.busy = Some("Restoring the snapshot");
        cx.notify();
        self.read(
            window,
            cx,
            move |backend, repo| backend.undo_op_snapshot(repo, &plan),
            move |this, answer, window, cx| {
                this.busy = None;
                match answer {
                    Ok(done) => {
                        super::say_policy(&done.policy, cx);
                        let done = done.output;
                        let kept: String =
                            done.kept.iter().map(|kept| format!(" {kept}.")).collect();
                        this.moves.done = Some(format!(
                            "Restored {} from snapshot #{}.{kept}",
                            format::plural(done.restored_refs, "reference", "references"),
                            done.seq
                        ));
                        this.moves.undo = None;
                    }
                    Err(problem) => {
                        if let Some(undo) = &mut this.moves.undo {
                            undo.running = false;
                            undo.error = Some(failure::failure_line(
                                "Couldn't restore this snapshot",
                                &problem,
                            ));
                        }
                    }
                }
                cx.emit(SurfaceEvent::RepositoryChanged(repo));
                this.reload(window, cx);
            },
        );
    }

    pub(super) fn render_moves(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let mode = self.moves.mode;
        let choose = |id: &'static str, label: &'static str, to: Mode, title: &'static str| {
            segment(id, label, mode == to, theme)
                .tooltip(tip(title))
                .on_click(cx.listener(move |this, _, window, cx| this.set_mode(to, window, cx)))
        };
        let name = self
            .moves
            .reference
            .strip_prefix(BRANCH)
            .unwrap_or(&self.moves.reference);
        let said = match mode {
            Mode::Moves => self.count_moves(name),
            Mode::Agents => self.count_snapshots(),
        };
        let bar = toolbar(theme)
            .child(
                segments("moves-modes", "Reflog source", theme)
                    .child(choose(
                        "moves-head",
                        "HEAD moves",
                        Mode::Moves,
                        "Git reflog entries for HEAD",
                    ))
                    .child(choose(
                        "moves-agents",
                        "Agent ops",
                        Mode::Agents,
                        "Pre-write snapshots recorded under refs/gitpulse/ops",
                    )),
            )
            .when(mode == Mode::Moves, |this| {
                this.child(
                    button("moves-reference", name.to_string(), Tone::Neutral, theme)
                        .aria_label(format!("Reflog reference: {name}"))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.open_references(window, cx)),
                        ),
                )
            })
            .child(
                div()
                    .id("moves-count")
                    .debug_selector(|| "moves-count".into())
                    .role(Role::Status)
                    .flex_1()
                    .child(caption(said, theme)),
            )
            .child(
                button("moves-refresh", "Refresh", Tone::Neutral, theme)
                    .on_click(cx.listener(|this, _, window, cx| this.load_moves(window, cx))),
            );
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(bar)
            .child(match mode {
                Mode::Moves => self.render_log(theme, cx),
                Mode::Agents => self.render_snapshots(theme, cx),
            })
    }

    fn count_moves(&self, name: &str) -> String {
        let Some(entries) = self.moves.log.value() else {
            return format!("{name}'s reflog");
        };
        if self.query.trim().is_empty() || entries.is_empty() {
            return format!(
                "{name}'s reflog · {}",
                format::plural(entries.len(), "entry", "entries")
            );
        }
        format!(
            "{} of {} match",
            reflog::filter(entries, &self.query).len(),
            format::plural(entries.len(), "loaded entry", "loaded entries")
        )
    }

    fn count_snapshots(&self) -> String {
        let Some(list) = self.moves.snapshots.value() else {
            return "Agent ops".into();
        };
        let count = format::plural(list.entries.len(), "snapshot", "snapshots");
        if !self.query.trim().is_empty() && !list.entries.is_empty() {
            let shown = reflog::filter_snapshots(&list.entries, &self.query).len();
            return format!("{shown} of {count} match");
        }
        if list.total > list.entries.len() {
            return format!("Agent ops · {count} (of {})", list.total);
        }
        format!("Agent ops · {count}")
    }

    fn retry(&self, theme: &Theme, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        button("moves-retry", "Try again", Tone::Neutral, theme)
            .on_click(cx.listener(|this, _, window, cx| this.load_moves(window, cx)))
    }

    fn render_log(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let problem = self.moves.log.error().map(|problem| {
            div().p(px(8.)).child(failed(
                "moves-failed",
                "Couldn't load the reflog",
                failure::one_line(problem, failure::DETAIL_MAX),
                self.retry(theme, cx),
                theme,
            ))
        });
        let Some(entries) = self.moves.log.value() else {
            return match problem {
                Some(problem) => problem.into_any_element(),
                None => {
                    loading("moves-loading", "Loading the reflog", theme, cx).into_any_element()
                }
            };
        };
        let shown = reflog::filter(entries, &self.query).len();
        let body = if entries.is_empty() {
            empty(
                "moves-empty",
                "No reflog entries",
                "Reference updates (commits, checkouts, resets, merges) will appear here.",
                theme,
            )
            .into_any_element()
        } else if shown == 0 {
            empty(
                "moves-empty",
                "No reflog entries match",
                "The commit filter narrows the entries already loaded. Clear it to see them all.",
                theme,
            )
            .into_any_element()
        } else {
            uniform_list(
                "moves-rows",
                shown,
                cx.processor(|this, rows: Range<usize>, window, cx| {
                    let theme = Theme::of(window, cx);
                    let Some(entries) = this.moves.log.value() else {
                        return Vec::new();
                    };
                    reflog::filter(entries, &this.query)
                        .into_iter()
                        .enumerate()
                        .skip(rows.start)
                        .take(rows.len())
                        .map(|(at, entry)| this.render_entry(at, entry, &theme, cx))
                        .collect()
                }),
            )
            .flex_1()
            .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .px(px(8.))
            .children(problem)
            .when(entries.len() >= MOST_MOVES, |this| {
                this.child(div().py(px(5.)).child(notice(
                    "moves-cut",
                    "Showing the 200 most recent reflog entries. Older reflog history may exist.",
                    Tone::Warn,
                    theme,
                )))
            })
            .child(columns(
                theme,
                &[
                    ("Selector", 150.),
                    ("SHA", 130.),
                    ("Action", 130.),
                    ("Message", 0.),
                    ("When", 80.),
                ],
            ))
            .child(body)
            .into_any_element()
    }

    fn render_entry(
        &self,
        at: usize,
        entry: &ReflogEntry,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let current = self.moves.selector.as_ref() == Some(&entry.selector)
            && self.current.as_ref() == Some(&entry.commit_id);
        let when = format::relative_time(entry.timestamp, format::now_seconds());
        let mark = self.suspects.marks.get(&entry.commit_id);
        let (open, right, more) = (entry.clone(), entry.clone(), entry.clone());
        let accent = theme.accent;
        list_row(
            row_id("move", at),
            format!(
                "Inspect {}, commit {}, {}: {}, {when}",
                entry.selector,
                short(&entry.commit_id, 8),
                entry.action,
                entry.message
            ),
            current,
            theme,
        )
        .focusable()
        .tab_stop(true)
        .border_1()
        .border_color(gpui::transparent_black())
        .focus_visible(move |style| style.border_color(accent))
        .text_size(TEXT_META)
        .on_click(cx.listener(move |this, _, window, cx| this.show_entry(&open, window, cx)))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                this.entry_menu(&right, event.position, window, cx);
            }),
        )
        .child(
            cell(150.)
                .font_family(CODE_FONT)
                .text_color(theme.accent)
                .child(entry.selector.clone()),
        )
        .child(
            cell(130.)
                .flex()
                .gap(px(5.))
                .font_family(CODE_FONT)
                .child(short(&entry.commit_id, 8).to_string())
                .children(mark.map(|mark| suspect_chip(mark, theme))),
        )
        .child(cell(130.).child(entry.action.clone()))
        .child(
            div()
                .id(row_id("move-message", at))
                .flex_1()
                .min_w_0()
                .truncate()
                .tooltip(tip(entry.message.clone()))
                .child(entry.message.clone()),
        )
        .child(
            div()
                .id(row_id("move-when", at))
                .flex_none()
                .w(px(80.))
                .truncate()
                .text_color(theme.muted)
                .tooltip(tip(format::date_time(entry.timestamp)))
                .child(when),
        )
        .child(
            icon_button(
                row_id("move-menu", at),
                Icon::Ellipsis,
                format!("Actions for {}", entry.selector),
                theme,
            )
            .size(px(20.))
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                let at = window.mouse_position();
                this.entry_menu(&more, at, window, cx);
            })),
        )
        .into_any_element()
    }

    fn render_snapshots(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let problem = self.moves.snapshots.error().map(|problem| {
            div().p(px(8.)).child(failed(
                "moves-failed",
                "Couldn't load agent operations",
                failure::one_line(problem, failure::DETAIL_MAX),
                self.retry(theme, cx),
                theme,
            ))
        });
        let list = self.moves.snapshots.value();
        let body = match list {
            None if problem.is_some() => div().into_any_element(),
            None => {
                loading("ops-loading", "Loading agent operations", theme, cx).into_any_element()
            }
            Some(list) if list.entries.is_empty() => empty(
                "ops-empty",
                "No agent op snapshots",
                "Gated agent Git writes will record restorable ref snapshots under refs/gitpulse/ops.",
                theme,
            )
            .into_any_element(),
            Some(list) => {
                let shown = reflog::filter_snapshots(&list.entries, &self.query);
                if shown.is_empty() {
                    empty(
                        "ops-empty",
                        "No agent ops match",
                        "The filter narrows the snapshots already loaded. Clear it to see them all.",
                        theme,
                    )
                    .into_any_element()
                } else {
                    // Never more than the limit of one read, so drawn in full.
                    div()
                        .flex()
                        .flex_col()
                        .child(columns(
                            theme,
                            &[("Snapshot", 170.), ("Command", 0.), ("Refs", 110.), ("When", 80.), ("Undo", 104.)],
                        ))
                        .children(
                            shown
                                .into_iter()
                                .map(|snapshot| self.render_snapshot(snapshot, theme, cx)),
                        )
                        .into_any_element()
                }
            }
        };
        div()
            .id("ops")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(8.))
            .children(problem)
            .children(self.moves.done.clone().map(|done| {
                div()
                    .py(px(5.))
                    .child(notice("op-undo-done", done, Tone::Ok, theme))
            }))
            .children(self.render_undo(theme, cx))
            .child(body)
            .into_any_element()
    }

    fn render_snapshot(
        &self,
        snapshot: &OpSnapshotSummary,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let seq = snapshot.seq;
        let changed = reflog::changed_refs(snapshot).len();
        let open = self.moves.undo.as_ref().is_some_and(|undo| undo.seq == seq);
        let refs = if changed > 0 {
            format!("{changed} changed / {}", snapshot.refs.len())
        } else {
            format!("{} matching", snapshot.refs.len())
        };
        let label = if open { "Close review" } else { "Review undo" };
        div()
            .flex()
            .items_center()
            .gap(px(7.))
            .min_h(px(30.))
            .px(px(8.))
            .rounded(px(6.))
            .text_size(TEXT_META)
            .when(open, |this| this.bg(theme.selection))
            .child(
                div()
                    .id(row_id("op-name", seq))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(5.))
                    .w(px(170.))
                    .tooltip(tip(snapshot.op_ref.clone()))
                    .child(format!("#{seq}"))
                    .children(snapshot.stash_oid.as_ref().map(|stash| {
                        div()
                            .id(row_id("op-stash", seq))
                            .tooltip(tip(format!("Worktree snapshot {stash}")))
                            .child(chip("worktree stash", Tone::Info, theme))
                    })),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(CODE_FONT)
                    .child(snapshot.command.clone()),
            )
            .child(cell(110.).child(refs))
            .child(
                div()
                    .id(row_id("op-when", seq))
                    .flex_none()
                    .w(px(80.))
                    .text_color(theme.muted)
                    .tooltip(tip(format::date_time(snapshot.created_at)))
                    .child(format::relative_time(
                        snapshot.created_at,
                        format::now_seconds(),
                    )),
            )
            .child(
                div().flex().flex_none().w(px(104.)).child(
                    button(row_id("op-review", seq), label, Tone::Neutral, theme)
                        .on_click(cx.listener(move |this, _, _, cx| this.review_undo(seq, cx))),
                ),
            )
            .into_any_element()
    }

    fn render_undo(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let undo = self.moves.undo.as_ref()?;
        let snapshot = self.snapshot(undo.seq)?;
        let seq = undo.seq;
        let refs = snapshot.refs.iter().map(|entry| render_ref(entry, theme));
        let buttons = if undo.running {
            div().child(disabled_button(
                "op-undo-confirm",
                "Restoring…",
                "the undo is running",
                theme,
            ))
        } else {
            div()
                .flex()
                .gap(px(6.))
                .child(
                    button("op-undo-cancel", "Cancel", Tone::Neutral, theme)
                        .on_click(cx.listener(move |this, _, _, cx| this.review_undo(seq, cx))),
                )
                .child(
                    button("op-undo-confirm", "Confirm undo", Tone::Danger, theme)
                        .on_click(cx.listener(|this, _, window, cx| this.confirm_undo(window, cx))),
                )
        };
        Some(
            div()
                .id("op-undo")
                .debug_selector(|| "op-undo".into())
                .role(Role::Region)
                .aria_label(format!("Review undo for snapshot #{seq}"))
                .flex()
                .flex_col()
                .flex_none()
                .gap(px(8.))
                .my(px(6.))
                .p(px(10.))
                .rounded(px(10.))
                .border_1()
                .border_color(theme.warn)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(format!("Review undo · Snapshot #{seq}"))
                                .child(caption(snapshot.op_ref.clone(), theme))
                                .child(
                                    div()
                                        .truncate()
                                        .font_family(CODE_FONT)
                                        .text_size(TEXT_META)
                                        .child(snapshot.command.clone()),
                                )
                                .children(snapshot.stash_oid.as_ref().map(|stash| {
                                    caption(
                                        format!(
                                            "Pre-op worktree stash preserved at {}",
                                            short(stash, 8)
                                        ),
                                        theme,
                                    )
                                })),
                        )
                        .child(buttons),
                )
                .children(undo.error.clone().map(|problem| {
                    notice("op-undo-failed", problem, Tone::Danger, theme)
                }))
                .map(|this| {
                    if snapshot.refs.is_empty() {
                        this.child(caption(
                            "No branch or tag references were recorded in this snapshot.",
                            theme,
                        ))
                    } else {
                        this.child(
                            div()
                                .id("op-undo-refs")
                                .flex()
                                .flex_col()
                                .max_h(px(160.))
                                .overflow_y_scroll()
                                .children(refs),
                        )
                    }
                })
                .child(notice(
                    "op-undo-deletes",
                    "Branches and tags created after this snapshot are deleted by the undo. They are not listed above. Those that moved since go back. Waylode keeps a backup of each under refs/gitpulse/backups. Protected and locked-in branches stay where they are, and so do branches that another worktree has checked out.",
                    Tone::Warn,
                    theme,
                ))
                .child(
                    checkbox(
                        "op-undo-discard",
                        "Allow this undo to discard my uncommitted changes. They can't be restored.",
                        Some(undo.discard),
                        theme,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(undo) = this.moves.undo.as_mut().filter(|undo| !undo.running) {
                            undo.discard = !undo.discard;
                            cx.notify();
                        }
                    })),
                )
                .into_any_element(),
        )
    }
}

fn render_ref(entry: &OpRefEntry, theme: &Theme) -> gpui::Div {
    let (word, tone) = match &entry.current_oid {
        Some(now) if *now == entry.oid => ("unchanged", Tone::Neutral),
        Some(_) => ("moved", Tone::Warn),
        None => ("deleted", Tone::Warn),
    };
    let now = entry
        .current_oid
        .as_ref()
        .map_or("deleted".to_string(), |now| short(now, 8).to_string());
    div()
        .flex()
        .items_center()
        .gap(px(8.))
        .py(px(2.))
        .font_family(CODE_FONT)
        .text_size(TEXT_META)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(entry.refname.clone()),
        )
        .child(now)
        .child("→")
        .child(short(&entry.oid, 8).to_string())
        .child(chip(word, tone, theme))
}

fn cell(wide: f32) -> gpui::Div {
    div().flex_none().w(px(wide)).truncate()
}

/// The names of the columns; a width of 0 takes what is left.
fn columns(theme: &Theme, names: &[(&'static str, f32)]) -> gpui::Div {
    div()
        .flex()
        .flex_none()
        .gap(px(7.))
        .px(px(9.))
        .py(px(4.))
        .text_size(TEXT_MICRO)
        .text_color(theme.muted)
        .children(names.iter().map(|(name, wide)| {
            if *wide == 0. {
                div().flex_1().child(*name)
            } else {
                cell(*wide).child(*name)
            }
        }))
}
