// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Conflict proposals that exist only as Git objects: the second half of
//! `ConflictEditor.svelte`.

use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{
    div, prelude::*, px, uniform_list, AnyElement, App, ClickEvent, Context, Entity, EventEmitter,
    FocusHandle, Focusable, FontWeight, Role, Subscription, Window,
};
use waylode_gpui_views::kit::format::grouped;
use waylode_gpui_views::kit::load::Turn;
use waylode_gpui_views::kit::theme::{TEXT_META, TEXT_MICRO};
use waylode_gpui_views::kit::widgets::{
    button, caption, card, chip, code, empty, list_row, notice, row_id, tip, toggle_chip, Tone,
};
use waylode_gpui_views::kit::{
    DialogSpec, Load, MenuEntry, SurfaceEvent, TextField, TextFieldEvent, Theme,
};

use super::blocks::*;
use super::drafts::MAX_CUSTOM;
use super::model::{chunks, next_conflict, unresolved, Choice};
use super::proposal::{
    can_accept, describe, evaluate, payload, restore_line_endings, seed_text, seed_unavailable,
    text_editable, uses_crlf, Edit, Mode, Source as From, Status, Workspace,
};
use super::view::{endings, result_height};
use crate::backend::Host;
use crate::text::{base_name, count, head, with_unseen_shown};
use crate::ui::{button_if, confirm, open_menu, run, Asking, Asks, Page};
use crate::wire::*;

/// More text than this is shown and not edited here.
const MAX_FIELD: usize = 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Doing {
    Loading,
    Building,
    Landing,
}

enum Block {
    Notice(&'static str, String, Tone),
    Mode,
    Progress,
    Segment(usize),
    Text,
    Whole,
    Result,
    Nothing,
}

pub struct ProposalView {
    host: Host,
    focus: FocusHandle,
    asking: Asking,
    page: Page,
    blocks: Vec<Block>,
    list: Load<ProposalListReport>,
    name: Entity<TextField>,
    target: Entity<TextField>,
    filter: Entity<TextField>,
    space: Option<Workspace>,
    statuses: HashMap<String, Status>,
    edit: Blocks,
    /// The text of the whole open file, while it is edited as one.
    text: Option<(String, Entity<TextField>, Subscription)>,
    doing: Option<Doing>,
    load_turn: Turn,
    /// Changes with every edit: a tree belongs to one set of choices.
    build_turn: Turn,
    error: Option<String>,
    tree: Option<ResolvedProposalTree>,
    landed: Option<ResolvedProposalLandOutcome>,
    _listen: [Subscription; 4],
}

impl EventEmitter<SurfaceEvent> for ProposalView {}

impl Focusable for ProposalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Asks for ProposalView {
    fn asking(&mut self) -> &mut Asking {
        &mut self.asking
    }
}

impl Edits for ProposalView {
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
        self.change(false, window, cx, |edit| {
            if let Choice::Custom(text) = &choice {
                edit.custom.insert(at, text.clone());
            }
            edit.mode = Mode::Chunks;
            edit.choices[at] = choice;
        });
    }

    fn write(&mut self, at: usize, text: String, window: &mut Window, cx: &mut Context<Self>) {
        if text.len() > MAX_CUSTOM {
            self.error = Some("A custom block is limited to 1 MiB. Edit larger files in whole-file custom text mode.".into());
            return cx.notify();
        }
        self.change(true, window, cx, |edit| {
            edit.custom.insert(at, text.clone());
            edit.mode = Mode::Chunks;
            edit.choices[at] = Choice::Custom(text);
        });
    }

    fn resolve_all(
        &mut self,
        choice: Choice,
        replace: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.change(false, window, cx, |edit| {
            super::model::resolve_all(&mut edit.choices, &choice, replace);
            edit.mode = Mode::Chunks;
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

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

impl ProposalView {
    pub fn new(host: Host, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| {
            TextField::new("proposal-ref", "Proposal ref", cx)
                .placeholder("refs/gitpulse/proposals/\u{2026}")
                .monospace()
        });
        let target = cx.new(|cx| {
            TextField::new("proposal-target", "Target branch", cx)
                .placeholder("Target branch (e.g. main)")
        });
        let filter = cx.new(|cx| {
            TextField::new("proposal-filter", "Filter proposal files", cx)
                .placeholder("Filter proposal files\u{2026}")
        });
        let listen = [
            cx.subscribe_in(&name, window, |view, _, event, window, cx| {
                if matches!(event, TextFieldEvent::Submitted) {
                    view.load(window, cx);
                }
                cx.notify();
            }),
            cx.subscribe(&target, |view, field, _, cx| {
                let text = field.read(cx).text().trim().to_string();
                if let Some(space) = &mut view.space {
                    space.target = text;
                }
                cx.notify();
            }),
            cx.subscribe(&filter, |_, _, _, cx| cx.notify()),
            cx.on_release(|view, _| {
                let space = view.space.take().filter(|_| view.landed.is_none());
                view.host.drafts.keep_proposal(&view.host.repo, space);
            }),
        ];
        let kept = host.drafts.kept_proposal(&host.repo);
        let mut view = Self {
            host,
            focus: cx.focus_handle(),
            asking: Asking::default(),
            page: Page::default(),
            blocks: Vec::new(),
            list: Load::Idle,
            name,
            target,
            filter,
            space: None,
            statuses: HashMap::new(),
            edit: Blocks::default(),
            text: None,
            doing: None,
            load_turn: Turn::default(),
            build_turn: Turn::default(),
            error: None,
            tree: None,
            landed: None,
            _listen: listen,
        };
        if let Some(space) = kept {
            let name = space.snapshot.proposal_ref.clone();
            view.name.update(cx, |field, cx| field.set_text(&name, cx));
            view.show(space, window, cx);
        }
        view.read_list(window, cx);
        view
    }

    pub fn count(&self) -> usize {
        self.list.value().map_or(0, |list| list.proposals.len())
    }

    /// Opens a proposal by its ref. One with edits goes on where it was.
    pub fn open(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.name.update(cx, |field, cx| field.set_text(name, cx));
        let open = self
            .space
            .as_ref()
            .filter(|space| !space.edited().is_empty());
        if open.is_none_or(|space| space.snapshot.proposal_ref != name) {
            self.load(window, cx);
        }
    }

    fn busy(&self) -> Option<&'static str> {
        Some(match self.doing? {
            Doing::Loading => "A proposal is being loaded.",
            Doing::Building => "The tree is being built.",
            Doing::Landing => "This proposal is being landed.",
        })
    }

    pub fn read_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.list.start();
        let repo = self.host.repo.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| backend.list_conflict_proposals(&repo, None),
            |view, list, _, cx| {
                view.list.finish(list);
                let first = view.list.value().and_then(|list| list.proposals.first());
                if let Some(first) = first.filter(|_| view.name.read(cx).is_empty()) {
                    let name = first.ref_name.clone();
                    view.name.update(cx, |field, cx| field.set_text(&name, cx));
                }
            },
        );
        cx.notify();
    }

    /// Edits are only in memory, so to replace them is asked first.
    fn unless_edited(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let edited = self
            .space
            .as_ref()
            .is_some_and(|space| !space.edited().is_empty());
        if !edited || self.landed.is_some() {
            return then(self, window, cx);
        }
        let spec = DialogSpec::confirm(
            "Discard proposal edits?",
            "Your choices and custom text for this proposal are kept only in memory and will be lost. Files on disk are unchanged.",
            "Discard edits",
        ).cancel_label("Keep editing")
        .destructive();
        confirm(self, spec, window, cx, then);
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name.read(cx).text().trim().to_string();
        if name.is_empty() {
            return;
        }
        if self.doing == Some(Doing::Landing) {
            self.error =
                Some("This proposal is still landing. Load another one when it finishes.".into());
            return cx.notify();
        }
        self.unless_edited(window, cx, move |view, window, cx| {
            let turn = view.load_turn.next();
            view.forget_tree();
            view.doing = Some(Doing::Loading);
            view.error = None;
            let repo = view.host.repo.clone();
            run(
                &view.host.backend.clone(),
                window,
                cx,
                move |backend| backend.load_conflict_proposal(&repo, &name),
                move |view, snapshot, window, cx| {
                    if !view.load_turn.is_current(turn) {
                        return;
                    }
                    view.doing = None;
                    match snapshot {
                        Ok(snapshot) => {
                            view.host.drafts.keep_proposal(&view.host.repo, None);
                            view.show(Workspace::open(snapshot), window, cx);
                        }
                        Err(error) => view.error = Some(error),
                    }
                },
            );
            cx.notify();
        });
    }

    fn show(&mut self, space: Workspace, window: &mut Window, cx: &mut Context<Self>) {
        let status = |file: &ProposalSessionFile| (file.file_path.clone(), space.status(file));
        self.statuses = space.snapshot.files.iter().map(status).collect();
        self.target
            .update(cx, |field, cx| field.set_text(&space.target, cx));
        self.filter.update(cx, |field, cx| field.set_text("", cx));
        self.space = Some(space);
        self.show_file(window, cx);
    }

    fn select(&mut self, file: String, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(space) = self.space.as_mut().filter(|_| self.doing.is_none()) {
            space.selected = Some(file);
            self.show_file(window, cx);
        }
    }

    fn show_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.text = None;
        self.page.to_top();
        let Some((file, edit)) = self.open_file() else {
            return self.edit.show(None);
        };
        self.edit.show(file.snapshot.document.clone());
        self.edit.set(&edit.choices, &edit.custom, cx);
        let open = next_conflict(&edit.choices, None, true, true);
        self.edit.active = open.or(self.edit.active);
        self.preview(false, window, cx);
        cx.notify();
    }

    /// The open file with its edit as it is now.
    fn open_file(&self) -> Option<(ProposalSessionFile, Edit)> {
        let space = self.space.as_ref()?;
        let file = space.file()?;
        Some((file.clone(), space.edits.get(&file.file_path)?.now.clone()))
    }

    fn forget_tree(&mut self) {
        self.build_turn.next();
        if self.doing == Some(Doing::Building) {
            self.doing = None;
        }
        self.tree = None;
        self.landed = None;
    }

    fn change(
        &mut self,
        typing: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Edit),
    ) {
        let Some(space) = self.space.as_mut().filter(|_| self.doing.is_none()) else {
            return;
        };
        let Some(edit) = space
            .selected
            .as_ref()
            .and_then(|file| space.edits.get_mut(file))
        else {
            return;
        };
        if typing {
            edit.type_in(now_ms(), change);
        } else {
            edit.change(change);
        }
        self.edited(typing, window, cx);
    }

    /// Everything that follows from a changed file.
    fn edited(&mut self, typing: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.forget_tree();
        let Some((file, edit)) = self.open_file() else {
            return;
        };
        self.statuses
            .insert(file.file_path.clone(), evaluate(&file, &edit));
        if let Some(space) = &self.space {
            self.host
                .drafts
                .proposal_edited(&self.host.repo, space.edited());
        }
        self.edit.set(&edit.choices, &edit.custom, cx);
        if let Some((path, field, _)) = self.text.as_ref().filter(|_| !typing) {
            if *path == file.file_path {
                field.update(cx, |field, cx| field.set_text(&edit.text, cx));
            }
        }
        self.preview(typing, window, cx);
        cx.notify();
    }

    fn preview(&mut self, typing: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((file, edit)) = self.open_file() else {
            return self.edit.no_result();
        };
        let stage = |number: u8, side: &str| {
            let stage = file
                .snapshot
                .stages
                .iter()
                .find(|stage| stage.stage == number);
            match stage {
                Some(stage) => stage
                    .text
                    .clone()
                    .unwrap_or_else(|| format!("(Binary or large {side} blob)")),
                None => "(File deleted on this side)".into(),
            }
        };
        let text = match edit.mode {
            Mode::Undecided | Mode::Accept => {
                let hidden = "(Binary, linked or large proposed blob: not shown)";
                file.proposed_text.clone().unwrap_or_else(|| hidden.into())
            }
            Mode::Content => edit.text,
            Mode::Ours => stage(2, "ours"),
            Mode::Theirs => stage(3, "theirs"),
            Mode::Chunks => return read_preview(self, typing, window, cx),
        };
        self.edit.result(text);
    }

    fn set_mode(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        // A box that never held real text takes the result on screen; one that
        // did keeps it, a deliberate empty included.
        let result = match &self.edit.preview {
            Load::Ready(source) => Some(source.text.clone()),
            _ => None,
        };
        self.change(false, window, cx, |edit| {
            let is_new = mode == Mode::Content && edit.mode == Mode::Chunks && !edit.text_seen;
            if let Some(result) = result.filter(|_| is_new && edit.text.is_empty()) {
                edit.text = result;
                edit.text_seen = true;
            }
            edit.mode = mode;
        });
    }

    fn seed(&mut self, from: From, window: &mut Window, cx: &mut Context<Self>) {
        let text = self
            .open_file()
            .and_then(|(file, _)| seed_text(&file, from).map(str::to_string));
        if let Some(text) = text {
            self.change(false, window, cx, |edit| {
                edit.mode = Mode::Content;
                edit.text = text;
                edit.text_seen = true;
            });
        }
    }

    fn travel(&mut self, again: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(space) = self.space.as_mut().filter(|_| self.doing.is_none()) else {
            return;
        };
        let edit = space
            .selected
            .as_ref()
            .and_then(|file| space.edits.get_mut(file));
        if edit.is_some_and(|edit| if again { edit.redo() } else { edit.undo() }) {
            self.edited(false, window, cx);
        }
    }

    fn resolved(&self) -> usize {
        self.statuses
            .values()
            .filter(|status| status.is_resolved())
            .count()
    }

    fn all_resolved(&self) -> bool {
        !self.statuses.is_empty() && self.resolved() == self.statuses.len()
    }

    fn build(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(space) = self.space.as_ref().filter(|_| self.doing.is_none()) else {
            return;
        };
        let Some(resolutions) = payload(&space.snapshot, &space.edits) else {
            self.error = Some(
                "Resolve every file without conflict markers before building the ODB tree.".into(),
            );
            return cx.notify();
        };
        let request = BuildProposalTreeInput {
            proposal_ref: space.snapshot.proposal_ref.clone(),
            expected_proposal_commit_oid: Some(space.snapshot.proposal_commit_oid.clone()),
            target_tip_oid: Some(space.snapshot.tip_oid.clone()),
            resolutions,
        };
        self.forget_tree();
        let turn = self.build_turn.next();
        self.doing = Some(Doing::Building);
        self.error = None;
        let repo = self.host.repo.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| backend.build_resolved_proposal_tree(&repo, &request),
            move |view, tree, _, _| {
                if view.build_turn.is_current(turn) {
                    view.doing = None;
                    match tree {
                        Ok(tree) => view.tree = Some(tree),
                        Err(error) => view.error = Some(error),
                    }
                }
            },
        );
        cx.notify();
    }

    fn land(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(space) = self.space.as_ref().filter(|_| self.doing.is_none()) else {
            return;
        };
        if space.target.trim().is_empty() {
            return;
        }
        let Some(resolutions) = payload(&space.snapshot, &space.edits) else {
            self.error = Some(
                "Resolve every file without conflict markers before verifying and landing.".into(),
            );
            return cx.notify();
        };
        let given = |text: &str| (!text.is_empty()).then(|| text.to_string());
        let snapshot = &space.snapshot;
        let request = LandResolvedProposalInput {
            proposal_ref: snapshot.proposal_ref.clone(),
            target_branch: space.target.trim().into(),
            expected_proposal_commit_oid: Some(snapshot.proposal_commit_oid.clone()),
            expected_target_tip_oid: Some(snapshot.tip_oid.clone()),
            tree_oid: self.tree.as_ref().map(|tree| tree.tree_oid.clone()),
            resolutions,
            resolver: given(&snapshot.resolver),
            requested_by: given(&snapshot.requested_by),
            commit_message: None,
        };
        let edits = space.edits.clone();
        let (repo, drafts) = (self.host.repo.clone(), self.host.drafts.clone());
        self.doing = Some(Doing::Landing);
        self.error = None;
        self.landed = None;
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| {
                let landed = backend.land_resolved_proposal(&repo, &request)?;
                // Also when the view is gone by now.
                drafts.proposal_landed(&repo, &edits);
                Ok(landed)
            },
            |view, landed, window, cx| {
                view.doing = None;
                match landed {
                    Ok(landed) => {
                        view.landed = Some(landed);
                        view.host.drafts.keep_proposal(&view.host.repo, None);
                        cx.emit(SurfaceEvent::RepositoryChanged(PathBuf::from(
                            &view.host.repo,
                        )));
                        view.read_list(window, cx);
                    }
                    Err(error) => view.error = Some(error),
                }
            },
        );
        cx.notify();
    }

    fn leave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy().is_some() {
            return;
        }
        self.unless_edited(window, cx, |view, _, cx| {
            view.load_turn.next();
            view.forget_tree();
            view.host.drafts.keep_proposal(&view.host.repo, None);
            view.space = None;
            view.statuses.clear();
            view.edit.show(None);
            view.text = None;
            view.error = None;
            cx.notify();
        });
    }

    fn lay_out(&self) -> Vec<Block> {
        let Some((file, edit)) = self.open_file() else {
            return vec![Block::Nothing];
        };
        if self.edit.expanded {
            return vec![Block::Result];
        }
        let mut out = vec![Block::Mode];
        if let Some(Err(why)) = self
            .statuses
            .get(&file.file_path)
            .map(|status| &status.answer)
        {
            out.push(Block::Notice(
                "proposal-file-status",
                why.clone(),
                Tone::Warn,
            ));
        }
        match edit.mode {
            Mode::Chunks => {
                out.push(Block::Progress);
                out.extend(self.edit.segments().into_iter().map(Block::Segment));
            }
            Mode::Content => out.push(Block::Text),
            _ => out.push(Block::Whole),
        }
        out.push(Block::Result);
        out
    }

    fn draw_block(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(window, cx);
        let content = match self.blocks.get(at) {
            None => return div().into_any_element(),
            Some(Block::Notice(id, text, tone)) => {
                notice(*id, with_unseen_shown(text), *tone, &theme).into_any_element()
            }
            Some(Block::Mode) => self.draw_mode(&theme, cx),
            Some(Block::Progress) => {
                let history = self.history();
                progress_bar(self, history, Self::open_all_menu, Self::travel, &theme, cx)
                    .into_any_element()
            }
            Some(Block::Segment(segment)) => draw_segment(self, *segment, window, cx),
            Some(Block::Text) => self.draw_text(&theme, window, cx),
            Some(Block::Whole) => self.draw_whole(&theme),
            Some(Block::Result) => self.draw_result(window, cx),
            Some(Block::Nothing) => {
                let hint = "This parked proposal does not list any conflicted files.";
                empty("proposal-empty", "No files in proposal", hint, &theme).into_any_element()
            }
        };
        div()
            .px(px(14.))
            .pb(px(8.))
            .child(content)
            .into_any_element()
    }

    fn history(&self) -> (bool, bool) {
        let space = self.space.as_ref();
        let edit = space.and_then(|space| space.edits.get(space.selected.as_ref()?));
        edit.map_or((false, false), |edit| (edit.can_undo(), edit.can_redo()))
    }

    fn open_all_menu(&mut self, event: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        let rows =
            all_choices().map(|(label, choice, replace)| MenuEntry::new(label, (choice, replace)));
        let label = "Resolve all. Applies to unresolved blocks; existing choices are preserved";
        open_menu(
            self,
            label,
            rows.into(),
            event.position(),
            window,
            cx,
            |view, (choice, replace), window, cx| {
                view.resolve_all(choice, replace, window, cx);
            },
        );
    }

    fn open_list_menu(&mut self, event: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        let now = self.name.read(cx).text();
        let items = self
            .list
            .value()
            .into_iter()
            .flat_map(|list| &list.proposals);
        let rows = items.map(|one| {
            let label = format!(
                "{} \u{b7} {} \u{b7} {}",
                one.requested_by, one.resolver, one.ref_name
            );
            MenuEntry::new(with_unseen_shown(&label), one.ref_name.clone())
                .checked(one.ref_name == now)
        });
        let rows = rows.collect();
        open_menu(
            self,
            "Conflict proposals",
            rows,
            event.position(),
            window,
            cx,
            |view, name, _, cx| {
                view.name.update(cx, |field, cx| field.set_text(&name, cx));
            },
        );
    }

    fn draw_mode(&mut self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some((file, edit)) = self.open_file() else {
            return div().into_any_element();
        };
        let document = file.snapshot.document.as_ref();
        let has_hunks =
            document.is_some_and(|d| d.diagnostics.is_empty() && chunks(d).next().is_some());
        let editable = text_editable(&file);
        let modes = [
            (
                "proposal-accept",
                "Accept proposal",
                Mode::Accept,
                (!can_accept(&file)).then(|| describe(&file)),
                describe(&file),
            ),
            (
                "proposal-chunks",
                "Hunk editor",
                Mode::Chunks,
                (!has_hunks).then(|| {
                    "No parseable conflict hunks; use Custom full-file text, Ours, or Theirs".into()
                }),
                "Resolve each conflict hunk individually".into(),
            ),
            (
                "proposal-content",
                "Custom text",
                Mode::Content,
                (!editable)
                    .then(|| "A submodule or symbolic link cannot be replaced with text".into()),
                "Edit the full file text directly".into(),
            ),
            (
                "proposal-ours",
                "Ours",
                Mode::Ours,
                None,
                "Use the whole current file".into(),
            ),
            (
                "proposal-theirs",
                "Theirs",
                Mode::Theirs,
                None,
                "Use the whole incoming file".into(),
            ),
        ];
        let busy = self.busy();
        let modes = modes.map(|(id, label, mode, cannot, about)| {
            let why = busy.map(str::to_string).or(cannot);
            match why {
                Some(why) => button_if(id, label, Tone::Neutral, Some(&why), theme, |_, _, _| {}),
                None => toggle_chip(id, label, edit.mode == mode, theme)
                    .tooltip(tip(about))
                    .on_click(
                        cx.listener(move |view, _, window, cx| view.set_mode(mode, window, cx)),
                    ),
            }
        });
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .child(
                code(with_unseen_shown(&file.file_path))
                    .flex_1()
                    .min_w(px(120.))
                    .truncate(),
            )
            .child(chip("Pure-ODB", Tone::Info, theme))
            .children(modes)
            .into_any_element()
    }

    fn draw_text(
        &mut self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some((file, edit)) = self.open_file() else {
            return div().into_any_element();
        };
        let busy = self.busy();
        let (can_undo, can_redo) = self.history();
        let travel = [
            ("proposal-undo", "Undo", false, can_undo),
            ("proposal-redo", "Redo", true, can_redo),
        ];
        let travel = travel.map(|(id, label, again, can)| {
            let why = busy.or((!can).then_some("There is nothing to go back to."));
            let press = cx.listener(move |view: &mut Self, _: &ClickEvent, window, cx| {
                view.travel(again, window, cx)
            });
            button_if(id, label, Tone::Neutral, why, theme, press)
        });
        let seeds = [
            ("proposal-load-proposed", "Load proposed", From::Proposed),
            ("proposal-load-ours", "Load ours", From::Ours),
            ("proposal-load-theirs", "Load theirs", From::Theirs),
        ];
        let seeds = seeds.map(|(id, label, from)| {
            let none = seed_text(&file, from)
                .is_none()
                .then(|| seed_unavailable(&file, from));
            let press = cx.listener(move |view: &mut Self, _: &ClickEvent, window, cx| {
                view.seed(from, window, cx)
            });
            button_if(id, label, Tone::Neutral, busy.or(none), theme, press)
        });
        let body = if !text_editable(&file) {
            caption("This file cannot be replaced with text.", theme).into_any_element()
        } else if edit.text.len() > MAX_FIELD {
            let size = grouped(edit.text.len() as u64);
            let text = format!("This text has {size} bytes, too many to edit here. It is used as it is; the result below shows all of it.");
            notice("proposal-text-large", text, Tone::Info, theme).into_any_element()
        } else {
            let field = self.text_field(&file, &edit, window, cx);
            field.update(cx, |field, cx| field.set_read_only(busy.is_some(), cx));
            field.into_any_element()
        };
        let about = "Edit the complete file text below. Useful when conflict markers are malformed or edits are needed outside conflict blocks.";
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .children(travel)
                    .children(seeds),
            )
            .child(caption(about, theme))
            .child(body)
            .into_any_element()
    }

    fn text_field(
        &mut self,
        file: &ProposalSessionFile,
        edit: &Edit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TextField> {
        if let Some((_, field, _)) = self
            .text
            .as_ref()
            .filter(|(path, _, _)| *path == file.file_path)
        {
            return field.clone();
        }
        let label = format!("Full-file custom text for {}", file.file_path);
        let field = cx.new(|cx| {
            TextField::new("proposal-text", label, cx)
                .multiline(12, 24)
                .monospace()
                .with_text(&edit.text)
        });
        let crlf = uses_crlf(file);
        let listen = cx.subscribe_in(&field, window, move |view, field, event, window, cx| {
            if matches!(event, TextFieldEvent::Changed) {
                let text = field.read(cx).text();
                view.change(true, window, cx, |edit| {
                    edit.mode = Mode::Content;
                    edit.text = restore_line_endings(&edit.text, &text, crlf);
                });
            }
        });
        self.text = Some((file.file_path.clone(), field.clone(), listen));
        field
    }

    fn draw_whole(&self, theme: &Theme) -> AnyElement {
        let Some((file, edit)) = self.open_file() else {
            return div().into_any_element();
        };
        let side = match edit.mode {
            Mode::Ours => Some((2, "current (ours)")),
            Mode::Theirs => Some((3, "incoming (theirs)")),
            _ => None,
        };
        let (title, text) = match side {
            Some((number, side)) => {
                let stage = file
                    .snapshot
                    .stages
                    .iter()
                    .find(|stage| stage.stage == number);
                let text = match stage {
                    Some(stage) => format!(
                        "Git object {} \u{b7} mode {} \u{b7} {} bytes.",
                        head(&stage.oid, 12),
                        stage.mode,
                        grouped(stage.size)
                    ),
                    None => "This side deleted the file; landing will keep the deletion.".into(),
                };
                (format!("Using whole-file {side} stage"), text)
            }
            None if edit.mode == Mode::Undecided => {
                ("Choose a version for this file".into(), describe(&file))
            }
            None => ("Accepting the proposed version".into(), describe(&file)),
        };
        card(theme)
            .id("proposal-whole")
            .debug_selector(|| "proposal-whole".into())
            .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
            .child(caption(text, theme))
            .into_any_element()
    }

    fn draw_result(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some((file, edit)) = self.open_file() else {
            return div().into_any_element();
        };
        let status = evaluate(&file, &edit);
        let why = status.answer.as_ref().err().cloned();
        let ready = why.is_none();
        let gone = "Empty file \u{2014} this resolution removes all content.";
        let note = match edit.mode {
            Mode::Chunks => ResultNote {
                eyebrow: "Pure-ODB result",
                title: "Resolved preview".into(),
                about: why.unwrap_or_else(|| "All hunks resolved without conflict markers.".into()),
                left: file.snapshot.document.as_ref().map(endings).unwrap_or_default(),
                right: match &self.edit.preview {
                    Load::Loading { .. } => "Updating\u{2026}".into(),
                    Load::Failed { .. } => "Preview unavailable".into(),
                    _ if ready => "Ready for ODB tree".into(),
                    _ => format!("{} remaining", unresolved(&edit.choices)),
                },
                empty: gone.into(),
            },
            Mode::Content => ResultNote {
                eyebrow: "Pure-ODB result",
                title: "Custom text preview".into(),
                about: why.clone().unwrap_or_else(|| "Marker-free custom text will be written to the resolved tree.".into()),
                left: "Custom full-file content".into(),
                right: if ready { "Ready for ODB tree".into() } else { status.badge },
                empty: why.unwrap_or_else(|| gone.into()),
            },
            _ => ResultNote {
                eyebrow: "Pure-ODB result",
                title: status.badge.clone(),
                about: "Read-only preview of the Pure-ODB blob that will be written to the resolved tree.".into(),
                left: status.badge,
                right: if ready { "Ready for ODB tree".into() } else { "Unresolved".into() },
                empty: "(Empty file)".into(),
            },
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

    fn draw_panel(&mut self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.busy();
        let none = (self.count() == 0).then_some("No proposals are parked here.");
        let empty_name = self
            .name
            .read(cx)
            .text()
            .trim()
            .is_empty()
            .then_some("Enter a proposal ref first.");
        let skipped = self.list.value().map_or(0, |list| list.skipped);
        let loading = self.doing == Some(Doing::Loading);
        let pick = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .child(button_if(
                "proposal-choose",
                "Choose\u{2026}",
                Tone::Neutral,
                none,
                theme,
                cx.listener(|view, event, window, cx| view.open_list_menu(event, window, cx)),
            ))
            .child(div().flex_1().min_w(px(220.)).child(self.name.clone()))
            .child(
                button("proposal-refresh", "Refresh refs", Tone::Neutral, theme)
                    .on_click(cx.listener(|view, _, window, cx| view.read_list(window, cx))),
            )
            .child(button_if(
                "proposal-load",
                if loading {
                    "Loading\u{2026}"
                } else {
                    "Load proposal"
                },
                Tone::Primary,
                busy.or(empty_name),
                theme,
                cx.listener(|view, _, window, cx| view.load(window, cx)),
            ));
        let mut out = div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(6.))
            .px(px(14.))
            .py(px(8.))
            .child(pick);
        if let Some(why) = self.list.error() {
            let text = format!("Couldn't list the proposals. {why}");
            out = out.child(notice("proposal-list-failed", text, Tone::Danger, theme));
        }
        if skipped > 0 {
            let text = format!(
                "{} could not be read and {} left out.",
                count(skipped, "proposal ref"),
                if skipped == 1 { "is" } else { "are" }
            );
            out = out.child(notice("proposal-skipped", text, Tone::Warn, theme));
        }
        if let Some(why) = &self.error {
            out = out.child(notice(
                "proposal-error",
                with_unseen_shown(why),
                Tone::Danger,
                theme,
            ));
        }
        if let Some(space) = &self.space {
            let snapshot = &space.snapshot;
            let open = (!self.all_resolved())
                .then_some("Resolve every file without conflict markers first.");
            let no_target = space
                .target
                .trim()
                .is_empty()
                .then_some("Enter the target branch first.");
            let target = if space.target.is_empty() {
                "unset"
            } else {
                &space.target
            };
            let about = format!(
                "{} \u{b7} resolver: {} \u{b7} by: {}",
                snapshot.proposal_ref, snapshot.resolver, snapshot.requested_by
            );
            let facts = format!(
                "target {target} \u{b7} tip {} \u{b7} {}/{} resolved",
                head(&snapshot.tip_oid, 8),
                self.resolved(),
                snapshot.files.len()
            );
            out = out
                .child(
                    div()
                        .id("proposal-snapshot")
                        .debug_selector(|| "proposal-snapshot".into())
                        .flex()
                        .flex_wrap()
                        .justify_between()
                        .gap(px(8.))
                        .child(code(with_unseen_shown(&about)).text_size(TEXT_META))
                        .child(
                            code(with_unseen_shown(&facts))
                                .text_size(TEXT_META)
                                .text_color(theme.muted),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.))
                        .when(snapshot.target_branch.is_none(), |this| {
                            this.child(div().w(px(180.)).child(self.target.clone()))
                        })
                        .child(button_if(
                            "proposal-build",
                            if self.doing == Some(Doing::Building) {
                                "Building ODB tree\u{2026}"
                            } else {
                                "Build resolved ODB tree"
                            },
                            Tone::Neutral,
                            busy.or(open),
                            theme,
                            cx.listener(|view, _, window, cx| view.build(window, cx)),
                        ))
                        .child(button_if(
                            "proposal-land",
                            if self.doing == Some(Doing::Landing) {
                                "Verifying & landing\u{2026}"
                            } else {
                                "Verify & Land"
                            },
                            Tone::Primary,
                            busy.or(open).or(no_target),
                            theme,
                            cx.listener(|view, _, window, cx| view.land(window, cx)),
                        ))
                        .child(button_if(
                            "proposal-exit",
                            "Exit proposal mode",
                            Tone::Neutral,
                            busy,
                            theme,
                            cx.listener(|view, _, window, cx| view.leave(window, cx)),
                        )),
                );
        }
        if let Some(tree) = &self.tree {
            let text = format!(
                "Resolved ODB tree {} ({}).",
                tree.tree_oid,
                count(tree.resolved_files.len(), "file")
            );
            out = out.child(notice("proposal-tree", text, Tone::Ok, theme));
        }
        if let Some(landed) = &self.landed {
            let green = if landed.green_ref_advanced {
                "green ref advanced"
            } else {
                "green ref not advanced"
            };
            let note = landed
                .green_ref_note
                .as_ref()
                .map(|note| format!(" ({note})"))
                .unwrap_or_default();
            let text = format!(
                "Landed commit {} onto {} \u{b7} {green}{note}.",
                landed.landed_oid, landed.target_branch
            );
            out = out.child(notice(
                "proposal-landed",
                with_unseen_shown(&text),
                Tone::Ok,
                theme,
            ));
            if let Some(note) = &landed.scan_note {
                out = out.child(notice(
                    "proposal-scan",
                    with_unseen_shown(note),
                    Tone::Warn,
                    theme,
                ));
            }
            if let Some(note) = &landed.checkout_note {
                out = out.child(notice(
                    "proposal-checkout",
                    with_unseen_shown(note),
                    Tone::Info,
                    theme,
                ));
            }
        }
        out.into_any_element()
    }

    fn draw_rail(&mut self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let space = self.space.as_ref()?;
        let wanted = self.filter.read(cx).text().to_lowercase();
        let files = space
            .snapshot
            .files
            .iter()
            .map(|file| file.file_path.clone());
        let files: Vec<_> = files
            .filter(|path| path.to_lowercase().contains(&wanted))
            .collect();
        let none = files.is_empty().then(|| {
            button(
                "proposal-filter-clear",
                "No matching files. Clear filter",
                Tone::Neutral,
                theme,
            )
            .on_click(cx.listener(|view, _, _, cx| {
                view.filter.update(cx, |field, cx| field.set_text("", cx));
                cx.notify();
            }))
        });
        let list = uniform_list(
            "proposal-files",
            files.len(),
            cx.processor(move |view: &mut Self, range: Range<usize>, window, cx| {
                let theme = Theme::of(window, cx);
                range
                    .map(|at| view.draw_file(&files[at], &theme, cx))
                    .collect::<Vec<_>>()
            }),
        );
        let total = format!("{}/{}", self.resolved(), self.statuses.len());
        Some(
            div()
                .id("proposal-rail")
                .role(Role::Complementary)
                .aria_label("Proposal conflicted files")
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
                        .child(div().font_weight(FontWeight::SEMIBOLD).child("Proposal files"))
                        .child(caption(total, theme)),
                )
                .child(self.filter.clone())
                .child(list.flex_1().min_h_0())
                .children(none)
                .child(caption("Pure-ODB mode: edits stay in memory and never modify your working tree or index. Alt \u{2191}/\u{2193} navigates hunks.", theme))
                .into_any_element(),
        )
    }

    fn draw_file(&self, path: &str, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let on = self
            .space
            .as_ref()
            .is_some_and(|space| space.selected.as_deref() == Some(path));
        let (badge, ok) = match self.statuses.get(path) {
            Some(status) => (status.badge.clone(), status.is_resolved()),
            None => ("Unresolved".into(), false),
        };
        let folder = path
            .rsplit_once('/')
            .map_or("Repository root", |(folder, _)| folder);
        let go = path.to_string();
        list_row(
            row_id("proposal-file", path),
            format!("{path}, {badge}"),
            on,
            theme,
        )
        .h(px(42.))
        .tooltip(tip(with_unseen_shown(path)))
        .on_click(cx.listener(move |view, _, window, cx| view.select(go.clone(), window, cx)))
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
        .child(chip(badge, if ok { Tone::Ok } else { Tone::Warn }, theme))
        .into_any_element()
    }
}

impl Render for ProposalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let rail = self.draw_rail(&theme, cx);
        let panel = self.draw_panel(&theme, cx);
        let body = if self.space.is_some() {
            self.blocks = self.lay_out();
            let page = self.page.draw(self.blocks.len(), cx, Self::draw_block);
            div().flex().flex_1().min_h_0().children(rail).child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .pt(px(8.))
                    .child(page),
            )
        } else {
            let hint = "Load a parked proposal to resolve it without touching your working tree.";
            div()
                .p(px(14.))
                .child(empty("proposal-none", "No proposal is open", hint, &theme))
        };
        div()
            .id("proposals")
            .debug_selector(|| "proposals".into())
            .track_focus(&self.focus)
            .key_context(KEYS)
            .on_action(cx.listener(|view, _: &NextConflict, _, cx| jump(view, true, false, cx)))
            .on_action(
                cx.listener(|view, _: &PreviousConflict, _, cx| jump(view, false, false, cx)),
            )
            .on_action(cx.listener(|view, _: &NextOpen, _, cx| jump(view, true, true, cx)))
            .on_action(cx.listener(|view, _: &PreviousOpen, _, cx| jump(view, false, true, cx)))
            .on_action(
                cx.listener(|view, _: &UndoChoice, window, cx| view.travel(false, window, cx)),
            )
            .on_action(
                cx.listener(|view, _: &RedoChoice, window, cx| view.travel(true, window, cx)),
            )
            .flex()
            .flex_col()
            .size_full()
            .child(panel)
            .child(body)
            .children(self.asking.dialog())
            .children(self.asking.menu())
    }
}

#[cfg(test)]
impl ProposalView {
    pub(super) fn edited_files(&self) -> Vec<String> {
        self.space.as_ref().map_or(Vec::new(), Workspace::edited)
    }

    pub(super) fn show_end(&mut self, cx: &mut Context<Self>) {
        self.page.show(self.blocks.len().saturating_sub(1));
        cx.notify();
    }
}
