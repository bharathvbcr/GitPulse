// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The conflicts of the working tree, ported from `ConflictEditor.svelte`.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    div, prelude::*, px, uniform_list, AnyElement, App, Context, Entity, EventEmitter, FocusHandle,
    Focusable, FontWeight, Role, Subscription, Task, Window,
};
use waylode_gpui_views::kit::drag::keep_focus;
use waylode_gpui_views::kit::format::grouped;
use waylode_gpui_views::kit::load::Turn;
use waylode_gpui_views::kit::theme::{TEXT_META, TEXT_MICRO};
use waylode_gpui_views::kit::widgets::{
    button, caption, card, checkbox, chip, code, disclosure, empty, failure, heading, list_row,
    loading, notice, row_id, segment, segments, surface, tip, toggle_chip, toolbar, Tone,
};
use waylode_gpui_views::kit::{
    DialogSpec, Load, MenuEntry, SurfaceEvent, TextField, Theme, ToastKind,
};

use super::blocks::*;
use super::drafts::{Draft, Recovered, Saved, State, Summary, Whole, MAX_CUSTOM};
use super::model::{
    apply_request, next_conflict, same_source, summarize_auto, tier_label, unresolved, Choice,
};
use super::proposal_view::ProposalView;
use crate::backend::Host;
use crate::operation::model::is_rebase;
use crate::operation::{OperationBanner, OperationState};
use crate::text::{base_name, clause, count, head, with_unseen_shown};
use crate::ui::{button_if, confirm, copy, open_menu, policy_note, run, Asking, Asks, Page};
use crate::wire::*;

const MAX_SIDE: u64 = 16 * 1024 * 1024;
/// From this width on the result stands beside the conflicts.
const WIDE: f32 = 1350.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Files,
    Proposals,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Doing {
    Saving,
    /// Many files at once, or what is settled by rule.
    Bulk(&'static str),
}

enum Block {
    Notice(&'static str, String, Tone),
    Recovery,
    Operation,
    OneAuto,
    AllAuto,
    AutoFile(usize),
    Whole,
    Waiting,
    Failed(String),
    Segment(usize),
    Result,
    Done,
    Staged,
}

struct Review {
    path: String,
    diff: Load<(Arc<Source>, DiffPayload)>,
}

#[derive(Clone)]
enum All {
    File,
    Files,
    Choose(Choice, bool),
}

pub struct ConflictsView {
    host: Host,
    focus: FocusHandle,
    asking: Asking,
    page: Page,
    blocks: Vec<Block>,
    tab: Tab,
    proposals: Entity<ProposalView>,
    banner: Entity<OperationBanner>,
    status: Load<Vec<FileStatus>>,
    status_turn: Turn,
    selected: Option<String>,
    file_turn: Turn,
    is_reading: bool,
    load_error: Option<String>,
    draft: Option<Draft>,
    edit: Blocks,
    doing: Option<Doing>,
    /// What went wrong, each replaced by the next of its kind.
    save_error: Option<String>,
    bulk_error: Option<String>,
    tool_error: Option<String>,
    auto_error: Option<String>,
    source_note: Option<String>,
    bulk_note: Option<String>,
    tool_note: Option<String>,
    one_auto: Option<(AutoResolveFilePreview, Option<Arc<Source>>)>,
    all_auto: Option<AutoResolveAllOutcome>,
    tool: MergetoolConfig,
    is_launching: bool,
    filter: Entity<TextField>,
    picked: BTreeSet<String>,
    whole_open: Option<bool>,
    whole_source: Option<(Whole, Arc<Source>)>,
    recovery_open: bool,
    recovery: Option<(String, usize)>,
    recovery_source: Option<(Recovered, Arc<Source>)>,
    review: Option<Review>,
    review_turn: Turn,
    flush: Option<Task<()>>,
    _listen: [Subscription; 5],
}

impl EventEmitter<SurfaceEvent> for ConflictsView {}

impl Focusable for ConflictsView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Asks for ConflictsView {
    fn asking(&mut self) -> &mut Asking {
        &mut self.asking
    }
}

impl Edits for ConflictsView {
    fn blocks(&mut self) -> &mut Blocks {
        &mut self.edit
    }

    fn host(&self) -> &Host {
        &self.host
    }

    fn locked(&self) -> Option<&'static str> {
        self.busy()
    }

    fn choose(&mut self, at: usize, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        self.change(None, window, cx, |state| {
            if let Choice::Custom(text) = &choice {
                state.custom.insert(at, text.clone());
            }
            state.choices[at] = choice;
            state.whole = None;
        });
    }

    fn write(&mut self, at: usize, text: String, window: &mut Window, cx: &mut Context<Self>) {
        if text.len() > MAX_CUSTOM {
            self.save_error = Some(
                "A custom block is limited to 1 MiB. Copy larger edits to an external editor."
                    .into(),
            );
            return cx.notify();
        }
        self.change(Some(&format!("custom:{at}")), window, cx, |state| {
            state.custom.insert(at, text.clone());
            state.choices[at] = Choice::Custom(text);
            state.whole = None;
        });
    }

    fn resolve_all(
        &mut self,
        choice: Choice,
        replace: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.change(None, window, cx, |state| {
            super::model::resolve_all(&mut state.choices, &choice, replace);
            state.whole = None;
        });
    }

    fn reveal(&mut self, segment: usize, _: &mut Context<Self>) {
        let at = self
            .blocks
            .iter()
            .position(|b| matches!(b, Block::Segment(s) if *s == segment));
        if let Some(at) = at {
            self.page.show(at);
        }
    }
}

impl ConflictsView {
    pub fn new(host: Host, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let proposals = cx.new(|cx| ProposalView::new(host.clone(), window, cx));
        let banner = cx.new(|_| OperationBanner::new(host.clone()));
        let filter = cx.new(|cx| {
            TextField::new("conflict-filter", "Filter conflicted files", cx)
                .placeholder("Filter files\u{2026}")
        });
        let listen = [
            cx.subscribe_in(
                &proposals,
                window,
                |view, _, event: &SurfaceEvent, window, cx| {
                    if matches!(event, SurfaceEvent::RepositoryChanged(_)) {
                        view.reload(window, cx);
                    }
                    cx.emit(event.clone());
                },
            ),
            cx.subscribe_in(
                &banner,
                window,
                |view, _, event: &SurfaceEvent, window, cx| {
                    if matches!(event, SurfaceEvent::RepositoryChanged(_)) {
                        view.reload(window, cx);
                    }
                    cx.emit(event.clone());
                },
            ),
            cx.subscribe(&filter, |_, _, _, cx| cx.notify()),
            cx.on_release(|view, cx| {
                let drafts = view.host.drafts.clone();
                cx.background_spawn(async move { drafts.flush() }).detach();
            }),
            cx.on_app_quit(|view, cx| {
                let drafts = view.host.drafts.clone();
                cx.background_spawn(async move { drafts.flush() })
            }),
        ];
        let tab = if host.drafts.kept_proposal(&host.repo).is_some() {
            Tab::Proposals
        } else {
            Tab::Files
        };
        keep_focus(window, cx);
        let mut view = Self {
            host,
            focus: cx.focus_handle(),
            asking: Asking::default(),
            page: Page::default(),
            blocks: Vec::new(),
            tab,
            proposals,
            banner,
            status: Load::Idle,
            status_turn: Turn::default(),
            selected: None,
            file_turn: Turn::default(),
            is_reading: false,
            load_error: None,
            draft: None,
            edit: Blocks::default(),
            doing: None,
            save_error: None,
            bulk_error: None,
            tool_error: None,
            auto_error: None,
            source_note: None,
            bulk_note: None,
            tool_note: None,
            one_auto: None,
            all_auto: None,
            tool: MergetoolConfig::default(),
            is_launching: false,
            filter,
            picked: BTreeSet::new(),
            whole_open: None,
            whole_source: None,
            recovery_open: false,
            recovery: None,
            recovery_source: None,
            review: None,
            review_turn: Turn::default(),
            flush: None,
            _listen: listen,
        };
        let repo = view.host.repo.clone();
        run(
            &view.host.backend.clone(),
            window,
            cx,
            move |backend| backend.mergetool_config(&repo),
            // Without an answer the button still works and says what Git said.
            |view, tool, _, _| view.tool = tool.unwrap_or_default(),
        );
        view.reload(window, cx);
        view
    }

    /// Opens a proposal by its ref, for instance from a worktree's row.
    pub fn open_proposal(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.tab = Tab::Proposals;
        self.proposals
            .update(cx, |view, cx| view.open(name, window, cx));
        cx.notify();
    }

    pub fn select(&mut self, file: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy().is_none() && self.selected.as_deref() != Some(file) {
            self.selected = Some(file.into());
            self.read_file(window, cx);
        }
    }

    /// Reads which files are in conflict, and the open one again: its bytes can
    /// change while its status stays.
    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let turn = self.status_turn.next();
        self.status.start();
        let repo = self.host.repo.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| {
                (
                    backend.status(&repo),
                    OperationState::read(backend.repo_operation(&repo)),
                )
            },
            move |view, (status, operation), window, cx| {
                if !view.status_turn.is_current(turn) {
                    return;
                }
                view.banner
                    .update(cx, |banner, cx| banner.set_state(operation, cx));
                view.status.finish(status);
                if view.status.error().is_some() {
                    return;
                }
                view.review = None;
                let files: BTreeSet<_> = view.conflicted().map(|file| file.path.clone()).collect();
                view.picked.retain(|path| files.contains(path));
                if view
                    .selected
                    .as_ref()
                    .is_some_and(|file| files.contains(file))
                {
                    return view.probe(window, cx);
                }
                let first = view.conflicted().next().map(|file| file.path.clone());
                view.selected = first;
                view.read_file(window, cx);
            },
        );
        cx.notify();
    }

    fn conflicted(&self) -> impl Iterator<Item = &FileStatus> {
        self.status
            .value()
            .into_iter()
            .flatten()
            .filter(|file| file.is_conflicted)
    }

    fn visible(&self, cx: &App) -> Vec<String> {
        let wanted = self.filter.read(cx).text().to_lowercase();
        let files = self.conflicted().map(|file| &file.path);
        files
            .filter(|path| path.to_lowercase().contains(&wanted))
            .cloned()
            .collect()
    }

    fn busy(&self) -> Option<&'static str> {
        match self.doing? {
            Doing::Saving => Some("A file is being saved."),
            Doing::Bulk(what) => Some(what),
        }
    }

    fn read_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let turn = self.file_turn.next();
        self.draft = None;
        self.edit.show(None);
        self.load_error = None;
        self.save_error = None;
        self.source_note = None;
        self.whole_open = None;
        self.whole_source = None;
        self.is_reading = self.selected.is_some();
        self.page.to_top();
        let Some(file) = self.selected.clone() else {
            return cx.notify();
        };
        let (repo, drafts) = (self.host.repo.clone(), self.host.drafts.clone());
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| {
                drafts.while_saving(|| ());
                backend.conflict_snapshot(&repo, &file)
            },
            move |view, snapshot, window, cx| {
                if view.file_turn.is_current(turn) {
                    view.is_reading = false;
                    let shown = snapshot.and_then(|snapshot| view.accept(snapshot, window, cx));
                    view.load_error = shown.err();
                }
            },
        );
        cx.notify();
    }

    /// Looks whether the source is still the one on screen. When it is, nothing
    /// that somebody types or reads moves.
    fn probe(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(file), false) = (self.selected.clone(), self.is_reading) else {
            return;
        };
        if self.draft.is_none() {
            return self.read_file(window, cx);
        }
        let turn = self.file_turn.next();
        let repo = self.host.repo.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| backend.conflict_snapshot(&repo, &file),
            move |view, snapshot, window, cx| {
                if !view.file_turn.is_current(turn) || view.doing.is_some() {
                    return;
                }
                let current = view.draft.as_ref().map(Draft::revision);
                let shown = match snapshot {
                    Ok(snapshot) if Some(snapshot.revision.as_str()) == current => return,
                    Ok(snapshot) => view.accept(snapshot, window, cx),
                    Err(error) => Err(error),
                };
                if let Err(error) = shown {
                    let why = clause(&error);
                    view.source_note = Some(format!("Couldn't refresh the source. {why}. Your draft is retained; refresh before saving."));
                }
            },
        );
    }

    fn accept(
        &mut self,
        snapshot: ConflictSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let draft = self.host.drafts.show(&self.host.repo, snapshot)?;
        if !draft.recovery.is_empty() {
            self.source_note = Some("This file changed on disk or belongs to a new operation. Previous drafts are retained in Draft recovery below.".into());
        }
        self.edit.show(draft.snapshot.document.clone());
        self.take(draft, cx);
        let open = next_conflict(&self.edit.choices(), None, true, true);
        self.edit.active = open.or(self.edit.active);
        self.preview(false, window, cx);
        Ok(())
    }

    fn take(&mut self, draft: Draft, cx: &mut Context<Self>) {
        self.edit.set(&draft.state.choices, &draft.state.custom, cx);
        self.draft = Some(draft);
        self.keep(cx);
    }

    /// Stores the drafts shortly after the last edit.
    fn keep(&mut self, cx: &mut Context<Self>) {
        let drafts = self.host.drafts.clone();
        self.flush = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(200))
                .await;
            cx.background_spawn(async move { drafts.flush() }).await;
            // The warning about the storage may have changed.
            let _ = this.update(cx, |_, cx| cx.notify());
        }));
    }

    fn preview(&mut self, typing: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.edit.document().is_some() {
            read_preview(self, typing, window, cx);
        }
    }

    fn change(
        &mut self,
        group: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut State),
    ) {
        let Some(draft) = self.draft.as_ref().filter(|_| self.doing.is_none()) else {
            return;
        };
        let (repo, file) = (&self.host.repo, &draft.snapshot.file_path);
        let mut state = State::clone(&draft.state);
        change(&mut state);
        match self.host.drafts.edit(repo, file, state, group) {
            Ok(draft) => self.take(draft, cx),
            Err(error) => {
                self.save_error = Some(error);
                if let Some(draft) = self.host.drafts.get(repo, file) {
                    self.take(draft, cx);
                }
            }
        }
        self.preview(group.is_some(), window, cx);
        cx.notify();
    }

    fn choose_whole(&mut self, whole: Whole, window: &mut Window, cx: &mut Context<Self>) {
        self.change(None, window, cx, |state| {
            state.whole = (state.whole != Some(whole)).then_some(whole);
        });
    }

    fn travel(&mut self, again: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.draft.as_ref().filter(|_| self.doing.is_none()) else {
            return;
        };
        let (drafts, repo, file) = (
            &self.host.drafts,
            &self.host.repo,
            &draft.snapshot.file_path,
        );
        let next = if again {
            drafts.redo(repo, file)
        } else {
            drafts.undo(repo, file)
        };
        if let Some(next) = next {
            self.take(next, cx);
            self.preview(false, window, cx);
        }
    }

    fn whole(&self) -> Option<Whole> {
        self.draft.as_ref()?.state.whole
    }

    fn is_pending(&self) -> bool {
        self.draft
            .as_ref()
            .is_some_and(|draft| draft.pending.is_some())
    }

    fn diagnostics(&self) -> &[String] {
        self.edit
            .document()
            .map_or(&[], |document| &document.diagnostics)
    }

    fn has_unresolved(&self) -> bool {
        let choices = self.edit.choices();
        self.whole().is_none()
            && !self.is_pending()
            && (choices.is_empty() || unresolved(&choices) > 0 || !self.diagnostics().is_empty())
    }

    /// Why the file cannot be saved, or nothing when it can.
    fn unsaveable(&self) -> Option<&'static str> {
        if let Some(why) = self.busy() {
            return Some(why);
        }
        if self.is_reading || self.draft.is_none() {
            return Some("The file is not loaded.");
        }
        if self.has_unresolved() {
            return Some("Resolve every block in this file before saving.");
        }
        let ready = matches!(self.edit.preview, Load::Ready(_));
        let needs_preview = self.whole().is_none() && !self.is_pending();
        (needs_preview && !ready).then_some("The preview of this result is not ready.")
    }

    fn said(policy: &PolicyVerdict, cx: &mut Context<Self>) {
        if let Some(note) = policy_note(policy) {
            cx.emit(SurfaceEvent::toast(ToastKind::Warning, note));
        }
    }

    fn changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(SurfaceEvent::RepositoryChanged(PathBuf::from(
            &self.host.repo,
        )));
        self.reload(window, cx);
    }

    fn start(&mut self, doing: Doing, cx: &mut Context<Self>) {
        self.doing = Some(doing);
        self.banner.update(cx, |banner, cx| banner.hold(true, cx));
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.doing = None;
        self.banner.update(cx, |banner, cx| banner.hold(false, cx));
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.draft.clone().filter(|_| self.unsaveable().is_none()) else {
            return;
        };
        let choice = match draft.state.whole {
            _ if draft.pending.is_some() => ConflictFileChoice::StageOnly,
            Some(whole) => whole.choice(),
            None => ConflictFileChoice::Chunks(draft.state.choices.clone()),
        };
        let request = ConflictSaveRequest {
            file_path: draft.snapshot.file_path.clone(),
            revision: draft.revision().into(),
            choice,
        };
        let saved = Saved {
            repo: self.host.repo.clone(),
            file: request.file_path.clone(),
            revision: request.revision.clone(),
            state: draft.state.clone(),
        };
        let drafts = self.host.drafts.clone();
        self.save_error = None;
        self.start(Doing::Saving, cx);
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| {
                // The drafts follow the file here, not in the view: it can be
                // gone by the time Git is done.
                let done = drafts.while_saving(|| {
                    let mut done = backend.save_conflict(&saved.repo, &request)?;
                    let outcome = &mut done.output;
                    if outcome.staged {
                        drafts.complete(&saved);
                    } else if let Some(snapshot) = outcome.snapshot.take() {
                        if let Err(error) = drafts.pending(&saved, snapshot) {
                            outcome.message += &format!(" Couldn't update the draft recovery. {}. Refresh and inspect the saved file before another action.", clause(&error));
                        }
                    }
                    Ok::<_, String>(done)
                });
                drafts.flush();
                (saved.file, done)
            },
            |view, (file, done), window, cx| {
                view.stop(cx);
                let done = match done {
                    Ok(done) => done,
                    Err(error) => return view.save_error = Some(error),
                };
                Self::said(&done.policy, cx);
                let outcome = done.output;
                if outcome.staged {
                    cx.emit(SurfaceEvent::success(format!(
                        "Saved conflict resolution for {file}"
                    )));
                } else {
                    if let Some(draft) = view.host.drafts.get(&view.host.repo, &file) {
                        view.take(draft, cx);
                    }
                    let kept = outcome
                        .recovery_path
                        .map(|path| format!(" Original retained at {path}"));
                    view.save_error = Some(outcome.message + &kept.unwrap_or_default());
                }
                view.changed(window, cx);
            },
        );
    }

    fn preview_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy().is_some() {
            return;
        }
        self.auto_error = None;
        self.start(Doing::Bulk("Conflicts are being scanned."), cx);
        self.auto_all(AutoResolveAllRequest::default(), window, cx);
    }

    fn apply_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self
            .all_auto
            .as_ref()
            .filter(|shown| !shown.apply && shown.resolved_count > 0);
        let Some(shown) = shown.filter(|_| self.busy().is_none()) else {
            return;
        };
        let request = apply_request(shown);
        self.auto_error = None;
        self.start(Doing::Bulk("Resolved files are being staged."), cx);
        self.auto_all(request, window, cx);
    }

    fn auto_all(
        &mut self,
        request: AutoResolveAllRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let repo = self.host.repo.clone();
        let applies = request.apply;
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| backend.auto_resolve_all_conflicts(&repo, &request),
            move |view, outcome, window, cx| {
                view.stop(cx);
                view.page.to_top();
                match outcome {
                    Ok(outcome) => {
                        if let Some(policy) = &outcome.policy {
                            Self::said(policy, cx);
                        }
                        view.auto_error.clone_from(&outcome.stopped_on_error);
                        view.all_auto = Some(outcome);
                    }
                    Err(error) => view.auto_error = Some(error),
                }
                if applies {
                    view.changed(window, cx);
                }
            },
        );
    }

    fn preview_one(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.selected.clone().filter(|_| self.busy().is_none()) else {
            return;
        };
        let repo = self.host.repo.clone();
        self.save_error = None;
        self.start(Doing::Bulk("The file is being looked at."), cx);
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| backend.auto_resolve_conflict(&repo, &file),
            |view, preview, _, cx| {
                view.stop(cx);
                match preview {
                    Ok(preview) => {
                        let text = preview.resolved_text.clone().filter(|_| preview.resolved);
                        view.one_auto = Some((preview, text.map(Source::new)));
                        view.page.to_top();
                    }
                    Err(error) => view.save_error = Some(error),
                }
            },
        );
    }

    fn apply_one(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((preview, Some(source))) =
            self.one_auto.as_ref().filter(|_| self.busy().is_none())
        else {
            return;
        };
        let request = ConflictSaveRequest {
            file_path: preview.file_path.clone(),
            revision: preview.revision.clone(),
            choice: ConflictFileChoice::Content(source.text.clone()),
        };
        let (repo, drafts) = (self.host.repo.clone(), self.host.drafts.clone());
        self.save_error = None;
        self.start(Doing::Saving, cx);
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| drafts.while_saving(|| backend.save_conflict(&repo, &request)),
            |view, done, window, cx| {
                view.stop(cx);
                match done {
                    Ok(done) => {
                        Self::said(&done.policy, cx);
                        if done.output.staged {
                            view.one_auto = None;
                        } else {
                            view.save_error = Some(done.output.message);
                        }
                        view.changed(window, cx);
                    }
                    Err(error) => view.save_error = Some(error),
                }
            },
        );
    }

    fn launch_tool(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.selected.clone().filter(|_| !self.is_launching) else {
            return;
        };
        self.is_launching = true;
        self.tool_error = None;
        self.tool_note = None;
        let repo = self.host.repo.clone();
        let path = file.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| backend.launch_mergetool(&repo, &path),
            move |view, done, _, cx| {
                view.is_launching = false;
                match done {
                    Ok(done) => {
                        Self::said(&done.policy, cx);
                        view.tool_note = Some(format!("Launched {} for {file}. Save in the external tool, then refresh the source.", done.output));
                    }
                    Err(error) => view.tool_error = Some(error),
                }
            },
        );
        cx.notify();
    }

    fn ask_bulk(
        &mut self,
        paths: Vec<String>,
        side: BulkResolveSide,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() || self.busy().is_some() {
            return;
        }
        let (name, label) = match side {
            BulkResolveSide::Ours => ("Ours", "Ours (current)"),
            BulkResolveSide::Theirs => ("Theirs", "Theirs (incoming)"),
        };
        let files = count(paths.len(), "file");
        let spec = DialogSpec::confirm(
            format!("Resolve {files} as {label}?"),
            format!("This will resolve and stage {files} using {label}. An undo snapshot will be recorded before modifying any files."),
            format!("Resolve as {name}"),
        );
        confirm(self, spec, window, cx, move |view, window, cx| {
            view.bulk(paths, side, name, window, cx);
        });
    }

    fn bulk(
        &mut self,
        paths: Vec<String>,
        side: BulkResolveSide,
        name: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy().is_some() {
            return;
        }
        self.bulk_error = None;
        self.bulk_note = None;
        self.start(Doing::Bulk("Files are being resolved."), cx);
        let (repo, drafts) = (self.host.repo.clone(), self.host.drafts.clone());
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| {
                let done =
                    drafts.while_saving(|| backend.bulk_resolve_conflicts(&repo, &paths, side));
                for path in done.iter().flat_map(|done| &done.output.resolved) {
                    drafts.discard(&repo, path);
                }
                drafts.flush();
                done
            },
            move |view, done, window, cx| {
                view.stop(cx);
                match done {
                    Ok(done) => {
                        Self::said(&done.policy, cx);
                        let outcome = done.output;
                        view.picked.retain(|path| !outcome.resolved.contains(path));
                        if !outcome.resolved.is_empty() {
                            let files = count(outcome.resolved.len(), "file");
                            view.bulk_note = Some(format!(
                                "Resolved {files} as {name}. Undo snapshot recorded at {}.",
                                outcome.op_snapshot_ref
                            ));
                        }
                        if !outcome.failed.is_empty() {
                            let failed = outcome
                                .failed
                                .iter()
                                .map(|one| format!("{}: {}", one.path, one.error));
                            view.bulk_error = Some(failed.collect::<Vec<_>>().join(" \u{b7} "));
                        }
                    }
                    Err(error) => view.bulk_error = Some(error),
                }
                // Also after an error: some of the files can be done.
                view.changed(window, cx);
            },
        );
    }

    fn open_review(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        let turn = self.review_turn.next();
        self.review = Some(Review {
            path: path.clone(),
            diff: Load::Loading { last: None },
        });
        let repo = self.host.repo.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| {
                let diff = backend.file_diff(&repo, &path, true, Some(false))?;
                Ok((Source::new(diff.text.clone()), diff))
            },
            move |view, diff, _, _| {
                if let Some(review) = view
                    .review
                    .as_mut()
                    .filter(|_| view.review_turn.is_current(turn))
                {
                    review.diff.finish(diff);
                }
            },
        );
        cx.notify();
    }

    /// Files with an older version of their draft, or that are no longer in
    /// conflict here.
    fn retained(&self, all: &[Summary]) -> Vec<Summary> {
        let here = |file: &str| self.conflicted().any(|one| one.path == file);
        all.iter()
            .filter(|one| one.recovery > 0 || !here(&one.file))
            .cloned()
            .collect()
    }

    fn versions(&self, file: &str) -> Vec<Recovered> {
        match self.host.drafts.get(&self.host.repo, file) {
            Some(draft) if draft.recovery.is_empty() => vec![draft.current()],
            Some(draft) => draft.recovery,
            None => Vec::new(),
        }
    }

    fn discard_draft(&mut self, file: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy().is_some() {
            return;
        }
        let spec = DialogSpec::confirm(
            "Discard retained conflict draft?",
            format!("This removes the retained choices and recovery copies for {file}. Files on disk are unchanged."),
            "Discard draft",
        ).cancel_label("Keep draft")
        .destructive();
        confirm(self, spec, window, cx, move |view, window, cx| {
            view.host.drafts.discard(&view.host.repo, &file);
            view.recovery = None;
            view.keep(cx);
            if view.selected.as_ref() == Some(&file) {
                view.read_file(window, cx);
            }
        });
    }

    fn reapply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.draft.as_ref() else {
            return;
        };
        let old = draft.recovery.last().cloned();
        let same = old.filter(|old| {
            let documents = draft
                .snapshot
                .document
                .as_ref()
                .zip(old.snapshot.document.as_ref());
            documents.is_some_and(|(a, b)| same_source(a, b))
        });
        let Some(old) = same else {
            self.source_note = Some("The previous source differs. Compare the retained version and copy the custom replacements you want to keep.".into());
            return cx.notify();
        };
        self.change(None, window, cx, |state| {
            state.choices.clone_from(&old.state.choices);
            state.custom.clone_from(&old.state.custom);
            state.whole = None;
        });
        self.source_note =
            Some("Matching previous choices reapplied. Review the preview before saving.".into());
    }

    fn open_all_menu(
        &mut self,
        event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut rows = vec![
            MenuEntry::new("Auto-resolve this file (preview)", All::File),
            MenuEntry::new("Auto-resolve all conflicted files\u{2026}", All::Files),
        ];
        let choices = all_choices().into_iter().enumerate();
        rows.extend(choices.map(|(at, (label, choice, replace))| {
            let row = MenuEntry::new(label, All::Choose(choice, replace));
            if at == 0 {
                row.apart()
            } else {
                row
            }
        }));
        let label = "Resolve all. Applies to unresolved blocks; existing choices are preserved";
        open_menu(
            self,
            label,
            rows,
            event.position(),
            window,
            cx,
            |view, chosen, window, cx| match chosen {
                All::File => view.preview_one(window, cx),
                All::Files => view.preview_all(window, cx),
                All::Choose(choice, replace) => view.resolve_all(choice, replace, window, cx),
            },
        );
    }

    fn lay_out(&self, summaries: &[Summary], is_wide: bool, cx: &App) -> Vec<Block> {
        let mut out = Vec::new();
        if self.edit.expanded && self.edit.document().is_some() {
            return vec![Block::Result];
        }
        let notices = [
            ("conflict-storage", self.host.drafts.warning(), Tone::Warn),
            ("conflict-save-error", self.save_error.clone(), Tone::Danger),
            ("conflict-bulk-error", self.bulk_error.clone(), Tone::Danger),
            ("conflict-tool-error", self.tool_error.clone(), Tone::Danger),
            ("conflict-auto-error", self.auto_error.clone(), Tone::Danger),
            ("conflict-bulk-note", self.bulk_note.clone(), Tone::Info),
            ("conflict-tool-note", self.tool_note.clone(), Tone::Info),
            ("conflict-source-note", self.source_note.clone(), Tone::Warn),
        ];
        let notices = notices
            .into_iter()
            .filter_map(|(id, text, tone)| Some(Block::Notice(id, text?, tone)));
        out.extend(notices);
        if !self.retained(summaries).is_empty() {
            out.push(Block::Recovery);
        }
        if self.banner.read(cx).is_shown() {
            out.push(Block::Operation);
        }
        if self.one_auto.is_some() {
            out.push(Block::OneAuto);
        }
        if let Some(all) = &self.all_auto {
            out.push(Block::AllAuto);
            out.extend((0..all.files.len()).map(Block::AutoFile));
        }
        if let Some(why) = self.status.error() {
            out.push(Block::Failed(why.into()));
            if self.status.value().is_none() {
                return out;
            }
        }
        if self.conflicted().next().is_none() {
            if self.status.value().is_none() {
                out.push(Block::Waiting);
            } else {
                out.push(Block::Done);
                if self.banner.read(cx).state().operation.is_some() {
                    out.push(Block::Staged);
                }
            }
            return out;
        }
        if self.is_reading {
            out.push(Block::Waiting);
            return out;
        }
        if let Some(why) = &self.load_error {
            out.push(Block::Failed(why.clone()));
            return out;
        }
        out.push(Block::Whole);
        if !self.diagnostics().is_empty() {
            let text = format!("{}. Repair these markers externally and refresh the source, or choose a complete side.", self.diagnostics().join(" \u{b7} "));
            out.push(Block::Notice("conflict-diagnostics", text, Tone::Danger));
        }
        if self.edit.document().is_none() {
            return out;
        }
        let kind = self
            .banner
            .read(cx)
            .state()
            .operation
            .as_ref()
            .map(|op| op.kind);
        if kind.is_some_and(is_rebase) {
            let text = "During a rebase, Current is the branch being rebased onto; Incoming is the commit being replayed. Check the labels below.";
            out.push(Block::Notice("conflict-rebase", text.into(), Tone::Info));
        }
        if self.edit.choices().is_empty() {
            let text = "No text conflict blocks were found. Review the file result carefully before staging; this may be a conflict resolved outside Waylode.";
            out.push(Block::Notice("conflict-none", text.into(), Tone::Warn));
        }
        out.extend(self.edit.segments().into_iter().map(Block::Segment));
        if !is_wide {
            out.push(Block::Result);
        }
        out
    }

    fn draw_block(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(window, cx);
        let Some(block) = self.blocks.get(at) else {
            return div().into_any_element();
        };
        let content = match block {
            Block::Notice(id, text, tone) => {
                notice(*id, with_unseen_shown(text), *tone, &theme).into_any_element()
            }
            Block::Recovery => self.draw_recovery(&theme, window, cx),
            Block::Operation => self.banner.clone().into_any_element(),
            Block::OneAuto => self.draw_one_auto(&theme, window, cx),
            Block::AllAuto => self.draw_all_auto(&theme, cx),
            Block::AutoFile(at) => self.draw_auto_file(*at, &theme),
            Block::Whole => self.draw_whole(&theme, window, cx),
            Block::Waiting => loading("conflict-loading", "Loading conflicts\u{2026}", &theme, cx)
                .into_any_element(),
            Block::Failed(why) => {
                let retry = button("conflict-retry", "Try again", Tone::Neutral, &theme).on_click(
                    cx.listener(|view, _, window, cx| {
                        if view.status.error().is_some() {
                            view.reload(window, cx);
                        } else {
                            view.read_file(window, cx);
                        }
                    }),
                );
                let what = if self.status.error().is_some() {
                    "Couldn't read the repository's files"
                } else {
                    "Couldn't load this file"
                };
                failure("conflict-failed", what, why, retry, &theme).into_any_element()
            }
            Block::Segment(segment) => draw_segment(self, *segment, window, cx),
            Block::Result => self.draw_result(window, cx),
            Block::Done => {
                let parked = self.banner.read(cx).state().operation.is_some();
                let (title, hint) = if parked {
                    (
                        "All conflicts resolved",
                        "Review the staged changes below, then continue the operation above.",
                    )
                } else {
                    (
                        "No merge conflicts",
                        "No conflicted files are listed in this repository.",
                    )
                };
                empty("conflict-empty", title, hint, &theme).into_any_element()
            }
            Block::Staged => self.draw_staged(&theme, window, cx),
        };
        div()
            .px(px(14.))
            .pb(px(8.))
            .child(content)
            .into_any_element()
    }

    fn draw_result(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(document) = self.edit.document() else {
            return div().into_any_element();
        };
        let left = unresolved(&self.edit.choices());
        let open = self.has_unresolved();
        let about = if self.whole().is_some() {
            "A whole-file choice is selected above. This block preview is retained for comparison."
        } else if !document.diagnostics.is_empty() {
            "Malformed markers block text resolution."
        } else if open {
            "Unresolved blocks still include conflict markers."
        } else {
            "Review this result, then save and stage the file."
        };
        let note = ResultNote {
            eyebrow: "File result",
            title: "Resolved preview".into(),
            about: about.into(),
            left: endings(document),
            right: match &self.edit.preview {
                Load::Loading { .. } => "Updating\u{2026}".into(),
                Load::Failed { .. } => "Preview unavailable".into(),
                _ if open => format!("{left} remaining"),
                _ => "Ready to stage".into(),
            },
            empty: "Empty file \u{2014} this resolution removes all content.".into(),
        };
        let height = result_height(self.edit.expanded, window);
        result_pane(
            self,
            note,
            height,
            |view, window, cx| view.preview(false, window, cx),
            window,
            cx,
        )
    }

    fn draw_recovery(
        &mut self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = self.recovery_open;
        let head = disclosure(
            "recovery",
            "Draft recovery \u{b7} retained choices",
            open,
            theme,
        )
        .on_click(cx.listener(|view, _, _, cx| {
            view.recovery_open = !view.recovery_open;
            cx.notify();
        }));
        if !open {
            return head.into_any_element();
        }
        let files = self.retained(&self.host.drafts.summaries(&self.host.repo));
        let shown = self.recovery.clone();
        let chips = files.into_iter().map(|one| {
            let on = shown.as_ref().is_some_and(|(file, _)| *file == one.file);
            let versions = count(one.recovery.max(1), "retained version");
            let label = format!("{} \u{b7} {versions}", with_unseen_shown(&one.file));
            let last = one.recovery.saturating_sub(1);
            toggle_chip(row_id("recovery-file", &one.file), label, on, theme).on_click(cx.listener(
                move |view, _, _, cx| {
                    view.recovery = Some((one.file.clone(), last));
                    cx.notify();
                },
            ))
        });
        let chips = div()
            .flex()
            .flex_wrap()
            .gap(px(5.))
            .children(chips.collect::<Vec<_>>());
        let detail = shown.and_then(|(file, at)| self.draw_version(file, at, theme, window, cx));
        card(theme)
            .child(head)
            .child(chips)
            .children(detail)
            .into_any_element()
    }

    fn draw_version(
        &mut self,
        file: String,
        at: usize,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let versions = self.versions(&file);
        let version = versions.get(at)?.clone();
        let source = match &self.recovery_source {
            Some((old, source)) if *old == version => source.clone(),
            _ => {
                let source = Source::new(version.text());
                self.recovery_source = Some((version, source.clone()));
                source
            }
        };
        let picks = versions.iter().enumerate().map(|(n, one)| {
            let label = format!(
                "Version {} \u{b7} {}",
                n + 1,
                head(&one.snapshot.revision, 12)
            );
            let file = file.clone();
            segment(row_id("recovery-version", n), label, n == at, theme).on_click(cx.listener(
                move |view, _, _, cx| {
                    view.recovery = Some((file.clone(), n));
                    cx.notify();
                },
            ))
        });
        let picks = segments("recovery-versions", "Retained source version", theme)
            .children(picks.collect::<Vec<_>>());
        let has_old = self
            .draft
            .as_ref()
            .is_some_and(|draft| !draft.recovery.is_empty());
        let is_here = self.selected.as_ref() == Some(&file) && has_old;
        let busy = self.busy();
        let text = source.text.clone();
        let actions = div()
            .flex()
            .flex_wrap()
            .gap(px(6.))
            .child(
                button(
                    "recovery-copy",
                    "Copy recovery version",
                    Tone::Neutral,
                    theme,
                )
                .on_click(cx.listener(move |view, _, _, cx| {
                    copy(&text, cx);
                    view.source_note = Some("Draft recovery copied.".into());
                    cx.notify();
                })),
            )
            .when(is_here, |this| {
                let press = cx.listener(|view: &mut Self, _: &gpui::ClickEvent, window, cx| {
                    view.reapply(window, cx)
                });
                this.child(button_if(
                    "recovery-reapply",
                    "Reapply latest matching draft",
                    Tone::Neutral,
                    busy,
                    theme,
                    press,
                ))
            })
            .child(button_if(
                "recovery-discard",
                "Discard retained draft",
                Tone::Danger,
                busy,
                theme,
                cx.listener(move |view, _, window, cx| {
                    view.discard_draft(file.clone(), window, cx)
                }),
            ));
        let about = "These choices belong to an earlier source or operation. Compare them with the current file before copying a custom replacement.";
        let text = source_view(
            "recovery-text",
            "Retained draft",
            &source,
            260.,
            window,
            cx,
            theme,
        );
        let all = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(caption(about, theme))
            .child(picks);
        Some(all.child(text).child(actions).into_any_element())
    }

    fn draw_one_auto(
        &mut self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some((preview, source)) = &self.one_auto else {
            return div().into_any_element();
        };
        let (label, tone) = if preview.resolved {
            (tier_label(preview.tier), Tone::Ok)
        } else {
            ("Fail-closed", Tone::Warn)
        };
        let apply = source.is_some().then(|| {
            let press = cx.listener(|view: &mut Self, _: &gpui::ClickEvent, window, cx| {
                view.apply_one(window, cx)
            });
            button_if(
                "auto-one-apply",
                "Apply & stage file",
                Tone::Primary,
                self.busy(),
                theme,
                press,
            )
        });
        let head = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .child(
                code(with_unseen_shown(&preview.file_path))
                    .flex_1()
                    .min_w_0()
                    .truncate(),
            )
            .child(chip(label, tone, theme))
            .children(apply)
            .child(
                button("auto-one-dismiss", "Dismiss", Tone::Neutral, theme).on_click(cx.listener(
                    |view, _, _, cx| {
                        view.one_auto = None;
                        cx.notify();
                    },
                )),
            );
        let why = preview.reason.as_ref().filter(|_| source.is_none());
        let why = why.map(|why| caption(with_unseen_shown(why), theme));
        let source = source.clone();
        card(theme)
            .id("auto-one")
            .debug_selector(|| "auto-one".into())
            .role(Role::Region)
            .aria_label("Single-file auto-resolve preview")
            .child(head)
            .children(why)
            .children(source.map(|source| {
                source_view(
                    "auto-one-text",
                    "Resolved file",
                    &source,
                    320.,
                    window,
                    cx,
                    theme,
                )
            }))
            .into_any_element()
    }

    fn draw_all_auto(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(all) = &self.all_auto else {
            return div().into_any_element();
        };
        let can_apply = !all.apply && all.resolved_count > 0;
        let busy = self.busy();
        let apply = can_apply.then(|| {
            let label = format!(
                "Confirm & stage {}",
                count(all.resolved_count, "resolved file")
            );
            let press = cx.listener(|view: &mut Self, _: &gpui::ClickEvent, window, cx| {
                view.apply_all(window, cx)
            });
            button_if("auto-all-apply", label, Tone::Primary, busy, theme, press)
        });
        card(theme)
            .id("auto-all")
            .debug_selector(|| "auto-all".into())
            .role(Role::Region)
            .aria_label("Batch auto-resolve review")
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Auto-resolve summary"),
                    )
                    .child(caption(summarize_auto(all), theme).flex_1())
                    .children(apply)
                    .child(button_if(
                        "auto-all-dismiss",
                        "Dismiss",
                        Tone::Neutral,
                        busy,
                        theme,
                        cx.listener(|view, _, _, cx| {
                            view.all_auto = None;
                            view.auto_error = None;
                            cx.notify();
                        }),
                    )),
            )
            .into_any_element()
    }

    fn draw_auto_file(&self, at: usize, theme: &Theme) -> AnyElement {
        let Some(file) = self.all_auto.as_ref().and_then(|all| all.files.get(at)) else {
            return div().into_any_element();
        };
        let (label, tone) = if file.resolved {
            (tier_label(file.tier), Tone::Ok)
        } else {
            ("Unresolved", Tone::Warn)
        };
        let note = match &file.reason {
            _ if file.staged => "Staged".to_string(),
            Some(why) => with_unseen_shown(why),
            None if !file.resolved => "Requires manual resolution".into(),
            None => String::new(),
        };
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .pl(px(12.))
            .child(code(with_unseen_shown(&file.file_path)).text_size(TEXT_META))
            .child(chip(label, tone, theme))
            .child(caption(note, theme))
            .into_any_element()
    }

    fn draw_whole(
        &mut self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(draft) = self.draft.clone() else {
            return div().into_any_element();
        };
        let whole = draft.state.whole;
        let busy = self.busy();
        let open = self
            .whole_open
            .unwrap_or(draft.snapshot.document.is_none() || whole.is_some());
        let label = if whole.is_some() {
            "Whole-file resolution \u{b7} side chosen"
        } else {
            "Whole-file resolution"
        };
        let mut out = div().flex().flex_col().gap(px(6.));
        let current = draft.current();
        let copy_draft = draft.state.is_resolution().then(|| {
            button("conflict-copy", "Copy current draft", Tone::Neutral, theme).on_click(
                cx.listener(move |view, _, _, cx| {
                    copy(&current.text(), cx);
                    view.source_note = Some("Draft recovery copied.".into());
                    cx.notify();
                }),
            )
        });
        let head =
            disclosure("whole", label, open, theme).on_click(cx.listener(move |view, _, _, cx| {
                view.whole_open = Some(!open);
                cx.notify();
            }));
        out = out.child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(head)
                .children(copy_draft),
        );
        let stage = |number: u8| {
            draft
                .snapshot
                .stages
                .iter()
                .find(|stage| stage.stage == number)
        };
        if open {
            let about = draft.snapshot.reason.clone().unwrap_or_else(|| "A complete side replaces this file, including changes outside the text conflict blocks. Git modes and binary bytes are preserved.".into());
            let sides = [
                (Whole::Ours, 2, "whole-ours", "Use current file"),
                (Whole::Theirs, 3, "whole-theirs", "Use incoming file"),
            ];
            let sides = sides.map(|(side, number, id, label)| {
                let stage = stage(number);
                let label = match stage {
                    Some(stage) => format!(
                        "{label} \u{b7} {} \u{b7} {} bytes",
                        stage.mode,
                        grouped(stage.size)
                    ),
                    None => format!("{label} \u{b7} keep deletion"),
                };
                let large = stage.is_some_and(|stage| stage.size > MAX_SIDE);
                let why = busy.or(large.then_some("This side is larger than 16 MiB."));
                match why {
                    Some(why) => {
                        button_if(id, label, Tone::Neutral, Some(why), theme, |_, _, _| {})
                    }
                    None => toggle_chip(id, label, whole == Some(side), theme).on_click(
                        cx.listener(move |view, _, window, cx| view.choose_whole(side, window, cx)),
                    ),
                }
            });
            out = out
                .child(caption(with_unseen_shown(&about), theme))
                .child(div().flex().flex_wrap().gap(px(6.)).children(sides));
            if !self.tool.configured {
                out = out.child(caption("No external merge tool configured. Run git config merge.tool <tool> to enable one-click launch.", theme));
            }
            if let Some(side) = whole.filter(|side| *side != Whole::WorkingTree) {
                let (number, name) = if side == Whole::Ours {
                    (2, "current")
                } else {
                    (3, "incoming")
                };
                let selected = stage(number);
                let text = match selected {
                    Some(stage) => format!("Selected {name} Git object {}. This complete side will replace the working file.", stage.oid),
                    None => "The selected side deleted this path. Saving will keep the deletion.".into(),
                };
                out = out.child(caption(text, theme));
                if let Some(text) = selected.and_then(|stage| stage.text.as_ref()) {
                    let source = match &self.whole_source {
                        Some((of, source)) if *of == side => source.clone(),
                        _ => Source::new(text.clone()),
                    };
                    self.whole_source = Some((side, source.clone()));
                    out = out.child(if text.is_empty() {
                        caption("(Empty file)", theme).into_any_element()
                    } else {
                        source_view(
                            "whole-text",
                            "Selected side",
                            &source,
                            300.,
                            window,
                            cx,
                            theme,
                        )
                        .into_any_element()
                    });
                }
            }
        }
        let is_external = self.edit.choices().is_empty()
            && self.diagnostics().is_empty()
            && draft.snapshot.worktree_mode != "160000";
        if is_external {
            let on = whole == Some(Whole::WorkingTree);
            let label = "Use the working file resolved externally";
            out = out.child(match busy {
                Some(why) => button_if(
                    "whole-external",
                    label,
                    Tone::Neutral,
                    Some(why),
                    theme,
                    |_, _, _| {},
                ),
                None => toggle_chip("whole-external", label, on, theme).on_click(cx.listener(
                    |view, _, window, cx| view.choose_whole(Whole::WorkingTree, window, cx),
                )),
            });
        }
        if whole == Some(Whole::WorkingTree) {
            out = out.child(caption("Working file selected. Staging preserves the bytes and file type loaded with this source.", theme));
        }
        out.into_any_element()
    }

    fn draw_staged(
        &mut self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let staged = self
            .status
            .value()
            .into_iter()
            .flatten()
            .filter(|file| file.is_staged);
        let paths: Vec<_> = staged.map(|file| file.path.clone()).collect();
        let shown = self.review.as_ref().map(|review| review.path.clone());
        let files = uniform_list(
            "staged-files",
            paths.len(),
            cx.processor(move |_, range: std::ops::Range<usize>, window, cx| {
                let theme = Theme::of(window, cx);
                let row = |at: usize| {
                    let path = paths[at].clone();
                    let on = shown.as_ref() == Some(&path);
                    list_row(
                        row_id("staged", &path),
                        format!("Review {path}"),
                        on,
                        &theme,
                    )
                    .h(px(26.))
                    .child(
                        code(with_unseen_shown(&path))
                            .text_size(TEXT_META)
                            .truncate(),
                    )
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.open_review(path.clone(), window, cx)
                    }))
                };
                range.map(row).collect::<Vec<_>>()
            }),
        );
        let height = self
            .status
            .value()
            .map_or(0, |all| all.iter().filter(|file| file.is_staged).count());
        let files = files.h(px((height as f32 * 26.).min(210.)));
        let detail = self.review.as_ref().map(|review| match &review.diff {
            Load::Failed { message, .. } => {
                let path = review.path.clone();
                let retry = button("staged-retry", "Try again", Tone::Neutral, theme)
                    .on_click(cx.listener(move |view, _, window, cx| view.open_review(path.clone(), window, cx)));
                failure("staged-failed", "Couldn't read the staged diff", message, retry, theme).into_any_element()
            }
            Load::Ready((source, diff)) => {
                let cut = diff.truncated.then(|| {
                    let why = diff.truncation_reason.as_deref().unwrap_or("the display limit was reached");
                    let text = format!("Partial staged diff: {why}. Review the complete diff in Git before continuing.");
                    notice("staged-cut", text, Tone::Warn, theme)
                });
                let body = if source.text.is_empty() {
                    caption("No textual changes for this file. Check its status and Git mode.", theme).into_any_element()
                } else {
                    source_view("staged-text", "Staged diff", source, 420., window, cx, theme).into_any_element()
                };
                div().flex().flex_col().gap(px(6.)).children(cut).child(body).into_any_element()
            }
            _ => caption("Loading staged diff\u{2026}", theme).into_any_element(),
        });
        card(theme)
            .id("staged-review")
            .debug_selector(|| "staged-review".into())
            .role(Role::Region)
            .aria_label("Final staged review")
            .child(heading("Review staged changes", 3, theme))
            .child(caption(
                "Includes all staged files in this repository.",
                theme,
            ))
            .child(files)
            .children(detail)
            .into_any_element()
    }

    fn draw_rail(
        &mut self,
        summaries: &[Summary],
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let files = self.visible(cx);
        let total = self.conflicted().count();
        let busy = self.busy();
        let picked = self.picked.len();
        let all_on = !files.is_empty() && files.iter().all(|file| self.picked.contains(file));
        let state = if all_on {
            Some(true)
        } else if picked > 0 {
            None
        } else {
            Some(false)
        };
        let select_all = checkbox("bulk-select-all", "Select all", state, theme).on_click(
            cx.listener(move |view, _, _, cx| {
                for file in view.visible(cx) {
                    if all_on {
                        view.picked.remove(&file);
                    } else {
                        view.picked.insert(file);
                    }
                }
                cx.notify();
            }),
        );
        let is_empty = files.is_empty();
        let summaries = summaries.to_vec();
        let rows = files.clone();
        let list = uniform_list(
            "conflict-files",
            rows.len(),
            cx.processor(move |view, range: std::ops::Range<usize>, window, cx| {
                let theme = Theme::of(window, cx);
                range
                    .map(|at| view.draw_file(&rows[at], &summaries, &theme, cx))
                    .collect::<Vec<_>>()
            }),
        );
        let none = is_empty.then(|| {
            let clear = button(
                "conflict-filter-clear",
                "Clear filter",
                Tone::Neutral,
                theme,
            )
            .on_click(cx.listener(|view, _, _, cx| {
                view.filter.update(cx, |field, cx| field.set_text("", cx));
                cx.notify();
            }));
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(caption("No matching files.", theme))
                .child(clear)
        });
        let nothing = (picked == 0).then_some("Select files first.");
        let bulk = [
            (
                "bulk-selected-ours",
                "Resolve selected as Ours",
                BulkResolveSide::Ours,
                true,
            ),
            (
                "bulk-selected-theirs",
                "Resolve selected as Theirs",
                BulkResolveSide::Theirs,
                true,
            ),
            (
                "bulk-remaining-ours",
                "Resolve remaining as Ours",
                BulkResolveSide::Ours,
                false,
            ),
            (
                "bulk-remaining-theirs",
                "Resolve remaining as Theirs",
                BulkResolveSide::Theirs,
                false,
            ),
        ];
        let bulk = bulk.map(|(id, label, side, selected)| {
            let why = busy.or(nothing.filter(|_| selected));
            let press = cx.listener(move |view: &mut Self, _: &gpui::ClickEvent, window, cx| {
                let paths = if selected {
                    view.picked.iter().cloned().collect()
                } else {
                    view.conflicted().map(|file| file.path.clone()).collect()
                };
                view.ask_bulk(paths, side, window, cx);
            });
            button_if(id, label, Tone::Neutral, why, theme, press)
        });
        let save = if cfg!(target_os = "macos") {
            "\u{2318}S"
        } else {
            "Ctrl+S"
        };
        let note = format!("Drafts survive view changes. {save} saves; Alt \u{2191}/\u{2193} navigates. Add Shift to skip resolved blocks.");
        div()
            .id("conflict-rail")
            .role(Role::Complementary)
            .aria_label("Conflicted files")
            .flex()
            .flex_col()
            .gap(px(6.))
            .w(px(240.))
            .flex_none()
            .p(px(8.))
            .border_r_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .justify_between()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Files to resolve"),
                    )
                    .child(caption(total.to_string(), theme)),
            )
            .child(self.filter.clone())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(select_all)
                    .when(picked > 0, |this| {
                        this.child(caption(format!("{picked} selected"), theme))
                    }),
            )
            .child(list.flex_1().min_h_0())
            .children(none)
            .children(bulk)
            .child(caption(note, theme))
            .into_any_element()
    }

    fn draw_file(
        &self,
        path: &str,
        summaries: &[Summary],
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let on = self.selected.as_deref() == Some(path);
        let saved = summaries.iter().find(|one| one.file == path);
        let badge = match saved {
            Some(one) if one.pending => "Stage pending".into(),
            Some(one) if one.whole.is_some() => "Side chosen".into(),
            Some(one) => format!("{}/{}", one.resolved, one.total),
            None => "Unmerged".into(),
        };
        let folder = path
            .rsplit_once('/')
            .map_or("Repository root", |(folder, _)| folder);
        let (tick, go) = (path.to_string(), path.to_string());
        let label = format!("Select {path} for bulk resolution");
        div()
            .flex()
            .items_center()
            .h(px(42.))
            .child(
                checkbox(
                    row_id("bulk-pick", path),
                    label,
                    Some(self.picked.contains(path)),
                    theme,
                )
                .flex_none()
                .size(px(20.))
                .overflow_hidden()
                .on_click(cx.listener(move |view, _, _, cx| {
                    if !view.picked.remove(&tick) {
                        view.picked.insert(tick.clone());
                    }
                    cx.notify();
                })),
            )
            .child(
                list_row(
                    row_id("conflict-file", path),
                    format!("{path}, {badge}"),
                    on,
                    theme,
                )
                .flex_1()
                .min_w_0()
                .tooltip(tip(with_unseen_shown(path)))
                .on_click(cx.listener(move |view, _, window, cx| view.select(&go, window, cx)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(div().truncate().child(with_unseen_shown(base_name(path))))
                        .child(
                            div()
                                .truncate()
                                .text_size(TEXT_MICRO)
                                .text_color(theme.muted)
                                .child(with_unseen_shown(folder)),
                        ),
                )
                .child(caption(badge, theme).text_size(TEXT_MICRO)),
            )
            .into_any_element()
    }

    fn draw_file_bar(&mut self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.busy();
        let launching = self.is_launching.then_some("The merge tool is starting.");
        let tool = match &self.tool.tool {
            Some(tool) if self.tool.configured => format!("Open in external merge tool ({tool})"),
            _ => "No merge tool configured. Run: git config merge.tool <tool>".into(),
        };
        let reading = self.is_reading.then_some("The file is being read.");
        let scanning = self.doing == Some(Doing::Bulk("Conflicts are being scanned."));
        let save = match self.whole() {
            _ if self.doing == Some(Doing::Saving) => "Saving & staging\u{2026}",
            _ if self.is_pending() => "Stage file again",
            Some(Whole::WorkingTree) => "Stage working file",
            _ => "Save & stage file",
        };
        let name = self
            .selected
            .as_deref()
            .map(with_unseen_shown)
            .unwrap_or_default();
        let bar = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .child(code(name).flex_1().min_w(px(120.)).truncate())
            .child(
                button_if(
                    "conflict-tool",
                    "Open in external merge tool",
                    Tone::Neutral,
                    busy.or(launching),
                    theme,
                    cx.listener(|view, _, window, cx| view.launch_tool(window, cx)),
                )
                .when(busy.or(launching).is_none(), |this| this.tooltip(tip(tool))),
            )
            .child(button_if(
                "conflict-refresh",
                "Refresh source",
                Tone::Neutral,
                busy.or(reading),
                theme,
                cx.listener(|view, _, window, cx| view.read_file(window, cx)),
            ))
            .child(button_if(
                "conflict-auto-all",
                if scanning {
                    "Scanning conflicts\u{2026}"
                } else {
                    "Auto-resolve all"
                },
                Tone::Neutral,
                busy,
                theme,
                cx.listener(|view, _, window, cx| view.preview_all(window, cx)),
            ))
            .child(button_if(
                "conflict-save",
                save,
                Tone::Primary,
                self.unsaveable(),
                theme,
                cx.listener(|view, _, window, cx| view.save(window, cx)),
            ));
        let history = self
            .draft
            .as_ref()
            .map(|draft| (!draft.undo.is_empty(), !draft.redo.is_empty()));
        let progress = history
            .filter(|_| self.edit.document().is_some())
            .map(|history| {
                progress_bar(self, history, Self::open_all_menu, Self::travel, theme, cx)
            });
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(6.))
            .px(px(14.))
            .py(px(8.))
            .child(bar)
            .children(progress)
            .into_any_element()
    }
}

/// The height of the result, all of the window when it is expanded.
pub(super) fn result_height(expanded: bool, window: &Window) -> f32 {
    let room = f32::from(window.viewport_size().height);
    if expanded {
        (room - 260.).max(200.)
    } else {
        320.
    }
}

pub(super) fn endings(document: &ConflictDocument) -> String {
    let ends = if document.crlf { "Contains CRLF" } else { "LF" };
    let last = if document.trailing_newline {
        "Final newline"
    } else {
        "No final newline"
    };
    format!("{ends} \u{b7} {last}")
}

impl Render for ConflictsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let is_wide = f32::from(window.viewport_size().width) >= WIDE;
        let summaries = self.host.drafts.summaries(&self.host.repo);
        let has_files = self.conflicted().next().is_some();
        let on_files = self.tab == Tab::Files;
        let proposals = self.proposals.read(cx).count();
        let tabs = [
            ("conflicts-files", "Working tree".to_string(), Tab::Files),
            (
                "conflicts-proposals",
                format!("Proposals ({proposals})"),
                Tab::Proposals,
            ),
        ]
        .map(|(id, label, tab)| {
            segment(id, label, self.tab == tab, &theme).on_click(cx.listener(
                move |view, _, _, cx| {
                    view.tab = tab;
                    cx.notify();
                },
            ))
        });
        let (title, about) = if on_files {
            (
                "Resolve conflicts",
                "Compare changes, choose what to keep, then stage each file.",
            )
        } else {
            ("Resolve Pure-ODB proposal", "Edit conflict hunks or custom text in memory without touching your working tree or index.")
        };
        let waiting = self.conflicted().count();
        let head = toolbar(&theme)
            .child(heading(title, 2, &theme))
            .child(caption(about, &theme).flex_1().min_w_0().truncate())
            .when(on_files && has_files, |this| {
                this.child(caption(
                    format!("{} to resolve", count(waiting, "file")),
                    &theme,
                ))
            })
            .child(segments("conflicts-tabs", "Where the conflicts are", &theme).children(tabs));
        let mut body = div().flex().flex_1().min_h_0().w_full();
        if on_files {
            self.blocks = self.lay_out(&summaries, is_wide, cx);
            if has_files {
                body = body.child(self.draw_rail(&summaries, &theme, cx));
            }
            let bar = has_files.then(|| self.draw_file_bar(&theme, cx));
            let beside = is_wide
                && !self.edit.expanded
                && !self.is_reading
                && self.edit.document().is_some();
            let result = beside.then(|| {
                let result = self.draw_result(window, cx);
                div().w(px(480.)).flex_none().px(px(12.)).child(result)
            });
            let page = self.page.draw(self.blocks.len(), cx, Self::draw_block);
            let main = div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .pt(px(8.))
                .children(bar)
                .child(page);
            body = body.child(main).children(result);
        } else {
            body = body.child(self.proposals.clone());
        }
        let keys = |this: gpui::Stateful<gpui::Div>| {
            this.key_context(KEYS)
                .on_action(cx.listener(|view, _: &NextConflict, _, cx| jump(view, true, false, cx)))
                .on_action(
                    cx.listener(|view, _: &PreviousConflict, _, cx| jump(view, false, false, cx)),
                )
                .on_action(cx.listener(|view, _: &NextOpen, _, cx| jump(view, true, true, cx)))
                .on_action(cx.listener(|view, _: &PreviousOpen, _, cx| jump(view, false, true, cx)))
                .on_action(cx.listener(|view, _: &Save, window, cx| view.save(window, cx)))
                .on_action(
                    cx.listener(|view, _: &UndoChoice, window, cx| view.travel(false, window, cx)),
                )
                .on_action(
                    cx.listener(|view, _: &RedoChoice, window, cx| view.travel(true, window, cx)),
                )
        };
        surface("conflicts", "Conflicts", &theme)
            .track_focus(&self.focus)
            .child(head)
            .child(
                div()
                    .id("conflicts-body")
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .map(|this| if on_files { keys(this) } else { this })
                    .child(body),
            )
            .children(self.asking.dialog())
            .children(self.asking.menu())
    }
}
