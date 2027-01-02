// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The list of branches and tags, with everything that can be done to one.

use std::collections::BTreeSet;
use std::time::Duration;

use gpui::{
    actions, div, list, prelude::*, px, AnyElement, App, ClickEvent, Context, Entity, EventEmitter,
    FocusHandle, Focusable, FontWeight, HighlightStyle, ListAlignment, ListOffset, ListState,
    MouseButton, MouseDownEvent, Pixels, Point, Role, SharedString, Stateful, StyledText,
    Subscription, Task, Window,
};
use waylode_gpui_views::kit::format::{now_seconds, plural, relative_time};
use waylode_gpui_views::kit::theme::{TEXT_META, TEXT_MICRO};
use waylode_gpui_views::kit::widgets::{
    button, checkbox, dot, empty, failure, icon_button, loading, notice, row_id, tip, toggle_chip,
    Tone,
};
use waylode_gpui_views::kit::{
    bind, icon, Destination, Icon, MenuEntry, TextField, TextFieldEvent, Theme,
};
use waylode_gpui_views::sidebar::model::{
    count_in, flatten, group, is_stale, leaf_name, Branch, Filter, Folds, Row, Section,
    SectionKind, Tab, Tag,
};

use super::desk::HistoryRequest;
use super::hands::Hands;
use super::parts::{badge, churn, disabled_button, ink, remark, OpenMenu};
use super::repo::Switched;
use crate::model::health::{health, STALE_DAYS};
use crate::model::refs::{
    can_delete_remote, full_ref, local_name, plan_force_push, signature_label, MergeRequest,
};
use crate::model::{pins, pull_request, rows, tooltip};
use crate::wire::{BranchInfo, MergeMode, PullRequest, TagInfo};

actions!(
    waylode_branch_list,
    [
        Up,
        Down,
        First,
        Last,
        Open,
        CheckOut,
        Unfold,
        Fold,
        TogglePin,
        ShowMenu,
        ClearFilter
    ]
);

const LIST: &str = "BranchList";
const PANE: &str = "BranchPane";

pub(super) fn bind_keys(cx: &mut App) {
    bind(
        cx,
        LIST,
        vec![
            ("up", Box::new(Up)),
            ("down", Box::new(Down)),
            ("home", Box::new(First)),
            ("end", Box::new(Last)),
            ("enter", Box::new(Open)),
            ("space", Box::new(Open)),
            ("secondary-enter", Box::new(CheckOut)),
            ("right", Box::new(Unfold)),
            ("left", Box::new(Fold)),
            ("p", Box::new(TogglePin)),
            ("shift-f10", Box::new(ShowMenu)),
            ("menu", Box::new(ShowMenu)),
        ],
    );
    bind(cx, PANE, vec![("escape", Box::new(ClearFilter))]);
}

/// How many lines a branch takes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RowLayout {
    One,
    Two,
    #[default]
    Three,
}

/// What the list asks the sidebar to open over itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenDialog {
    Merge(MergeRequest),
    /// The branch and commit to tag; `None` is HEAD.
    Tag(Option<(String, String)>),
    Cleanup,
}

#[derive(Clone)]
enum Act {
    Create,
    CreateTag,
    Pin(String),
    CheckOut(String),
    Merge(BranchInfo, MergeMode),
    Compare(BranchInfo),
    OpenPull(u64),
    Copy(String),
    Rename(BranchInfo),
    Push(String),
    ForcePush(BranchInfo),
    Pull(String),
    SetUpstream(BranchInfo),
    UnsetUpstream(BranchInfo),
    Move(BranchInfo),
    Delete(BranchInfo),
    DeleteRemote(BranchInfo),
    TagHere(String, String),
    Detach(String),
    Filter(String),
    PushTag(TagInfo),
    Verify(String),
    DeleteTag(TagInfo),
    DeleteRemoteTag(TagInfo),
}

struct Creating {
    name: Entity<TextField>,
    orphan: bool,
    suggesting: bool,
    _submit: Subscription,
}

const FILTER_DELAY: Duration = Duration::from_millis(80);

pub struct BranchList {
    hands: Hands,
    focus: FocusHandle,
    search: Entity<TextField>,
    query: String,
    settle: Task<()>,
    tab: Tab,
    folds: Folds,
    pins: BTreeSet<String>,
    branches: Vec<Branch>,
    tags: Vec<Tag>,
    sections: Vec<Section>,
    rows: Vec<Row>,
    state: ListState,
    cursor: Option<usize>,
    layout: RowLayout,
    /// The branch or tag the history is narrowed to.
    shown: Option<String>,
    menu: OpenMenu<Act>,
    creating: Option<Creating>,
    _watch: Vec<Subscription>,
}

impl EventEmitter<OpenDialog> for BranchList {}

impl Focusable for BranchList {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl BranchList {
    pub fn new(hands: Hands, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| {
            TextField::new("branch-filter", "Filter branches", cx).placeholder("Filter branches…")
        });
        let watch = vec![
            cx.subscribe_in(&search, window, |this, search, event, _, cx| {
                if matches!(event, TextFieldEvent::Changed) {
                    let query = search.read(cx).text();
                    this.settle = cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(FILTER_DELAY).await;
                        // An error here means that the view is gone.
                        let _ = this.update(cx, |this, cx| {
                            this.query = query;
                            this.rebuild(cx);
                        });
                    });
                    cx.notify();
                }
            }),
            cx.observe(&hands.repo, |this, _, cx| this.rebuild(cx)),
            cx.subscribe(&hands.repo, |this, _, _: &Switched, cx| {
                this.query.clear();
                this.search.update(cx, |search, cx| search.set_text("", cx));
                this.settle = Task::ready(());
                this.tab = Tab::All;
                this.folds = Folds::default();
                this.cursor = None;
                this.shown = None;
                this.creating = None;
                this.menu.close();
                this.load_pins(cx);
                this.rebuild(cx);
            }),
        ];
        let mut this = Self {
            hands,
            focus: cx.focus_handle(),
            search,
            query: String::new(),
            settle: Task::ready(()),
            tab: Tab::All,
            folds: Folds::default(),
            pins: BTreeSet::new(),
            branches: Vec::new(),
            tags: Vec::new(),
            sections: Vec::new(),
            rows: Vec::new(),
            state: ListState::new(0, ListAlignment::Top, px(200.)),
            cursor: None,
            layout: RowLayout::default(),
            shown: None,
            menu: OpenMenu::default(),
            creating: None,
            _watch: watch,
        };
        this.load_pins(cx);
        this.rebuild(cx);
        this
    }

    pub fn set_layout(&mut self, layout: RowLayout, cx: &mut Context<Self>) {
        if self.layout != layout {
            self.layout = layout;
            self.state.reset(self.rows.len());
            cx.notify();
        }
    }

    /// What the history view is narrowed to now, when it changed by itself.
    pub fn set_shown(&mut self, name: Option<String>, cx: &mut Context<Self>) {
        self.shown = name;
        cx.notify();
    }

    fn load_pins(&mut self, cx: &App) {
        let repo = self.hands.repo.read(cx);
        self.pins = match repo.path() {
            Some(path) => pins::load(&**repo.prefs(), path),
            None => BTreeSet::new(),
        };
    }

    fn key(&self, row: &Row) -> String {
        match row {
            Row::Section { id, .. } => format!("section {id}"),
            Row::Folder { id, .. } => format!("folder {id}"),
            Row::Branch {
                section, branch, ..
            } => format!("{section} {}", self.branches[*branch].name),
            Row::Tag { tag } => format!("tag {}", self.tags[*tag].name),
        }
    }

    /// Draws the rows anew from what is known. The row on top and the row the
    /// keys are on stay, wherever they went.
    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let old: Vec<String> = self.rows.iter().map(|row| self.key(row)).collect();
        let repo = self.hands.repo.read(cx);
        self.branches = repo.branch_list().iter().map(rows::branch).collect();
        self.tags = repo.tag_list().iter().map(rows::tag).collect();
        let now = now_seconds() as f64;
        self.sections = group(&self.branches, &self.tags, &self.pins);
        let shown = Filter::new(&self.query, self.tab).apply(
            &self.sections,
            &self.branches,
            &self.tags,
            now,
        );
        self.rows = flatten(&shown, &self.folds);
        let new: Vec<String> = self.rows.iter().map(|row| self.key(row)).collect();
        if new != old {
            let top = self.state.logical_scroll_top();
            let find = |at: usize| {
                let key = old.get(at)?;
                new.iter().position(|other| other == key)
            };
            let kept = find(top.item_ix).unwrap_or_else(|| top.item_ix.min(new.len()));
            self.cursor = self
                .cursor
                .and_then(|at| find(at).or_else(|| new.len().checked_sub(1).map(|n| at.min(n))));
            self.state.reset(new.len());
            self.state.scroll_to(ListOffset {
                item_ix: kept,
                offset_in_item: top.offset_in_item,
            });
        }
        cx.notify();
    }

    fn info<'a>(&self, branch: usize, cx: &'a App) -> Option<&'a BranchInfo> {
        self.hands.repo.read(cx).branch_list().get(branch)
    }

    /// The selector of a branch's or tag's row.
    #[cfg(test)]
    pub(super) fn row_of(&self, name: &str) -> String {
        let at = self.rows.iter().position(|row| match row {
            Row::Branch { branch, .. } => self.branches[*branch].name == name,
            Row::Tag { tag } => self.tags[*tag].name == name,
            _ => false,
        });
        let at = at.unwrap_or_else(|| panic!("{name} is not listed"));
        format!("branch-row-{at}")
    }

    fn set_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        self.tab = tab;
        self.rebuild(cx);
    }

    fn clear_filter(&mut self, cx: &mut Context<Self>) {
        self.search.update(cx, |search, cx| search.set_text("", cx));
        self.settle = Task::ready(());
        self.query.clear();
        self.rebuild(cx);
    }

    fn toggle(&mut self, id: &str, cx: &mut Context<Self>) {
        self.folds.set(id, !self.folds.is_open(id));
        self.rebuild(cx);
    }

    fn toggle_pin(&mut self, name: &str, cx: &mut Context<Self>) {
        if !self.pins.remove(name) {
            self.pins.insert(name.to_string());
        }
        let repo = self.hands.repo.read(cx);
        let saved = match repo.path() {
            Some(path) => pins::save(&**repo.prefs(), path, &self.pins),
            None => Ok(()),
        };
        if let Err(why) = saved {
            self.hands.say(
                waylode_gpui_views::kit::ToastKind::Error,
                crate::model::text::failure("save", "the pinned branches", &why),
                cx,
            );
        }
        self.rebuild(cx);
    }

    /// Shows the checked-out branch, out of any filter that hides it.
    fn locate(&mut self, cx: &mut Context<Self>) {
        let current = self.hands.repo.read(cx).current();
        let Some(name) = current.map(|branch| branch.name.clone()) else {
            return;
        };
        rows::reveal(&name, &mut self.folds);
        self.rebuild(cx);
        let find = |this: &Self| {
            this.rows.iter().position(|row| match row {
                Row::Branch { branch, .. } => {
                    let branch = &this.branches[*branch];
                    branch.remote.is_none() && branch.name == name
                }
                _ => false,
            })
        };
        if find(self).is_none() {
            self.tab = Tab::All;
            self.clear_filter(cx);
        }
        if let Some(at) = find(self) {
            self.cursor = Some(at);
            self.state.scroll_to(ListOffset {
                item_ix: at.saturating_sub(2),
                offset_in_item: px(0.),
            });
        }
        cx.notify();
    }

    fn select_ref(&mut self, name: &str, cx: &mut Context<Self>) {
        self.shown = if self.shown.as_deref() == Some(name) {
            None
        } else {
            Some(name.to_string())
        };
        let request = HistoryRequest::Filter(self.shown.clone());
        self.hands.history(request, cx);
        cx.notify();
    }

    fn check_out(&self, name: String, window: &mut Window, cx: &mut App) {
        self.hands.run(window, cx, async move |hands, cx| {
            hands.checkout(name, cx).await;
        });
    }

    fn go(&mut self, at: usize, cx: &mut Context<Self>) {
        if !self.rows.is_empty() {
            let at = at.min(self.rows.len() - 1);
            self.cursor = Some(at);
            self.state.scroll_to_reveal_item(at);
            cx.notify();
        }
    }

    fn here(&self) -> Option<Row> {
        self.cursor.and_then(|at| self.rows.get(at)).cloned()
    }

    fn open_row(&mut self, cx: &mut Context<Self>) {
        match self.here() {
            Some(Row::Section { id, .. } | Row::Folder { id, .. }) => self.toggle(&id, cx),
            Some(Row::Branch { branch, .. }) => {
                let name = self.branches[branch].name.clone();
                self.select_ref(&name, cx);
            }
            Some(Row::Tag { tag }) => {
                let name = self.tags[tag].name.clone();
                self.select_ref(&name, cx);
            }
            None => {}
        }
    }

    fn fold(&mut self, want: bool, cx: &mut Context<Self>) {
        if let Some(Row::Section { id, open, .. } | Row::Folder { id, open, .. }) = self.here() {
            if open != want {
                self.toggle(&id, cx);
            }
        }
    }

    fn open_menu(
        &mut self,
        row: usize,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (label, entries) = match self.rows.get(row) {
            Some(Row::Branch { branch, .. }) => {
                let Some(branch) = self.info(*branch, cx).cloned() else {
                    return;
                };
                ("Branch actions", self.branch_menu(&branch, cx))
            }
            Some(Row::Tag { tag }) => {
                let Some(tag) = self.hands.repo.read(cx).tag_list().get(*tag).cloned() else {
                    return;
                };
                ("Branch actions", tag_menu(tag))
            }
            _ => return,
        };
        self.cursor = Some(row);
        window.focus(&self.focus, cx);
        self.show_menu(label, entries, at, window, cx);
    }

    fn show_menu(
        &mut self,
        label: &'static str,
        entries: Vec<MenuEntry<Act>>,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let chosen = Self::act;
        self.menu.open(
            (label, entries),
            at,
            window,
            cx,
            |this| &mut this.menu,
            chosen,
        );
    }

    fn branch_menu(&self, branch: &BranchInfo, cx: &App) -> Vec<MenuEntry<Act>> {
        let repo = self.hands.repo.read(cx);
        let b = || branch.clone();
        let name = || branch.name.clone();
        let pin = if self.pins.contains(&branch.name) {
            "Unpin branch"
        } else {
            "Pin branch"
        };
        let mut menu = vec![MenuEntry::new(pin, Act::Pin(name())).icon(Icon::Star)];
        if !branch.is_current {
            let local = local_name(branch).to_string();
            menu.push(
                MenuEntry::new("Checkout", Act::CheckOut(local))
                    .icon(Icon::GitBranch)
                    .apart(),
            );
            for (label, mode) in [
                ("Merge into current…", MergeMode::Default),
                ("Fast-forward merge…", MergeMode::FfOnly),
                ("Squash merge…", MergeMode::Squash),
            ] {
                menu.push(MenuEntry::new(label, Act::Merge(b(), mode)).icon(Icon::GitMerge));
            }
        }
        menu.push(MenuEntry::new("Compare with current", Act::Compare(b())).icon(Icon::GitCompare));
        if let Some(pr) = repo.pull_request(branch, &repo.pull_scope()) {
            let open = format!("Open pull request #{}", pr.number);
            menu.push(MenuEntry::new(open, Act::OpenPull(pr.number)).icon(Icon::GitPullRequest));
            menu.push(
                MenuEntry::new("Copy pull request link", Act::Copy(pr.url.clone()))
                    .icon(Icon::Link),
            );
        }
        if !branch.is_remote {
            menu.push(
                MenuEntry::new("Rename…", Act::Rename(b()))
                    .icon(Icon::Pencil)
                    .apart(),
            );
            menu.push(MenuEntry::new("Push", Act::Push(name())).icon(Icon::Upload));
            if plan_force_push(Some(branch)).is_ok() {
                menu.push(
                    MenuEntry::new("Force push…", Act::ForcePush(b()))
                        .icon(Icon::AlertTriangle)
                        .danger(),
                );
            }
            menu.push(MenuEntry::new("Pull", Act::Pull(name())).icon(Icon::Download));
            menu.push(MenuEntry::new("Set upstream…", Act::SetUpstream(b())).icon(Icon::Link2));
            if branch.upstream.is_some() {
                menu.push(
                    MenuEntry::new("Unset upstream", Act::UnsetUpstream(b())).icon(Icon::Unlink2),
                );
            }
            if !branch.is_current {
                menu.push(
                    MenuEntry::new("Move branch to commit…", Act::Move(b()))
                        .icon(Icon::Crosshair)
                        .danger(),
                );
                menu.push(
                    MenuEntry::new("Delete…", Act::Delete(b()))
                        .icon(Icon::Trash2)
                        .danger(),
                );
            }
        } else if can_delete_remote(branch) {
            let remote = branch.remote_name.as_deref().unwrap_or_default();
            menu.push(
                MenuEntry::new(format!("Delete from {remote}…"), Act::DeleteRemote(b()))
                    .icon(Icon::Trash2)
                    .danger(),
            );
        }
        menu.push(
            MenuEntry::new("Copy name", Act::Copy(name()))
                .icon(Icon::Copy)
                .apart(),
        );
        if !branch.is_remote && !branch.tip_commit_id.is_empty() {
            let here = Act::TagHere(name(), branch.tip_commit_id.clone());
            menu.push(MenuEntry::new("Create tag here…", here).icon(Icon::Tag));
        }
        menu
    }

    fn act(&mut self, act: Act, window: &mut Window, cx: &mut Context<Self>) {
        let hands = self.hands.clone();
        macro_rules! run {
            ($method:ident $(, $arg:expr)*) => {
                hands.run(window, cx, async move |hands, cx| {
                    hands.$method($($arg,)* cx).await;
                })
            };
        }
        match act {
            Act::Create => self.start_creating(window, cx),
            Act::CreateTag => cx.emit(OpenDialog::Tag(None)),
            Act::Pin(name) => self.toggle_pin(&name, cx),
            Act::CheckOut(name) => self.check_out(name, window, cx),
            Act::Merge(branch, mode) => {
                let target = self.hands.repo.read(cx).current();
                cx.emit(OpenDialog::Merge(MergeRequest {
                    target: target.map(|branch| branch.name.clone()),
                    source_ref: full_ref(&branch),
                    mode,
                }));
            }
            Act::Compare(branch) => {
                let repo = self.hands.repo.read(cx);
                let from = repo
                    .current()
                    .map(|branch| branch.name.as_str())
                    .or(repo.default_branch())
                    .unwrap_or("main")
                    .to_string();
                let to = if branch.is_remote {
                    full_ref(&branch)
                } else {
                    branch.name
                };
                hands.history(HistoryRequest::Compare { from, to }, cx);
            }
            Act::OpenPull(number) => {
                if let Some(path) = self.hands.repo.read(cx).path() {
                    let repo = path.into();
                    hands.go(Destination::PullRequest { repo, number }, cx);
                }
            }
            Act::Copy(text) => hands.copy(&text, cx),
            Act::Rename(branch) => run!(rename, branch),
            Act::Push(name) => run!(push_branch, name),
            Act::ForcePush(branch) => run!(force_push, Some(branch)),
            Act::Pull(name) => {
                let request = PullRequest {
                    branch: Some(name),
                    ..Default::default()
                };
                run!(pull, request);
            }
            Act::SetUpstream(branch) => run!(choose_upstream, branch),
            Act::UnsetUpstream(branch) => run!(clear_upstream, branch),
            Act::Move(branch) => run!(force_move, branch),
            Act::Delete(branch) => run!(delete_branch, branch),
            Act::DeleteRemote(branch) => run!(delete_remote_branch, branch),
            Act::TagHere(name, commit) => cx.emit(OpenDialog::Tag(Some((name, commit)))),
            Act::Detach(tag) => run!(checkout_detached, tag),
            Act::Filter(name) => self.select_ref(&name, cx),
            Act::PushTag(tag) => run!(push_tag, tag),
            Act::Verify(tag) => run!(verify_tag, tag),
            Act::DeleteTag(tag) => run!(delete_tag, tag),
            Act::DeleteRemoteTag(tag) => run!(delete_remote_tag, tag),
        }
    }

    fn start_creating(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.creating.take().is_some() {
            cx.notify();
            return;
        }
        let name = cx.new(|cx| {
            TextField::new("branch-create-name", "New branch name", cx).placeholder("feat/name")
        });
        let submit = cx.subscribe_in(&name, window, |this, _, event, window, cx| {
            if matches!(event, TextFieldEvent::Submitted) {
                this.submit_create(window, cx);
            }
        });
        // The menu gives the focus back before this runs.
        window.focus(&name.focus_handle(cx), cx);
        self.creating = Some(Creating {
            name,
            orphan: false,
            suggesting: false,
            _submit: submit,
        });
        cx.notify();
    }

    fn submit_create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(creating) = &self.creating else {
            return;
        };
        let name = creating.name.read(cx).text().trim().to_string();
        if name.is_empty() {
            return;
        }
        let (orphan, field) = (creating.orphan, creating.name.clone());
        let view = cx.entity();
        self.hands.run(window, cx, async move |hands, cx| {
            if hands.create_branch(name, orphan, cx).await {
                view.update(cx, |this, cx| {
                    // Only the form this came from.
                    this.creating = this.creating.take().filter(|form| form.name != field);
                    cx.notify();
                });
            }
        });
    }

    fn suggest(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(creating) = self.creating.as_mut().filter(|form| !form.suggesting) else {
            return;
        };
        creating.suggesting = true;
        let field = creating.name.clone();
        cx.notify();
        let view = cx.entity();
        self.hands.run(window, cx, async move |hands, cx| {
            let name = hands.suggest_name(cx).await;
            view.update(cx, |this, cx| {
                let form = this.creating.as_mut();
                if let Some(form) = form.filter(|form| form.name == field) {
                    form.suggesting = false;
                    if let Some(name) = name {
                        field.update(cx, |field, cx| field.set_text(&name, cx));
                    }
                    cx.notify();
                }
            });
        });
    }

    fn draw_row(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(window, cx);
        let Some(row) = self.rows.get(at).cloned() else {
            return div().into_any_element();
        };
        let on = self.cursor == Some(at);
        match row {
            Row::Section {
                id,
                label,
                count,
                open,
            } => {
                let kind = self
                    .sections
                    .iter()
                    .find(|section| section.root.id == id)
                    .map(|section| section.kind);
                let shape = match kind {
                    Some(SectionKind::Pinned) => Icon::Star,
                    Some(SectionKind::Remote) => Icon::Cloud,
                    Some(SectionKind::Tags) => Icon::Tag,
                    _ => Icon::GitBranch,
                };
                self.head(at, 0, id, label, count, open, Some(shape), &theme, cx)
            }
            Row::Folder {
                depth,
                id,
                label,
                count,
                open,
            } => self.head(at, depth, id, label, count, open, None, &theme, cx),
            Row::Branch { depth, branch, .. } => self.branch_row(at, depth, branch, on, &theme, cx),
            Row::Tag { tag } => self.tag_row(at, tag, on, &theme, cx),
        }
    }

    #[expect(clippy::too_many_arguments, reason = "the parts of one row")]
    fn head(
        &self,
        at: usize,
        depth: usize,
        id: String,
        label: String,
        count: usize,
        open: bool,
        shape: Option<Icon>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let fold = if open {
            Icon::ChevronDown
        } else {
            Icon::ChevronRight
        };
        let name = format!("{label} ({count})");
        self.frame(at, row_id("branch-group", &id), name, false, theme)
            .aria_expanded(open)
            .h(px(26.))
            .pl(px(8. + depth as f32 * 12.))
            .text_color(theme.muted)
            .text_size(TEXT_META)
            .child(icon(fold, px(12.), theme.muted))
            .children(shape.map(|shape| icon(shape, px(12.), theme.muted)))
            .child(div().min_w_0().truncate().child(self.marked(&label, theme)))
            .child(div().flex_none().child(format!("({count})")))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.cursor = Some(at);
                this.toggle(&id, cx);
            }))
            .into_any_element()
    }

    fn frame(
        &self,
        at: usize,
        id: SharedString,
        label: String,
        selected: bool,
        theme: &Theme,
    ) -> Stateful<gpui::Div> {
        let on = self.cursor == Some(at);
        let over = theme.hover;
        let name = id.to_string();
        div()
            .id(id)
            .debug_selector(move || name)
            .role(Role::TreeItem)
            .aria_label(label)
            .aria_selected(selected)
            .w_full()
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(6.))
            .pr(px(4.))
            .rounded(px(8.))
            .border_1()
            .border_color(if on {
                theme.accent.opacity(0.6)
            } else {
                gpui::transparent_black()
            })
            .cursor_pointer()
            .when(selected, |this| this.bg(theme.selection))
            .when(!selected, |this| this.hover(move |style| style.bg(over)))
    }

    /// A name with the letters the filter found in the accent colour.
    fn marked(&self, text: &str, theme: &Theme) -> StyledText {
        let style = HighlightStyle {
            color: Some(theme.accent),
            font_weight: Some(FontWeight::BOLD),
            ..Default::default()
        };
        let found = rows::matches(text, &self.query);
        StyledText::new(text.to_string())
            .with_highlights(found.into_iter().map(|range| (range, style)))
    }

    fn branch_row(
        &self,
        at: usize,
        depth: usize,
        index: usize,
        _: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let repo = self.hands.repo.read(cx);
        let Some(info) = repo.branch_list().get(index) else {
            return div().into_any_element();
        };
        let branch = &self.branches[index];
        let now = now_seconds();
        let stale = is_stale(info.last_commit_timestamp, now as f64);
        let pr = repo.pull_request(info, &repo.pull_scope());
        let selected = info.is_current || self.shown.as_deref() == Some(&info.name);
        let state = health(info, now, STALE_DAYS);
        let hint = tooltip::branch(info, pr, now);

        let name = div()
            .min_w_0()
            .truncate()
            .when(info.is_current, |this| {
                this.font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.accent)
            })
            .child(self.marked(leaf_name(branch), theme));
        let words = div()
            .flex()
            .min_w_0()
            .items_center()
            .gap(px(5.))
            .child(name)
            .children(
                info.is_default
                    .then(|| badge("default", theme.muted, theme)),
            )
            .children(info.is_gone.then(|| badge("gone", theme.warn, theme)))
            .children(
                (stale && self.layout == RowLayout::One).then(|| badge("stale", theme.warn, theme)),
            );

        let mut numbers: Vec<AnyElement> = Vec::new();
        let missing = info.additions == 0
            && info.deletions == 0
            && info.commits_ahead_of_base == 0
            && !info.is_current
            && !info.is_default;
        if let Some(pr) = pr {
            let (_, tone) = pull_request::checks(pr);
            numbers.push(ink(format!("#{}", pr.number), tone.ink(theme)).into_any_element());
        }
        if missing && repo.stats_failed() {
            numbers.push(
                ink("?", theme.warn)
                    .id(row_id("branch-stats-failed", at))
                    .tooltip(tip("Churn unavailable (stats failed)"))
                    .into_any_element(),
            );
        } else if missing && repo.stats_pending() {
            numbers.push(ink("…", theme.muted).into_any_element());
        }
        numbers.extend(
            churn(info.additions, info.deletions, theme).map(IntoElement::into_any_element),
        );
        if info.is_current {
            let sum = crate::model::files::summarize(repo.status_list());
            if let Some(churn) = churn(sum.additions, sum.deletions, theme) {
                numbers.push(ink("wt", theme.muted).into_any_element());
                numbers.push(churn.into_any_element());
            }
        }
        if info.files_changed > 0 {
            let files = div()
                .flex()
                .items_center()
                .gap(px(2.))
                .child(icon(Icon::FileDiff, px(9.), theme.muted))
                .child(info.files_changed.to_string());
            numbers.push(files.into_any_element());
        }
        if info.ahead_count > 0 {
            numbers.push(ink(format!("↑{}", info.ahead_count), theme.ok).into_any_element());
        }
        if info.behind_count > 0 {
            numbers.push(ink(format!("↓{}", info.behind_count), theme.warn).into_any_element());
        }
        if info.commits_ahead_of_base > 0 && !info.is_current {
            let text = format!("+{}", info.commits_ahead_of_base);
            numbers.push(ink(text, theme.muted).into_any_element());
        }
        let numbers = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(5.))
            .text_size(TEXT_MICRO)
            .text_color(theme.muted)
            .children(numbers);

        let age = || {
            let mut text = match info.last_commit_timestamp {
                0 => String::new(),
                at => relative_time(at, now),
            };
            let author = info.last_author.trim();
            if !author.is_empty() {
                if !text.is_empty() {
                    text.push_str(" · ");
                }
                text.push_str(author);
            }
            div()
                .min_w_0()
                .truncate()
                .text_size(TEXT_MICRO)
                .text_color(if stale { theme.warn } else { theme.muted })
                .child(text)
        };
        let glyph = icon(
            Icon::GitBranch,
            px(13.),
            if info.is_current {
                theme.accent
            } else {
                theme.muted
            },
        );
        let (height, body) = match self.layout {
            RowLayout::One => (
                28.,
                div().flex_1().min_w_0().flex().gap(px(6.)).child(words),
            ),
            RowLayout::Two => (
                42.,
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(words)
                    .child(
                        div()
                            .flex()
                            .min_w_0()
                            .gap(px(6.))
                            .child(numbers)
                            .child(age()),
                    ),
            ),
            RowLayout::Three => (
                58.,
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .child(words)
                    .child(numbers)
                    .child(age()),
            ),
        };
        let one_line = (self.layout == RowLayout::One).then(|| {
            // The body took the numbers in the other layouts.
            div()
                .flex()
                .flex_none()
                .gap(px(5.))
                .text_size(TEXT_MICRO)
                .children(
                    (info.ahead_count > 0).then(|| ink(format!("↑{}", info.ahead_count), theme.ok)),
                )
                .children(
                    (info.behind_count > 0)
                        .then(|| ink(format!("↓{}", info.behind_count), theme.warn)),
                )
                .children(churn(info.additions, info.deletions, theme))
        });
        let pinned = self.pins.contains(&info.name).then(|| {
            let name = info.name.clone();
            icon_button(
                row_id("branch-unpin", at),
                Icon::Star,
                "Unpin branch",
                theme,
            )
            .tab_stop(false)
            .size(px(18.))
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.toggle_pin(&name, cx);
            }))
        });
        let copied = info.name.clone();
        let hands = self.hands.clone();
        let quiet = |this: Stateful<gpui::Div>| {
            this.tab_stop(false)
                .size(px(20.))
                .opacity(0.35)
                .group_hover("branch-row", |style| style.opacity(1.))
        };
        let name = info.name.clone();
        let local = local_name(info).to_string();
        let label = hint.replace('\n', ". ");
        let dotted = state.needs_attention().then(|| {
            dot(state.tone().ink(theme))
                .id(row_id("branch-health", at))
                .tooltip(tip(format!("{}: {}", state.title, state.detail)))
        });
        self.frame(at, row_id("branch-row", at), label, selected, theme)
            .group("branch-row")
            .h(px(height))
            .pl(px(8. + depth as f32 * 12.))
            .tooltip(tip(hint))
            .children(pinned)
            .child(glyph)
            .child(body)
            .children(one_line)
            .children(dotted)
            .child(
                quiet(icon_button(
                    row_id("branch-copy", at),
                    Icon::Copy,
                    format!("Copy branch name {copied}"),
                    theme,
                ))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    hands.copy(&copied, cx);
                }),
            )
            .child(
                quiet(icon_button(
                    row_id("branch-more", at),
                    Icon::MoreHorizontal,
                    "Branch actions",
                    theme,
                ))
                .on_click(cx.listener(
                    move |this, event: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        this.open_menu(at, event.position(), window, cx);
                    },
                )),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.open_menu(at, event.position, window, cx);
                }),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.cursor = Some(at);
                this.select_ref(&name, cx);
                if event.click_count() == 2 {
                    this.check_out(local.clone(), window, cx);
                }
            }))
            .into_any_element()
    }

    fn tag_row(
        &self,
        at: usize,
        index: usize,
        _: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let repo = self.hands.repo.read(cx);
        let Some(tag) = repo.tag_list().get(index) else {
            return div().into_any_element();
        };
        let signature = if repo.is_verifying(&tag.name) {
            Some(ink("Checking…", theme.muted).into_any_element())
        } else {
            repo.signature(&tag.name).map(|check| {
                let (text, good) = signature_label(Some(check));
                let (shape, color) = if good {
                    (Icon::ShieldCheck, theme.ok)
                } else {
                    (Icon::ShieldAlert, theme.muted)
                };
                let mut hint = text.to_string();
                if !check.signer.is_empty() {
                    hint.push_str(&format!(" ({})", check.signer));
                }
                if !check.key.is_empty() {
                    hint.push_str(&format!(" · {}", check.key));
                }
                div()
                    .id(row_id("tag-signature", at))
                    .debug_selector(move || format!("tag-signature-{at}"))
                    .flex()
                    .flex_none()
                    .gap(px(3.))
                    .text_color(color)
                    .child(icon(shape, px(11.), color))
                    .child(text)
                    .tooltip(tip(hint))
                    .into_any_element()
            })
        };
        let ahead = (tag.compared_to.is_some() && tag.commits_ahead_of_base > 0)
            .then(|| ink(format!("+{}", tag.commits_ahead_of_base), theme.muted));
        let hint = tooltip::tag(tag);
        let name = tag.name.clone();
        let selected = self.shown.as_deref() == Some(&tag.name);
        let id = row_id("branch-row", at);
        self.frame(at, id, hint.replace('\n', ". "), selected, theme)
            .h(px(28.))
            .pl(px(8.))
            .tooltip(tip(hint))
            .child(icon(Icon::Tag, px(12.), theme.muted))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(self.marked(&tag.name, theme)),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap(px(5.))
                    .text_size(TEXT_MICRO)
                    .children(signature)
                    .children(ahead),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.open_menu(at, event.position, window, cx);
                }),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.cursor = Some(at);
                this.select_ref(&name, cx);
            }))
            .into_any_element()
    }

    fn toolbar(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let repo = self.hands.repo.read(cx);
        let locate = match repo.current() {
            Some(_) => icon_button(
                "branch-locate",
                Icon::Crosshair,
                "Locate checked-out branch",
                theme,
            )
            .on_click(cx.listener(|this, _, _, cx| this.locate(cx))),
            None => disabled_button(
                "branch-locate",
                "Locate",
                "No branch is checked out.",
                theme,
            ),
        };
        let fold = rows::offers_expand(&self.sections, &self.folds).map(|expand| {
            let (shape, label) = if expand {
                (Icon::ChevronsUpDown, "Expand all folders")
            } else {
                (Icon::ChevronsDownUp, "Collapse all folders")
            };
            icon_button("branch-fold", shape, label, theme).on_click(cx.listener(
                move |this, _, _, cx| {
                    rows::fold_all(&this.sections, &mut this.folds, expand);
                    this.rebuild(cx);
                },
            ))
        });
        let has_repo = repo.path().is_some();
        let count = repo.branch_list().len();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(2.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .child(format!("Branches ({count})")),
            )
            .when(has_repo, |this| {
                this.child(locate)
                    .children(fold)
                    .child(
                        icon_button("branch-create", Icon::Plus, "Create branch", theme).on_click(
                            cx.listener(|this, event: &ClickEvent, window, cx| {
                                let entries = vec![
                                    MenuEntry::new("Branch", Act::Create).icon(Icon::GitBranch),
                                    MenuEntry::new("Tag", Act::CreateTag).icon(Icon::Tag),
                                ];
                                this.show_menu("Create", entries, event.position(), window, cx);
                            }),
                        ),
                    )
                    .child(
                        icon_button(
                            "branch-cleanup",
                            Icon::Sparkles,
                            "Clean stale branches",
                            theme,
                        )
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(OpenDialog::Cleanup))),
                    )
                    .child(
                        button("branch-merge", "Merge…", Tone::Neutral, theme)
                            .aria_label("Merge branches")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let target = this.hands.repo.read(cx).current();
                                cx.emit(OpenDialog::Merge(MergeRequest {
                                    target: target.map(|branch| branch.name.clone()),
                                    source_ref: String::new(),
                                    mode: MergeMode::Default,
                                }));
                            })),
                    )
            })
    }

    fn create_form(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let form = self.creating.as_ref()?;
        let suggest = if form.suggesting {
            disabled_button(
                "branch-suggest",
                "Suggesting…",
                "A name is on its way.",
                theme,
            )
            .into_any_element()
        } else {
            icon_button(
                "branch-suggest",
                Icon::Sparkles,
                "Suggest branch name",
                theme,
            )
            .on_click(cx.listener(|this, _, window, cx| this.suggest(window, cx)))
            .into_any_element()
        };
        let orphan = form.orphan;
        Some(
            div()
                .flex()
                .flex_none()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .flex()
                        .gap(px(4.))
                        .items_center()
                        .child(div().flex_1().min_w_0().child(form.name.clone()))
                        .child(suggest)
                        .child(
                            button("branch-create-submit", "Create", Tone::Primary, theme)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.submit_create(window, cx);
                                })),
                        ),
                )
                .child(
                    checkbox("branch-orphan", "Orphan", Some(orphan), theme)
                        .aria_label("Create orphan branch")
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(form) = &mut this.creating {
                                form.orphan = !form.orphan;
                                cx.notify();
                            }
                        })),
                )
                .into_any_element(),
        )
    }

    fn chips(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let now = now_seconds() as f64;
        let count = |tab| count_in(tab, &self.branches, &self.pins, now);
        let pinned = self
            .sections
            .iter()
            .find(|section| section.kind == SectionKind::Pinned)
            .map_or(0, Section::count);
        let mut tabs = vec![
            ("branch-tab-all", "All".to_string(), Tab::All),
            (
                "branch-tab-local",
                format!("Local ({})", count(Tab::Local)),
                Tab::Local,
            ),
            (
                "branch-tab-remote",
                format!("Remote ({})", count(Tab::Remote)),
                Tab::Remote,
            ),
        ];
        if pinned > 0 || self.tab == Tab::Pinned {
            tabs.push((
                "branch-tab-pinned",
                format!("Pinned ({pinned})"),
                Tab::Pinned,
            ));
        }
        tabs.push((
            "branch-tab-active",
            format!("Active ({})", count(Tab::Active)),
            Tab::Active,
        ));
        tabs.push((
            "branch-tab-stale",
            format!("Stale ({})", count(Tab::Stale)),
            Tab::Stale,
        ));
        div()
            .flex()
            .flex_none()
            .flex_wrap()
            .gap(px(4.))
            .children(tabs.into_iter().map(|(id, label, tab)| {
                toggle_chip(id, label, self.tab == tab, theme)
                    .on_click(cx.listener(move |this, _, _, cx| this.set_tab(tab, cx)))
            }))
    }

    fn body(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let repo = self.hands.repo.read(cx);
        let busy = repo.branches.is_loading();
        let retry = |id, label| {
            let hands = self.hands.clone();
            button(id, label, Tone::Neutral, theme)
                .on_click(move |_, _, cx| hands.repo.update(cx, |repo, cx| repo.refresh(cx)))
        };
        if self.rows.is_empty() {
            return match repo.branches.error() {
                Some(why) if !busy => failure(
                    "branches-failed",
                    "Branches unavailable",
                    repo.git_problem().unwrap_or(why),
                    retry("branches-retry", "Try again"),
                    theme,
                )
                .into_any_element(),
                _ if busy && repo.branches.value().is_none() => {
                    loading("branches-loading", "Loading branches…", theme, cx).into_any_element()
                }
                _ => {
                    let query = self.query.trim();
                    let title = if query.is_empty() {
                        "No branches found".to_string()
                    } else {
                        format!("No branches match \"{query}\"")
                    };
                    empty("branches-empty", title, "", theme).into_any_element()
                }
            };
        }
        let stale = (repo.branches.error().is_some() && !busy).then(|| {
            notice(
                "branches-stale",
                "Status stale: the last read failed, so this list may be out of date.",
                Tone::Warn,
                theme,
            )
            .child(retry("branches-retry", "Refresh"))
        });
        let focused = theme.accent;
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(4.))
            .children(stale)
            .child(
                div()
                    .id("branch-list")
                    .debug_selector(|| "branch-list".into())
                    .key_context(LIST)
                    .track_focus(&self.focus)
                    .tab_stop(true)
                    .role(Role::Tree)
                    .aria_label("Branches")
                    .flex_1()
                    .min_h_0()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(gpui::transparent_black())
                    .focus_visible(move |style| style.border_color(focused))
                    .on_action(cx.listener(|this, _: &Up, _, cx| {
                        this.go(this.cursor.map_or(0, |at| at.saturating_sub(1)), cx);
                    }))
                    .on_action(cx.listener(|this, _: &Down, _, cx| {
                        this.go(this.cursor.map_or(0, |at| at + 1), cx);
                    }))
                    .on_action(cx.listener(|this, _: &First, _, cx| this.go(0, cx)))
                    .on_action(cx.listener(|this, _: &Last, _, cx| this.go(usize::MAX, cx)))
                    .on_action(cx.listener(|this, _: &Open, _, cx| this.open_row(cx)))
                    .on_action(cx.listener(|this, _: &Unfold, _, cx| this.fold(true, cx)))
                    .on_action(cx.listener(|this, _: &Fold, _, cx| this.fold(false, cx)))
                    .on_action(cx.listener(|this, _: &CheckOut, window, cx| {
                        if let Some(Row::Branch { branch, .. }) = this.here() {
                            if let Some(branch) = this.info(branch, cx) {
                                let name = local_name(branch).to_string();
                                this.check_out(name, window, cx);
                            }
                        }
                    }))
                    .on_action(cx.listener(|this, _: &TogglePin, _, cx| {
                        if let Some(Row::Branch { branch, .. }) = this.here() {
                            let name = this.branches[branch].name.clone();
                            this.toggle_pin(&name, cx);
                        }
                    }))
                    .on_action(cx.listener(|this, _: &ShowMenu, window, cx| {
                        if let Some(at) = this.cursor {
                            let bounds = this.state.bounds_for_item(at);
                            let at_point =
                                bounds.map_or_else(Default::default, |b| b.bottom_left());
                            this.open_menu(at, at_point, window, cx);
                        }
                    }))
                    .child(
                        list(
                            self.state.clone(),
                            cx.processor(|this, at, window, cx| this.draw_row(at, window, cx)),
                        )
                        .size_full(),
                    ),
            )
            .into_any_element()
    }
}

fn tag_menu(tag: TagInfo) -> Vec<MenuEntry<Act>> {
    let name = || tag.name.clone();
    vec![
        MenuEntry::new("Checkout (detached)", Act::Detach(name())).icon(Icon::GitBranch),
        MenuEntry::new("Filter history", Act::Filter(name())).icon(Icon::Tag),
        MenuEntry::new("Push tag…", Act::PushTag(tag.clone())).icon(Icon::Upload),
        MenuEntry::new("Verify signature", Act::Verify(name())).icon(Icon::ShieldCheck),
        MenuEntry::new("Copy name", Act::Copy(name())).icon(Icon::Copy),
        MenuEntry::new("Delete…", Act::DeleteTag(tag.clone()))
            .icon(Icon::Trash2)
            .danger()
            .apart(),
        MenuEntry::new("Delete from remote…", Act::DeleteRemoteTag(tag.clone()))
            .icon(Icon::Trash2)
            .danger(),
    ]
}

impl Render for BranchList {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let repo = self.hands.repo.read(cx);
        let tags = if repo.tags.error().is_some() {
            let text = "The tag list couldn't be read, so this may not be complete.";
            Some(remark(Icon::AlertTriangle, text, Tone::Warn, &theme))
        } else if repo.tags.value().is_some_and(|tags| tags.truncated) {
            let text = format!(
                "Showing the newest {}. Older tags exist and are not listed.",
                plural(repo.tag_list().len(), "tag", "tags")
            );
            Some(remark(Icon::AlertTriangle, text, Tone::Warn, &theme))
        } else {
            None
        };
        let clear = (!self.search.read(cx).is_empty()).then(|| {
            icon_button(
                "branch-filter-clear",
                Icon::X,
                "Clear branch filter",
                &theme,
            )
            .on_click(cx.listener(|this, _, _, cx| this.clear_filter(cx)))
        });
        div()
            .id("branches")
            .key_context(PANE)
            .role(Role::Region)
            .aria_label("Branches")
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(6.))
            .on_action(cx.listener(|this, _: &ClearFilter, _, cx| {
                if this.search.read(cx).is_empty() {
                    cx.propagate();
                } else {
                    this.clear_filter(cx);
                }
            }))
            .child(self.toolbar(&theme, cx))
            .children(tags.map(|tags| {
                tags.id("branch-tags-notice")
                    .debug_selector(|| "branch-tags-notice".into())
            }))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap(px(4.))
                    .items_center()
                    .child(div().flex_1().min_w_0().child(self.search.clone()))
                    .children(clear),
            )
            .child(self.chips(&theme, cx))
            .children(self.create_form(&theme, cx))
            .child(self.body(&theme, cx))
            .children(self.menu.draw())
    }
}
