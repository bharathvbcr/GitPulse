// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What can be done from a commit. Each change names its exact target when it
//! is asked for, and runs on that target whatever is selected by then.

use gpui::{prelude::*, ClipboardItem, Context, Pixels, Point, Window};
use waylode_gpui_views::kit::{DialogSpec, Icon, MenuEntry, SurfaceEvent, ToastKind};

use super::rebase::{RebaseDialog, RebaseEvent};
use super::{HistoryView, MovedBranch, Pick};
use crate::model::copy::{self, labelled};
use crate::model::selection::MAX_REPLAY_COMMITS;
use crate::model::{failure, filter, short};
use crate::wire::{RebaseOutcomeStatus, ResetMode, ResetPreview};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Act {
    CopyHash,
    CopyMessage,
    Branch,
    Move,
    Reset,
    Checkout,
    CherryPick { origin: bool },
    Revert,
    Bisect,
    Author,
}

/// The commit an action was opened on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Target {
    pub id: String,
    pub summary: String,
    pub author: String,
    /// How the list called it, such as `HEAD@{3}`.
    pub label: Option<String>,
    /// Every selected commit, oldest first, when there are several.
    pub batch: Vec<String>,
}

impl HistoryView {
    pub(super) fn open_commit_menu(
        &mut self,
        target: Target,
        moves: bool,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let many = target.batch.len();
        let over = many > MAX_REPLAY_COMMITS;
        let plain = |label: &'static str, act: Act, icon: Icon| {
            MenuEntry::new(label, Pick::Act(act, target.clone())).icon(icon)
        };
        // A change waits for the one that is running.
        let change = |label: String, act: Act, icon: Icon, limited: bool| {
            let entry = match self.busy {
                Some(running) => {
                    MenuEntry::unavailable(label, format!("{running} is still running"))
                }
                None if limited => MenuEntry::unavailable(label, copy::too_many(many)),
                None => MenuEntry::new(label, Pick::Act(act, target.clone())),
            };
            entry.icon(icon)
        };
        let replay = |one: &str, several: String| {
            if many > 1 {
                several
            } else {
                one.to_string()
            }
        };
        let mut rows = vec![
            plain("Copy full SHA", Act::CopyHash, Icon::Copy),
            if target.summary.is_empty() {
                MenuEntry::unavailable("Copy message", "the commit has no message").icon(Icon::Copy)
            } else {
                plain("Copy message", Act::CopyMessage, Icon::Copy)
            },
            change("Create branch here…".into(), Act::Branch, Icon::Plus, false).apart(),
        ];
        if moves {
            rows.push(change(
                "Move branch here…".into(),
                Act::Move,
                Icon::GitBranch,
                false,
            ));
        }
        rows.extend([
            change(
                "Reset Branch Here (keep changes)…".into(),
                Act::Reset,
                Icon::RotateCcw,
                false,
            ),
            change(
                "Check out commit".into(),
                Act::Checkout,
                Icon::GitBranch,
                false,
            ),
            change(
                replay(
                    "Cherry-pick onto current branch",
                    format!("Cherry-pick {many} commits"),
                ),
                Act::CherryPick { origin: false },
                Icon::GitCommit,
                over,
            ),
            change(
                replay(
                    "Cherry-pick with origin (-x)",
                    format!("Cherry-pick {many} commits with origin (-x)"),
                ),
                Act::CherryPick { origin: true },
                Icon::GitCommit,
                over,
            ),
            change(
                replay("Revert this commit", format!("Revert {many} commits")),
                Act::Revert,
                Icon::Undo2,
                over,
            ),
            change(
                "Start bisect from here…".into(),
                Act::Bisect,
                Icon::SearchCode,
                false,
            ),
            if target.author.trim().is_empty() {
                MenuEntry::unavailable("Filter by this author", "the author is not known here")
                    .icon(Icon::Filter)
            } else {
                plain("Filter by this author", Act::Author, Icon::Filter)
            },
        ]);
        self.open_menu("Commit actions", rows, at, window, cx);
    }

    pub(super) fn act(
        &mut self,
        act: Act,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match act {
            Act::CopyHash => self.copy_hash(&target.id, cx),
            Act::CopyMessage => self.copy_message(&target.summary, cx),
            Act::Branch => self.create_branch(target, window, cx),
            Act::Move => self.move_branch(target, window, cx),
            Act::Reset => self.reset(target, window, cx),
            Act::Checkout => self.write(
                "Checkout",
                "Couldn't check out the commit",
                window,
                cx,
                move |backend, repo| backend.checkout_detached(repo, &target.id),
                |_, _, _, _| {},
            ),
            Act::CherryPick { origin } => self.replay(false, origin, target, window, cx),
            Act::Revert => self.replay(true, false, target, window, cx),
            Act::Bisect => self.start_bisect(target, window, cx),
            Act::Author => {
                let author = filter::quoted(target.author.trim());
                self.show_list(crate::model::lists::HistoryList::Commits, window, cx);
                self.set_filter(&format!("author:{author}"), window, cx);
            }
        }
    }

    pub(super) fn copy_hash(&mut self, id: &str, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(id.to_string()));
        cx.emit(SurfaceEvent::toast(
            ToastKind::Info,
            format!("Copied SHA {}", short(id, 7)),
        ));
    }

    pub(super) fn copy_message(&mut self, message: &str, cx: &mut Context<Self>) {
        if message.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(message.to_string()));
        cx.emit(SurfaceEvent::toast(
            ToastKind::Info,
            "Copied commit message",
        ));
    }

    fn create_branch(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        let spec = DialogSpec::text("Create Branch Here", "Branch name", "", "Create Branch")
            .message(format!(
                "New branch at {}{}",
                short(&target.id, 8),
                labelled(target.label.as_deref())
            ))
            .validate(|name| {
                name.trim()
                    .is_empty()
                    .then(|| "Enter a branch name.".into())
            });
        self.ask(
            spec,
            window,
            cx,
            Box::new(move |this, name, window, cx| {
                let name = name.unwrap_or_default().trim().to_string();
                let (asked, at) = (name.clone(), target.id.clone());
                this.write(
                    "Creating the branch",
                    "Couldn't create the branch",
                    window,
                    cx,
                    move |backend, repo| backend.create_branch(repo, &asked, &at),
                    move |_, (), _, cx| {
                        cx.emit(SurfaceEvent::success(format!(
                            "Created branch \"{name}\" at {}",
                            short(&target.id, 7)
                        )));
                    },
                );
            }),
        );
    }

    fn move_branch(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        let movable = copy::movable(&self.branches);
        if movable.is_empty() {
            cx.emit(SurfaceEvent::toast(
                ToastKind::Info,
                "No unchecked-out local branches to move.",
            ));
            return;
        }
        let only = match movable.as_slice() {
            [only] => only.clone(),
            _ => String::new(),
        };
        let branches = self.branches.clone();
        let spec = DialogSpec::text("Move Branch Here", "Branch to move", only, "Next")
            .message(copy::move_question(
                &target.id,
                target.label.as_deref(),
                &movable,
            ))
            .validate(move |name| {
                if name.trim().is_empty() {
                    return Some("Enter a local branch name.".into());
                }
                copy::move_problem(name, &branches)
            });
        self.ask(
            spec,
            window,
            cx,
            Box::new(move |this, name, window, cx| {
                let name = name.unwrap_or_default().trim().to_string();
                this.confirm_move(name, target, window, cx);
            }),
        );
    }

    fn confirm_move(
        &mut self,
        name: String,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let spec = DialogSpec::confirm(
            "Move branch pointer?",
            format!(
                "Force-move \"{name}\" to {}{}? Commits unique to \"{name}\" may become unreachable until undone.",
                short(&target.id, 8),
                labelled(target.label.as_deref())
            ),
            "Move branch",
        )
        .destructive();
        self.ask(
            spec,
            window,
            cx,
            Box::new(move |this, _, window, cx| {
                let (asked, to) = (name.clone(), target.id.clone());
                this.write(
                    "Moving the branch",
                    "Couldn't move the branch",
                    window,
                    cx,
                    move |backend, repo| backend.force_move_branch(repo, &asked, &to),
                    move |this, previous, _, cx| {
                        if previous.is_empty() {
                            cx.emit(SurfaceEvent::success(format!(
                                "Moved branch \"{name}\" to {}",
                                short(&target.id, 7)
                            )));
                        } else {
                            this.moved = Some(MovedBranch {
                                name,
                                previous,
                                to: target.id,
                            });
                        }
                    },
                );
            }),
        );
    }

    pub(super) fn undo_move(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(moved) = self.moved.clone() else {
            return;
        };
        let (name, to) = (moved.name.clone(), moved.previous.clone());
        self.write(
            "Moving the branch back",
            "Couldn't undo the branch move",
            window,
            cx,
            move |backend, repo| backend.force_move_branch(repo, &name, &to),
            move |this, _, _, cx| {
                this.moved = None;
                cx.emit(SurfaceEvent::success(format!(
                    "Restored branch \"{}\" to {}",
                    moved.name,
                    short(&moved.previous, 7)
                )));
            },
        );
    }

    fn reset(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        let (id, label) = (target.id, target.label);
        self.read(
            window,
            cx,
            move |backend, repo| backend.reset_preview(repo, &id),
            move |this, preview, window, cx| match preview {
                Ok(preview) => this.confirm_reset(preview, label.as_deref(), window, cx),
                Err(problem) => cx.emit(SurfaceEvent::error(format!(
                    "Couldn't preview the reset: {}",
                    failure::one_line(&problem, failure::DETAIL_MAX)
                ))),
            },
        );
    }

    fn confirm_reset(
        &mut self,
        preview: ResetPreview,
        label: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (title, message) = copy::reset_question(&preview, label);
        let mut spec = DialogSpec::confirm(title, message, "Reset");
        if preview.leaving_total > 0 {
            spec = spec.destructive();
        }
        self.ask(
            spec,
            window,
            cx,
            Box::new(move |this, _, window, cx| {
                let to = preview.target.clone();
                this.write(
                    "Reset",
                    "Couldn't reset",
                    window,
                    cx,
                    move |backend, repo| backend.reset(repo, ResetMode::Keep, &to),
                    move |this, _, _, cx| {
                        // The selector now names another commit.
                        if let Some(pinned) = &mut this.pinned {
                            pinned.label = None;
                        }
                        cx.emit(SurfaceEvent::success(copy::reset_done(&preview)));
                    },
                );
            }),
        );
    }

    fn replay(
        &mut self,
        revert: bool,
        origin: bool,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if target.batch.len() > 1 {
            return self.run_replay(revert, origin, target.batch, None, window, cx);
        }
        let id = target.id.clone();
        self.read(
            window,
            cx,
            move |backend, repo| backend.commit_details(repo, &id, None),
            move |this, details, window, cx| {
                // When the parents cannot be read Git itself refuses a merge.
                let parents = details.map_or_else(|_| Vec::new(), |details| details.parent_ids);
                if parents.len() < 2 {
                    return this.run_replay(revert, origin, vec![target.id], None, window, cx);
                }
                let count = parents.len();
                let (title, confirm) = if revert {
                    ("Revert Merge Commit", "Revert")
                } else {
                    ("Cherry-pick Merge Commit", "Cherry-pick")
                };
                let spec = DialogSpec::text(title, "Parent number", "1", confirm)
                    .message(copy::replay_merge_question(revert, &target.id, &parents))
                    .validate(move |typed| copy::parent_number(typed, count).err());
                this.ask(
                    spec,
                    window,
                    cx,
                    Box::new(move |this, typed, window, cx| {
                        if let Ok(parent) = copy::parent_number(&typed.unwrap_or_default(), count) {
                            let commits = vec![target.id];
                            this.run_replay(revert, origin, commits, Some(parent), window, cx);
                        }
                    }),
                );
            },
        );
    }

    fn run_replay(
        &mut self,
        revert: bool,
        origin: bool,
        commits: Vec<String>,
        mainline: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if commits.len() > MAX_REPLAY_COMMITS {
            return cx.emit(SurfaceEvent::error(copy::too_many(commits.len())));
        }
        let many = commits.len() > 1;
        let (name, failed) = match (revert, many) {
            (true, false) => ("Revert", "Couldn't revert the commit"),
            (true, true) => ("Revert", "Couldn't revert the commits"),
            (false, false) => ("Cherry-pick", "Couldn't cherry-pick the commit"),
            (false, true) => ("Cherry-pick", "Couldn't cherry-pick the commits"),
        };
        self.write(
            name,
            failed,
            window,
            cx,
            move |backend, repo| {
                if revert {
                    backend.revert(repo, &commits, false, mainline)
                } else {
                    backend.cherry_pick(repo, &commits, false, origin, mainline)
                }
            },
            |this, _, _, _| this.chosen = Default::default(),
        );
    }

    fn start_bisect(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        let spec = DialogSpec::text("Start Bisect From Here", "Commit with the problem", "HEAD", "Start Bisect")
            .message(format!(
                "Finds the commit that introduced a problem. {}{} is taken as a commit without it.\nWhich later commit, branch or tag has the problem? Git then checks out commits between the two for you to test.",
                short(&target.id, 8),
                labelled(target.label.as_deref())
            ))
            .validate(|typed| {
                typed
                    .trim()
                    .is_empty()
                    .then(|| "Enter a commit, branch or tag.".into())
            });
        self.ask(
            spec,
            window,
            cx,
            Box::new(move |this, bad, window, cx| {
                let bad = bad.unwrap_or_default().trim().to_string();
                this.write(
                    "Starting the bisect",
                    "Couldn't start the bisect",
                    window,
                    cx,
                    move |backend, repo| backend.bisect_start(repo, &bad, &target.id),
                    |_, said, _, cx| {
                        let first = said.trim().lines().next().unwrap_or_default();
                        let said = if first.is_empty() {
                            "Bisect started"
                        } else {
                            first
                        };
                        cx.emit(SurfaceEvent::toast(ToastKind::Info, said));
                    },
                );
            }),
        );
    }

    /// Puts a file back from the current commit, or from before it.
    pub(super) fn restore_file(
        &mut self,
        path: String,
        parent: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(commit) = self.current.clone() {
            self.restore(commit, path, parent, None, window, cx);
        }
    }

    fn restore(
        &mut self,
        commit: String,
        path: String,
        parent: bool,
        confirmed: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (at, file) = (commit.clone(), path.clone());
        self.write(
            "Restoring the file",
            "Couldn't restore the file",
            window,
            cx,
            move |backend, repo| {
                backend.restore_file_from_commit(repo, &at, &file, parent, confirmed.as_deref())
            },
            move |this, loss, window, cx| {
                let Some(loss) = loss else {
                    let from = if parent { "before " } else { "" };
                    cx.emit(SurfaceEvent::success(format!(
                        "Restored {path} from {from}{}",
                        short(&commit, 7)
                    )));
                    return;
                };
                // Nothing was written. The token stands for this very loss: if
                // the file changes meanwhile the host asks again.
                let spec = DialogSpec::confirm(
                    "Overwrite this file?",
                    copy::restore_question(&path, &loss, parent, &commit),
                    "Restore file",
                )
                .destructive();
                this.ask(
                    spec,
                    window,
                    cx,
                    Box::new(move |this, _, window, cx| {
                        this.restore(commit, path, parent, Some(loss.token), window, cx);
                    }),
                );
            },
        );
    }

    /// Opens the plan that replays the commits after a branch.
    pub fn open_rebase(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        if self.rebase.is_some() || self.busy.is_some() {
            return;
        }
        let backend = self.backend.clone();
        let branches = self.branches.clone();
        let rebase = cx.new(|cx| RebaseDialog::new(backend, repo, &branches, window, cx));
        cx.subscribe_in(
            &rebase,
            window,
            |this, _, event: &RebaseEvent, window, cx| {
                this.rebase = None;
                cx.notify();
                let RebaseEvent::Done(done) = event else {
                    return;
                };
                super::say_policy(&done.policy, cx);
                let outcome = &done.output;
                if let (RebaseOutcomeStatus::Paused, Some(detail)) =
                    (outcome.status, &outcome.detail)
                {
                    cx.emit(SurfaceEvent::toast(
                        ToastKind::Warning,
                        format!("The rebase stopped. {detail}"),
                    ));
                }
                if let Some(repo) = this.repo.clone() {
                    cx.emit(SurfaceEvent::RepositoryChanged(repo));
                }
                this.reload(window, cx);
            },
        )
        .detach();
        self.graph.card = None;
        self.rebase = Some(rebase);
        cx.notify();
    }
}
