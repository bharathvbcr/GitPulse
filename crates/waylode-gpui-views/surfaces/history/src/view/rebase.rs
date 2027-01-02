// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The plan of an interactive rebase: which commits to keep, fold, reword or
//! drop, and in what order.

use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    actions, div, prelude::*, px, uniform_list, App, Context, Entity, EventEmitter, FocusHandle,
    Focusable, MouseButton, Role, ScrollStrategy, UniformListScrollHandle, Window,
};
use waylode_gpui_views::kit::dialog::{self, Cancel};
use waylode_gpui_views::kit::load::Turn;
use waylode_gpui_views::kit::theme::{CODE_FONT, TEXT_HEAD, TEXT_META};
use waylode_gpui_views::kit::widgets::{
    button, caption, checkbox, disabled_button, empty, icon_button, loading, notice, row_id, tip,
    Tone,
};
use waylode_gpui_views::kit::{
    self, icon, Icon, Menu, MenuEntry, TextField, TextFieldEvent, Theme,
};

use crate::backend::HistoryBackend;
use crate::model::rebase::{self, Action, Item};
use crate::model::{failure, short};
use crate::wire::{BranchInfo, Guarded, RebaseOutcome};

actions!(
    waylode_rebase,
    [
        /// Moves the commit of this row one earlier.
        MoveUp,
        /// Moves the commit of this row one later.
        MoveDown
    ]
);

const ROW: &str = "RebaseRow";

pub(super) fn bind_keys(cx: &mut App) {
    kit::bind(
        cx,
        ROW,
        vec![
            ("alt-up", Box::new(MoveUp)),
            ("alt-down", Box::new(MoveDown)),
        ],
    );
}

#[derive(Clone, Debug)]
pub(super) enum RebaseEvent {
    Closed,
    Done(Box<Guarded<RebaseOutcome>>),
}

struct Row {
    item: Item,
    focus: FocusHandle,
    /// The new message, once the commit is to be reworded.
    message: Option<Entity<TextField>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Pick {
    Onto(String),
    Action(String, Action),
}

pub(super) struct RebaseDialog {
    backend: Arc<dyn HistoryBackend>,
    repo: PathBuf,
    focus: FocusHandle,
    before: Option<FocusHandle>,
    onto: Entity<TextField>,
    /// Branches to choose from, the default one first.
    branches: Vec<String>,
    /// What the rows are the commits after.
    loaded: String,
    /// The commits as the host listed them, to notice when they change.
    listed: Vec<String>,
    rows: Vec<Row>,
    dirty: bool,
    /// Another target typed over an edited plan, waiting for a word.
    pending: Option<String>,
    reading: bool,
    unread: Option<String>,
    turn: Turn,
    stale: bool,
    update_refs: bool,
    running: bool,
    error: Option<String>,
    menu: Option<Entity<Menu<Pick>>>,
    scroll: UniformListScrollHandle,
}

impl EventEmitter<RebaseEvent> for RebaseDialog {}

impl Focusable for RebaseDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// The default branch, the local ones and then the remote ones, each once.
fn choices(branches: &[BranchInfo]) -> Vec<String> {
    let first = branches.iter().filter(|branch| branch.is_default);
    let local = branches.iter().filter(|branch| !branch.is_remote);
    let remote = branches.iter().filter(|branch| branch.is_remote);
    let mut names: Vec<String> = Vec::new();
    for branch in first.chain(local).chain(remote) {
        let name = branch.name.trim();
        if !name.is_empty() && !names.iter().any(|known| known == name) {
            names.push(name.into());
        }
    }
    names
}

impl RebaseDialog {
    pub fn new(
        backend: Arc<dyn HistoryBackend>,
        repo: PathBuf,
        branches: &[BranchInfo],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let start = branches
            .iter()
            .find(|branch| branch.is_default)
            .map_or("main", |branch| branch.name.as_str())
            .to_string();
        let onto = cx.new(|cx| {
            TextField::new("rebase-onto", "Onto", cx)
                .placeholder("Branch or commit")
                .with_text(&start)
        });
        cx.subscribe_in(&onto, window, |this, _, event, window, cx| match event {
            TextFieldEvent::Changed => this.type_onto(false, window, cx),
            TextFieldEvent::Submitted => this.type_onto(true, window, cx),
            TextFieldEvent::Blurred => {}
        })
        .detach();
        let before = window.focused(cx);
        let first = onto.focus_handle(cx);
        window.focus(&first, cx);
        let mut this = Self {
            backend,
            repo,
            focus: cx.focus_handle(),
            before,
            onto,
            branches: choices(branches),
            loaded: String::new(),
            listed: Vec::new(),
            rows: Vec::new(),
            dirty: false,
            pending: None,
            reading: false,
            unread: None,
            turn: Turn::default(),
            stale: false,
            update_refs: false,
            running: false,
            error: None,
            menu: None,
            scroll: UniformListScrollHandle::new(),
        };
        this.load(start, window, cx);
        this
    }

    fn typed(&self, cx: &App) -> String {
        self.onto.read(cx).text().trim().to_string()
    }

    fn type_onto(&mut self, now: bool, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.typed(cx);
        let turn = self.turn.next();
        cx.notify();
        if self.running {
            return;
        }
        // An older read was given up with its turn.
        self.reading = false;
        if typed == self.loaded {
            self.pending = None;
            return;
        }
        if self.dirty {
            self.pending = Some(typed);
            return;
        }
        if now {
            return self.load(typed, window, cx);
        }
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.turn.is_current(turn) {
                    this.load(typed, window, cx);
                }
            });
        })
        .detach();
    }

    fn load(&mut self, onto: String, window: &mut Window, cx: &mut Context<Self>) {
        let turn = self.turn.next();
        self.error = None;
        self.pending = None;
        self.dirty = false;
        self.unread = None;
        cx.notify();
        if onto.is_empty() {
            self.rows.clear();
            self.listed.clear();
            self.loaded.clear();
            self.reading = false;
            self.unread = Some("Enter a target branch or commit revision.".into());
            return;
        }
        self.reading = true;
        let (backend, repo, asked) = (self.backend.clone(), self.repo.clone(), onto.clone());
        cx.spawn_in(window, async move |this, cx| {
            let answer = cx
                .background_spawn(async move { backend.list_rebase_commits(&repo, &asked) })
                .await;
            let _ = this.update_in(cx, |this, _, cx| {
                if !this.turn.is_current(turn) {
                    return;
                }
                this.reading = false;
                this.stale = false;
                this.rows.clear();
                this.listed.clear();
                match answer {
                    Ok(commits) => {
                        this.listed = commits.iter().map(|commit| commit.id.clone()).collect();
                        this.rows = rebase::seed(&commits)
                            .into_iter()
                            .map(|item| Row {
                                item,
                                focus: cx.focus_handle().tab_stop(true),
                                message: None,
                            })
                            .collect();
                    }
                    Err(problem) => {
                        this.unread = Some(failure::failure_line(
                            &format!("Couldn't load commits for {onto}..HEAD"),
                            &problem,
                        ));
                    }
                }
                this.loaded = onto;
                cx.notify();
            });
        })
        .detach();
    }

    /// Something changed the repository. The plan stands while it is still
    /// about the same commits.
    pub fn repository_changed(&mut self, cx: &mut Context<Self>) {
        if self.running || self.loaded.is_empty() || self.stale {
            return;
        }
        let (backend, repo, onto) = (self.backend.clone(), self.repo.clone(), self.loaded.clone());
        let asked = onto.clone();
        cx.spawn(async move |this, cx| {
            let answer = cx
                .background_spawn(async move { backend.list_rebase_commits(&repo, &asked) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.loaded != onto || this.reading {
                    return;
                }
                let same = answer
                    .is_ok_and(|commits| commits.iter().map(|commit| &commit.id).eq(&this.listed));
                if !same {
                    this.stale = true;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn items(&self) -> Vec<Item> {
        self.rows.iter().map(|row| row.item.clone()).collect()
    }

    /// Puts the rows in the order of `items`, with their fields and focus.
    fn arrange(&mut self, items: Vec<Item>) {
        let mut rows: HashMap<String, Row> = std::mem::take(&mut self.rows)
            .into_iter()
            .map(|row| (row.item.id.clone(), row))
            .collect();
        self.rows = items
            .into_iter()
            .filter_map(|item| {
                let mut row = rows.remove(&item.id)?;
                row.item = item;
                Some(row)
            })
            .collect();
    }

    fn autosquash(&mut self, cx: &mut Context<Self>) {
        let items = self.items();
        let next = rebase::autosquash(&items);
        if next != items {
            self.arrange(next);
            self.dirty = true;
            cx.notify();
        }
    }

    fn shift(&mut self, id: &str, down: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        let Some(at) = self.rows.iter().position(|row| row.item.id == id) else {
            return;
        };
        if let Some(next) = rebase::moved(&self.items(), at, down) {
            self.arrange(next);
            self.dirty = true;
            let to = if down { at + 1 } else { at - 1 };
            self.scroll.scroll_to_item(to, ScrollStrategy::Nearest);
            window.focus(&self.rows[to].focus.clone(), cx);
            cx.notify();
        }
    }

    fn set_action(
        &mut self,
        id: &str,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = self.rows.iter_mut().find(|row| row.item.id == id) else {
            return;
        };
        if row.item.action == action {
            return;
        }
        row.item.action = action;
        self.dirty = true;
        if action == Action::Reword && row.message.is_none() {
            let field = cx.new(|cx| {
                TextField::new(
                    row_id("rebase-message", id),
                    format!("Message for {}", short(id, 8)),
                    cx,
                )
                .with_text(&row.item.summary)
            });
            let id = id.to_string();
            cx.subscribe_in(&field, window, move |this, field, event, _, cx| {
                if *event != TextFieldEvent::Changed {
                    return;
                }
                let typed = field.read(cx).text();
                if let Some(row) = this.rows.iter_mut().find(|row| row.item.id == id) {
                    row.item.summary = typed;
                    this.dirty = true;
                    cx.notify();
                }
            })
            .detach();
            row.message = Some(field);
        }
        cx.notify();
    }

    /// Why the plan cannot run now.
    fn blocked(&self, cx: &App) -> Option<String> {
        if self.reading {
            return Some("the commits are being read".into());
        }
        if self.unread.is_some() || self.typed(cx) != self.loaded {
            return Some("the commits of this target are not loaded".into());
        }
        if self.pending.is_some() {
            return Some("the target changed".into());
        }
        if self.stale {
            return Some("the repository changed".into());
        }
        if self.rows.is_empty() {
            return Some("there is nothing to rebase".into());
        }
        rebase::problem(&self.items())
    }

    fn run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.running || self.blocked(cx).is_some() {
            return;
        }
        self.running = true;
        self.error = None;
        self.onto
            .update(cx, |field, cx| field.set_read_only(true, cx));
        cx.notify();
        let (backend, repo, onto) = (self.backend.clone(), self.repo.clone(), self.loaded.clone());
        let (steps, refs) = (rebase::steps(&self.items()), self.update_refs);
        cx.spawn_in(window, async move |this, cx| {
            let answer = cx
                .background_spawn(
                    async move { backend.rebase_interactive(&repo, &onto, &steps, refs) },
                )
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.running = false;
                this.onto
                    .update(cx, |field, cx| field.set_read_only(false, cx));
                match answer {
                    Ok(done) => {
                        this.give_focus_back(window, cx);
                        cx.emit(RebaseEvent::Done(Box::new(done)));
                    }
                    Err(problem) => {
                        this.error = Some(failure::failure_line(
                            "Couldn't complete the rebase",
                            &problem,
                        ));
                        this.repository_changed(cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn give_focus_back(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(before) = &self.before {
            window.focus(before, cx);
        }
    }

    /// Closes the plan, unless it is running.
    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.running {
            self.give_focus_back(window, cx);
            cx.emit(RebaseEvent::Closed);
        }
    }

    fn open_menu(
        &mut self,
        label: String,
        rows: Vec<MenuEntry<Pick>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let at = window.mouse_position();
        let menu = cx.new(|cx| Menu::open(label, rows, at, window, cx));
        cx.subscribe_in(&menu, window, |this, _, event, window, cx| {
            match event {
                kit::menu::MenuEvent::Chose(Pick::Onto(name)) => {
                    this.onto.update(cx, |field, cx| field.set_text(name, cx));
                    this.type_onto(true, window, cx);
                }
                kit::menu::MenuEvent::Chose(Pick::Action(id, action)) => {
                    this.set_action(id, *action, window, cx);
                }
                kit::menu::MenuEvent::Closed => this.menu = None,
            }
            cx.notify();
        })
        .detach();
        self.menu = Some(menu);
        cx.notify();
    }

    fn open_branches(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self
            .branches
            .iter()
            .map(|name| {
                MenuEntry::new(name.clone(), Pick::Onto(name.clone())).checked(*name == self.loaded)
            })
            .collect();
        self.open_menu("Branches".into(), rows, window, cx);
    }

    fn open_actions(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.rows.iter().find(|row| row.item.id == id) else {
            return;
        };
        let rows = Action::ALL
            .map(|action| {
                MenuEntry::new(action.label(), Pick::Action(id.to_string(), action))
                    .checked(action == row.item.action)
            })
            .to_vec();
        self.open_menu(format!("Action for {}", short(id, 8)), rows, window, cx);
    }

    fn render_row(&self, at: usize, theme: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let Some(row) = self.rows.get(at) else {
            return div().into_any_element();
        };
        let id = &row.item.id;
        let name = short(id, 8).to_string();
        let dropped = row.item.action == Action::Drop;
        let arrow = |up: bool| {
            let (shape, word, key) = if up {
                (Icon::ArrowUp, "up", "Alt+↑")
            } else {
                (Icon::ArrowDown, "down", "Alt+↓")
            };
            let can = !self.running && if up { at > 0 } else { at + 1 < self.rows.len() };
            if !can {
                return div().size(px(20.)).into_any_element();
            }
            let id = id.clone();
            icon_button(
                row_id(&format!("rebase-{word}"), at),
                shape,
                format!("Move commit {name} {word} ({key})"),
                theme,
            )
            .size(px(20.))
            .on_click(cx.listener(move |this, _, window, cx| this.shift(&id, !up, window, cx)))
            .into_any_element()
        };
        let action = row.item.action.label();
        let action = if self.running {
            disabled_button(
                row_id("rebase-action", at),
                action,
                "the rebase is running",
                theme,
            )
        } else {
            let id = id.clone();
            button(row_id("rebase-action", at), action, Tone::Neutral, theme)
                .aria_label(format!("Action for {name}: {action}"))
                .on_click(
                    cx.listener(move |this, _, window, cx| this.open_actions(&id, window, cx)),
                )
        };
        let (up, down) = (id.clone(), id.clone());
        let accent = theme.accent;
        let message = row
            .message
            .as_ref()
            .filter(|_| row.item.action == Action::Reword && !self.running);
        let group = row_id("rebase-row", at);
        div()
            .id(row_id("rebase-commit", id))
            .debug_selector(move || group.to_string())
            .key_context(ROW)
            .track_focus(&row.focus)
            .role(Role::Group)
            .aria_label(format!("Rebase commit {name}"))
            .on_action(cx.listener(move |this, _: &MoveUp, window, cx| {
                this.shift(&up, false, window, cx);
            }))
            .on_action(cx.listener(move |this, _: &MoveDown, window, cx| {
                this.shift(&down, true, window, cx);
            }))
            .flex()
            .items_center()
            .gap(px(6.))
            .h(px(36.))
            .px(px(6.))
            .rounded(px(6.))
            .border_1()
            .border_color(gpui::transparent_black())
            .focus_visible(move |style| style.border_color(accent))
            .child(arrow(true))
            .child(arrow(false))
            .child(
                div()
                    .id(row_id("rebase-hash", at))
                    .flex_none()
                    .w(px(64.))
                    .font_family(CODE_FONT)
                    .text_size(TEXT_META)
                    .text_color(theme.accent)
                    .tooltip(tip(id.clone()))
                    .child(name.clone()),
            )
            .child(div().flex().flex_none().w(px(78.)).child(action))
            .child(match message {
                Some(field) => div().flex_1().min_w_0().child(field.clone()),
                None => div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .when(dropped, |this| this.line_through().text_color(theme.muted))
                    .child(row.item.summary.clone()),
            })
            .into_any_element()
    }

    fn render_body(&self, theme: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let typed = self.typed(cx);
        let target = if typed.is_empty() { "onto" } else { &typed };
        if self.reading {
            return loading(
                "rebase-loading",
                format!("Loading commits in {target}..HEAD…"),
                theme,
                cx,
            )
            .into_any_element();
        }
        if let Some(problem) = &self.unread {
            return notice("rebase-unread", problem.clone(), Tone::Danger, theme)
                .child(
                    button("rebase-retry", "Try again", Tone::Neutral, theme).on_click(
                        cx.listener(|this, _, window, cx| {
                            let typed = this.typed(cx);
                            this.load(typed, window, cx);
                        }),
                    ),
                )
                .into_any_element();
        }
        if self.rows.is_empty() {
            return empty(
                "rebase-empty",
                format!("No commits in {}..HEAD to rebase.", self.loaded),
                "Choose a different base branch or commit revision in Onto.",
                theme,
            )
            .into_any_element();
        }
        uniform_list(
            "rebase-rows",
            self.rows.len(),
            cx.processor(|this, shown: Range<usize>, window, cx| {
                let theme = Theme::of(window, cx);
                shown.map(|at| this.render_row(at, &theme, cx)).collect()
            }),
        )
        .track_scroll(&self.scroll)
        .flex_1()
        .into_any_element()
    }
}

impl Render for RebaseDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let can_edit = !self.running && !self.reading && !self.rows.is_empty();
        let problem = (!self.reading)
            .then(|| rebase::problem(&self.items()))
            .flatten();
        let blocked = self.blocked(cx);
        let squash = if can_edit {
            button("rebase-autosquash", "Autosquash", Tone::Neutral, &theme)
                .tooltip(tip(
                    "Reorder fixup! and squash! commits after their target commits",
                ))
                .on_click(cx.listener(|this, _, _, cx| this.autosquash(cx)))
        } else {
            disabled_button(
                "rebase-autosquash",
                "Autosquash",
                "there are no commits to reorder now",
                &theme,
            )
        };
        let start = match (self.running, blocked) {
            (true, _) => {
                disabled_button("rebase-start", "Rebasing…", "the rebase is running", &theme)
            }
            (false, Some(why)) => disabled_button("rebase-start", "Start rebase", why, &theme),
            (false, None) => button("rebase-start", "Start rebase", Tone::Primary, &theme)
                .on_click(cx.listener(|this, _, window, cx| this.run(window, cx))),
        };
        let cancel = if self.running {
            disabled_button(
                "rebase-cancel",
                "Cancel",
                "a running rebase cannot be closed",
                &theme,
            )
        } else {
            button("rebase-cancel", "Cancel", Tone::Neutral, &theme)
                .on_click(cx.listener(|this, _, window, cx| this.close(window, cx)))
        };
        let head = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .child(icon(Icon::GitMerge, px(15.), theme.accent))
            .child(
                div()
                    .flex_1()
                    .text_size(TEXT_HEAD)
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child("Interactive rebase"),
            )
            .child(caption("Onto", &theme))
            .child(div().w(px(200.)).child(self.onto.clone()))
            .when(!self.branches.is_empty() && !self.running, |this| {
                this.child(
                    icon_button(
                        "rebase-branches",
                        Icon::ChevronDown,
                        "Choose a branch",
                        &theme,
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.open_branches(window, cx))),
                )
            })
            .child(squash);
        let pending = self.pending.clone().map(|next| {
            let next = if next.is_empty() {
                "(empty)".into()
            } else {
                next
            };
            notice(
                "rebase-pending",
                format!("Target changed to {next}. Loading commits will replace your edits."),
                Tone::Warn,
                &theme,
            )
            .child(
                button("rebase-keep", "Keep edits", Tone::Neutral, &theme).on_click(cx.listener(
                    |this, _, _, cx| {
                        let loaded = this.loaded.clone();
                        this.onto
                            .update(cx, |field, cx| field.set_text(&loaded, cx));
                        this.pending = None;
                        cx.notify();
                    },
                )),
            )
            .child(
                button(
                    "rebase-discard",
                    "Discard edits & load",
                    Tone::Danger,
                    &theme,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    let typed = this.typed(cx);
                    this.load(typed, window, cx);
                })),
            )
        });
        let view = cx.entity();
        let content = dialog::frame("rebase", "Interactive rebase", px(760.), &theme)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &Cancel, window, cx| this.close(window, cx)))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(head)
            .when(self.stale, |this| {
                this.child(notice(
                    "rebase-stale",
                    "Repository changed. Close and reopen this plan before rebasing.",
                    Tone::Warn,
                    &theme,
                ))
            })
            .children(pending)
            .children(problem.map(|said| notice("rebase-problem", said, Tone::Warn, &theme)))
            .children(
                self.error
                    .clone()
                    .map(|said| notice("rebase-failed", said, Tone::Danger, &theme)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .h(px(340.))
                    .min_h_0()
                    .child(self.render_body(&theme, cx)),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        checkbox(
                            "rebase-update-refs",
                            "Update stacked branch refs",
                            Some(self.update_refs),
                            &theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            if !this.running {
                                this.update_refs = !this.update_refs;
                                cx.notify();
                            }
                        })),
                    )
                    .child(div().flex_1())
                    .child(cancel)
                    .child(start),
            );
        div()
            .child(dialog::float(content, window, move |window, cx| {
                view.update(cx, |this, cx| {
                    // A press on the open menu is outside the plan as well.
                    if this.menu.is_none() {
                        this.close(window, cx);
                    }
                });
            }))
            .children(self.menu.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::choices;
    use crate::wire::BranchInfo;

    #[test]
    fn offers_the_default_branch_first_and_each_name_once() {
        let branch = |name: &str, is_remote: bool, is_default: bool| BranchInfo {
            name: name.into(),
            is_remote,
            is_default,
            ..BranchInfo::default()
        };
        let list = [
            branch("origin/main", true, false),
            branch("topic", false, false),
            branch("main", false, true),
            branch("topic", false, false),
        ];
        assert_eq!(choices(&list), ["main", "topic", "origin/main"]);
    }
}
