// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The files of one root, and everything that changes them.
//!
//! The tree and the dashboard press the same buttons, so the questions asked
//! before a file goes, and the calls after the answer, are here once.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{App, AppContext, Context, Entity, EventEmitter, FocusHandle, Window};
use waylode_gpui_views::explorer::ExplorerBackend;
use waylode_gpui_views::kit::load::Turn;
use waylode_gpui_views::kit::{
    Dialog, DialogAnswer, DialogSpec, Load, Prefs, SurfaceEvent, ToastKind,
};

use super::{ask, ask_in};
use crate::backend::FilesBackend;
use crate::model::discard;
use crate::model::file_ops::{
    agent_references, child_path, describe_delete, describe_tray, line_count, new_path_problem,
    with_ancestors, TrayOutcome,
};
use crate::model::file_status::{has_unstaged_changes, is_untracked_code};
use crate::wire::{DiscardPlan, FileStatus, FileWriteError, ShownFile};

/// The folder a view works in, and its hosts.
#[derive(Clone)]
pub struct Host {
    pub root: PathBuf,
    /// It is a folder outside Git: no status, no history, no file operations.
    pub folder: bool,
    pub files: Arc<dyn FilesBackend>,
    pub explorer: Arc<dyn ExplorerBackend>,
    pub prefs: Arc<dyn Prefs>,
}

impl Host {
    pub fn new(
        root: PathBuf,
        folder: bool,
        files: Arc<dyn FilesBackend>,
        prefs: Arc<dyn Prefs>,
    ) -> Self {
        Self {
            explorer: files.explorer(&root, folder),
            root,
            folder,
            files,
            prefs,
        }
    }

    pub fn root_text(&self) -> String {
        self.root.to_string_lossy().into_owned()
    }

    pub fn full_path(&self, path: &str) -> PathBuf {
        self.root.join(path)
    }
}

/// What was listed, or why not.
#[derive(Clone, Debug, Default)]
pub struct Listing {
    pub files: Arc<Vec<String>>,
    /// The host stopped at its file or depth limit.
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ActionEvent {
    Surface(SurfaceEvent),
    Created(String),
    Moved {
        from: String,
        to: String,
    },
    Deleted(String),
    /// Files changed some other way: a discard, or its undo.
    Changed,
}

/// The question on screen.
enum Question {
    NewFile(String),
    NewFolder(String),
    Move(String),
    Delete(String),
    DiscardShown(DiscardPlan),
    DiscardUnsaved(String),
}

pub struct Actions {
    host: Host,
    pub listing: Load<Listing>,
    /// Empty and ready for a folder outside Git.
    pub statuses: Load<Rc<Vec<FileStatus>>>,
    turn: Turn,
    dialog: Option<(Entity<Dialog>, Question)>,
    /// What the dialog gave focus to: where the next try is typed.
    dialog_focus: Option<FocusHandle>,
    /// A change is running: another press does nothing.
    busy: bool,
    /// The last discard, as long as it can be taken back.
    undo: Option<(String, String)>,
}

impl EventEmitter<ActionEvent> for Actions {}

impl Actions {
    pub fn new(host: Host, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            host,
            listing: Load::Idle,
            statuses: Load::Idle,
            turn: Turn::default(),
            dialog: None,
            dialog_focus: None,
            busy: false,
            undo: None,
        };
        this.refresh(cx);
        this
    }

    pub fn host(&self) -> &Host {
        &self.host
    }

    pub fn dialog(&self) -> Option<Entity<Dialog>> {
        self.dialog.as_ref().map(|it| it.0.clone())
    }

    pub fn is_busy(&self) -> bool {
        self.busy
    }

    /// What can be taken back: its words.
    pub fn undo_note(&self) -> Option<&str> {
        self.undo.as_ref().map(|it| it.0.as_str())
    }

    pub fn status_of(&self, path: &str) -> Option<&FileStatus> {
        self.statuses.value()?.iter().find(|it| it.path == path)
    }

    pub fn status_map(&self) -> HashMap<String, FileStatus> {
        let all = self.statuses.value().into_iter().flat_map(|it| it.iter());
        all.map(|it| (it.path.clone(), it.clone())).collect()
    }

    fn say(&self, kind: ToastKind, text: impl Into<String>, cx: &mut Context<Self>) {
        cx.emit(ActionEvent::Surface(SurfaceEvent::toast(kind, text)));
    }

    fn fail(&self, what: &str, why: &str, cx: &mut Context<Self>) {
        let why = why.trim().trim_end_matches('.');
        self.say(ToastKind::Error, format!("{what}: {why}."), cx);
    }

    fn repository_changed(&self, cx: &mut Context<Self>) {
        let root = self.host.root.clone();
        cx.emit(ActionEvent::Surface(SurfaceEvent::RepositoryChanged(root)));
    }

    /// Reads the files and their status again. What is shown stays until then.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let turn = self.turn.next();
        self.listing.start();
        self.statuses.start();
        let host = self.host.clone();
        ask(
            cx,
            move || {
                let root = host.root_text();
                if host.folder {
                    let listing = host.files.list_folder_files(&root).map(|it| Listing {
                        files: Arc::new(it.files),
                        truncated: it.truncated,
                    });
                    return (listing, Ok(Vec::new()));
                }
                let listing = host.files.list_repo_files(&root).map(|files| Listing {
                    files: Arc::new(files),
                    truncated: false,
                });
                (listing, host.files.status(&root))
            },
            move |this, (listing, statuses), cx| {
                if this.turn.is_current(turn) {
                    this.listing.finish(listing);
                    this.statuses.finish(statuses.map(Rc::new));
                    cx.notify();
                }
            },
        );
        cx.notify();
    }

    fn listed(&self) -> Arc<Vec<String>> {
        let listing = self.listing.value();
        listing.map(|it| it.files.clone()).unwrap_or_default()
    }

    fn open_dialog(
        &mut self,
        spec: DialogSpec,
        question: Question,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy || self.dialog.is_some() {
            return;
        }
        let dialog = cx.new(|cx| Dialog::open(spec, window, cx));
        self.dialog_focus = window.focused(cx);
        cx.subscribe_in(&dialog, window, |this, _, answer, window, cx| {
            this.answered(answer.clone(), window, cx);
        })
        .detach();
        self.dialog = Some((dialog, question));
        cx.notify();
    }

    fn answered(&mut self, answer: DialogAnswer, window: &mut Window, cx: &mut Context<Self>) {
        let Some((dialog, question)) = self.dialog.take() else {
            return;
        };
        cx.notify();
        let DialogAnswer::Confirmed(text) = answer else {
            return;
        };
        let text = text.unwrap_or_default().trim().to_string();
        match question {
            Question::NewFile(folder) | Question::NewFolder(folder) if text.is_empty() => {
                let _ = folder;
            }
            Question::NewFile(folder) => {
                let path = child_path(&folder, &text);
                let question = Question::NewFile(folder);
                self.create(path.clone(), Some(path), (dialog, question), window, cx);
            }
            // Git keeps no empty folder, so the folder gets a file.
            Question::NewFolder(folder) => {
                let path = format!("{}/.gitkeep", child_path(&folder, &text));
                self.create(
                    path,
                    None,
                    (dialog, Question::NewFolder(folder)),
                    window,
                    cx,
                );
            }
            Question::Move(path) => {
                let to = text.trim_end_matches('/').to_string();
                if !to.is_empty() && to != path {
                    self.move_path(path, to, cx);
                }
            }
            Question::Delete(path) => self.delete(path, cx),
            Question::DiscardShown(plan) => self.discard_shown(plan, cx),
            Question::DiscardUnsaved(path) => self.discard_unsaved(path, cx),
        }
    }

    // New files and folders

    pub fn new_file(&mut self, folder: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.ask_new(folder, false, window, cx);
    }

    pub fn new_folder(&mut self, folder: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.ask_new(folder, true, window, cx);
    }

    fn ask_new(&mut self, folder: &str, is_dir: bool, window: &mut Window, cx: &mut Context<Self>) {
        let what = if is_dir { "folder" } else { "file" };
        let place = if folder.is_empty() {
            "repository root".to_string()
        } else {
            format!("{folder}/")
        };
        let existing = with_ancestors(&self.listed());
        let parent = folder.to_string();
        let confirm = if is_dir { "Create folder" } else { "Create" };
        let spec = DialogSpec::text(format!("New {what}"), "Name", "", confirm)
            .message(format!("Create {what} in {place}"))
            .validate(move |name| new_path_problem(name, &parent, &existing));
        let question = if is_dir {
            Question::NewFolder(folder.into())
        } else {
            Question::NewFile(folder.into())
        };
        self.open_dialog(spec, question, window, cx);
    }

    /// `opens` is the file to show afterwards. A name that is taken puts the
    /// question back with the reason.
    fn create(
        &mut self,
        path: String,
        opens: Option<String>,
        asked: (Entity<Dialog>, Question),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.busy = true;
        self.dialog = Some(asked);
        let host = self.host.clone();
        ask_in(
            window,
            cx,
            move || host.files.create_file(&host.root_text(), &path),
            move |this, answer, window, cx| {
                this.busy = false;
                match answer {
                    Ok(done) => {
                        this.dialog = None;
                        this.note_unchecked(done.checked, cx);
                        this.refresh(cx);
                        this.repository_changed(cx);
                        if let Some(path) = opens {
                            cx.emit(ActionEvent::Created(path));
                        }
                    }
                    Err(FileWriteError::AlreadyExists { message, .. }) => {
                        if let Some((dialog, _)) = &this.dialog {
                            if let Some(focus) = &this.dialog_focus {
                                window.focus(focus, cx);
                            }
                            dialog.update(cx, |dialog, cx| dialog.refuse(message, cx));
                        }
                    }
                    Err(error) => {
                        this.dialog = None;
                        this.fail("Couldn't create the file", error.message(), cx);
                    }
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    /// An action that ran with no gate to ask must not look approved.
    fn note_unchecked(&self, checked: bool, cx: &mut Context<Self>) {
        if !checked {
            let text = "This ran without a policy check: no gate was available.";
            self.say(ToastKind::Warning, text, cx);
        }
    }

    // Move and delete

    pub fn ask_move(
        &mut self,
        path: &str,
        is_dir: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let what = if is_dir { "folder" } else { "file" };
        let title = format!("Rename or move {what}");
        let spec = DialogSpec::text(title, "New path", path, "Move")
            .message(format!("New repository-relative path for {path}"));
        let path = path.to_string();
        self.open_dialog(spec, Question::Move(path), window, cx);
    }

    /// Runs one change, then reads the files again.
    fn change<T: Send + 'static>(
        &mut self,
        cx: &mut Context<Self>,
        work: impl FnOnce(&Host, &str) -> T + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        if self.busy {
            return;
        }
        self.busy = true;
        let host = self.host.clone();
        ask(
            cx,
            move || work(&host, &host.root_text()),
            move |this, answer, cx| {
                this.busy = false;
                done(this, answer, cx);
                this.refresh(cx);
            },
        );
        cx.notify();
    }

    fn move_path(&mut self, from: String, to: String, cx: &mut Context<Self>) {
        let (source, target) = (from.clone(), to.clone());
        self.change(
            cx,
            move |host, root| host.files.move_path(root, &source, &target),
            move |this, answer, cx| match answer {
                Ok(done) => {
                    this.note_unchecked(done.checked, cx);
                    this.repository_changed(cx);
                    cx.emit(ActionEvent::Moved { from, to });
                }
                Err(why) => this.fail("Couldn't move it", &why, cx),
            },
        );
    }

    pub fn ask_delete(
        &mut self,
        path: &str,
        is_dir: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Git cannot bring an untracked file back, so which files those are
        // must be known before anyone is asked.
        let statuses = match &self.statuses {
            Load::Ready(statuses) => statuses.clone(),
            _ => {
                let why = "Its status could not be read, so nothing was deleted.";
                self.fail("Couldn't delete it", why, cx);
                return;
            }
        };
        let untracked: HashSet<String> = statuses
            .iter()
            .filter(|it| is_untracked_code(&it.status_code))
            .map(|it| it.path.clone())
            .collect();
        let message = describe_delete(path, is_dir, &self.listed(), &untracked);
        let title = if is_dir {
            "Delete folder"
        } else {
            "Delete file"
        };
        let spec = DialogSpec::confirm(title, message, "Delete").destructive();
        self.open_dialog(spec, Question::Delete(path.into()), window, cx);
    }

    fn delete(&mut self, path: String, cx: &mut Context<Self>) {
        let target = path.clone();
        self.change(
            cx,
            move |host, root| host.files.delete_path(root, &target),
            move |this, answer, cx| match answer {
                Ok(done) => {
                    this.note_unchecked(done.checked, cx);
                    this.repository_changed(cx);
                    if done.output.left_behind {
                        let text = format!(
                            "{path} still holds ignored files, which Waylode does not delete."
                        );
                        this.say(ToastKind::Warning, text, cx);
                    }
                    cx.emit(ActionEvent::Deleted(path));
                }
                Err(why) => this.fail("Couldn't delete it", &why, cx),
            },
        );
    }

    // Index

    /// Stages or unstages these files, or all that have something to.
    pub fn change_index(&mut self, stage: bool, only: Option<Vec<String>>, cx: &mut Context<Self>) {
        let Some(statuses) = self.statuses.value() else {
            return;
        };
        let wanted = |it: &&FileStatus| {
            let has_some = if stage {
                has_unstaged_changes(it)
            } else {
                it.is_staged
            };
            has_some && only.as_ref().is_none_or(|only| only.contains(&it.path))
        };
        let files: Vec<&FileStatus> = statuses.iter().filter(wanted).collect();
        if files.is_empty() {
            return;
        }
        // Staging a conflicted file says it is resolved, so it is done for one
        // file by name and never by the way.
        if stage && only.is_none() && files.iter().any(|it| it.is_conflicted) {
            let why =
                "Resolve conflicts before staging all files. Stage each resolved file explicitly.";
            self.say(ToastKind::Error, why, cx);
            return;
        }
        let mut paths: Vec<String> = Vec::new();
        for it in files {
            // Unstaging only the new name of a rename leaves the old one deleted.
            let renamed = !stage && it.status_code.starts_with('R');
            paths.extend(it.old_path.clone().filter(|_| renamed));
            paths.push(it.path.clone());
        }
        let verb = if stage { "stage" } else { "unstage" };
        self.change(
            cx,
            move |host, root| host.files.change_index(root, &paths, stage),
            move |this, answer, cx| match answer {
                Ok(done) => {
                    this.note_unchecked(done.checked, cx);
                    this.repository_changed(cx);
                }
                Err(why) => this.fail(&format!("Couldn't {verb} the changes"), &why, cx),
            },
        );
    }

    // Discard

    /// Asks what a discard would take, names it, and waits for the answer.
    pub fn ask_discard(
        &mut self,
        new_only: bool,
        path: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        self.busy = true;
        let (host, of) = (self.host.clone(), path.clone());
        ask_in(
            window,
            cx,
            move || {
                let root = host.root_text();
                host.files.preview_discard(&root, new_only, of.as_deref())
            },
            move |this, plan, window, cx| {
                this.busy = false;
                cx.notify();
                let plan = match plan {
                    Ok(plan) => plan,
                    Err(why) => return this.fail("Couldn't discard the changes", &why, cx),
                };
                let (words, question) = match &path {
                    Some(path) if plan.files.is_empty() && !plan.left.is_empty() => (
                        discard::confirm_unsaved(path, &plan.left),
                        Question::DiscardUnsaved(path.clone()),
                    ),
                    _ if plan.files.is_empty() => {
                        let text = discard::nothing(&plan.left, path.as_deref());
                        return this.say(ToastKind::Info, text, cx);
                    }
                    _ => (discard::confirm(&plan), Question::DiscardShown(plan)),
                };
                let spec = DialogSpec::confirm(words.title, words.message, words.confirm);
                this.open_dialog(spec.destructive(), question, window, cx);
            },
        );
        cx.notify();
    }

    fn discard_shown(&mut self, plan: DiscardPlan, cx: &mut Context<Self>) {
        let files: Vec<ShownFile> = plan
            .files
            .into_iter()
            .map(|it| ShownFile {
                path: it.path,
                token: it.token,
            })
            .collect();
        self.change(
            cx,
            move |host, root| host.files.discard_shown(root, &files),
            |this, answer, cx| match answer {
                Ok(done) => {
                    this.note_unchecked(done.checked, cx);
                    let done = done.output;
                    let text = discard::done(&done);
                    match &done.stash_oid {
                        Some(oid) => this.undo = Some((text, oid.clone())),
                        None => this.say(ToastKind::Success, text, cx),
                    }
                    if let Some(note) = discard::remaining_note(&done) {
                        this.say(ToastKind::Warning, note, cx);
                    }
                    this.repository_changed(cx);
                    cx.emit(ActionEvent::Changed);
                }
                Err(why) => this.fail("Couldn't discard the changes", &why, cx),
            },
        );
    }

    fn discard_unsaved(&mut self, path: String, cx: &mut Context<Self>) {
        self.change(
            cx,
            move |host, root| host.files.discard_changes(root, &path),
            |this, answer, cx| match answer {
                Ok(done) => {
                    this.note_unchecked(done.checked, cx);
                    this.repository_changed(cx);
                    cx.emit(ActionEvent::Changed);
                }
                Err(why) => this.fail("Couldn't discard the changes", &why, cx),
            },
        );
    }

    /// Pops the stash entry the last discard made, wherever it stands now.
    pub fn undo_discard(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some((_, oid)) = self.undo.take() else {
            return;
        };
        self.change(
            cx,
            move |host, root| {
                let entries = host.files.stashes(root)?;
                let entry = entries
                    .iter()
                    .find(|it| it.oid == oid)
                    .ok_or("The stash entry of this discard is no longer in the Stash list.")?;
                host.files.pop_stash(root, entry)
            },
            |this, answer: Result<(), String>, cx| match answer {
                Ok(()) => {
                    this.repository_changed(cx);
                    cx.emit(ActionEvent::Changed);
                }
                Err(why) => this.fail("Couldn't undo the discard", &why, cx),
            },
        );
    }

    pub fn dismiss_undo(&mut self, cx: &mut Context<Self>) {
        self.undo = None;
        cx.notify();
    }

    // Elsewhere

    /// Opens a file outside the app; when no app takes it, shows where it is.
    pub fn open_outside(&mut self, path: String, in_editor: bool, cx: &mut Context<Self>) {
        let host = self.host.clone();
        let shown = host.full_path(&path);
        ask(
            cx,
            move || {
                let root = host.root_text();
                if in_editor {
                    host.files.open_in_editor(&root, &path, None)
                } else {
                    host.files.open_in_default_app(&root, &path)
                }
            },
            move |this, answer, cx| match answer {
                Ok(()) => {}
                Err(why) if in_editor => this.fail("Couldn't open the editor", &why, cx),
                Err(_) => cx.emit(ActionEvent::Surface(SurfaceEvent::Reveal(shown))),
            },
        );
    }

    /// Writes references to these rows into an agent's prompt.
    pub fn send_to_agent(
        &mut self,
        agent: String,
        rows: Vec<(String, bool)>,
        cx: &mut Context<Self>,
    ) {
        let text = agent_references(rows.iter().map(|(path, is_dir)| (path.as_str(), *is_dir)));
        self.send_text(agent, text, cx);
    }

    pub fn send_text(&mut self, agent: String, text: String, cx: &mut Context<Self>) {
        if text.is_empty() {
            return;
        }
        let host = self.host.clone();
        ask(
            cx,
            move || host.explorer.send_to_agent(&agent, &text),
            |this, answer, cx| match answer {
                Ok(text) => this.say(ToastKind::Success, text, cx),
                Err(why) => this.fail("Couldn't send it to the agent", &why, cx),
            },
        );
    }

    pub fn add_to_tray(&mut self, paths: Vec<String>, cx: &mut Context<Self>) {
        let host = self.host.clone();
        ask(
            cx,
            move || {
                let root = host.root_text();
                let mut out = TrayOutcome::default();
                for path in paths {
                    let added = host
                        .files
                        .file_blob(&root, host.folder, &path)
                        .and_then(|blob| blob.text.ok_or_else(|| "it is not text".to_string()))
                        .and_then(|text| match line_count(&text) {
                            0 => Err("the file is empty".to_string()),
                            lines => host.files.add_to_tray(&root, &path, 1, lines),
                        });
                    match added {
                        Ok(true) => out.added += 1,
                        Ok(false) => out.already += 1,
                        Err(why) => out.refused.push(format!("{path}: {why}")),
                    }
                }
                out
            },
            |this, out, cx| {
                let kind = if out.refused.is_empty() {
                    ToastKind::Success
                } else {
                    ToastKind::Warning
                };
                this.say(kind, describe_tray(&out), cx);
            },
        );
    }

    /// Changed files and how many could be discarded, for the buttons.
    pub fn counts(&self, _: &App) -> (usize, usize) {
        let all = self.statuses.value().map_or(&[][..], |it| it.as_slice());
        let discardable = all.iter().filter(|it| has_unstaged_changes(it)).count();
        let untracked = all.iter().filter(|it| is_untracked_code(&it.status_code));
        (discardable, untracked.count())
    }
}
