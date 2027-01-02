// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! One worktree's row, and what can be done to it.

use std::path::PathBuf;
use std::time::Duration;

use gpui::{div, prelude::*, px, AnyElement, ClickEvent, Context, FontWeight, Window};
use waylode_gpui_views::kit::theme::TEXT_META;
use waylode_gpui_views::kit::widgets::{
    button, caption, card, checkbox, chip, code, icon_button, link, notice, row_id, tip, Tone,
};
use waylode_gpui_views::kit::{
    Destination, DialogSpec, Icon, Load, MenuEntry, SurfaceEvent, TextField, Theme,
};

use super::form::Setup;
use super::model::{
    can_land, create_notices, is_dirty, merge_notices, remove_notices, row_title, run_state_label,
    squashes_by_default, submodule_loss_note, SQUASH_DETAIL,
};
use super::view::{Moving, Settled, WorktreeEvent, WorktreesView};
use crate::agent_worktree::{agent_layout, is_task_lane, kind_label};
use crate::stack::submit::{pull_request_for_branch, pull_requests_by_head, BranchScope};
use crate::text::{count, failure as couldnt, head};
use crate::ui::{button_if, confirm, lines, open_menu, run};
use crate::wire::{
    AddWorktree, LaneRun, MovedByHand, PreRemoveHookFailed, WorktreeInfo, WorktreeRemoval,
};

/// What the second press will do.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Act {
    Remove { note: Option<&'static str> },
    Merge { squash: bool },
    Fork,
}

/// An action that was pressed once, with the row as it was shown then.
pub(super) struct Armed {
    pub act: Act,
    path: String,
    head: String,
    dirty: Option<usize>,
}

impl Armed {
    fn new(act: Act, wt: &WorktreeInfo) -> Self {
        Self {
            act,
            path: wt.path.clone(),
            head: wt.head.clone(),
            dirty: wt.dirty_files,
        }
    }

    /// Whether the row still shows what the person agreed to.
    pub fn still_holds(&self, list: &[WorktreeInfo]) -> bool {
        let same = |wt: &WorktreeInfo| {
            wt.path == self.path && wt.head == self.head && wt.dirty_files == self.dirty
        };
        list.iter().any(same)
    }
}

/// One folder, as the system compares paths.
fn same_folder(a: &str, b: &str) -> bool {
    let (a, b) = (
        a.trim_end_matches(['/', '\\']),
        b.trim_end_matches(['/', '\\']),
    );
    if cfg!(any(target_os = "macos", target_os = "windows")) {
        a.to_lowercase() == b.to_lowercase()
    } else {
        a == b
    }
}

impl WorktreesView {
    fn armed_for(&self, path: &str) -> Option<Act> {
        self.armed
            .as_ref()
            .filter(|armed| armed.path == path)
            .map(|armed| armed.act)
    }

    fn arm(&mut self, act: Act, wt: &WorktreeInfo, window: &Window, cx: &mut Context<Self>) {
        self.armed = Some(Armed::new(act, wt));
        // A sentence more to read takes longer.
        let wait = if matches!(act, Act::Remove { note: Some(_) }) {
            8
        } else {
            4
        };
        self.hold_arm(wait, window, cx);
    }

    fn hold_arm(&mut self, seconds: u64, window: &Window, cx: &mut Context<Self>) {
        let turn = self.arm_turn.next();
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_secs(seconds))
                .await;
            // An error here means that the view is gone.
            let _ = this.update(cx, |view, cx| {
                if view.arm_turn.is_current(turn) {
                    view.armed = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Takes the armed press back, if it was this one.
    fn take_armed(&mut self, path: &str, is: impl Fn(Act) -> bool) -> Option<Act> {
        let act = self.armed_for(path).filter(|act| is(*act))?;
        self.armed = None;
        self.arm_turn.next();
        Some(act)
    }

    /// Why nothing may be done to this row now.
    fn held(&self, path: &str) -> Option<&'static str> {
        let landing = self.land.busy.then_some("Worktrees are being landed.");
        self.acting.get(path).copied().or(landing)
    }

    /// The row that was pressed, as it is now.
    fn row(&self, path: &str) -> Option<WorktreeInfo> {
        self.list().iter().find(|wt| wt.path == path).cloned()
    }

    fn remove(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(wt) = self.row(path).filter(|_| self.held(path).is_none()) else {
            return;
        };
        let pressed = self.take_armed(path, |act| matches!(act, Act::Remove { .. }));
        if pressed.is_some() {
            // Force destroys uncommitted work, so only where the press named it.
            // A worktree that was not scanned is not a clean one.
            let force = is_dirty(&wt);
            return self.remove_now(wt, force, window, cx);
        }
        if self.checking.is_some() {
            return;
        }
        self.armed = None;
        if !is_dirty(&wt) {
            return self.arm(Act::Remove { note: None }, &wt, window, cx);
        }
        self.checking = Some(wt.path.clone());
        run(
            &self.host.backend.clone(),
            window,
            cx,
            {
                let path = wt.path.clone();
                move |backend| backend.list_submodules(&path)
            },
            move |view, listed, window, cx| {
                view.checking = None;
                let note = submodule_loss_note(&listed);
                if view
                    .list()
                    .iter()
                    .any(|now| now.path == wt.path && now.dirty_files == wt.dirty_files)
                {
                    view.arm(Act::Remove { note }, &wt, window, cx);
                }
            },
        );
        cx.notify();
    }

    fn remove_now(
        &mut self,
        wt: WorktreeInfo,
        force: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.acting
            .insert(wt.path.clone(), "This worktree is being removed.");
        self.problem = None;
        let (repo, path) = (self.host.repo.clone(), wt.path.clone());
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| backend.remove_worktree(&repo, &path, force),
            move |view, done, window, cx| {
                view.acting.remove(&wt.path);
                match done {
                    Ok(Ok(done)) => view.removed(&wt.path, &done.output, window, cx),
                    Ok(Err(PreRemoveHookFailed { message })) => {
                        view.failed(couldnt("remove", "the worktree", &message), cx);
                        // A clean one is never forced, so without this it could
                        // not be removed here while its hook keeps failing.
                        if !force {
                            view.offer_past_hook(wt, &message, window, cx);
                        }
                    }
                    Err(error) => {
                        view.failed(couldnt("remove", "the worktree", &error), cx);
                        view.changed(window, cx);
                    }
                }
            },
        );
        cx.notify();
    }

    fn offer_past_hook(
        &mut self,
        wt: WorktreeInfo,
        why: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let message = format!("{}\n{why}\n\nThe hook runs once more, and the worktree is removed even if it fails again. Files that are not committed there are deleted too.", wt.path);
        let spec = DialogSpec::confirm("Remove the worktree anyway?", message, "Remove anyway")
            .destructive();
        confirm(self, spec, window, cx, move |view, window, cx| {
            view.remove_now(wt, true, window, cx);
        });
    }

    fn removed(
        &mut self,
        path: &str,
        done: &WorktreeRemoval,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.say(remove_notices(done), cx);
        cx.emit(WorktreeEvent::Gone(path.into()));
        self.changed(window, cx);
    }

    fn merge(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(wt) = self.row(path).filter(|_| self.held(path).is_none()) else {
            return;
        };
        let Some(Act::Merge { squash }) =
            self.take_armed(path, |act| matches!(act, Act::Merge { .. }))
        else {
            let squash = squashes_by_default(wt.branch.as_deref());
            return self.arm(Act::Merge { squash }, &wt, window, cx);
        };
        self.acting
            .insert(wt.path.clone(), "This worktree is being merged.");
        self.problem = None;
        self.merged = None;
        let (repo, path) = (self.host.repo.clone(), wt.path.clone());
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| {
                // The commit the row showed: nothing is merged if the branch moved since.
                let tip = Some(wt.head.as_str());
                backend.worktree_merge_teardown(
                    &repo,
                    &wt.path,
                    None,
                    Some(squash),
                    tip,
                    None,
                    None,
                )
            },
            move |view, done, window, cx| {
                view.acting.remove(&path);
                let why = match done {
                    Ok(Ok(done)) => {
                        let done = done.output;
                        view.say(merge_notices(&done), cx);
                        if done.worktree_removed {
                            cx.emit(WorktreeEvent::Gone(PathBuf::from(&path)));
                        }
                        if !done.auto_resolved.is_empty() {
                            view.merged = Some(Settled {
                                branch: done.merged_branch,
                                target: done.target_branch,
                                files: done.auto_resolved,
                                open: false,
                            });
                        }
                        return view.changed(window, cx);
                    }
                    Ok(Err(refused)) => refused.message().to_string(),
                    Err(error) => error,
                };
                view.failed(couldnt("merge", "the worktree", &why), cx);
                view.changed(window, cx);
            },
        );
        cx.notify();
    }

    fn toggle_squash(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Armed {
            act: Act::Merge { squash },
            ..
        }) = &mut self.armed
        {
            *squash = !*squash;
            self.hold_arm(4, window, cx);
        }
    }

    fn fork(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(wt) = self.row(path).filter(|_| self.held(path).is_none()) else {
            return;
        };
        if self.take_armed(path, |act| act == Act::Fork).is_none() {
            return self.arm(Act::Fork, &wt, window, cx);
        }
        self.acting
            .insert(wt.path.clone(), "This worktree is being forked.");
        self.problem = None;
        let setup = self
            .form
            .as_ref()
            .map_or_else(Setup::default, |form| form.setup);
        let request = AddWorktree {
            fork_from: Some(wt.path.clone()),
            ..setup.request()
        };
        let repo = self.host.repo.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| backend.add_worktree(&repo, &request),
            move |view, done, window, cx| {
                view.acting.remove(&wt.path);
                match done {
                    Ok(done) => {
                        view.say(create_notices(&done.output), cx);
                        let path = done.output.path;
                        cx.emit(SurfaceEvent::success(format!(
                            "Forked {} into {path}",
                            wt.name
                        )));
                        view.changed(window, cx);
                        view.open_folder(&path, cx);
                    }
                    Err(error) => view.failed(couldnt("fork", "the worktree", &error), cx),
                }
            },
        );
        cx.notify();
    }

    fn toggle_lock(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(wt) = self.row(path).filter(|_| self.held(path).is_none()) else {
            return;
        };
        let what = if wt.is_locked { "unlock" } else { "lock" };
        self.acting
            .insert(wt.path.clone(), "The lock is being changed.");
        let repo = self.host.repo.clone();
        let path = wt.path.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| {
                if wt.is_locked {
                    backend.unlock_worktree(&repo, &wt.path)
                } else {
                    backend.lock_worktree(&repo, &wt.path, None)
                }
            },
            move |view, done, window, cx| {
                view.acting.remove(&path);
                match done {
                    Ok(_) => view.changed(window, cx),
                    Err(error) => view.failed(couldnt(what, "the worktree", &error), cx),
                }
            },
        );
        cx.notify();
    }

    fn sync_caches(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.held(path).is_some() {
            return;
        }
        self.acting
            .insert(path.into(), "The build cache is being synced.");
        let (repo, path) = (self.host.repo.clone(), path.to_string());
        let key = path.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| backend.worktree_cow_sync(&repo, &path),
            move |view, done, window, cx| {
                view.acting.remove(&key);
                match done {
                    Ok(_) => view.changed(window, cx),
                    Err(error) => view.failed(couldnt("sync", "the build cache", &error), cx),
                }
            },
        );
        cx.notify();
    }

    fn toggle_move(&mut self, path: &str, cx: &mut Context<Self>) {
        let open = self
            .moving
            .as_ref()
            .filter(|moving| moving.path == path || moving.busy);
        if let Some(open) = open {
            if !open.busy {
                self.moving = None;
            }
            return cx.notify();
        }
        let Some(wt) = self.row(path) else { return };
        let label = if wt.is_prunable {
            format!("Folder {} is in now", wt.name)
        } else {
            format!("New folder for {}", wt.name)
        };
        let to = cx.new(|cx| {
            TextField::new("worktree-move-to", label, cx)
                .placeholder("/absolute/path")
                .monospace()
                .with_text(path)
        });
        self.moving = Some(Moving {
            path: path.into(),
            to,
            busy: false,
        });
        cx.notify();
    }

    /// Moves the folder, or records where somebody moved it to.
    fn submit_move(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(moving) = self.moving.as_mut().filter(|moving| !moving.busy) else {
            return;
        };
        let path = moving.path.clone();
        let to = moving.to.read(cx).text().trim().to_string();
        if to.is_empty() || self.held(&path).is_some() {
            return;
        }
        let Some(wt) = self.row(&path) else { return };
        if let Some(moving) = &mut self.moving {
            moving.busy = true;
        }
        self.problem = None;
        let (backend, drafts) = (self.host.backend.clone(), self.host.drafts.clone());
        run(
            &backend,
            window,
            cx,
            move |backend| {
                let mut files = backend.unsaved_files(&path)?;
                files.extend(drafts.unsaved(&path));
                files.sort();
                files.dedup();
                Ok(files)
            },
            move |view, unsaved: Result<Vec<String>, String>, window, cx| {
                let stop = match unsaved {
                    Ok(files) if files.is_empty() => None,
                    Ok(files) => Some(format!(
                        "Save or discard your edits in this worktree first: {}",
                        files.join(", ")
                    )),
                    Err(error) => Some(couldnt("check", "this worktree for unsaved edits", &error)),
                };
                if let Some(stop) = stop {
                    if let Some(moving) = &mut view.moving {
                        moving.busy = false;
                    }
                    return view.failed(stop, cx);
                }
                if wt.is_prunable {
                    let moved = MovedByHand {
                        recorded: wt.path,
                        now_at: to,
                    };
                    view.repair(Some(moved), window, cx);
                } else {
                    view.move_now(wt.path, to, window, cx);
                }
            },
        );
        cx.notify();
    }

    fn move_now(&mut self, from: String, to: String, window: &mut Window, cx: &mut Context<Self>) {
        let repo = self.host.repo.clone();
        self.acting
            .insert(from.clone(), "This worktree is being moved.");
        let key = from.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| backend.move_worktree(&repo, &from, &to),
            move |view, done, window, cx| {
                view.acting.remove(&key);
                match done {
                    Ok(done) => {
                        view.moving = None;
                        view.relocated(done.output, window, cx);
                    }
                    Err(error) => {
                        if let Some(moving) = &mut view.moving {
                            moving.busy = false;
                        }
                        view.failed(couldnt("move", "the worktree", &error), cx);
                    }
                }
            },
        );
    }

    fn summarize(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(wt) = self.row(path) else { return };
        let load = self.summaries.entry(wt.path.clone()).or_insert(Load::Idle);
        if load.is_loading() {
            return;
        }
        load.start();
        let repo = self.host.repo.clone();
        let key = wt.path.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| backend.worktree_ai_summary(&repo, &wt.path, wt.branch.as_deref()),
            move |view, text, _, cx| {
                if let Err(error) = &text {
                    view.failed(couldnt("summarize", "the worktree", error), cx);
                }
                if let Some(load) = view.summaries.get_mut(&key) {
                    load.finish(text);
                }
            },
        );
        cx.notify();
    }

    fn open_route(
        &mut self,
        wt: &WorktreeInfo,
        url: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.emit(SurfaceEvent::OpenUrl(url));
        let (path, branch) = (wt.path.clone(), wt.branch.clone());
        let key = path.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| backend.worktree_routes(&path, branch.as_deref()),
            move |view, routes, _, _| {
                let rows = view.worktrees.value_mut().into_iter().flatten();
                // A failed look keeps the ports that were found before.
                if let (Some(wt), Ok(routes)) = (rows.into_iter().find(|wt| wt.path == key), routes)
                {
                    wt.active_routes = routes;
                }
            },
        );
    }

    fn bind(
        &mut self,
        path: &str,
        task: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (repo, path) = (self.host.repo.clone(), path.to_string());
        let key = path.clone();
        let asked = task.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| match &asked {
                Some(task) => backend.bind_worktree_task(&repo, &path, task),
                None => backend.unbind_worktree_task(&repo, &path),
            },
            move |view, done, window, cx| match done {
                Ok(_) => {
                    view.around.bindings.insert(key, Ok(task));
                    view.reload(window, cx);
                }
                Err(error) => {
                    let what = if task.is_some() { "bind" } else { "unbind" };
                    view.failed(couldnt(what, "the worktree's task", &error), cx);
                }
            },
        );
    }

    fn pick_task(
        &mut self,
        path: String,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Ok(tasks)) = &self.around.tasks else {
            return;
        };
        let rows = tasks
            .leases
            .iter()
            .map(|l| MenuEntry::new(l.task_id.clone(), l.task_id.clone()));
        let rows = rows.collect();
        open_menu(
            self,
            "Bind to a task",
            rows,
            event.position(),
            window,
            cx,
            move |view, id, window, cx| {
                view.bind(&path, Some(id), window, cx);
            },
        );
    }

    /// The task line. A worktree bound to a task has every change inside it
    /// judged against that task's planned files, an unbound one against none.
    fn draw_task(
        &self,
        wt: &WorktreeInfo,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let unknown = |why: &str| {
            let why = why.to_string();
            let id = row_id("worktree-task-unknown", &wt.name);
            let text = caption("task state unavailable", theme).text_color(theme.warn);
            Some(
                text.id(id.clone())
                    .debug_selector(move || id.to_string())
                    .tooltip(tip(why))
                    .into_any_element(),
            )
        };
        let tasks = match self.around.tasks.as_ref()? {
            Ok(tasks) if tasks.available => tasks,
            Ok(tasks) if !tasks.error.is_empty() => return unknown(&tasks.error),
            Ok(_) => return None,
            Err(why) => return unknown(why),
        };
        let bound = match self.around.bindings.get(&wt.path)? {
            Ok(bound) => bound,
            Err(why) => return unknown(why),
        };
        let row = div().flex().flex_wrap().items_center().gap(px(6.));
        let Some(task) = bound else {
            if tasks.leases.is_empty() {
                return None;
            }
            let path = wt.path.clone();
            let pick = button(
                row_id("worktree-bind", &wt.name),
                "Bind to a task\u{2026}",
                Tone::Neutral,
                theme,
            )
            .on_click(cx.listener(move |view, event, window, cx| {
                view.pick_task(path.clone(), event, window, cx);
            }));
            return Some(
                row.child(caption("no task", theme))
                    .child(pick)
                    .into_any_element(),
            );
        };
        let scope = self.around.scopes.get(task).map(|scope| {
            let planned = scope.planned_files.join(", ");
            let planned = if planned.is_empty() {
                "nothing".into()
            } else {
                planned
            };
            let mut about = format!("Planned: {planned}");
            for (what, files) in [
                ("Agent-appended", &scope.agent_appended_files),
                ("Forbidden", &scope.forbidden_changes),
            ] {
                if !files.is_empty() {
                    about += &format!("\n{what}: {}", files.join(", "));
                }
            }
            let widened = match scope.agent_appended_files.len() {
                0 => String::new(),
                n => format!(" +{n} widened"),
            };
            caption(
                format!("{} planned{widened}", scope.planned_files.len()),
                theme,
            )
            .id(row_id("worktree-scope", &wt.name))
            .tooltip(tip(head(&about, 2000)))
        });
        let lease = tasks.leases.iter().find(|lease| &lease.task_id == task);
        let lease = match lease {
            // Bound says what the folder is for, leased who holds the task now.
            None => caption("not leased", theme).id(row_id("worktree-lease", &wt.name)),
            Some(lease) => {
                let agent = lease
                    .agent
                    .as_ref()
                    .map(|agent| format!(" ({agent})"))
                    .unwrap_or_default();
                let until = lease.expires_at.as_ref();
                let about = match until {
                    Some(at) => format!("Leased by {}{agent}, expires {at}", lease.owner),
                    None => format!("Leased by {}{agent}, no expiry", lease.owner),
                };
                let who = lease.agent.as_ref().unwrap_or(&lease.owner);
                let end = if until.is_some() {
                    ""
                } else {
                    " \u{b7} no expiry"
                };
                caption(format!("{who}{end}"), theme)
                    .id(row_id("worktree-lease", &wt.name))
                    .tooltip(tip(about))
            }
        };
        let path = wt.path.clone();
        let unbind = button(
            row_id("worktree-unbind", &wt.name),
            "Unbind",
            Tone::Neutral,
            theme,
        )
        .aria_description("Clear this worktree's task binding")
        .on_click(cx.listener(move |view, _, window, cx| view.bind(&path, None, window, cx)));
        let about = format!("Changes in this worktree are judged against {task}'s planned files");
        let name = chip(task.clone(), Tone::Primary, theme);
        let row = row
            .child(
                name.id(row_id("worktree-bound", &wt.name))
                    .tooltip(tip(about)),
            )
            .children(scope)
            .child(lease)
            .child(unbind);
        Some(row.into_any_element())
    }

    fn lane_run(&self, path: &str) -> Option<&LaneRun> {
        self.around
            .runs
            .iter()
            .find(|run| same_folder(&run.cwd, path))
    }

    fn draw_chips(
        &self,
        wt: &WorktreeInfo,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut out = Vec::new();
        if let Some(layout) = agent_layout(&wt.path) {
            let task = is_task_lane(&layout.kind);
            let run = self.lane_run(&wt.path).filter(|_| task);
            if let Some(run) = run {
                let title = if run.task_title.is_empty() {
                    "Task"
                } else {
                    &run.task_title
                };
                let state = run_state_label(&run.state);
                let id = run.task_id.clone();
                let open = link(
                    row_id("worktree-task", &wt.name),
                    format!("{title} \u{b7} {state}"),
                    theme,
                )
                .tooltip(tip(format!(
                    "Open the task this worktree's agent is working on: {title} ({state})"
                )))
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(SurfaceEvent::Go(Destination::Task { id: id.clone() }));
                }));
                out.push(open.into_any_element());
            } else {
                let label = kind_label(&layout.kind);
                let mut about = if task {
                    "Waylode task worktree \u{2014} no agent is running in it".to_string()
                } else {
                    format!("Agent worktree ({label})")
                };
                if !layout.slug.is_empty() {
                    about += &format!(": {}", layout.slug);
                }
                let id = row_id("worktree-agent", &wt.name);
                out.push(
                    chip(label, Tone::Primary, theme)
                        .id(id)
                        .tooltip(tip(about))
                        .into_any_element(),
                );
            }
        }
        let marks = [
            (wt.is_main, "main", Tone::Neutral),
            (wt.is_bare, "bare", Tone::Neutral),
            (wt.is_locked, "locked", Tone::Muted),
            (wt.is_prunable, "folder missing", Tone::Warn),
        ];
        for (_, label, tone) in marks.into_iter().filter(|(on, ..)| *on) {
            out.push(chip(label, tone, theme).into_any_element());
        }
        out.extend(self.draw_pr(wt, theme, cx));
        out
    }

    fn draw_pr(
        &self,
        wt: &WorktreeInfo,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let github = self
            .around
            .github
            .as_ref()
            .filter(|github| github.available)?;
        let name = wt.branch.as_deref()?;
        let branches = &self.around.branches;
        let branch = branches.iter().find(|b| !b.is_remote && b.name == name)?;
        let default = branches.iter().find(|b| b.is_default && !b.is_remote);
        let scope = BranchScope {
            default_branch: default.map(|b| b.name.as_str()),
            remote: Some(github.remote_name.as_str()).filter(|remote| !remote.is_empty()),
        };
        let heads = pull_requests_by_head(&github.pull_requests);
        let pr = pull_request_for_branch(&heads, branch, scope, branches)?;
        let go = Destination::PullRequest {
            repo: self.host.repo.clone().into(),
            number: pr.number,
        };
        let open = link(
            row_id("worktree-pr", &wt.name),
            format!("#{}", pr.number),
            theme,
        )
        .tooltip(tip(format!(
            "Open pull request #{}: {}",
            pr.number, pr.title
        )))
        .on_click(cx.listener(move |_, _, _, cx| cx.emit(SurfaceEvent::Go(go.clone()))));
        Some(open.into_any_element())
    }

    fn remove_label(&self, wt: &WorktreeInfo) -> String {
        if self.checking.as_deref() == Some(wt.path.as_str()) {
            return "Checking its submodules\u{2026}".into();
        }
        let Some(Act::Remove { note }) = self.armed_for(&wt.path) else {
            return format!("Remove {}", wt.name);
        };
        match wt.dirty_files {
            None => "Not scanned for changes \u{2014} click again to try a clean remove".into(),
            Some(0) => "Click again to remove".into(),
            Some(n) => {
                let note = note.map(|note| format!("{note} ")).unwrap_or_default();
                format!(
                    "Discard {}? {note}Click again to remove",
                    count(n, "changed file")
                )
            }
        }
    }

    fn draw_actions(&self, wt: &WorktreeInfo, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        type Press = fn(&mut WorktreesView, &str, &mut Window, &mut Context<WorktreesView>);
        let held = self.held(&wt.path);
        let armed = self.armed_for(&wt.path);
        let name = &wt.name;
        let mut row = div().flex().flex_none().items_center().gap(px(2.));
        let mut add = |id: &str, shape: Icon, label: String, hot: bool, press: Press| {
            let id = row_id(id, name);
            let path = wt.path.clone();
            let one = match held {
                // A button that cannot act says why instead of its name alone.
                Some(why) => icon_button(id, shape, format!("{label}. {why}"), theme).opacity(0.4),
                None => icon_button(id, shape, label, theme)
                    .when(hot, |this| this.bg(theme.tint(theme.danger)))
                    .on_click(
                        cx.listener(move |view, _, window, cx| press(view, &path, window, cx)),
                    ),
            };
            row = std::mem::replace(&mut row, div()).child(one);
        };
        add(
            "worktree-open",
            Icon::ExternalLink,
            format!("Open {name}"),
            false,
            |view, path, _, cx| {
                view.open_folder(path, cx);
            },
        );
        add(
            "worktree-fork",
            Icon::GitFork,
            format!("Fork {name}"),
            armed == Some(Act::Fork),
            Self::fork,
        );
        if !wt.is_main {
            let hot = matches!(armed, Some(Act::Merge { .. }));
            let label = format!("Merge {name} into the default branch and remove it");
            add("worktree-merge", Icon::GitMerge, label, hot, Self::merge);
            add(
                "worktree-sync",
                Icon::RefreshCw,
                format!("Sync {name}'s build cache"),
                false,
                Self::sync_caches,
            );
            let label = if wt.is_prunable {
                format!("Say where {name} is now")
            } else {
                format!("Move {name}")
            };
            add(
                "worktree-move",
                Icon::FolderInput,
                label,
                false,
                |view, path, _, cx| {
                    view.toggle_move(path, cx);
                },
            );
            let (shape, label) = if wt.is_locked {
                (Icon::LockOpen, format!("Unlock {name}"))
            } else {
                (Icon::Lock, format!("Lock {name}"))
            };
            add("worktree-lock", shape, label, false, Self::toggle_lock);
            let hot = matches!(armed, Some(Act::Remove { .. }));
            add(
                "worktree-remove",
                Icon::Trash2,
                self.remove_label(wt),
                hot,
                Self::remove,
            );
        }
        add(
            "worktree-summary",
            Icon::Sparkles,
            format!("AI summary for {name}"),
            false,
            Self::summarize,
        );
        row.into_any_element()
    }

    /// What the next press would do, in words, under the row.
    fn draw_armed(
        &self,
        wt: &WorktreeInfo,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let what = wt.branch.as_deref().unwrap_or(&wt.name);
        let text = |id: &'static str, text: String, tone| notice(id, text, tone, theme);
        Some(match self.armed_for(&wt.path)? {
            Act::Remove { note } => {
                let question = match wt.dirty_files {
                    None => "Not scanned \u{2014} clean remove?".to_string(),
                    Some(0) => "Remove?".into(),
                    Some(n) => format!("Discard {}?", count(n, "changed file")),
                };
                let note = note.map(|note| format!(" {note}")).unwrap_or_default();
                let words = format!("{question}{note} Press remove again to confirm.");
                text("worktree-remove-note", words, Tone::Danger).into_any_element()
            }
            Act::Merge { squash } => {
                let words = format!("Merge {what} into the default branch and remove this worktree? Press merge again to confirm.");
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(text("worktree-merge-confirm", words, Tone::Warn))
                    .child(
                        checkbox(
                            "worktree-squash",
                            "Squash into one commit",
                            Some(squash),
                            theme,
                        )
                        .on_click(
                            cx.listener(|view, _, window, cx| view.toggle_squash(window, cx)),
                        ),
                    )
                    .child(caption(SQUASH_DETAIL, theme))
                    .into_any_element()
            }
            Act::Fork => {
                let words = format!("Fork {what} (HEAD and uncommitted changes) into a new worktree? Press fork again to run.");
                text("worktree-fork-confirm", words, Tone::Info).into_any_element()
            }
        })
    }

    fn draw_move(
        &self,
        wt: &WorktreeInfo,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let moving = self
            .moving
            .as_ref()
            .filter(|moving| moving.path == wt.path)?;
        let about = if wt.is_prunable {
            format!(
                "Git records {} at {}, but it is not there any more. Name the folder it is in now.",
                wt.branch.as_deref().unwrap_or("this worktree"),
                wt.path
            )
        } else {
            "The whole folder moves, with your changes and any other repository inside it. Nothing may be running in it. Isolation settings, and the folders you trust in Claude Code or Codex, go on naming the old one.".into()
        };
        let label = match (wt.is_prunable, moving.busy) {
            (true, false) => "Repair",
            (true, true) => "Repairing\u{2026}",
            (false, false) => "Move",
            (false, true) => "Moving\u{2026}",
        };
        let busy = moving.busy.then_some("This is under way.");
        let path = wt.path.clone();
        let buttons = div()
            .flex()
            .justify_end()
            .gap(px(6.))
            .child(button_if(
                "worktree-move-cancel",
                "Cancel",
                Tone::Neutral,
                busy,
                theme,
                cx.listener(move |view, _, _, cx| view.toggle_move(&path, cx)),
            ))
            .child(button_if(
                "worktree-move-go",
                label,
                Tone::Primary,
                busy,
                theme,
                cx.listener(|view, _, window, cx| view.submit_move(window, cx)),
            ));
        let form = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(caption(about, theme));
        Some(
            form.child(moving.to.clone())
                .child(buttons)
                .into_any_element(),
        )
    }

    fn draw_numbers(&self, wt: &WorktreeInfo, theme: &Theme) -> Option<AnyElement> {
        let diff = wt
            .diff_stat
            .as_ref()
            .filter(|diff| diff.insertions + diff.deletions > 0);
        let base = wt
            .main_divergence
            .as_ref()
            .filter(|d| d.ahead + d.behind > 0);
        if diff.is_none() && base.is_none() {
            return None;
        }
        let num = |text: String, ink| div().text_color(ink).child(text);
        let diff = diff.map(|diff| {
            let about = format!(
                "Uncommitted changes: +{} -{} ({})",
                diff.insertions,
                diff.deletions,
                count(diff.files_changed, "file")
            );
            div()
                .id(row_id("worktree-diff", &wt.name))
                .flex()
                .gap(px(4.))
                .child("HEAD\u{b1}")
                .child(num(format!("+{}", diff.insertions), theme.ok))
                .child(num(format!("-{}", diff.deletions), theme.danger))
                .tooltip(tip(about))
        });
        let base = base.map(|d| {
            let about = format!(
                "Against the default branch: {} ahead, {} behind",
                d.ahead, d.behind
            );
            div()
                .id(row_id("worktree-base", &wt.name))
                .flex()
                .gap(px(4.))
                .child("base\u{2195}")
                .child(num(format!("\u{2191}{}", d.ahead), theme.accent))
                .child(num(format!("\u{2193}{}", d.behind), theme.warn))
                .tooltip(tip(about))
        });
        let row = code("")
            .flex()
            .gap(px(12.))
            .text_size(TEXT_META)
            .text_color(theme.muted);
        Some(row.children(diff).children(base).into_any_element())
    }

    fn draw_routes(
        &self,
        wt: &WorktreeInfo,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if wt.active_routes.is_empty() {
            return None;
        }
        let links = wt.active_routes.iter().enumerate().map(|(at, route)| {
            let end = if route.is_portless { " portless" } else { "" };
            let kind = if route.is_portless {
                format!("Portless: {}", route.hostname)
            } else {
                "Localhost".into()
            };
            let (wt, url) = (wt.clone(), route.url.clone());
            link(
                row_id("worktree-route", format!("{}-{at}", wt.name)),
                format!(":{}{end}", route.port),
                theme,
            )
            .tooltip(tip(format!("Open {url} in browser ({kind})")))
            .on_click(cx.listener(move |view, _, window, cx| {
                view.open_route(&wt, url.clone(), window, cx);
            }))
        });
        let links: Vec<_> = links.collect();
        Some(
            div()
                .flex()
                .flex_wrap()
                .gap(px(8.))
                .children(links)
                .into_any_element(),
        )
    }

    pub(super) fn draw_row(&self, at: usize, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(wt) = self.list().get(at) else {
            return div().into_any_element();
        };
        let name = wt.name.clone();
        let select = can_land(wt).then(|| {
            let path = wt.path.clone();
            let on = self.land.selected.contains(&wt.path);
            checkbox(
                row_id("worktree-select", &name),
                format!("Select {name} for Land Queue"),
                Some(on),
                theme,
            )
            .flex_none()
            .size(px(20.))
            .overflow_hidden()
            .on_click(cx.listener(move |view, _, _, cx| view.select_lane(&path, cx)))
        });
        let branch = match &wt.branch {
            Some(branch) => branch.clone(),
            None if wt.is_detached => head(&wt.head, 7),
            None => String::new(),
        };
        let open = {
            let path = wt.path.clone();
            link(row_id("worktree-name", &name), name.clone(), theme)
                .font_weight(FontWeight::MEDIUM)
                .tooltip(tip(row_title(wt)))
                .on_click(cx.listener(move |view, _, _, cx| view.open_folder(&path, cx)))
        };
        let changed = is_dirty(wt).then(|| {
            let go = Destination::Diff {
                repo: wt.path.clone().into(),
                commit: None,
                path: None,
                staged: false,
            };
            let n = wt.dirty_files.unwrap_or_default();
            link(
                row_id("worktree-changed", &name),
                format!("{n} changed"),
                theme,
            )
            .text_color(theme.warn)
            .tooltip(tip(format!(
                "Preview {n} uncommitted changes in {}",
                wt.path
            )))
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(SurfaceEvent::Go(go.clone()))))
            .into_any_element()
        });
        let changed = changed.or_else(|| {
            wt.dirty_files
                .is_none()
                .then(|| caption("not scanned", theme).into_any_element())
        });
        let summary =
            self.summaries
                .get(&wt.path)
                .and_then(|load| match (load.value(), load.is_loading()) {
                    (Some(text), _) => Some(
                        lines(text)
                            .text_size(TEXT_META)
                            .text_color(theme.muted)
                            .into_any_element(),
                    ),
                    (None, true) => {
                        Some(caption("Summarizing diff\u{2026}", theme).into_any_element())
                    }
                    _ => None,
                });
        let hot = self.armed_for(&wt.path).is_some();
        let busy = self.acting.get(&wt.path).map(|what| caption(*what, theme));
        card(theme)
            .id(row_id("worktree-row", &name))
            .debug_selector(move || format!("worktree-row-{name}"))
            .p(px(10.))
            .gap(px(4.))
            .when(hot, |this| this.border_color(theme.warn))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .children(select)
                    .child(div().flex_1().min_w_0().overflow_hidden().child(open))
                    .children(changed)
                    .child(self.draw_actions(wt, theme, cx)),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.))
                    .children(self.draw_chips(wt, theme, cx))
                    .child(code(branch).text_size(TEXT_META).text_color(theme.muted))
                    .children(self.draw_numbers(wt, theme)),
            )
            .children(self.draw_routes(wt, theme, cx))
            .children(busy)
            .children(self.draw_armed(wt, theme, cx))
            .children(self.draw_move(wt, theme, cx))
            .children(summary)
            .children(self.draw_task(wt, theme, cx))
            .into_any_element()
    }
}
