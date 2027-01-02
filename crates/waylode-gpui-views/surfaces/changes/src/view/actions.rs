// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the viewer changes in the repository and where it leads: staging,
//! discarding and bringing back, the clipboard, the editor and definitions.

use std::path::PathBuf;
use std::time::Duration;

use gpui::{prelude::*, ClipboardItem, Context, Div, Focusable, Stateful, Window};
use waylode_gpui_views::diff::parse::LineKind;
use waylode_gpui_views::diff::row_model::Step;
use waylode_gpui_views::kit::format::plural;
use waylode_gpui_views::kit::{Destination, SurfaceEvent, ToastKind};

use super::{ChangesView, Undo, Undone};
use crate::backend::ChangesBackend;
use crate::model::discard::{
    discard_question, discarded_note, remaining_note, unsaved_discard_question,
};
use crate::model::patch_builder::{build_file_patch_for_hunk, build_file_patch_from_lines};
use crate::model::selection::Selection;
use crate::model::symbols::first_identifier;
use crate::model::viewed_files::step_unviewed;
use crate::reads::find_definition;
use crate::wire::{FilePatch, ShownFile};

pub(super) const BLANKS_HIDDEN: &str =
    "Turn off Ignore whitespace to stage — this view hides whitespace-only changes";
const PARTIAL: &str = "Partial data — the diff is truncated, so staging would silently stage less than this hunk shows";
const UNDO_FOR: Duration = Duration::from_secs(30);
const COPIED_FOR: Duration = Duration::from_millis(1600);

impl ChangesView {
    /// Why nothing of this diff can be staged, when that is so.
    pub(super) fn staging_blocked(&self) -> Option<&'static str> {
        if self.ignore_whitespace {
            return Some(BLANKS_HIDDEN);
        }
        self.document()?.is_partial().then_some(PARTIAL)
    }

    /// Runs one change of the repository on screen. Until it is over, another
    /// press does nothing.
    fn act<T: Send + 'static>(
        &mut self,
        what: String,
        work: impl FnOnce(&dyn ChangesBackend, &str) -> Result<T, String> + Send + 'static,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &str, T, &mut Context<Self>) + 'static,
    ) {
        let repo = self.repo.clone();
        self.act_in(repo, what, work, cx, then);
    }

    fn act_in<T: Send + 'static>(
        &mut self,
        repo: String,
        what: String,
        work: impl FnOnce(&dyn ChangesBackend, &str) -> Result<T, String> + Send + 'static,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &str, T, &mut Context<Self>) + 'static,
    ) {
        if self.acting {
            return;
        }
        self.acting = true;
        let backend = self.backend.clone();
        let run = cx.background_spawn(async move {
            let answer = work(&*backend, &repo);
            (repo, answer)
        });
        cx.spawn(async move |this, cx| {
            let (repo, answer) = run.await;
            this.update(cx, |this, cx| {
                this.acting = false;
                match answer {
                    Ok(value) => {
                        then(this, &repo, value, cx);
                        this.changed(&repo, cx);
                    }
                    Err(why) => this.emit_toast(ToastKind::Error, format!("{what}: {why}"), cx),
                }
                // Also after a failure: what was on screen may be why.
                if this.repo == repo {
                    this.read_statuses(cx);
                    this.read_diff(cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn selected_file(&self) -> Option<(String, bool)> {
        match &self.selection {
            Selection::File { path, staged } if self.is_working_tree_file() => {
                Some((path.clone(), *staged))
            }
            _ => None,
        }
    }

    pub(super) fn toggle_file_staged(&mut self, cx: &mut Context<Self>) {
        let Some((path, staged)) = self.selected_file() else {
            return;
        };
        if !staged {
            let what = "Couldn't stage the file".to_string();
            let work = move |backend: &dyn ChangesBackend, repo: &str| {
                backend.stage_file(repo, &path).map(|_| ())
            };
            return self.act(what, work, cx, |_, _, (), _| ());
        }
        // A rename is two paths of the index.
        let old = self.statuses.value().and_then(|statuses| {
            let status = statuses
                .iter()
                .find(|status| status.path == path && status.is_staged)?;
            status
                .old_path
                .clone()
                .filter(|_| status.status_code.starts_with('R'))
        });
        let what = "Couldn't unstage the file".to_string();
        let work = move |backend: &dyn ChangesBackend, repo: &str| match old {
            Some(old) => backend
                .change_index(repo, &[path, old], "unstage")
                .map(|_| ()),
            None => backend.unstage_file(repo, &path).map(|_| ()),
        };
        self.act(what, work, cx, |_, _, (), _| ());
    }

    fn send_patch(&mut self, patch: Option<FilePatch>, cx: &mut Context<Self>) {
        let Some((_, staged)) = self.selected_file() else {
            return;
        };
        if let Some(why) = self.staging_blocked() {
            return self.emit_toast(ToastKind::Warning, why, cx);
        }
        let (Some(patch), Some(doc)) = (patch, self.document()) else {
            return;
        };
        let index = doc.index_id(!staged);
        let what = if staged { "unstage" } else { "stage" };
        let what = format!("Couldn't {what} these changes");
        let work = move |backend: &dyn ChangesBackend, repo: &str| {
            if staged {
                backend.unstage_selective_patch(repo, &patch, &index)
            } else {
                backend.stage_selective_patch(repo, &patch, &index)
            }
        };
        self.act(what, work, cx, |this, _, (), _| this.selected.clear());
    }

    fn hunk_patch(&self, line: usize) -> Option<FilePatch> {
        let doc = self.document()?;
        build_file_patch_for_hunk(&doc.diff, self.selection.path()?, line)
    }

    fn line_patch(&self) -> Option<FilePatch> {
        let doc = self.document().filter(|_| !self.selected.is_empty())?;
        build_file_patch_from_lines(&doc.diff, self.selection.path()?, &self.selected)
    }

    pub(super) fn stage_hunk(&mut self, line: usize, cx: &mut Context<Self>) {
        self.send_patch(self.hunk_patch(line), cx);
    }

    pub(super) fn stage_selected(&mut self, cx: &mut Context<Self>) {
        self.send_patch(self.line_patch(), cx);
    }

    fn discard_patch(&mut self, patch: Option<FilePatch>, what: String, cx: &mut Context<Self>) {
        let unstaged = self.selected_file().is_some_and(|(_, staged)| !staged);
        if !unstaged || self.staging_blocked().is_some() {
            return;
        }
        let worktree = self.document().and_then(|doc| doc.worktree_id());
        let (Some(patch), Some(worktree)) = (patch, worktree) else {
            return;
        };
        let name = patch.new_path.rsplit('/').next().unwrap_or_default();
        let note = format!("Discarded {what} in {name}");
        let work = move |backend: &dyn ChangesBackend, repo: &str| {
            backend
                .discard_selective_patch(repo, &patch, &worktree)
                .map(|answer| answer.output)
        };
        let failed = format!("Couldn't discard {what}");
        self.act(failed, work, cx, move |this, repo, token, cx| {
            this.selected.clear();
            if token.is_empty() {
                this.emit_toast(ToastKind::Info, note, cx);
            } else {
                this.offer_undo(repo, note, Undone::Lines(token), cx);
            }
        });
    }

    pub(super) fn discard_hunk(&mut self, line: usize, cx: &mut Context<Self>) {
        self.discard_patch(self.hunk_patch(line), "1 hunk".into(), cx);
    }

    pub(super) fn discard_selected(&mut self, cx: &mut Context<Self>) {
        let what = plural(self.selected.len(), "line", "lines");
        self.discard_patch(self.line_patch(), what, cx);
    }

    fn offer_undo(&mut self, repo: &str, text: String, what: Undone, cx: &mut Context<Self>) {
        self.undo = Some(Undo {
            repo: repo.to_string(),
            text,
            what,
        });
        let turn = self.undo_turn.next();
        let timer = cx.background_executor().timer(UNDO_FOR);
        cx.spawn(async move |this, cx| {
            timer.await;
            this.update(cx, |this, cx| {
                if this.undo_turn.is_current(turn) {
                    this.undo = None;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn undo_discard(&mut self, cx: &mut Context<Self>) {
        if self.acting {
            return;
        }
        let Some(undo) = self.undo.take() else {
            return;
        };
        self.undo_turn.next();
        let what = "Couldn't undo the discard".to_string();
        let work = move |backend: &dyn ChangesBackend, repo: &str| match undo.what {
            Undone::Lines(token) => backend.undo_selective_discard(repo, &token).map(|_| ()),
            Undone::Stash(oid) => {
                // It may have moved in the list since.
                let stashes = backend.stash_list(repo)?;
                let entry = stashes.entries.iter().find(|entry| entry.oid == oid);
                let entry = entry
                    .ok_or("The stash entry of this discard is no longer in the Stash list.")?;
                backend
                    .stash_action(repo, "pop", entry.index, &entry.oid)
                    .map(|_| ())
            }
        };
        self.act_in(undo.repo, what, work, cx, |_, _, (), _| ());
    }

    /// Asks before the unstaged changes of the file go, and says which.
    pub(super) fn discard_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((path, _)) = self.selected_file() else {
            return;
        };
        if self.acting || self.dialog.is_some() || self.staging_blocked().is_some() {
            return;
        }
        self.acting = true;
        let (backend, repo) = (self.backend.clone(), self.repo.clone());
        let asked = (repo.clone(), path.clone());
        let read =
            cx.background_spawn(
                async move { backend.preview_discard(&asked.0, false, Some(&asked.1)) },
            );
        cx.spawn_in(window, async move |this, cx| {
            let plan = read.await;
            this.update_in(cx, |this, window, cx| {
                this.acting = false;
                cx.notify();
                let plan = match plan {
                    Ok(plan) => plan,
                    Err(why) => {
                        let text = format!("Couldn't discard the changes: {why}");
                        return this.emit_toast(ToastKind::Error, text, cx);
                    }
                };
                if plan.files.is_empty() && plan.left.is_empty() {
                    let text = format!("Nothing to discard in {path}.");
                    return this.emit_toast(ToastKind::Info, text, cx);
                }
                if plan.files.is_empty() {
                    let question = unsaved_discard_question(&path, &plan.left);
                    return this.ask(question, window, cx, move |this, _, cx| {
                        let work = move |backend: &dyn ChangesBackend, repo: &str| {
                            backend.discard_changes(repo, &path).map(|_| ())
                        };
                        let what = "Couldn't discard the changes".to_string();
                        this.act_in(repo, what, work, cx, |_, _, (), _| ());
                    });
                }
                let question = discard_question(&plan);
                this.ask(question, window, cx, move |this, _, cx| {
                    let files: Vec<ShownFile> = plan
                        .files
                        .into_iter()
                        .map(|file| ShownFile {
                            path: file.path,
                            token: file.token,
                        })
                        .collect();
                    let work = move |backend: &dyn ChangesBackend, repo: &str| {
                        backend
                            .discard_changes_batch(repo, &files)
                            .map(|answer| answer.output)
                    };
                    let what = "Couldn't discard the changes".to_string();
                    this.act_in(repo, what, work, cx, |this, repo, done, cx| {
                        let note = discarded_note(&done);
                        match done.stash_oid.clone() {
                            Some(oid) => this.offer_undo(repo, note, Undone::Stash(oid), cx),
                            None => this.emit_toast(ToastKind::Info, note, cx),
                        }
                        this.warn(remaining_note(&done), cx);
                    });
                });
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn copy_patch(&mut self, cx: &mut Context<Self>) {
        let Some(doc) = self
            .document()
            .filter(|doc| !doc.text().is_empty())
            .cloned()
        else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(doc.text().to_string()));
        if let Some(why) = doc.cut() {
            let text = format!("Copied a partial patch — this diff {why}.");
            self.emit_toast(ToastKind::Warning, text, cx);
        }
        self.shows_copied = true;
        let turn = self.copied.next();
        let timer = cx.background_executor().timer(COPIED_FOR);
        cx.spawn(async move |this, cx| {
            timer.await;
            this.update(cx, |this, cx| {
                if this.copied.is_current(turn) {
                    this.shows_copied = false;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// The selected lines without their signs.
    pub(super) fn copy_lines(&mut self, cx: &mut Context<Self>) {
        let Some(doc) = self.document() else { return };
        let picked = if self.selected.is_empty() {
            self.cursor_line().into_iter().collect()
        } else {
            self.selected.clone()
        };
        if picked.is_empty() {
            return;
        }
        let text: Vec<&str> = picked
            .iter()
            .map(|line| super::reading::shown_text(doc, *line))
            .collect();
        let text = text.join("\n");
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        let note = format!("Copied {}", plural(picked.len(), "line", "lines"));
        self.emit_toast(ToastKind::Success, note, cx);
    }

    /// The file the keys act on: the only one, else the one in view.
    fn current_path(&self) -> Option<String> {
        let doc = self.document();
        let section = doc.and_then(|doc| doc.single().or(doc.section_at(self.current_line())));
        section
            .map(|section| section.path.clone())
            .filter(|path| !path.is_empty())
            .or(self.selection.path().map(str::to_string))
    }

    pub(super) fn open_in_editor(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.current_path() else {
            return;
        };
        let number = |line: usize| {
            let row = self.document()?.diff.lines.get(line)?;
            row.new_no.or(row.old_no)
        };
        let first = self.selected.first().and_then(|line| number(*line));
        let hunk = || {
            use crate::model::patch_builder::parse_hunk_header_numbers;
            let doc = self.document()?;
            let header = doc.diff.content(self.current_hunk()?);
            Some(u64::from(parse_hunk_header_numbers(header).new_start))
        };
        let line = first
            .or_else(hunk)
            .or_else(|| number(self.current_line()))
            .filter(|line| *line > 0);
        let (backend, repo) = (self.backend.clone(), self.repo.clone());
        let open = cx.background_spawn(async move { backend.open_in_editor(&repo, &path, line) });
        cx.spawn(async move |this, cx| {
            if let Err(why) = open.await {
                this.update(cx, |this, cx| {
                    let text = format!("Couldn't open the file in your editor: {why}");
                    this.emit_toast(ToastKind::Error, text, cx);
                })
                .ok();
            }
        })
        .detach();
    }

    /// The name a definition is looked up for: on a selected line, else that
    /// of the hunk.
    fn current_name(&self) -> Option<String> {
        let doc = self.document()?;
        let on_line = self.selected.first();
        on_line
            .and_then(|line| first_identifier(doc.diff.body(*line)))
            .map(str::to_string)
            .or_else(|| self.current_symbol().map(|(name, _)| name.clone()))
    }

    pub(super) fn go_to_definition(&mut self, name: String, cx: &mut Context<Self>) {
        let path = self.current_path().unwrap_or_default();
        let (backend, repo) = (self.backend.clone(), self.repo.clone());
        let read = cx.background_spawn(async move {
            let found = find_definition(&*backend, &repo, &name, &path);
            (repo, name, found)
        });
        cx.spawn(async move |this, cx| {
            let (repo, name, found) = read.await;
            this.update(cx, |this, cx| match found {
                Ok(Some((path, line))) => cx.emit(SurfaceEvent::Go(Destination::File {
                    repo: PathBuf::from(repo),
                    path,
                    line: Some(line),
                })),
                Ok(None) => {
                    let text = format!("No DevMap definition found for \"{name}\".");
                    this.emit_toast(ToastKind::Info, text, cx);
                }
                Err(why) => {
                    let text = format!("Couldn't look up \"{name}\": {why}");
                    this.emit_toast(ToastKind::Error, text, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn step_file(&mut self, by: isize, cx: &mut Context<Self>) {
        let (path, staged) = (self.selection.path(), self.selection.is_staged());
        if let Some(entry) = self.rail.step(path, staged, by).cloned() {
            self.open_entry(&entry, cx);
        }
    }

    fn step_to_unviewed(&mut self, forward: bool, cx: &mut Context<Self>) {
        let viewed = self.viewed_paths();
        let (path, staged) = (self.selection.path(), self.selection.is_staged());
        match step_unviewed(&self.rail, path, staged, &viewed, forward).cloned() {
            Some(entry) => self.open_entry(&entry, cx),
            None if self.rail.entries.is_empty() => {}
            None => {
                let text = "All files in this diff are marked viewed.";
                self.emit_toast(ToastKind::Info, text, cx);
            }
        }
    }

    pub(super) fn set_viewed(&mut self, path: String, on: bool, cx: &mut Context<Self>) {
        let scope = self.selection.viewed_scope(&self.repo);
        // Without blank changes the file reads as another one, so its id says
        // nothing about the whole change.
        let ids = self
            .document()
            .filter(|doc| !self.ignore_whitespace && !doc.is_partial())
            .map(|doc| doc.content_ids());
        let id = ids.and_then(|ids| ids.get(&path)).cloned();
        let saved = self
            .viewed
            .set(&scope, &path, on, id.as_deref().unwrap_or_default());
        self.warn(saved.err(), cx);
        self.lay_out_rail(cx);
    }

    fn stage_lines_or_hunk(&mut self, staged: bool, cx: &mut Context<Self>) {
        if self.selected_file().is_none_or(|(_, side)| side != staged) {
            return;
        }
        if !self.selected.is_empty() {
            self.stage_selected(cx);
        } else if let Some(hunk) = self.current_hunk() {
            self.stage_hunk(hunk, cx);
        }
    }

    fn stage_current_hunk(&mut self, staged: bool, cx: &mut Context<Self>) {
        let here = self.selected_file().is_some_and(|(_, side)| side == staged);
        if let Some(hunk) = self.current_hunk().filter(|_| here) {
            self.stage_hunk(hunk, cx);
        }
    }

    fn stage_whole(&mut self, staged: bool, cx: &mut Context<Self>) {
        let here = self.selected_file().is_some_and(|(_, side)| side == staged);
        if here && self.staging_blocked().is_none() {
            self.toggle_file_staged(cx);
        }
    }

    pub(super) fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shows_image() {
            if !self.is_text_svg() {
                return;
            }
            self.svg_as_code = true;
        }
        self.search.open = true;
        window.focus(&self.search.field.focus_handle(cx), cx);
        self.run_search(cx);
        cx.notify();
    }

    pub(super) fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.open = false;
        self.run_search(cx);
        window.focus(&self.rows_focus, cx);
        cx.notify();
    }

    /// The handlers of the keys bound in [`super::bind_keys`].
    pub(super) fn with_actions(
        &self,
        root: Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        use super::*;
        root.on_action(cx.listener(|this, _: &Find, window, cx| this.open_find(window, cx)))
            .on_action(cx.listener(|this, _: &FindNext, _, cx| this.step_match(1, cx)))
            .on_action(cx.listener(|this, _: &FindPrevious, _, cx| this.step_match(-1, cx)))
            .on_action(cx.listener(|this, _: &CloseFind, window, cx| this.close_find(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleHistory, window, cx| {
                this.toggle_tab(RailTab::History, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleTurns, window, cx| {
                this.toggle_tab(RailTab::Turns, window, cx);
            }))
            .on_action(
                cx.listener(|this, _: &NextChange, _, cx| this.step_change(Step::Forward, cx)),
            )
            .on_action(
                cx.listener(|this, _: &PreviousChange, _, cx| this.step_change(Step::Back, cx)),
            )
            .on_action(cx.listener(|this, _: &NextFile, _, cx| this.step_file(1, cx)))
            .on_action(cx.listener(|this, _: &PreviousFile, _, cx| this.step_file(-1, cx)))
            .on_action(cx.listener(|this, _: &NextUnviewed, _, cx| this.step_to_unviewed(true, cx)))
            .on_action(
                cx.listener(|this, _: &PreviousUnviewed, _, cx| this.step_to_unviewed(false, cx)),
            )
            .on_action(cx.listener(|this, _: &OpenInEditor, _, cx| this.open_in_editor(cx)))
            .on_action(
                cx.listener(|this, _: &StageLines, _, cx| this.stage_lines_or_hunk(false, cx)),
            )
            .on_action(
                cx.listener(|this, _: &UnstageLines, _, cx| this.stage_lines_or_hunk(true, cx)),
            )
            .on_action(cx.listener(|this, _: &StageFile, _, cx| this.stage_whole(false, cx)))
            .on_action(cx.listener(|this, _: &UnstageFile, _, cx| this.stage_whole(true, cx)))
            .on_action(cx.listener(|this, _: &StageHunk, _, cx| this.stage_current_hunk(false, cx)))
            .on_action(
                cx.listener(|this, _: &UnstageHunk, _, cx| this.stage_current_hunk(true, cx)),
            )
            .on_action(
                cx.listener(|this, _: &DiscardFile, window, cx| this.discard_file(window, cx)),
            )
            .on_action(cx.listener(|this, _: &GoToDefinition, _, cx| {
                if let Some(name) = this.current_name() {
                    this.go_to_definition(name, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &RowDown, _, cx| this.move_cursor(1, false, cx)))
            .on_action(cx.listener(|this, _: &RowUp, _, cx| this.move_cursor(-1, false, cx)))
            .on_action(cx.listener(|this, _: &ExtendDown, _, cx| this.move_cursor(1, true, cx)))
            .on_action(cx.listener(|this, _: &ExtendUp, _, cx| this.move_cursor(-1, true, cx)))
            .on_action(cx.listener(|this, _: &PageDown, _, cx| {
                this.move_cursor(this.page(), false, cx);
            }))
            .on_action(cx.listener(|this, _: &PageUp, _, cx| {
                this.move_cursor(-this.page(), false, cx);
            }))
            .on_action(
                cx.listener(|this, _: &FirstRow, _, cx| this.move_cursor(isize::MIN, false, cx)),
            )
            .on_action(
                cx.listener(|this, _: &LastRow, _, cx| this.move_cursor(isize::MAX, false, cx)),
            )
            .on_action(cx.listener(|this, _: &ToggleLine, _, cx| {
                if let Some(line) = this.cursor_line() {
                    this.toggle_line(line, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CommentOnLine, window, cx| {
                if !this.selected.is_empty() {
                    this.comment_on_selected(window, cx);
                } else if let Some(line) = this.cursor_line() {
                    this.comment_on(line, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CopyLines, _, cx| this.copy_lines(cx)))
            .on_action(cx.listener(|this, _: &NextMatch, _, cx| {
                if this.search.open {
                    this.step_match(1, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &PreviousMatch, _, cx| {
                if this.search.open {
                    this.step_match(-1, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Escape, window, cx| {
                if this.search.open {
                    this.close_find(window, cx);
                } else if this.selected.is_empty() {
                    cx.propagate();
                } else {
                    this.selected.clear();
                    cx.notify();
                }
            }))
    }

    /// The symbol of the hunk the keys act on, and who calls it.
    pub(super) fn current_symbol(&self) -> Option<&(String, Option<crate::reads::SymbolCounts>)> {
        let at = self.current_hunk()?;
        let section = self.document()?.single()?;
        let place = section.hunks.iter().position(|hunk| hunk.index == at)?;
        self.symbols.get(place).filter(|(name, _)| !name.is_empty())
    }

    /// A line of the file, in the words of a comment.
    pub(super) fn signed(&self, line: usize) -> String {
        let Some(doc) = self.document() else {
            return String::new();
        };
        let sign = match doc.diff.lines[line].kind {
            LineKind::Add => '+',
            LineKind::Del => '-',
            _ => ' ',
        };
        format!("{sign}{}", doc.diff.body(line))
    }
}
