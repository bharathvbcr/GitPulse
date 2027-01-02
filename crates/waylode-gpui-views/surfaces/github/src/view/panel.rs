// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! One repository on GitHub: what is read, when, and what it opens.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    prelude::*, px, App, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyDownEvent,
    ListAlignment, ListOffset, ListState, Subscription, Task, Window,
};
use waylode_gpui_views::kit::event::SurfaceEvent;
use waylode_gpui_views::kit::format::{now_seconds, relative_time};
use waylode_gpui_views::kit::load::Turn;
use waylode_gpui_views::kit::{Load, Prefs, TextField, TextFieldEvent};

use super::create::{CreateForm, Place};
use super::desk::{field_text, Desk, Link, Seat, Word};
use super::firebase::FirebaseView;
use super::forge::ForgeModal;
use super::inbox::Inbox;
use super::issues::{self, IssuesView};
use super::local::{outgoing, LocalChecks};
use super::orchestrate::Orchestration;
use super::pull::{Around, PullView};
use super::releases::{self, ReleasesView};
use super::runs::{self, RunsView, WorkflowsView};
use super::GitHubEvent;
use crate::backend::GitHubBackend;
use crate::model::actions::{describe_worktree, elsewhere_notice, repository_ref, with_verdict};
use crate::model::lists::{
    direct_number, filter_pull_requests, merge_context, merge_pages, query_needs_github,
    refresh_first_page, search_request, sort_by_risk, Facet,
};
use crate::model::merge::{MergeOrder, OrderRead};
use crate::model::stack::{group_by_stack, stack_index, DetailTab, OpenDetail, Placement};
use crate::model::text::failure;
use crate::wire::{
    BranchInfo, ForgeKind, ForgeRepoRef, GitHubContext, GitHubWriteTarget, PrOrderReport, PrState,
    PrTriageBatchEntry, PrTriageBatchItemInput, PullRequestInfo, PullRequestSearch,
    WorkflowRunInfo,
};

pub(super) const PAGE: usize = 50;
/// How often the page looks at GitHub on its own, in turns of [`TICK`].
const TICKS: u32 = 2;
const TICK: Duration = Duration::from_secs(30);
/// Narrower than this, the side column goes under the list.
pub(super) const WIDE: f32 = 880.;

/// One row of the list, with its place in a stack.
pub(super) struct Row {
    pub pr: PullRequestInfo,
    pub depth: usize,
    pub parent: Option<u64>,
    pub position: usize,
    pub size: usize,
}

/// The rows of a state other than what the first read holds.
pub(super) struct Pages {
    state: PrState,
    items: Vec<PullRequestInfo>,
    next: bool,
    cursor: Option<String>,
    total: Option<u64>,
    extra: bool,
}

pub(super) struct Found {
    query: String,
    state: PrState,
    pub answer: PullRequestSearch,
}

/// A pull request that is open on the page.
pub(super) struct Opened {
    number: u64,
    pub view: Entity<PullView>,
    /// What the list said of it, to see when it says something else.
    seen: String,
    _heard: [Subscription; 2],
}

/// The parts that belong to one GitHub repository. They go with it.
pub(super) struct Sections {
    pub orchestration: Entity<Orchestration>,
    pub issues: Entity<IssuesView>,
    pub workflows: Entity<WorkflowsView>,
    pub runs: Entity<RunsView>,
    pub releases: Entity<ReleasesView>,
    _heard: Vec<Subscription>,
}

/// A checkout that is being made for a pull request.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Checkout {
    InPlace(u64),
    Worktree(u64),
}

/// The GitHub page of one repository. The host makes another for another
/// repository.
pub struct GitHubView {
    pub(super) desk: Desk<Self>,
    pub(super) focus: FocusHandle,
    active: bool,
    pub(super) wide: bool,
    // What GitHub said.
    pub(super) context: Option<Rc<GitHubContext>>,
    context_turn: Turn,
    pub(super) loading: bool,
    quiet: bool,
    /// Counts the GitHub repositories shown here, to drop answers for another.
    epoch: u64,
    pub(super) fetched_at: Option<i64>,
    pub(super) listed_at: Option<i64>,
    pub(super) background_error: Option<String>,
    pub(super) said: Option<String>,
    pub(super) problem: Option<String>,
    /// Said once the read that a change asked for is done.
    say_after: Option<String>,
    pub(super) choosing_remote: bool,
    target: Option<GitHubWriteTarget>,
    target_of: String,
    pub(super) forge: Option<ForgeRepoRef>,
    pub(super) branches: Load<Vec<BranchInfo>>,
    branches_turn: Turn,
    // The list.
    pub(super) state: PrState,
    pages: Option<Pages>,
    page_turn: Turn,
    pub(super) paging: bool,
    pub(super) state_loading: bool,
    pub(super) page_error: Option<String>,
    pub(super) query: Entity<TextField>,
    /// What the filter field holds.
    pub(super) typed: String,
    found: Option<Found>,
    search_turn: Turn,
    pub(super) searching: bool,
    pub(super) search_error: Option<String>,
    pub(super) facet: Facet,
    pub(super) by_risk: bool,
    pub(super) grouped: bool,
    pub(super) rows: Vec<Row>,
    pub(super) list: ListState,
    row_focus: HashMap<u64, FocusHandle>,
    triage: HashMap<(u64, String), PrTriageBatchEntry>,
    triage_asked: HashSet<(u64, String)>,
    order: MergeOrder,
    pub(super) order_now: Option<Rc<PrOrderReport>>,
    /// The runs of one read, kept so that the same read gives the same list.
    runs_now: Option<(Rc<GitHubContext>, Rc<Vec<WorkflowRunInfo>>)>,
    // What is open.
    pub(super) placement: Placement,
    pub(super) row: Option<Opened>,
    pub(super) pin: Option<Opened>,
    pub(super) pin_focus: FocusHandle,
    /// Goes up when a person reads again, for a pull request no list holds.
    reads: u64,
    pub(super) checkout: Option<Checkout>,
    pub(super) create: Option<(Entity<CreateForm>, Subscription)>,
    pub(super) modal: Option<(Entity<ForgeModal>, Subscription)>,
    pub(super) in_inbox: bool,
    pub(super) inbox: Entity<Inbox>,
    pub(super) local: Entity<LocalChecks>,
    pub(super) firebase: Entity<FirebaseView>,
    pub(super) sections: Sections,
    _ticks: Task<()>,
    _heard: Vec<Subscription>,
}

impl EventEmitter<Word> for GitHubView {}
impl EventEmitter<GitHubEvent> for GitHubView {}

impl Seat for GitHubView {
    fn desk(&mut self) -> &mut Desk<Self> {
        &mut self.desk
    }
}

impl Focusable for GitHubView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

fn listen<V: Seat>(
    view: &Entity<V>,
    window: &mut Window,
    cx: &mut Context<GitHubView>,
) -> Subscription {
    cx.subscribe_in(view, window, |this, _, word: &Word, window, cx| {
        this.hear_word(word.clone(), window, cx)
    })
}

impl Sections {
    fn new(link: &Link, window: &mut Window, cx: &mut Context<GitHubView>) -> Self {
        let orchestration = cx.new(|cx| Orchestration::new(link.clone(), window, cx));
        let issues = cx.new(|cx| IssuesView::new(link.clone(), window, cx));
        let workflows = cx.new(|cx| WorkflowsView::new(link.clone(), window, cx));
        let runs = cx.new(|_| RunsView::new(link.clone()));
        let releases = cx.new(|cx| ReleasesView::new(link.clone(), window, cx));
        let heard = vec![
            listen(&orchestration, window, cx),
            listen(&issues, window, cx),
            listen(&workflows, window, cx),
            listen(&runs, window, cx),
            listen(&releases, window, cx),
        ];
        Self {
            orchestration,
            issues,
            workflows,
            runs,
            releases,
            _heard: heard,
        }
    }
}

impl GitHubView {
    pub fn new(
        backend: Arc<dyn GitHubBackend>,
        prefs: Arc<dyn Prefs>,
        repo: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let link = Link {
            backend,
            prefs,
            repo: repo.to_string_lossy().into_owned(),
        };
        let query = cx.new(|cx| {
            TextField::new("pr-filter", "Filter pull requests", cx)
                .placeholder("Filter by #number, title, branch, author:, label:, or @me")
        });
        let inbox = cx.new(|_| Inbox::new(link.clone()));
        let local = cx.new(|_| LocalChecks::new(link.clone()));
        let firebase = cx.new(|cx| FirebaseView::new(link.clone(), window, cx));
        let sections = Sections::new(&link, window, cx);
        let heard = vec![
            cx.subscribe_self(|_, word: &Word, cx| {
                if let Word::Out(event) = word {
                    cx.emit(event.clone());
                }
            }),
            cx.subscribe_in(
                &query,
                window,
                |this, field, event, window, cx| match event {
                    TextFieldEvent::Changed => {
                        let typed = field_text(field, cx);
                        if this.typed != typed {
                            this.typed = typed;
                            this.apply(window, cx);
                        }
                    }
                    TextFieldEvent::Submitted => this.submit_query(window, cx),
                    TextFieldEvent::Blurred => {}
                },
            ),
            listen(&inbox, window, cx),
            listen(&local, window, cx),
            listen(&firebase, window, cx),
            // The header says what these two are doing.
            cx.observe(&local, |_, _, cx| cx.notify()),
            cx.observe(&inbox, |_, _, cx| cx.notify()),
        ];
        let ticks = cx.spawn_in(window, async move |this, cx| {
            let mut ticks = 0u32;
            loop {
                cx.background_executor().timer(TICK).await;
                ticks = ticks.wrapping_add(1);
                let gone = this.update_in(cx, |this, window, cx| {
                    if this.active {
                        // The ages on the page move on.
                        cx.notify();
                        if ticks.is_multiple_of(TICKS) {
                            this.refresh_quietly(window, cx);
                        }
                    }
                });
                if gone.is_err() {
                    return;
                }
            }
        });
        let mut view = Self {
            desk: Desk::new(link),
            focus: cx.focus_handle(),
            active: true,
            wide: true,
            context: None,
            context_turn: Turn::default(),
            loading: false,
            quiet: false,
            epoch: 0,
            fetched_at: None,
            listed_at: None,
            background_error: None,
            said: None,
            problem: None,
            say_after: None,
            choosing_remote: false,
            target: None,
            target_of: String::new(),
            forge: None,
            branches: Load::Idle,
            branches_turn: Turn::default(),
            state: PrState::Open,
            pages: None,
            page_turn: Turn::default(),
            paging: false,
            state_loading: false,
            page_error: None,
            query,
            typed: String::new(),
            found: None,
            search_turn: Turn::default(),
            searching: false,
            search_error: None,
            facet: Facet::All,
            by_risk: false,
            grouped: false,
            rows: Vec::new(),
            list: ListState::new(FIXED, ListAlignment::Top, px(400.)),
            row_focus: HashMap::new(),
            triage: HashMap::new(),
            triage_asked: HashSet::new(),
            order: MergeOrder::default(),
            order_now: None,
            runs_now: None,
            placement: Placement::default(),
            row: None,
            pin: None,
            pin_focus: cx.focus_handle(),
            reads: 0,
            checkout: None,
            create: None,
            modal: None,
            in_inbox: false,
            inbox,
            local,
            firebase,
            sections,
            _ticks: ticks,
            _heard: heard,
        };
        view.load(window, cx);
        view.read_branches(window, cx);
        // Without it the page still works; only the banner is missing.
        view.read_in(
            window,
            cx,
            |link| link.backend.forge_discover(&link.repo),
            |this, answer, window, cx| {
                this.forge = answer.ok().flatten();
                this.apply(window, cx);
            },
        );
        view
    }

    // What the host tells.

    /// Whether the page is on screen. Nothing is read on a clock while not.
    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        self.active = active;
        let runs = self.sections.runs.clone();
        runs.update(cx, |runs, cx| runs.set_active(active, cx));
        let firebase = self.firebase.clone();
        firebase.update(cx, |view, cx| view.set_active(active, cx));
    }

    /// The repositories open in the app, for the inbox.
    pub fn set_open_checkouts(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        let paths = paths.iter().map(|p| p.to_string_lossy().into_owned());
        let paths = paths.collect();
        self.inbox.update(cx, |inbox, _| inbox.set_open(paths));
    }

    /// The checkout moved: another branch, a commit, a push.
    pub fn checkout_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.read_branches(window, cx);
    }

    /// The task board changed.
    pub fn tasks_changed(&mut self, cx: &mut Context<Self>) {
        let issues = self.sections.issues.clone();
        issues.update(cx, |issues, cx| issues.read_tasks(cx));
    }

    /// Opens a pull request, in its row or above the list.
    pub fn show_pull_request(
        &mut self,
        number: u64,
        tab: DetailTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.in_inbox = false;
        let listed = self.listed().iter().any(|pr| pr.number == number);
        self.placement = self.placement.reveal(number, tab, listed);
        let in_row = self.placement.row.is_some_and(|row| row.number == number);
        if in_row && !self.rows.iter().any(|row| row.pr.number == number) {
            self.clear_filter(window, cx);
        }
        self.apply(window, cx);
        let pinned = self.placement.pin.is_some_and(|pin| pin.number == number);
        let opened = if pinned { &self.pin } else { &self.row };
        if let Some(opened) = opened {
            let view = opened.view.clone();
            view.update(cx, |view, cx| view.select_tab(tab, window, cx));
        }
        if pinned {
            self.list.scroll_to(ListOffset::default());
            window.focus(&self.pin_focus, cx);
        } else {
            self.go_to_row(number, window, cx);
        }
    }

    // What the page knows.

    pub(super) fn shown(&self) -> Option<&GitHubContext> {
        self.context.as_deref().filter(|c| c.error.is_none())
    }

    fn pages(&self) -> Option<&Pages> {
        self.pages
            .as_ref()
            .filter(|pages| pages.state == self.state)
    }

    /// The rows loaded for the picked state.
    pub(super) fn loaded(&self) -> &[PullRequestInfo] {
        match (self.pages(), &self.context) {
            (Some(pages), _) => &pages.items,
            (None, Some(context)) => &context.pull_requests,
            (None, None) => &[],
        }
    }

    pub(super) fn has_next(&self) -> bool {
        match self.pages() {
            Some(pages) => pages.next,
            None => self.context.as_ref().is_some_and(|c| c.prs_truncated),
        }
    }

    pub(super) fn cursor(&self) -> Option<String> {
        match self.pages() {
            Some(pages) => pages.cursor.clone(),
            None => self.context.as_ref()?.prs_end_cursor.clone(),
        }
    }

    pub(super) fn total(&self) -> Option<u64> {
        match self.pages() {
            Some(pages) => pages.total,
            None => self.context.as_ref()?.prs_total_count,
        }
    }

    pub(super) fn has_extra_pages(&self) -> bool {
        self.pages().is_some_and(|pages| pages.extra)
    }

    /// The answer of GitHub's search, while the query it was for is on screen.
    pub(super) fn found(&self) -> Option<&Found> {
        let found = self.found.as_ref()?;
        (found.query == self.typed.trim() && found.state == self.state).then_some(found)
    }

    pub(super) fn listed(&self) -> &[PullRequestInfo] {
        match self.found() {
            Some(found) => &found.answer.pull_requests,
            None => self.loaded(),
        }
    }

    pub(super) fn listed_is(&self, number: u64) -> bool {
        self.listed().iter().any(|pr| pr.number == number)
    }

    /// The pull request a typed number names, when the list does not hold it.
    pub(super) fn direct(&self) -> Option<u64> {
        let number = direct_number(&self.typed)?;
        let loaded = self.loaded().iter().any(|pr| pr.number == number);
        (!loaded).then_some(number)
    }

    pub(super) fn is_on_github(&self) -> bool {
        let forge = self.forge.as_ref();
        forge.is_none_or(|forge| forge.kind == ForgeKind::GitHub)
    }

    pub(super) fn can_search(&self) -> bool {
        !self.typed.trim().is_empty() && self.found().is_none() && self.is_on_github()
    }

    pub(super) fn is_filtered(&self) -> bool {
        self.facet != Facet::All || !self.typed.trim().is_empty()
    }

    /// The repository the page shows, as the host checks a change against it.
    pub(super) fn repository(&self) -> String {
        match self.context.as_ref().filter(|c| !c.owner.is_empty()) {
            Some(c) => repository_ref(&c.host, &c.owner, &c.repo),
            None => String::new(),
        }
    }

    fn slug(&self) -> String {
        if let Some(c) = self.context.as_ref().filter(|c| !c.owner.is_empty()) {
            return format!("{}/{}", c.owner, c.repo);
        }
        let forge = self.forge.as_ref();
        match forge.filter(|forge| forge.kind == ForgeKind::GitHub) {
            Some(forge) => forge.full_path.clone(),
            None => "this repository".into(),
        }
    }

    pub(super) fn risk(&self, pr: &PullRequestInfo) -> Option<&PrTriageBatchEntry> {
        self.triage.get(&(pr.number, pr.head_oid.clone()))
    }

    fn current(&self) -> Option<&BranchInfo> {
        let all = self.branches.value()?;
        all.iter().find(|b| b.is_current && !b.is_remote)
    }

    pub(super) fn branch(&self) -> Option<String> {
        self.current().map(|branch| branch.name.clone())
    }

    fn known_default(&self) -> Option<String> {
        let all = self.branches.value()?;
        let found = all.iter().find(|b| b.is_default && !b.is_remote);
        found.map(|branch| branch.name.clone())
    }

    pub(super) fn default_branch(&self) -> String {
        self.known_default().unwrap_or_else(|| "main".into())
    }

    /// Why a pull request cannot be changed or checked out now.
    pub(super) fn locked(&self, cx: &App) -> Option<&'static str> {
        if self.checkout.is_some() {
            return Some("A pull request is being checked out");
        }
        let mut open = self.row.iter().chain(&self.pin);
        let busy = open.any(|opened| opened.view.read(cx).is_busy());
        busy.then_some("A pull request is being changed")
    }

    // Reading.

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let turn = self.context_turn.next();
        self.loading = true;
        self.read_in(
            window,
            cx,
            |link| link.backend.context(&link.repo),
            move |this, answer, window, cx| {
                if !this.context_turn.is_current(turn) {
                    return;
                }
                this.loading = false;
                let error = match &answer {
                    Ok(next) => next.error.clone(),
                    Err(why) => Some(why.clone()),
                };
                match (error, answer) {
                    (None, Ok(next)) => {
                        let listed = next.prs_error.is_none();
                        this.show_context(next, window, cx);
                        if this.state == PrState::Open && listed {
                            this.page_turn.next();
                            this.pages = None;
                            this.paging = false;
                            this.page_error = None;
                        }
                        let runs = this.sections.runs.clone();
                        runs.update(cx, |runs, cx| runs.restart(cx));
                    }
                    (Some(why), _) if this.shown().is_some() => {
                        let what = match this.fetched_at {
                            Some(at) => {
                                format!("data fetched {}", relative_time(at, now_seconds()))
                            }
                            None => "the last data read".into(),
                        };
                        let why = failure("refresh", "the remote", &why);
                        this.problem = Some(format!("{why} — showing {what}"));
                    }
                    (Some(_), Ok(next)) => this.context = Some(Rc::new(next)),
                    (error, _) => {
                        this.context = Some(Rc::new(GitHubContext {
                            error,
                            ..GitHubContext::default()
                        }))
                    }
                }
                if let Some(said) = this.say_after.take() {
                    this.said = Some(said);
                }
                this.apply(window, cx);
            },
        );
        cx.notify();
    }

    fn refresh_quietly(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.quiet || self.loading || self.paging {
            return;
        }
        self.quiet = true;
        let turn = self.context_turn.next();
        self.read_in(
            window,
            cx,
            |link| link.backend.context(&link.repo),
            move |this, answer, window, cx| {
                this.quiet = false;
                // The person asked for something newer meanwhile.
                if !this.context_turn.is_current(turn) || this.paging {
                    return;
                }
                let next = match answer {
                    Ok(next) => match &next.error {
                        None => Ok(next),
                        Some(why) => Err(why.clone()),
                    },
                    Err(why) => Err(why),
                };
                match next {
                    Ok(next) => {
                        this.background_error = None;
                        let (first, error) = (next.pull_requests.clone(), next.prs_error.clone());
                        let (more, total) = (next.prs_truncated, next.prs_total_count);
                        this.show_context(next, window, cx);
                        let open = this.pages.as_mut();
                        let open = open.filter(|pages| pages.state == PrState::Open);
                        if let Some(pages) = open.filter(|_| error.is_none()) {
                            if more {
                                pages.items = refresh_first_page(&pages.items, &first);
                                pages.total = total;
                            } else {
                                this.pages = None;
                            }
                        }
                        this.apply(window, cx);
                    }
                    Err(why) => {
                        this.background_error =
                            Some(format!("Couldn't refresh GitHub in the background. {why}"));
                    }
                }
            },
        );
    }

    fn show_context(&mut self, next: GitHubContext, window: &mut Window, cx: &mut Context<Self>) {
        let now = repository_ref(&next.host, &next.owner, &next.repo);
        let before = self.repository();
        if !before.is_empty() && !next.owner.is_empty() && before != now {
            self.drop_remote(window, cx);
        }
        let at = now_seconds();
        self.fetched_at = Some(at);
        if next.prs_error.is_none() {
            self.listed_at = Some(at);
        }
        let held = self.context.as_deref();
        self.context = Some(Rc::new(merge_context(held, next)));
        self.read_target(window, cx);
    }

    /// The checkout works with another GitHub repository now. Nothing of the
    /// last one may stay on screen.
    fn drop_remote(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.epoch += 1;
        self.context = None;
        self.target = None;
        self.target_of.clear();
        self.page_turn.next();
        self.state = PrState::Open;
        self.pages = None;
        self.paging = false;
        self.state_loading = false;
        self.page_error = None;
        self.drop_search();
        self.placement = Placement::default();
        self.row = None;
        self.pin = None;
        self.listed_at = None;
        self.create = None;
        self.triage.clear();
        self.triage_asked.clear();
        self.order = MergeOrder::default();
        self.order_now = None;
        let link = self.desk.link.clone();
        self.sections = Sections::new(&link, window, cx);
        let (runs, active) = (self.sections.runs.clone(), self.active);
        runs.update(cx, |runs, cx| runs.set_active(active, cx));
    }

    fn read_target(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.repository();
        if shown.is_empty() || shown == self.target_of {
            return;
        }
        self.target_of = shown;
        let epoch = self.epoch;
        self.read_in(
            window,
            cx,
            |link| link.backend.write_target(&link.repo),
            move |this, answer, window, cx| {
                if this.epoch == epoch {
                    this.target = answer.ok();
                    this.apply(window, cx);
                }
            },
        );
    }

    fn read_branches(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let turn = self.branches_turn.next();
        self.branches.start();
        self.read_in(
            window,
            cx,
            |link| link.backend.branches(&link.repo),
            move |this, answer, window, cx| {
                if this.branches_turn.is_current(turn) {
                    this.branches.finish(answer);
                    this.apply(window, cx);
                }
            },
        );
    }

    pub(super) fn load_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.said = None;
        self.problem = None;
        self.reads += 1;
        self.triage_asked.clear();
        self.load(window, cx);
        self.read_branches(window, cx);
        let workflows = self.sections.workflows.clone();
        workflows.update(cx, |workflows, cx| workflows.reload(cx));
        if self.state != PrState::Open {
            self.read_page(None, window, cx);
        }
        if self.found().is_some() {
            self.search(window, cx);
        }
    }

    fn reload_then_say(&mut self, said: String, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(row) = self.placement.row {
            self.placement = self.placement.acted(row.number);
        }
        self.load_all(window, cx);
        self.say_after = Some(said);
    }

    pub(super) fn pick_state(
        &mut self,
        state: PrState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if state == self.state {
            return;
        }
        self.page_turn.next();
        self.state = state;
        self.facet = Facet::All;
        self.placement.row = None;
        self.page_error = None;
        self.paging = false;
        self.state_loading = false;
        self.pages = (state != PrState::Open).then(|| Pages {
            state,
            items: Vec::new(),
            next: false,
            cursor: None,
            total: None,
            extra: false,
        });
        if state != PrState::Open {
            self.read_page(None, window, cx);
        }
        self.apply(window, cx);
    }

    fn read_page(&mut self, cursor: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let (turn, state, append) = (self.page_turn.next(), self.state, cursor.is_some());
        self.paging = append;
        self.state_loading = !append;
        self.page_error = None;
        self.read_in(
            window,
            cx,
            move |link| {
                let b = &link.backend;
                let page = b.pr_page(&link.repo, state, cursor.as_deref(), PAGE);
                page.map_err(|why| {
                    let verb = if append { "load more" } else { "load" };
                    let word = super::rows::state_word(state);
                    failure(verb, &format!("{word}pull requests"), &why)
                })
            },
            move |this, answer, window, cx| {
                if !this.page_turn.is_current(turn) {
                    return;
                }
                this.paging = false;
                this.state_loading = false;
                match answer {
                    Ok(page) => {
                        let total = this.total().filter(|_| append);
                        let items = if append {
                            merge_pages(this.loaded(), &page.pull_requests)
                        } else {
                            page.pull_requests
                        };
                        this.pages = Some(Pages {
                            state,
                            items,
                            next: page.has_next_page,
                            cursor: page.end_cursor,
                            total: page.total_count.or(total),
                            extra: append,
                        });
                    }
                    Err(why) => this.page_error = Some(why),
                }
                this.apply(window, cx);
            },
        );
        cx.notify();
    }

    pub(super) fn load_more(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cursor = self.cursor().filter(|_| self.has_next());
        if cursor.is_none() || self.loading || self.paging || self.state_loading {
            return;
        }
        // A quiet read under way would put the older first page back.
        self.context_turn.next();
        self.read_page(cursor, window, cx);
    }

    fn type_query(&mut self, text: &str, cx: &mut Context<Self>) {
        self.typed = text.into();
        self.query.update(cx, |field, cx| field.set_text(text, cx));
    }

    fn drop_search(&mut self) {
        self.search_turn.next();
        self.found = None;
        self.searching = false;
        self.search_error = None;
    }

    pub(super) fn clear_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.facet = Facet::All;
        self.type_query("", cx);
        self.drop_search();
        self.apply(window, cx);
    }

    pub(super) fn search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.typed.trim().to_string();
        if query.is_empty() {
            return;
        }
        let (state, text) = search_request(&query, self.state);
        let turn = self.search_turn.next();
        self.searching = false;
        self.search_error = None;
        self.pick_state(state, window, cx);
        if text.is_empty() {
            self.type_query("", cx);
            self.apply(window, cx);
            return;
        }
        self.searching = true;
        self.read_in(
            window,
            cx,
            move |link| {
                let found = link.backend.pr_search(&link.repo, state, &text);
                found.map_err(|why| {
                    let word = super::rows::state_word(state);
                    failure("search", &format!("{word}pull requests on GitHub"), &why)
                })
            },
            move |this, answer, window, cx| {
                if !this.search_turn.is_current(turn) {
                    return;
                }
                this.searching = false;
                match answer {
                    Ok(answer) => {
                        this.found = Some(Found {
                            query,
                            state,
                            answer,
                        })
                    }
                    Err(why) => this.search_error = Some(why),
                }
                this.apply(window, cx);
            },
        );
        cx.notify();
    }

    fn submit_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(number) = self.direct() {
            self.show_pull_request(number, DetailTab::Overview, window, cx);
        } else if self.can_search() {
            self.search(window, cx);
        }
    }

    /// Adds the words of a preset to the query, or takes them out.
    pub(super) fn toggle_preset(
        &mut self,
        token: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let query = self.typed.clone();
        let same = |part: &&str| part.eq_ignore_ascii_case(token);
        let mut parts: Vec<&str> = query.split_whitespace().collect();
        if parts.iter().any(same) {
            parts.retain(|part| !same(part));
        } else {
            parts.push(token);
        }
        let next = parts.join(" ");
        self.type_query(&next, cx);
        if query_needs_github(&next) {
            self.search(window, cx);
        }
        self.apply(window, cx);
    }

    fn start_order(
        &mut self,
        read: Option<OrderRead>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(read) = read else { return };
        let epoch = self.epoch;
        self.read_in(
            window,
            cx,
            move |link| {
                let order = link.backend.pr_order(&read.repo);
                (read.turn, order)
            },
            move |this, (turn, answer), window, cx| {
                if this.epoch == epoch && this.order.finish(turn, answer) {
                    this.order_now = this.order.order.clone().map(Rc::new);
                    this.apply(window, cx);
                }
            },
        );
    }

    /// The risk of the open pull requests, from what is on this computer.
    fn read_triage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let open: &[PullRequestInfo] = match (self.state, &self.context) {
            (PrState::Open, _) => self.listed(),
            (_, Some(context)) => &context.pull_requests,
            _ => &[],
        };
        let mut missing = Vec::new();
        for pr in open {
            let key = (pr.number, pr.head_oid.clone());
            if !self.triage.contains_key(&key) && !self.triage_asked.contains(&key) {
                missing.push((key, pr.base_ref.clone(), pr.head_ref.clone()));
            }
        }
        if missing.is_empty() {
            return;
        }
        let keys: Vec<(u64, String)> = missing.iter().map(|(key, ..)| key.clone()).collect();
        self.triage_asked.extend(keys.iter().cloned());
        let asked: Vec<PrTriageBatchItemInput> = missing
            .into_iter()
            .map(
                |((number, head), base_ref, head_ref)| PrTriageBatchItemInput {
                    number,
                    base_ref: Some(base_ref),
                    head_ref: Some(head_ref),
                    head_oid: (!head.is_empty()).then_some(head),
                },
            )
            .collect();
        let epoch = self.epoch;
        self.read_in(
            window,
            cx,
            move |link| link.backend.triage_batch(&link.repo, &asked),
            move |this, answer, window, cx| {
                // Without it the chips say that the risk is not known.
                let Ok(report) = answer else { return };
                if this.epoch != epoch {
                    return;
                }
                for entry in report.items {
                    let asked = keys.iter().find(|(number, _)| *number == entry.number);
                    if let Some(head) = entry.head_oid.clone() {
                        this.triage.insert((entry.number, head), entry.clone());
                    }
                    if let Some(key) = asked {
                        this.triage.insert(key.clone(), entry);
                    }
                }
                this.apply(window, cx);
            },
        );
    }

    // Following what was read.

    /// Brings everything on the page in line with what is known now.
    pub(super) fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let open = self.state == PrState::Open;
        let context = self.context.clone();
        let unread = open && self.found().is_none();
        let unread = unread && context.as_ref().is_some_and(|c| c.prs_error.is_some());
        if context.is_some() && !self.state_loading && !unread {
            let listed: Vec<u64> = self.listed().iter().map(|pr| pr.number).collect();
            self.placement = self.placement.settle(&listed);
        }
        self.rebuild(cx);
        let prs: &[PullRequestInfo] = context.as_ref().map_or(&[], |c| &c.pull_requests);
        let repo = self.desk.link.repo.clone();
        let read = self.order.sync(Some(&repo), prs);
        self.start_order(read, window, cx);
        if self.order.order.is_none() {
            self.order_now = None;
        }
        self.read_triage(window, cx);
        self.follow_details(window, cx);
        self.follow_sections(cx);
        cx.notify();
    }

    /// Works out the rows again. The scroll place stays, because only the part
    /// of the list that changed is measured again.
    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let login = self.context.as_ref().and_then(|c| c.viewer_login.clone());
        let mut prs = match self.found() {
            Some(found) => found.answer.pull_requests.clone(),
            None => filter_pull_requests(self.loaded(), self.facet, &self.typed, login.as_deref()),
        };
        if self.in_inbox || self.shown().is_none() {
            prs.clear();
        }
        if self.by_risk {
            let risk = |pr: &PullRequestInfo| {
                let entry = self.triage.get(&(pr.number, pr.head_oid.clone()));
                entry.map(|entry| entry.deterministic_risk.clone())
            };
            sort_by_risk(&mut prs, risk);
        }
        let grouped = self.grouped && self.state == PrState::Open && self.found().is_none();
        let rows: Vec<Row> = if grouped {
            let places = group_by_stack(&prs).into_iter();
            let rows = places.map(|place| Row {
                pr: prs[place.index].clone(),
                depth: place.depth,
                parent: place.parent,
                position: place.position,
                size: place.size,
            });
            rows.collect()
        } else {
            let rows = prs.into_iter().map(|pr| Row {
                pr,
                depth: 0,
                parent: None,
                position: 1,
                size: 1,
            });
            rows.collect()
        };
        let old = std::mem::replace(&mut self.rows, rows);
        let same = |(a, b): &(&Row, &Row)| a.pr.number == b.pr.number;
        let head = old.iter().zip(&self.rows).take_while(same).count();
        let (left, right) = (&old[head..], &self.rows[head..]);
        let tail = left.iter().rev().zip(right.iter().rev());
        let tail = tail.take_while(same).count();
        let numbers: Vec<u64> = self.rows[head..self.rows.len() - tail]
            .iter()
            .map(|row| row.pr.number)
            .collect();
        let gone = 1 + head..1 + old.len() - tail;
        if !gone.is_empty() || !numbers.is_empty() {
            // A focused row stays drawn when it is scrolled away, so the keys
            // still reach it.
            let handles = numbers.into_iter().map(|n| Some(self.focus_of(n, cx)));
            let handles: Vec<Option<FocusHandle>> = handles.collect();
            self.list.splice_focusable(gone, handles);
        }
    }

    pub(super) fn focus_of(&mut self, number: u64, cx: &App) -> FocusHandle {
        let handle = self.row_focus.entry(number);
        handle.or_insert_with(|| cx.focus_handle()).clone()
    }

    fn around(&self, number: u64, with_title: bool, cx: &App) -> Around {
        let prs: &[PullRequestInfo] = match &self.context {
            Some(context) if self.state == PrState::Open => &context.pull_requests,
            _ => &[],
        };
        let stack = stack_index(prs).remove(&number);
        let chain = stack.iter().flat_map(|place| &place.chain);
        let titles = chain.filter_map(|number| {
            let pr = prs.iter().find(|pr| pr.number == *number)?;
            Some((*number, pr.title.clone()))
        });
        let titles = titles.collect();
        Around {
            slug: self.slug(),
            locked: self.locked(cx).is_some(),
            list_head: self
                .pr(number)
                .map_or(String::new(), |pr| pr.head_oid.clone()),
            stack,
            titles,
            order: self.order_now.clone(),
            order_reading: self.order.loading,
            order_error: self.order.error.clone(),
            with_title,
        }
    }

    fn pr(&self, number: u64) -> Option<&PullRequestInfo> {
        let open = self.context.iter().flat_map(|c| &c.pull_requests);
        let mut all = self.listed().iter().chain(open);
        all.find(|pr| pr.number == number)
    }

    fn follow_details(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (row, pin) = (self.row.take(), self.pin.take());
        let (at_row, at_pin) = (self.placement.row, self.placement.pin);
        // A row that left the list goes on above it with what was typed in it.
        let moves = |slot: Option<OpenDetail>, held: &Option<Opened>| {
            slot.zip(held.as_ref())
                .is_some_and(|(slot, held)| slot.number == held.number)
        };
        let (row, pin) = if moves(at_pin, &row) && !moves(at_pin, &pin) {
            (None, row)
        } else {
            (row, pin)
        };
        self.row = self.follow_detail(at_row, row, false, window, cx);
        self.pin = self.follow_detail(at_pin, pin, true, window, cx);
    }

    fn follow_detail(
        &mut self,
        slot: Option<OpenDetail>,
        held: Option<Opened>,
        with_title: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Opened> {
        let slot = slot?;
        let number = slot.number;
        let around = self.around(number, with_title, cx);
        let seen = match self.pr(number) {
            Some(pr) => format!("{} {}", pr.updated_at, pr.ci_status),
            None => self.reads.to_string(),
        };
        if let Some(mut held) = held.filter(|held| held.number == number) {
            let changed = held.seen != seen;
            held.seen = seen;
            held.view.update(cx, |view, cx| {
                view.set_around(around, cx);
                if changed {
                    view.list_changed(window, cx);
                }
            });
            return Some(held);
        }
        let link = self.desk.link.clone();
        let view = cx.new(|cx| PullView::new(link, number, slot.tab, around, window, cx));
        let heard = [
            listen(&view, window, cx),
            cx.observe_in(&view, window, |this, _, window, cx| {
                this.follow_lock(window, cx)
            }),
        ];
        Some(Opened {
            number,
            view,
            seen,
            _heard: heard,
        })
    }

    /// While one pull request is being changed, the others wait.
    fn follow_lock(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let locked = self.locked(cx).is_some();
        let open = self.row.iter().chain(&self.pin);
        let views: Vec<Entity<PullView>> = open.map(|opened| opened.view.clone()).collect();
        let mut changed = false;
        for view in views {
            changed |= view.update(cx, |view, cx| view.set_locked(locked, cx));
        }
        if changed {
            cx.notify();
        }
    }

    fn follow_sections(&mut self, cx: &mut Context<Self>) {
        let out = outgoing(&self.branches);
        self.local
            .update(cx, |local, cx| local.set_outgoing(out, cx));
        let Some(context) = self.context.clone() else {
            return;
        };
        let (repository, branch) = (self.repository(), self.branch());
        let target = self.target.as_ref();
        let target = target.filter(|target| target.repository == repository);
        let elsewhere = elsewhere_notice(target);
        let s = &self.sections;
        let issues = issues::Listed {
            issues: Rc::new(context.issues.clone()),
            truncated: context.issues_truncated,
            error: context.issues_error.clone(),
        };
        s.issues.update(cx, |view, cx| view.set(issues, cx));
        let releases = releases::Listed {
            releases: Rc::new(context.releases.clone()),
            truncated: context.releases_truncated,
            error: context.releases_error.clone(),
            runs: context.workflow_runs.iter().take(3).cloned().collect(),
            branch: branch.clone(),
            default_branch: self.known_default(),
        };
        s.releases.update(cx, |view, cx| view.set(releases, cx));
        // The same read gives the same list, which is how the view sees that
        // its own later read is still the newest.
        let runs = match &self.runs_now {
            Some((of, runs)) if Rc::ptr_eq(of, &context) => runs.clone(),
            _ => Rc::new(context.workflow_runs.clone()),
        };
        self.runs_now = Some((context.clone(), runs.clone()));
        let listed = runs::Listed {
            runs,
            truncated: context.runs_truncated,
            error: context.runs_error.clone(),
            repository: repository.clone(),
            elsewhere,
            branch: branch.clone(),
        };
        let for_workflows = listed.clone();
        s.runs.update(cx, |view, cx| view.set(listed, cx));
        s.workflows
            .update(cx, |view, cx| view.set(for_workflows, cx));
        let base = context.pull_requests.first().map(|pr| pr.base_ref.clone());
        let base = base.or(self.known_default());
        let (order, error) = (self.order_now.clone(), self.order.error.clone());
        let reading = self.order.loading;
        s.orchestration
            .update(cx, |view, cx| view.set(base, order, reading, error, cx));
        let place = self.place();
        if let Some((create, _)) = &self.create {
            create.update(cx, |create, cx| create.set_place(place, cx));
        }
    }

    fn place(&self) -> Place {
        let current = self.current();
        Place {
            repository: self.repository(),
            branch: current.map(|branch| branch.name.clone()),
            unpublished: current.is_some_and(|branch| {
                branch.is_gone || branch.upstream.as_ref().is_none_or(String::is_empty)
            }),
            remotes: self
                .context
                .as_ref()
                .map_or_else(Vec::new, |context| context.remotes.clone()),
            default_base: self.default_branch(),
        }
    }

    // What the person does.

    fn hear_word(&mut self, word: Word, window: &mut Window, cx: &mut Context<Self>) {
        match word {
            Word::Out(event) => cx.emit(event),
            Word::Changed(said) => self.reload_then_say(said, window, cx),
            Word::CheckedOut(said) => self.checked_out(said, window, cx),
            Word::WorktreeOpened(said) => {
                self.problem = None;
                self.said = Some(said);
            }
            Word::Select(number) => self.show_pull_request(number, DetailTab::Overview, window, cx),
            Word::ReadOrder => {
                let read = self.order.load();
                self.start_order(read, window, cx);
                self.apply(window, cx);
            }
            Word::ReadAgain => self.load_all(window, cx),
            // Lines are shown by the pull request that holds them, and the
            // form and the modal are closed by their own listeners.
            Word::Jump(_) | Word::Close => {}
        }
        cx.notify();
    }

    fn checked_out(&mut self, said: String, window: &mut Window, cx: &mut Context<Self>) {
        self.problem = None;
        self.said = Some(said);
        self.read_branches(window, cx);
        let repo = PathBuf::from(&self.desk.link.repo);
        cx.emit(GitHubEvent::Surface(SurfaceEvent::RepositoryChanged(repo)));
    }

    pub(super) fn toggle_row(&mut self, number: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.placement = self.placement.toggle_row(number);
        self.apply(window, cx);
    }

    pub(super) fn close_pin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.placement = self.placement.close_pin();
        window.focus(&self.focus, cx);
        self.apply(window, cx);
    }

    pub(super) fn check_out(
        &mut self,
        what: Checkout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.locked(cx).is_some() {
            return;
        }
        self.checkout = Some(what);
        self.problem = None;
        self.said = None;
        let repository = self.repository();
        self.follow_lock(window, cx);
        self.read_in(
            window,
            cx,
            move |link| {
                let (b, repo) = (&link.backend, &link.repo);
                match what {
                    Checkout::InPlace(number) => b
                        .checkout_pr(repo, number, &repository)
                        .map(|done| {
                            let said = match done.output.as_str() {
                                "" => format!("Checked out pull request #{number} in place."),
                                said => said.to_string(),
                            };
                            with_verdict(&said, &done.policy)
                        })
                        .map_err(|why| {
                            failure("check out", &format!("pull request #{number}"), &why)
                        }),
                    Checkout::Worktree(number) => b
                        .open_pr_worktree(repo, number, &repository)
                        .map(|done| with_verdict(&describe_worktree(&done.output), &done.policy))
                        .map_err(|why| failure("open", "the pull request in a worktree", &why)),
                }
            },
            move |this, answer, window, cx| {
                this.checkout = None;
                match (what, answer) {
                    (_, Err(why)) => this.problem = Some(why),
                    (Checkout::InPlace(_), Ok(said)) => this.checked_out(said, window, cx),
                    (Checkout::Worktree(_), Ok(said)) => this.said = Some(said),
                }
                this.follow_lock(window, cx);
            },
        );
        cx.notify();
    }

    pub(super) fn choose_remote(
        &mut self,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let context = self.context.as_ref();
        let used = context.and_then(|c| c.remotes.iter().find(|remote| remote.selected));
        if self.choosing_remote || used.is_some_and(|remote| remote.name == name) {
            return;
        }
        self.choosing_remote = true;
        self.problem = None;
        self.said = None;
        self.read_in(
            window,
            cx,
            move |link| {
                let chosen = link.backend.set_default_remote(&link.repo, &name);
                chosen
                    .map(|done| {
                        let said = match done.output.as_str() {
                            "" => format!("Now using {name}."),
                            said => said.to_string(),
                        };
                        with_verdict(&said, &done.policy)
                    })
                    .map_err(|why| failure("switch to", &name, &why))
            },
            |this, answer, window, cx| {
                this.choosing_remote = false;
                match answer {
                    Ok(said) => {
                        this.drop_remote(window, cx);
                        this.reload_then_say(said, window, cx);
                        this.apply(window, cx);
                    }
                    Err(why) => this.problem = Some(why),
                }
            },
        );
        cx.notify();
    }

    pub(super) fn toggle_create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        if self.create.is_some() {
            self.close_create(window, cx);
            return;
        }
        let (link, place) = (self.desk.link.clone(), self.place());
        let form = cx.new(|cx| CreateForm::new(link, place, window, cx));
        let heard = cx.subscribe_in(&form, window, |this, _, word: &Word, window, cx| {
            if matches!(word, Word::Close) {
                this.create = None;
                window.focus(&this.focus, cx);
            }
            this.hear_word(word.clone(), window, cx);
        });
        self.create = Some((form, heard));
    }

    /// Folds the form. What was typed is kept for the next time.
    fn close_create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let busy = self.create.as_ref();
        if busy.is_some_and(|(form, _)| form.read(cx).is_busy()) {
            return;
        }
        self.create = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub(super) fn open_forge(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let link = self.desk.link.clone();
        let modal = cx.new(|cx| ForgeModal::new(link, window, cx));
        let heard = cx.subscribe_in(&modal, window, |this, _, word: &Word, window, cx| {
            if matches!(word, Word::Close) {
                this.modal = None;
                window.focus(&this.focus, cx);
            }
            this.hear_word(word.clone(), window, cx);
        });
        self.modal = Some((modal, heard));
        cx.notify();
    }

    pub(super) fn show_inbox(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.in_inbox = on;
        if on {
            self.inbox.update(cx, |inbox, cx| inbox.show(cx));
        }
        self.apply(window, cx);
    }

    pub(super) fn set_wide(&mut self, wide: bool, cx: &mut Context<Self>) {
        if self.wide != wide {
            self.wide = wide;
            let end = self.rows.len() + FIXED;
            if wide {
                self.list.splice(end..end + 1, 0);
            } else {
                self.list.splice(end..end, 1);
            }
            cx.notify();
        }
    }

    // Keys.

    fn go_to_row(&mut self, number: u64, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.rows.iter().position(|row| row.pr.number == number);
        let Some(at) = at else { return };
        self.list.scroll_to_reveal_item(at + 1);
        let handle = self.focus_of(number, cx);
        window.focus(&handle, cx);
        cx.notify();
    }

    /// The row that holds the focus.
    pub(super) fn focused_row(&self, window: &Window, cx: &App) -> Option<usize> {
        self.rows.iter().position(|row| {
            let handle = self.row_focus.get(&row.pr.number);
            handle.is_some_and(|handle| handle.contains_focused(window, cx))
        })
    }

    /// The keys that act wherever the focus is on the page: they are not
    /// bindings, because they must do nothing while the person types.
    pub(super) fn key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let held = &event.keystroke.modifiers;
        if self.in_inbox || held.control || held.platform || held.alt || held.function {
            return;
        }
        let contexts = window.context_stack();
        let inside = |name: &str| contexts.iter().any(|context| context.contains(name));
        if inside("KitDialog") || inside("KitMenu") {
            return;
        }
        let typing = inside("TextField");
        match event.keystroke.key.as_str() {
            "escape" if typing => window.focus(&self.focus, cx),
            "escape" if self.create.is_some() => self.close_create(window, cx),
            "escape" if self.placement.row.is_some() => {
                let number = self.placement.row.map(|row| row.number);
                self.placement.row = None;
                self.apply(window, cx);
                if let Some(number) = number {
                    self.go_to_row(number, window, cx);
                }
            }
            "escape" if self.is_filtered() => self.clear_filter(window, cx),
            _ if typing => return,
            "/" => {
                self.list.scroll_to(ListOffset::default());
                window.focus(&self.query.focus_handle(cx), cx);
            }
            key @ ("j" | "k") if !self.rows.is_empty() => {
                let last = self.rows.len() - 1;
                let to = match (key, self.focused_row(window, cx)) {
                    ("j", None) => 0,
                    ("j", Some(at)) => (at + 1).min(last),
                    (_, None) => last,
                    (_, Some(at)) => at.saturating_sub(1),
                };
                self.go_to_row(self.rows[to].pr.number, window, cx);
            }
            "enter" => {
                let at = self.focused_row(window, cx);
                let number = at.map(|at| self.rows[at].pr.number);
                // A button inside the row acts on its own.
                let Some(number) = number.filter(|number| {
                    let handle = self.row_focus.get(number);
                    handle.is_some_and(|handle| handle.is_focused(window))
                }) else {
                    return;
                };
                self.toggle_row(number, window, cx);
            }
            _ => return,
        }
        cx.stop_propagation();
    }
}

/// The rows of the list that are not pull requests: what is above them, the
/// foot, and the issues. The side column is one more on a narrow page.
pub(super) const FIXED: usize = 3;
