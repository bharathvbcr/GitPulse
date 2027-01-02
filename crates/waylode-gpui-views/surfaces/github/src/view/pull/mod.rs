// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! One pull request: what it is, its conversation and its files, and every
//! change that can be made to it. The answers of GitHub are kept here; the
//! three tabs are drawn by the modules below.

mod files;
mod overview;
mod talk;

pub(super) use overview::risk_tone;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;

use gpui::{
    div, prelude::*, px, App, Context, Entity, EventEmitter, FocusHandle, Focusable, Subscription,
    Window,
};
use waylode_gpui_views::kit::format::{now_seconds, short_hash};
use waylode_gpui_views::kit::load::Turn;
use waylode_gpui_views::kit::theme::{TEXT_META, TEXT_TITLE};
use waylode_gpui_views::kit::widgets::{
    button, caption, chip, loading, notice, segment, segments, tip, Tone,
};
use waylode_gpui_views::kit::{Load, TextField, Theme, ToastKind};

use super::ai::AiReviews;
use super::check::{head_of, CheckView};
use super::desk::{
    field_text, hear, pass_on, press, problem_notice, retry, Desk, Link, Outcome, Problem, Seat,
    Word,
};
use super::parts::{churn, column, fact_chip, line, now_ms, when};
use super::patch::{PatchView, PatchWord, Span};
use super::thread::ThreadCard;
use super::AgentTarget;
use crate::model::actions::{describe_worktree, with_verdict, EditForm};
use crate::model::comments::{to_github, Comments, ReviewComment, SendProgress};
use crate::model::diff::{append_files, fill_file, split_patch, PatchFile};
use crate::model::drafts::{reply_key, review_key, Drafts};
use crate::model::facts::{
    author_name, ci_fact, detail_blocks_merge, merge_fact, new_commits_arrived, patch_head,
    preflight_blocks, review_fact, state_fact, PatchHead,
};
use crate::model::handoff::discussion_prompt;
use crate::model::merge::{after_preflight, MergeTarget, PreflightStep, NOT_LOADED};
use crate::model::runs::CheckAction;
use crate::model::stack::{DetailTab, StackPlace};
use crate::model::text::failure;
use crate::model::viewed::{LocalMarks, ViewedSync, Write};
use crate::wire::{
    DiffJumpTarget, PrAction, PrMergeMethod, PrOrderReport, PrPreflightReport, PrReviewVerdict,
    PrTriageReport, PullRequestCheckRun, PullRequestCommit, PullRequestDetail, PullRequestDiff,
    PullRequestThreadsReport, PullRequestTimelineItem, PullRequestTimelinePage,
};

/// What the list around a pull request knows of it.
#[derive(Clone, Default, PartialEq)]
pub struct Around {
    /// `owner/repo`, for the text an agent gets.
    pub slug: String,
    /// Another pull request is being changed or checked out.
    pub locked: bool,
    /// The head the list last saw.
    pub list_head: String,
    pub stack: Option<StackPlace>,
    /// The title of the pull requests in the stack.
    pub titles: BTreeMap<u64, String>,
    pub order: Option<Rc<PrOrderReport>>,
    pub order_reading: bool,
    pub order_error: Option<String>,
    /// Shown apart from the list, so it names itself.
    pub with_title: bool,
}

struct EditFields {
    title: Entity<TextField>,
    base: Entity<TextField>,
    body: Entity<TextField>,
    before: PullRequestDetail,
}

#[derive(Default)]
struct Timeline {
    items: Vec<PullRequestTimelineItem>,
    total: u64,
    next: bool,
    cursor: Option<String>,
    loaded: bool,
    loading: bool,
    error: Option<String>,
    /// The last read asked for more, so trying again asks for more too.
    appending: bool,
    /// A comment that was just posted is further down than what is loaded.
    posted_below: bool,
    turn: Turn,
}

#[derive(Default)]
struct Files {
    diff: Option<PullRequestDiff>,
    list: Rc<Vec<PatchFile>>,
    /// The files came as a list, because the diff did not come whole.
    listed: bool,
    page: u32,
    more: bool,
    paging: bool,
    page_error: Option<String>,
    loading: bool,
    error: Option<String>,
    /// The commit the files were asked for at.
    of: Option<String>,
    reading: BTreeSet<String>,
    failed: BTreeMap<String, String>,
    turn: Turn,
    /// The turn of the files on screen.
    now: u64,
}

#[derive(Default)]
struct Picked {
    span: Option<Span>,
    files: Option<Rc<Vec<PatchFile>>>,
    cut: bool,
    reading: bool,
    error: Option<String>,
    turn: Turn,
}

pub struct PullView {
    desk: Desk<Self>,
    focus: FocusHandle,
    number: u64,
    around: Around,
    detail: Load<PullRequestDetail>,
    detail_turn: Turn,
    /// The list's head when the detail was asked for.
    head_at_read: String,
    read_at: i64,
    tab: DetailTab,
    talk_opened: bool,
    busy: bool,
    problem: Option<Problem>,
    // Checks.
    open_check: Option<String>,
    checks: HashMap<String, (Entity<CheckView>, Subscription)>,
    check_busy: Option<CheckAction>,
    check_said: Option<Result<String, Problem>>,
    // Merging.
    preflight: Load<PrPreflightReport>,
    preflight_turn: Turn,
    override_preflight: bool,
    override_reason: Entity<TextField>,
    method: PrMergeMethod,
    delete_branch: bool,
    triage: Load<PrTriageReport>,
    triage_turn: Turn,
    // What the person writes.
    review: Entity<TextField>,
    comment: Entity<TextField>,
    edit: Option<EditFields>,
    comments: Option<Comments>,
    earlier: Vec<ReviewComment>,
    progress: SendProgress,
    include_inline: bool,
    files_form: bool,
    files_verdict: PrReviewVerdict,
    // The conversation.
    timeline: Timeline,
    threads: Load<PullRequestThreadsReport>,
    threads_of: Option<String>,
    threads_turn: Turn,
    cards: HashMap<String, (Entity<ThreadCard>, Subscription)>,
    adding_task: bool,
    // The files.
    files: Files,
    picked: Picked,
    commits: Vec<PullRequestCommit>,
    commits_cut: bool,
    commits_of: Option<String>,
    viewed: Option<ViewedSync>,
    viewed_of: Option<String>,
    patch: Entity<PatchView>,
    ai: Entity<AiReviews>,
    _heard: Vec<Subscription>,
}

impl EventEmitter<Word> for PullView {}

impl Seat for PullView {
    fn desk(&mut self) -> &mut Desk<Self> {
        &mut self.desk
    }
}

impl Focusable for PullView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

const BUSY: &str = "A change to this pull request is being sent";

fn check_key(check: &PullRequestCheckRun) -> String {
    format!(
        "{}/{}/{}",
        check.workflow_name,
        check.name,
        check.check_run_id.unwrap_or_default()
    )
}

impl PullView {
    pub fn new(
        link: Link,
        number: u64,
        tab: DetailTab,
        around: Around,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let drafts = Drafts(link.prefs.clone());
        let (on_review, on_comment) = (
            review_key(&link.repo, number),
            reply_key(&link.repo, number, "conversation"),
        );
        let review = cx.new(|cx| {
            let label = format!("Review comment for #{number}");
            TextField::new(format!("review-{number}"), label, cx)
                .placeholder("Review comment (required to comment or request changes)")
                .multiline(2, 10)
                .with_text(&drafts.words(&on_review))
        });
        let comment = cx.new(|cx| {
            let label = format!("Discussion comment for #{number}");
            TextField::new(format!("comment-{number}"), label, cx)
                .placeholder("Write a comment (Markdown supported)")
                .multiline(3, 12)
                .with_text(&drafts.words(&on_comment))
        });
        let override_reason = cx.new(|cx| {
            TextField::new("override-reason", "Preflight override reason", cx)
                .placeholder("Override reason (optional)")
        });
        let patch = cx.new(|cx| PatchView::new(link.clone(), window, cx));
        let ai = cx.new(|cx| AiReviews::new(link.clone(), number, cx));
        let kept = drafts.clone();
        let heard = vec![
            hear(
                &review,
                window,
                cx,
                move |this: &mut Self, text, _| {
                    let warning = drafts.set_body(&on_review, "pr-review", &text);
                    this.warn(warning);
                },
                |_, _, _| {},
            ),
            hear(
                &comment,
                window,
                cx,
                move |this: &mut Self, text, _| {
                    let warning = kept.set_body(&on_comment, "pr-reply", &text);
                    this.warn(warning);
                },
                |this, window, cx| this.post_comment(window, cx),
            ),
            cx.subscribe_in(&patch, window, |this, _, word: &PatchWord, window, cx| {
                this.hear_patch(word.clone(), window, cx)
            }),
            cx.subscribe_in(&patch, window, Self::hear_inner::<PatchView>),
            cx.subscribe_in(&ai, window, Self::hear_inner::<AiReviews>),
        ];
        let mut view = Self {
            desk: Desk::new(link),
            focus: cx.focus_handle(),
            number,
            around,
            detail: Load::Idle,
            detail_turn: Turn::default(),
            head_at_read: String::new(),
            read_at: 0,
            tab,
            talk_opened: false,
            busy: false,
            problem: None,
            open_check: None,
            checks: HashMap::new(),
            check_busy: None,
            check_said: None,
            preflight: Load::Idle,
            preflight_turn: Turn::default(),
            override_preflight: false,
            override_reason,
            method: PrMergeMethod::Squash,
            delete_branch: false,
            triage: Load::Idle,
            triage_turn: Turn::default(),
            review,
            comment,
            edit: None,
            comments: None,
            earlier: Vec::new(),
            progress: SendProgress::default(),
            include_inline: true,
            files_form: false,
            files_verdict: PrReviewVerdict::Comment,
            timeline: Timeline::default(),
            threads: Load::Idle,
            threads_of: None,
            threads_turn: Turn::default(),
            cards: HashMap::new(),
            adding_task: false,
            files: Files::default(),
            picked: Picked::default(),
            commits: Vec::new(),
            commits_cut: false,
            commits_of: None,
            viewed: None,
            viewed_of: None,
            patch,
            ai,
            _heard: heard,
        };
        view.load(window, cx);
        // The files need the commit that is being read; the rest does not.
        view.read_tab(window, cx);
        view
    }

    fn warn(&mut self, warning: Option<String>) {
        if let Some(warning) = warning {
            self.problem = Some(warning.into());
        }
    }

    /// Words of a view inside this one.
    fn hear_inner<V: Seat>(
        &mut self,
        _: &Entity<V>,
        word: &Word,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match word {
            Word::Jump(target) => self.jump(target.clone(), window, cx),
            _ => {
                pass_on(word, cx);
            }
        }
    }

    fn jump(&mut self, target: DiffJumpTarget, window: &mut Window, cx: &mut Context<Self>) {
        self.show_span(None, window, cx);
        self.select_tab(DetailTab::Files, window, cx);
        self.patch.update(cx, |patch, cx| patch.jump_to(target, cx));
        cx.notify();
    }

    pub fn set_around(&mut self, around: Around, cx: &mut Context<Self>) {
        if self.around != around {
            self.around = around;
            cx.notify();
        }
    }

    /// Answers whether it changed.
    pub fn set_locked(&mut self, locked: bool, cx: &mut Context<Self>) -> bool {
        let changed = self.around.locked != locked;
        if changed {
            self.around.locked = locked;
            cx.notify();
        }
        changed
    }

    /// The list was read again. The facts of the same commit may have changed.
    /// A new commit waits for the person, who may be writing on the one shown.
    pub fn list_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.busy && !self.has_new_commits() {
            self.load(window, cx);
        }
    }

    pub fn is_busy(&self) -> bool {
        self.busy
    }

    fn pr(&self) -> Option<&PullRequestDetail> {
        self.detail.value()
    }

    fn head(&self) -> String {
        self.pr().map_or(String::new(), |pr| pr.head_oid.clone())
    }

    fn has_new_commits(&self) -> bool {
        self.pr().is_some_and(|pr| {
            new_commits_arrived(&self.around.list_head, &pr.head_oid, &self.head_at_read)
        })
    }

    fn blocked(&self) -> Option<&'static str> {
        let locked = self
            .around
            .locked
            .then_some("Another pull request is being changed");
        self.busy.then_some(BUSY).or(locked)
    }

    fn scope(&self) -> String {
        format!("pr:{}:{}:{}", self.desk.link.repo, self.number, self.head())
    }

    // Reading.

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let turn = self.detail_turn.next();
        let listed = self.around.list_head.clone();
        let number = self.number;
        self.detail.start();
        cx.notify();
        self.read_in(
            window,
            cx,
            move |link| {
                link.backend
                    .pr_view(&link.repo, number)
                    .map_err(|why| failure("load", &format!("#{number}"), &why))
            },
            move |this, answer, window, cx| {
                if !this.detail_turn.is_current(turn) {
                    return;
                }
                let before = this.head();
                let ok = answer.is_ok();
                this.detail.finish(answer);
                if ok {
                    this.read_at = now_seconds();
                    this.head_at_read = listed;
                    this.detail_arrived(before, window, cx);
                }
            },
        );
    }

    fn detail_arrived(&mut self, before: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pr) = self.pr().cloned() else { return };
        if pr.head_oid != before {
            self.override_preflight = false;
            self.override_reason
                .update(cx, |field, cx| field.set_text("", cx));
            self.open_comments();
        }
        // Diagnostics belong to the checks of one commit.
        if !before.is_empty() && pr.head_oid != before {
            self.checks.clear();
            self.open_check = None;
        }
        self.read_triage(window, cx);
        if pr.state == "OPEN" {
            self.read_preflight(0, None, window, cx);
        }
        self.sync_cards(window, cx);
        self.read_tab(window, cx);
    }

    /// The comments kept for the commit on screen, and those of earlier ones.
    fn open_comments(&mut self) {
        let prefix = format!("pr:{}:{}:", self.desk.link.repo, self.number);
        let scope = self.scope();
        let prefs = self.desk.link.prefs.clone();
        let drafts = Drafts(prefs.clone());
        for note in drafts.take_line_notes(&prefix, &scope) {
            let scope = note.scope_key.clone();
            let warning = Comments::new(prefs.clone(), scope).add(note, now_ms());
            self.warn(warning);
        }
        let comments = Comments::new(prefs, scope);
        self.earlier = comments.earlier(&prefix);
        self.comments = Some(comments);
        self.progress = SendProgress::default();
        self.files_form = false;
    }

    fn notes(&self) -> &[ReviewComment] {
        self.comments.as_ref().map_or(&[], Comments::list)
    }

    fn read_preflight(
        &mut self,
        reads: usize,
        merge: Option<(MergeTarget, bool)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let turn = self.preflight_turn.next();
        let number = self.number;
        let base = self.pr().map(|pr| pr.base_ref.clone());
        self.preflight.start();
        self.read_in(
            window,
            cx,
            move |link| {
                link.backend
                    .preflight(&link.repo, Some(number), base.as_deref(), None)
                    .map_err(|why| failure("run preflight for", &format!("#{number}"), &why))
            },
            move |this, answer, window, cx| {
                let current = this.preflight_turn.is_current(turn);
                if current {
                    if let Err(why) = &answer {
                        // An old report would speak for a commit it never saw.
                        this.preflight = Load::Failed {
                            message: why.clone(),
                            last: None,
                        };
                    } else {
                        this.preflight.finish(answer);
                    }
                    let head = this.head();
                    if this
                        .preflight
                        .value()
                        .is_some_and(|report| !preflight_blocks(report, &head))
                    {
                        this.override_preflight = false;
                    }
                }
                if let Some((target, auto)) = merge {
                    this.merge_checked(target, auto, reads, current, window, cx);
                }
            },
        );
        cx.notify();
    }

    fn read_triage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pr) = self.pr().cloned() else { return };
        let turn = self.triage_turn.next();
        let current = self.files.of.as_ref() == Some(&pr.head_oid)
            && self.patch_head() != PatchHead::Other
            && !self.files.list.is_empty();
        let paths: Option<Vec<String>> = current.then(|| {
            let files = self.files.list.iter();
            files.map(|file| file.path.clone()).collect()
        });
        self.triage.start();
        self.read_in(
            window,
            cx,
            move |link| {
                let (base, head) = (&pr.base_ref, &pr.head_ref);
                let paths = paths.as_deref();
                link.backend
                    .triage(
                        &link.repo,
                        Some(pr.number),
                        base,
                        head,
                        Some(&pr.head_oid),
                        paths,
                    )
                    .map_err(|why| failure("triage", &format!("#{}", pr.number), &why))
            },
            move |this, answer, _, _| {
                if this.triage_turn.is_current(turn) {
                    this.triage.finish(answer);
                }
            },
        );
        cx.notify();
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.timeline.loaded {
            self.read_timeline(false, window, cx);
        }
        if self.threads.value().is_some() {
            self.read_threads(window, cx);
        }
        self.load(window, cx);
    }

    pub fn select_tab(&mut self, tab: DetailTab, window: &mut Window, cx: &mut Context<Self>) {
        self.tab = tab;
        self.read_tab(window, cx);
        cx.notify();
    }

    /// Reads what the open tab shows and is not here yet.
    fn read_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.tab {
            DetailTab::Overview => {}
            DetailTab::Conversation => {
                self.talk_opened = true;
                if !self.timeline.loaded && !self.timeline.loading {
                    self.read_timeline(false, window, cx);
                }
                self.want_threads(window, cx);
            }
            DetailTab::Files => {
                if self.pr().is_none() {
                    return;
                }
                let head = self.head();
                if self.files.of.as_ref() != Some(&head) && !self.files.loading {
                    self.read_files(window, cx);
                }
                self.read_viewed(window, cx);
                self.read_commits(window, cx);
                self.want_threads(window, cx);
            }
        }
    }

    // Changing.

    /// Asks about a change and makes it, then reads what it may have changed.
    fn run(&mut self, action: PrAction, done: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pr) = self.pr().cloned().filter(|_| !self.busy) else {
            return;
        };
        self.busy = true;
        self.problem = None;
        self.lock_cards(cx);
        let sent = match &action {
            PrAction::Review { comments, .. } if !comments.is_empty() => self.notes().to_vec(),
            _ => Vec::new(),
        };
        let kind = action.clone();
        let repository = pr.repository.clone();
        self.act(
            action,
            &repository,
            Some(&pr),
            done,
            window,
            cx,
            move |this, outcome, window, cx| {
                this.busy = false;
                this.lock_cards(cx);
                match outcome {
                    Outcome::Cancelled => {}
                    Outcome::Done(said) => this.ran(&kind, sent, said, window, cx),
                    Outcome::Failed(mut problem) => {
                        if !sent.is_empty() {
                            problem.message.push_str(" Local inline comments were kept. If the pull request has changed, refresh its diff and try again.");
                        }
                        this.problem = Some(problem);
                    }
                }
            },
        );
    }

    fn ran(
        &mut self,
        action: &PrAction,
        sent: Vec<ReviewComment>,
        said: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            PrAction::Review { body, .. } => self.clear_sent(false, body, cx),
            PrAction::Merge { .. } => {
                let body = field_text(&self.review, cx);
                self.clear_sent(false, &body, cx);
            }
            PrAction::Comment { body, .. } => self.clear_sent(true, body, cx),
            PrAction::Edit(_) => self.edit = None,
            _ => {}
        }
        if !sent.is_empty() {
            let warning = self
                .comments
                .as_mut()
                .and_then(|comments| comments.remove_sent(&sent));
            self.warn(warning);
            self.files_form = false;
        }
        cx.emit(Word::Changed(said));
        if matches!(action, PrAction::Comment { .. }) {
            self.show_posted(window, cx);
            return;
        }
        if matches!(action, PrAction::Review { .. }) && self.timeline.loaded {
            self.read_timeline(false, window, cx);
        }
        if !sent.is_empty() && self.threads.value().is_some() {
            self.read_threads(window, cx);
        }
        self.load(window, cx);
    }

    /// Empties a field whose words were sent. Words typed meanwhile stay.
    fn clear_sent(&mut self, comment: bool, sent: &str, cx: &mut Context<Self>) {
        let field = if comment { &self.comment } else { &self.review };
        if field_text(field, cx) != sent {
            return;
        }
        field.update(cx, |field, cx| field.set_text("", cx));
        let repo = &self.desk.link.repo;
        let (key, kind) = if comment {
            (reply_key(repo, self.number, "conversation"), "pr-reply")
        } else {
            (review_key(repo, self.number), "pr-review")
        };
        Drafts(self.desk.link.prefs.clone()).set_body(&key, kind, "");
    }

    fn run_check(&mut self, action: CheckAction, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pr) = self.pr().cloned() else { return };
        if self.busy || self.check_busy.is_some() {
            return;
        }
        self.check_busy = Some(action.clone());
        self.check_said = None;
        self.act_on_check(
            action,
            &pr.repository,
            window,
            cx,
            |this, outcome, window, cx| {
                this.check_busy = None;
                match outcome {
                    Outcome::Cancelled => {}
                    Outcome::Done(said) => {
                        this.say(ToastKind::Success, said.clone(), cx);
                        this.check_said = Some(Ok(said));
                        this.load(window, cx);
                    }
                    Outcome::Failed(problem) => this.check_said = Some(Err(problem)),
                }
            },
        );
    }

    fn has_inline(&self) -> bool {
        !self.notes().is_empty() && self.include_inline && !self.head().is_empty()
    }

    fn submit_review(
        &mut self,
        verdict: PrReviewVerdict,
        inline: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let head = self.head();
        let inline = inline && !self.notes().is_empty() && !head.is_empty();
        if inline && self.patch_head() == PatchHead::Other {
            self.problem = Some("The files shown are from a newer commit than this review would name, so your inline comments could land on the wrong lines. Refresh, then submit again.".to_string().into());
            cx.notify();
            return;
        }
        let pinned = (inline || verdict == PrReviewVerdict::Approve) && !head.is_empty();
        let action = PrAction::Review {
            number: self.number,
            verdict,
            body: field_text(&self.review, cx),
            commit_id: pinned.then_some(head),
            comments: if inline {
                to_github(self.notes())
            } else {
                Vec::new()
            },
        };
        self.run(action, "Review submitted.", window, cx);
    }

    /// The pull request as it was when Merge was pressed.
    fn merge_target(&self) -> Option<MergeTarget> {
        self.pr().map(|pr| MergeTarget {
            repo: self.desk.link.repo.clone(),
            number: pr.number,
            head_oid: pr.head_oid.clone(),
        })
    }

    fn merge(&mut self, auto: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.problem = None;
        let Some(target) = self.merge_target() else {
            self.problem = Some(NOT_LOADED.to_string().into());
            return;
        };
        if matches!(self.preflight, Load::Ready(_)) {
            self.merge_now(target, auto, window, cx);
            return;
        }
        self.busy = true;
        self.read_preflight(1, Some((target, auto)), window, cx);
    }

    fn merge_checked(
        &mut self,
        pressed: MergeTarget,
        auto: bool,
        reads: usize,
        current: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now = self.merge_target();
        let read = current && matches!(self.preflight, Load::Ready(_));
        let failed = current && self.preflight.error().is_some();
        match after_preflight(&pressed, now.as_ref(), read, failed, reads) {
            PreflightStep::Ready { .. } => {
                self.busy = false;
                self.merge_now(pressed, auto, window, cx);
            }
            PreflightStep::Again => {
                self.read_preflight(reads + 1, Some((pressed, auto)), window, cx)
            }
            PreflightStep::Refused(why) => {
                self.busy = false;
                self.problem = Some(why.to_string().into());
            }
        }
    }

    fn merge_now(
        &mut self,
        target: MergeTarget,
        auto: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let number = target.number;
        if !self.override_preflight {
            let refused = match self.preflight.value() {
                None => Some(format!("Preflight couldn't be read, so nothing says #{number} is safe to merge. Run it again, or check \"Override preflight\" to merge without it.")),
                Some(report) if preflight_blocks(report, &target.head_oid) => {
                    Some(if !report.head_oid.is_empty() && report.head_oid != target.head_oid {
                        format!("Preflight blocked merge: remote head ({}) differs from reviewed head ({}). Refresh the pull request or check \"Override preflight\".", short_hash(&report.head_oid), short_hash(&target.head_oid))
                    } else if report.blockers.is_empty() {
                        "Preflight blocked merge: policy gate refused this pull request. Resolve blockers or check \"Override preflight\".".into()
                    } else {
                        format!("Preflight blocked merge: {}. Resolve blockers or check \"Override preflight\".", report.blockers.join("; "))
                    })
                }
                Some(_) => None,
            };
            if let Some(why) = refused {
                self.problem = Some(why.into());
                cx.notify();
                return;
            }
        }
        let reason = field_text(&self.override_reason, cx).trim().to_string();
        let override_reason = (self.override_preflight && !reason.is_empty()).then_some(reason);
        let (method, override_preflight) = (self.method, self.override_preflight);
        if auto {
            let action = PrAction::EnableAutoMerge {
                number,
                method,
                head_oid: target.head_oid,
                override_preflight,
                override_reason,
            };
            self.run(
                action,
                &format!("Enabled auto-merge on #{number}."),
                window,
                cx,
            );
        } else {
            let action = PrAction::Merge {
                number,
                method,
                delete_branch: self.delete_branch,
                head_oid: target.head_oid,
                override_preflight,
                override_reason,
            };
            self.run(action, &format!("Merged #{number}."), window, cx);
        }
    }

    /// Why Merge cannot be pressed, if it cannot.
    fn merge_off(&self) -> Option<&'static str> {
        let pr = self.pr()?;
        if pr.is_draft {
            return Some("A draft cannot be merged");
        }
        if let Some(why) = self.blocked() {
            return Some(why);
        }
        (self.merge_blocked() && !self.override_preflight).then_some("Merge is blocked by preflight or branch protection; resolve blockers or check Override preflight")
    }

    fn merge_blocked(&self) -> bool {
        let Some(pr) = self.pr() else { return false };
        let report = self.preflight.value();
        report.is_some_and(|report| preflight_blocks(report, &pr.head_oid))
            || detail_blocks_merge(&pr.mergeable, &pr.merge_state, &pr.review_decision, report)
    }

    fn open_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(before) = self.pr().cloned() else {
            return;
        };
        let number = self.number;
        let title = cx.new(|cx| {
            TextField::new("edit-title", format!("Title of #{number}"), cx).with_text(&before.title)
        });
        let base = cx.new(|cx| {
            TextField::new("edit-base", format!("Base branch of #{number}"), cx)
                .with_text(&before.base_ref)
        });
        let body = cx.new(|cx| {
            TextField::new("edit-body", format!("Description of #{number}"), cx)
                .multiline(4, 16)
                .with_text(&before.body)
        });
        for field in [&title, &base, &body] {
            cx.observe(field, |_, _, cx| cx.notify()).detach();
        }
        window.focus(&title.focus_handle(cx), cx);
        self.edit = Some(EditFields {
            title,
            base,
            body,
            before,
        });
        cx.notify();
    }

    fn edited(&self, cx: &App) -> Option<PrAction> {
        let edit = self.edit.as_ref()?;
        let (title, base, body) = (
            field_text(&edit.title, cx),
            field_text(&edit.base, cx),
            field_text(&edit.body, cx),
        );
        let form = EditForm {
            title: &title,
            base: &base,
            body: &body,
        };
        crate::model::actions::pull_request_edit(&edit.before, &form).map(PrAction::Edit)
    }

    fn check_out(&mut self, worktree: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pr) = self.pr().cloned().filter(|_| !self.busy) else {
            return;
        };
        self.busy = true;
        self.problem = None;
        self.lock_cards(cx);
        let number = self.number;
        self.read_in(
            window,
            cx,
            move |link| {
                let (b, repo) = (&link.backend, &link.repo);
                if worktree {
                    return b
                        .open_pr_worktree(repo, number, &pr.repository)
                        .map(|made| with_verdict(&describe_worktree(&made.output), &made.policy))
                        .map_err(|why| failure("open", &format!("#{number} in a worktree"), &why));
                }
                let done = b.checkout_pr(repo, number, &pr.repository);
                done.map(|done| {
                    let said = if done.output.is_empty() {
                        format!("Checked out pull request #{number} in place.")
                    } else {
                        done.output
                    };
                    with_verdict(&said, &done.policy)
                })
                .map_err(|why| failure("check out", &format!("#{number}"), &why))
            },
            move |this, answer, _, cx| {
                this.busy = false;
                this.lock_cards(cx);
                match answer {
                    Ok(said) if worktree => cx.emit(Word::WorktreeOpened(said)),
                    Ok(said) => cx.emit(Word::CheckedOut(said)),
                    Err(why) => this.problem = Some(why.into()),
                }
            },
        );
        cx.notify();
    }

    // Drawing.

    fn tabs(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let changed = self.pr().map_or(0, |pr| pr.changed_files);
        let talk = if self.timeline.loaded {
            format!("Conversation ({})", self.timeline.total)
        } else {
            "Conversation".into()
        };
        let tab = |tab: DetailTab, id: &'static str, label: String, cx: &mut Context<Self>| {
            segment(id, label, self.tab == tab, theme)
                .on_click(cx.listener(move |this, _, window, cx| this.select_tab(tab, window, cx)))
        };
        segments("pull-tabs", "Pull request view", theme)
            .child(tab(
                DetailTab::Overview,
                "tab-overview",
                "Overview".into(),
                cx,
            ))
            .child(tab(DetailTab::Conversation, "tab-conversation", talk, cx))
            .child(tab(
                DetailTab::Files,
                "tab-files",
                format!("Files ({changed})"),
                cx,
            ))
    }

    fn stack_bar(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let stack = self.around.stack.as_ref().filter(|s| s.chain.len() >= 2)?;
        let go = |id: String, label: String, number: u64, cx: &mut Context<Self>| {
            let title = self.around.titles.get(&number).cloned().unwrap_or_default();
            button(id, label, Tone::Neutral, theme)
                .tooltip(tip(format!("#{number} {title}")))
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(Word::Select(number))))
        };
        let mut bar = line().child(caption(
            format!(
                "Stack {} of {} (base: {})",
                stack.position,
                stack.chain.len(),
                stack.root_base
            ),
            theme,
        ));
        if let Some(parent) = stack.parent {
            let label = format!("← Parent #{parent}");
            bar = bar.child(go("stack-parent".into(), label, parent, cx));
        }
        for (at, number) in stack.chain.iter().enumerate() {
            if at > 0 {
                bar = bar.child(caption("→", theme));
            }
            bar = if *number == self.number {
                bar.child(chip(format!("#{number}"), Tone::Info, theme))
            } else {
                bar.child(go(
                    format!("stack-{number}"),
                    format!("#{number}"),
                    *number,
                    cx,
                ))
            };
        }
        for child in &stack.children {
            let label = format!("Child #{child} →");
            bar = bar.child(go(format!("stack-child-{child}"), label, *child, cx));
        }
        Some(bar)
    }

    fn header(&self, pr: &PullRequestDetail, theme: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let number = self.number;
        let open = pr.state == "OPEN";
        let facts = [
            Some(state_fact(&pr.state, pr.is_draft)),
            Some(ci_fact(&pr.ci_status)),
            review_fact(&pr.review_decision, "", pr.is_draft),
            open.then(|| merge_fact(&pr.mergeable, &pr.merge_state)),
        ];
        let reading = self.detail.is_loading();
        let off = if reading {
            Some("The pull request is being read")
        } else {
            self.blocked()
        };
        let label = if reading { "Refreshing…" } else { "Refresh" };
        let threads = self.threads.value().filter(|t| !t.threads.is_empty());
        let threads = threads.map(|report| {
            let open = report.threads.iter().filter(|t| !t.is_resolved).count();
            let more = if report.truncated { "+" } else { "" };
            let one = open == 1 && !report.truncated;
            let tone = if open > 0 { Tone::Warn } else { Tone::Muted };
            let word = if one { "thread" } else { "threads" };
            chip(format!("{open}{more} unresolved {word}"), tone, theme)
        });
        let url = pr.url.clone();
        let author = match author_name(&pr.author) {
            "" => "unknown",
            name => name,
        };
        let branch = format!(
            "{} → {} @ {}",
            head_of(pr),
            pr.base_ref,
            short_hash(&pr.head_oid)
        );
        column()
            .when(self.around.with_title, |this| {
                this.child(
                    div()
                        .text_size(TEXT_TITLE)
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(format!("{} #{number}", pr.title)),
                )
            })
            .child(
                line()
                    .children(facts.iter().flatten().map(|fact| fact_chip(fact, theme)))
                    .when(pr.is_cross_repository, |this| {
                        this.child(chip("fork", Tone::Warn, theme))
                    })
                    .when(pr.auto_merge_enabled, |this| {
                        this.child(chip("Auto-merge", Tone::Info, theme))
                    })
                    .children(threads)
                    .child(div().flex_1())
                    .child(
                        button("pull-discuss", "Discuss in Manvi", Tone::Neutral, theme).on_click(
                            cx.listener(|this, _, _, cx| {
                                if let Some(pr) = this.pr() {
                                    let text = discussion_prompt(pr, &this.around.slug);
                                    this.hand_over(text, AgentTarget::Manvi, cx);
                                }
                            }),
                        ),
                    )
                    .child(press(
                        "pull-refresh",
                        label,
                        Tone::Neutral,
                        off,
                        theme,
                        cx,
                        |this: &mut Self, window, cx| this.refresh(window, cx),
                    ))
                    .when(crate::model::text::web_address(&url).is_some(), |this| {
                        this.child(
                            button("pull-open", "Open on GitHub", Tone::Neutral, theme).on_click(
                                cx.listener(move |this, _, _, cx| this.open_url(&url, cx)),
                            ),
                        )
                    }),
            )
            .child(
                line()
                    .text_size(TEXT_META)
                    .text_color(theme.muted)
                    .child(format!("by {author}"))
                    .child(branch)
                    .child(churn(pr.additions, pr.deletions, theme))
                    .child(format!(
                        "in {} file{}",
                        pr.changed_files,
                        if pr.changed_files == 1 { "" } else { "s" }
                    ))
                    .children(when("pull-opened", "opened ", &pr.created_at, theme))
                    .children(when("pull-updated", "updated ", &pr.updated_at, theme))
                    .child(format!(
                        "as of {}",
                        waylode_gpui_views::kit::format::date_time(self.read_at)
                    )),
            )
            .children(self.stack_bar(theme, cx))
    }

    fn notices(&self, pr: &PullRequestDetail, theme: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let mut out = column();
        if let Some(why) = self.detail.error() {
            let text = format!("{why} What is shown is from the last read.");
            out = out.child(retry(
                "pull-stale",
                text,
                theme,
                cx,
                |this: &mut Self, w, cx| this.load(w, cx),
            ));
        }
        if self.has_new_commits() {
            let text = format!(
                "New commits arrived. This still shows {}; the head is now {}.",
                short_hash(&pr.head_oid),
                short_hash(&self.around.list_head)
            );
            out = out.child(notice("pull-new", text, Tone::Warn, theme).child(press(
                "pull-new-refresh",
                "Refresh",
                Tone::Neutral,
                self.blocked(),
                theme,
                cx,
                |this: &mut Self, window, cx| this.refresh(window, cx),
            )));
        }
        if !self.earlier.is_empty() {
            let count = self.earlier.len();
            let (s, is, it) = if count == 1 {
                (" was", "is", "it")
            } else {
                ("s were", "are", "them")
            };
            let text = format!("{count} inline comment{s} written on an earlier commit and {is} not part of a review of this one.");
            out = out
                .child(notice("pull-earlier", text, Tone::Info, theme).child(press(
                    "pull-earlier-discard",
                    format!("Discard {it}"),
                    Tone::Danger,
                    self.blocked(),
                    theme,
                    cx,
                    move |this: &mut Self, window, cx| {
                        let message = format!("{count} inline comment{s} written on an earlier commit. They are only kept on this computer and cannot be brought back.");
                        this.discard(
                            true,
                            "Discard earlier comments?",
                            &message,
                            "Discard",
                            window,
                            cx,
                            |this, _, cx| {
                                let gone = std::mem::take(&mut this.earlier);
                                let warning =
                                    this.comments.as_mut().and_then(|c| c.discard(&gone));
                                this.warn(warning);
                                cx.notify();
                            },
                        );
                    },
                )))
                .children(self.earlier.iter().take(50).map(|comment| {
                    line()
                        .pl(px(12.))
                        .child(caption(
                            format!("{}:{}", comment.file_path, comment.start_line),
                            theme,
                        ))
                        .child(comment.note.clone())
                }))
                .when(count > 50, |this| {
                    this.child(caption(format!("{} more are not listed.", count - 50), theme))
                });
        }
        out
    }
}

impl Render for PullView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let Some(pr) = self.pr().cloned() else {
            let why = self.detail.error().map(str::to_string);
            return column()
                .id("pull")
                .debug_selector(|| "pull".into())
                .track_focus(&self.focus)
                .child(match why {
                    Some(why) => retry(
                        "pull-failed",
                        why,
                        &theme,
                        cx,
                        |this: &mut Self, window, cx| this.load(window, cx),
                    )
                    .into_any_element(),
                    None => {
                        let what = format!("pull request #{}", self.number);
                        loading("pull-loading", what, &theme, cx).into_any_element()
                    }
                });
        };
        let body = match self.tab {
            DetailTab::Overview => self.overview(&pr, &theme, cx),
            DetailTab::Conversation => self.talk(&theme, cx),
            DetailTab::Files => self.files_tab(&pr, &theme, cx),
        };
        column()
            .id("pull")
            .debug_selector(|| "pull".into())
            .track_focus(&self.focus)
            .gap(px(10.))
            .child(self.header(&pr, &theme, cx))
            .child(self.notices(&pr, &theme, cx))
            .child(self.tabs(&theme, cx))
            .children(
                self.problem
                    .clone()
                    .map(|problem| problem_notice("pull-problem", &problem, &theme, cx)),
            )
            .child(body)
            .children(self.desk.draw())
    }
}
