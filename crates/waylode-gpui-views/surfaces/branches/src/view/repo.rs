// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The repository the views of this crate share: what was last read of it, what
//! is running in it, and when to read it again.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use gpui::{App, AppContext as _, Context, EventEmitter, Task};
use waylode_gpui_views::kit::load::Turn;
use waylode_gpui_views::kit::{Load, Prefs};

use crate::backend::Backend;
use crate::model::pull_request::{ByHead, Scope};
use crate::model::{remotes, stash};
use crate::wire::*;

/// What [`Repo::act`] answers when the same thing is still running. Nobody is
/// told: they pressed twice.
pub const ALREADY_RUNNING: &str = "This is already running.";
pub const NO_REPOSITORY: &str = "No repository is open.";
pub const REPOSITORY_CHANGED: &str =
    "The repository changed while this was waiting; nothing was run.";

/// A part of the repository that is read by itself and can fail by itself.
#[derive(Default)]
pub struct Facet<T> {
    load: Load<T>,
    turn: Turn,
}

impl<T> std::ops::Deref for Facet<T> {
    type Target = Load<T>;

    fn deref(&self) -> &Load<T> {
        &self.load
    }
}

/// Another repository is open, or none.
pub struct Switched;

pub struct Repo {
    backend: Arc<dyn Backend>,
    prefs: Arc<dyn Prefs>,
    path: Option<String>,
    pub statuses: Facet<Vec<FileStatus>>,
    pub branches: Facet<Vec<BranchInfo>>,
    pub tags: Facet<TagList>,
    pub stash: Facet<StashList>,
    pub operation: Facet<Option<RepoOperation>>,
    pub trust: Facet<TrustPreview>,
    pub github: Facet<GitHubContext>,
    about: Facet<ResolvedRepo>,
    /// Asked only when Git does not answer.
    preflight: Facet<GitPreflight>,
    stats: Facet<BranchStatsReport>,
    by_head: ByHead,
    signatures: HashMap<String, CommitSignatureCheck>,
    verifying: HashSet<String>,
    /// What changes the repository now, by the name given to [`Self::act`].
    running: Vec<String>,
    auto_fetch: Task<()>,
    auto_fetch_error: Option<String>,
}

impl EventEmitter<Switched> for Repo {}

type Pick<T> = fn(&mut Repo) -> &mut Facet<T>;

impl Repo {
    pub fn new(
        backend: Arc<dyn Backend>,
        prefs: Arc<dyn Prefs>,
        path: Option<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            backend,
            prefs,
            path: None,
            statuses: Facet::default(),
            branches: Facet::default(),
            tags: Facet::default(),
            stash: Facet::default(),
            operation: Facet::default(),
            trust: Facet::default(),
            github: Facet::default(),
            about: Facet::default(),
            preflight: Facet::default(),
            stats: Facet::default(),
            by_head: ByHead::default(),
            signatures: HashMap::new(),
            verifying: HashSet::new(),
            running: Vec::new(),
            auto_fetch: Task::ready(()),
            auto_fetch_error: None,
        };
        this.open(path, cx);
        this
    }

    pub fn path(&self) -> Option<&str> {
        self.path.as_deref()
    }

    pub fn prefs(&self) -> &Arc<dyn Prefs> {
        &self.prefs
    }

    /// Shows another repository. Answers about the one before are dropped.
    pub fn open(&mut self, path: Option<String>, cx: &mut Context<Self>) {
        if self.path == path && path.is_some() {
            return;
        }
        self.path = path;
        let forget = |turn: &mut Turn| {
            turn.next();
        };
        macro_rules! clear {
            ($($facet:ident)*) => { $( self.$facet.load = Load::default(); forget(&mut self.$facet.turn); )* };
        }
        clear!(statuses branches tags stash operation trust github about preflight stats);
        self.by_head = ByHead::default();
        self.signatures.clear();
        self.verifying.clear();
        self.running.clear();
        self.auto_fetch_error = None;
        self.refresh(cx);
        self.schedule_auto_fetch(cx);
        cx.emit(Switched);
        cx.notify();
    }

    fn load<T: Send + 'static>(
        &mut self,
        pick: Pick<T>,
        read: fn(&dyn Backend, &str) -> Result<T, String>,
        then: fn(&mut Self, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let facet = pick(self);
        facet.load.start();
        let turn = facet.turn.next();
        let backend = self.backend.clone();
        let read = cx.background_spawn(async move { read(&*backend, &path) });
        cx.spawn(async move |this, cx| {
            let answer = read.await;
            // An error here means that the repository view is gone.
            let _ = this.update(cx, |this, cx| {
                let facet = pick(this);
                if facet.turn.is_current(turn) {
                    facet.load.finish(answer);
                    then(this, cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Reads everything again. What is shown stays until the answers are in.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        fn nothing(_: &mut Repo, _: &mut Context<Repo>) {}
        self.load(
            |this| &mut this.about,
            |b, r| b.resolve_repo(r),
            nothing,
            cx,
        );
        self.load(
            |this| &mut this.statuses,
            |b, r| b.status(r),
            |this, cx| {
                if this.statuses.error().is_some() {
                    this.load(
                        |this| &mut this.preflight,
                        |b, _| b.git_preflight(),
                        nothing,
                        cx,
                    );
                }
            },
            cx,
        );
        self.load_branches(cx);
        self.load(|this| &mut this.tags, |b, r| b.tags(r), nothing, cx);
        self.load(
            |this| &mut this.stash,
            |b, r| b.stash_list(r).and_then(stash::check),
            nothing,
            cx,
        );
        self.load(
            |this| &mut this.operation,
            |b, r| b.repo_operation(r),
            nothing,
            cx,
        );
        self.load(
            |this| &mut this.trust,
            |b, r| b.repository_trust(r),
            nothing,
            cx,
        );
        self.load(
            |this| &mut this.github,
            |b, r| b.github_context(r),
            |this, _| {
                let prs = this.github.value().map(|read| &read.pull_requests[..]);
                this.by_head = ByHead::new(prs.unwrap_or_default());
            },
            cx,
        );
        cx.notify();
    }

    fn load_branches(&mut self, cx: &mut Context<Self>) {
        self.load(
            |this| &mut this.branches,
            |b, r| b.branches(r),
            |this, cx| {
                if this.branches.error().is_none() {
                    this.apply_stats();
                    this.load_stats(cx);
                }
            },
            cx,
        );
    }

    /// Sizes are read a part at a time: the host says when there is more.
    fn load_stats(&mut self, cx: &mut Context<Self>) {
        self.load(
            |this| &mut this.stats,
            |b, r| b.branch_stats(r),
            |this, cx| {
                this.apply_stats();
                let more = |report: &BranchStatsReport| report.capped && report.computed > 0;
                if this.stats.error().is_none() && this.stats.value().is_some_and(more) {
                    this.load_stats(cx);
                }
            },
            cx,
        );
    }

    /// Puts the sizes on the branches that still have the same tip.
    fn apply_stats(&mut self) {
        let Some(report) = self.stats.load.value() else {
            return;
        };
        let sizes: HashMap<_, _> = report
            .updates
            .iter()
            .map(|size| ((&size.name, size.is_remote, &size.tip_commit_id), size))
            .collect();
        for branch in self.branches.load.value_mut().into_iter().flatten() {
            let key = (&branch.name, branch.is_remote, &branch.tip_commit_id);
            let Some(size) = sizes.get(&key) else {
                continue;
            };
            branch.additions = size.additions;
            branch.deletions = size.deletions;
            branch.files_changed = size.files_changed;
            branch.commits_ahead_of_base = size.commits_ahead_of_base;
            branch.commits_behind_base = size.commits_behind_base;
            if !report.compared_to.is_empty() {
                branch.compared_to = Some(report.compared_to.clone());
            }
        }
    }

    pub fn stats_failed(&self) -> bool {
        self.stats.error().is_some()
    }

    pub fn stats_pending(&self) -> bool {
        self.stats.is_loading()
    }

    pub fn status_list(&self) -> &[FileStatus] {
        self.statuses.value().map_or(&[], Vec::as_slice)
    }

    pub fn branch_list(&self) -> &[BranchInfo] {
        self.branches.value().map_or(&[], Vec::as_slice)
    }

    pub fn tag_list(&self) -> &[TagInfo] {
        self.tags.value().map_or(&[], |list| &list.tags)
    }

    pub fn stash_entries(&self) -> &[StashEntry] {
        self.stash.value().map_or(&[], |list| &list.entries)
    }

    pub fn is_bare(&self) -> bool {
        self.about.value().is_some_and(|about| about.is_bare)
    }

    pub fn conflicted(&self) -> usize {
        let files = self.status_list();
        files.iter().filter(|file| file.is_conflicted).count()
    }

    /// The checked-out branch, `None` on a detached HEAD or before it is read.
    pub fn current(&self) -> Option<&BranchInfo> {
        self.branch_list()
            .iter()
            .find(|branch| branch.is_current && !branch.is_remote)
    }

    pub fn default_branch(&self) -> Option<&str> {
        self.branch_list()
            .iter()
            .find(|branch| branch.is_default && !branch.is_remote)
            .map(|branch| branch.name.as_str())
    }

    /// What is wrong with Git itself, when that is why reads fail.
    pub fn git_problem(&self) -> Option<&str> {
        let preflight = self.preflight.value()?;
        match preflight.status {
            PreflightStatus::Ok | PreflightStatus::Unchecked => None,
            _ => Some(
                preflight
                    .message
                    .as_deref()
                    .unwrap_or("Git couldn't be used."),
            ),
        }
    }

    pub fn pull_scope(&self) -> Scope {
        Scope {
            default_branch: self.default_branch().map(str::to_string),
            remote: self.github.value().map(|read| read.remote_name.clone()),
            names: self
                .branch_list()
                .iter()
                .map(|branch| branch.name.clone())
                .collect(),
        }
    }

    pub fn pull_request(&self, branch: &BranchInfo, scope: &Scope) -> Option<&PullRequestInfo> {
        self.by_head.find(branch, scope)
    }

    pub fn is_running(&self, what: &str) -> bool {
        self.running.iter().any(|name| name == what)
    }

    /// Whether anything whose name starts so is running: `pull` is also a pull
    /// with a rebase.
    pub fn is_running_any(&self, prefix: &str) -> bool {
        self.running
            .iter()
            .any(|name| name.split('-').next() == Some(prefix))
    }

    pub fn is_busy(&self) -> bool {
        !self.running.is_empty()
    }

    /// What the pill says while a remote is being talked to.
    pub fn remote_label(&self) -> Option<&'static str> {
        self.running.iter().find_map(|name| {
            Some(match name.as_str() {
                "fetch" => "Fetching…",
                "pull" => "Pulling…",
                "pull-rebase" => "Pulling (rebase)…",
                "push" => "Pushing…",
                "push-force" => "Force pushing…",
                _ => return None,
            })
        })
    }

    /// Asks the host something, off the main thread.
    pub fn ask<T: Send + 'static>(
        &self,
        read: impl FnOnce(&dyn Backend, &str) -> Result<T, String> + Send + 'static,
        cx: &App,
    ) -> Task<Result<T, String>> {
        let Some(path) = self.path.clone() else {
            return Task::ready(Err(NO_REPOSITORY.into()));
        };
        let backend = self.backend.clone();
        cx.background_spawn(async move { read(&*backend, &path) })
    }

    /// Changes the repository at `path` and reads it again. It is refused when
    /// another one is open now, or when the same thing is still running.
    pub fn act<T: Send + 'static>(
        &mut self,
        path: &str,
        what: impl Into<String>,
        change: impl FnOnce(&dyn Backend, &str) -> Result<T, String> + Send + 'static,
        cx: &mut Context<Self>,
    ) -> Task<Result<T, String>> {
        let what = what.into();
        let refused = if self.path.as_deref() != Some(path) {
            Some(REPOSITORY_CHANGED)
        } else if self.is_running(&what) {
            Some(ALREADY_RUNNING)
        } else {
            None
        };
        match refused {
            Some(why) => Task::ready(Err(why.to_string())),
            None => {
                self.running.push(what.clone());
                cx.notify();
                let work = self.ask(change, cx);
                let path = path.to_string();
                cx.spawn(async move |this, cx| {
                    let answer = work.await;
                    // An error here means that the repository view is gone.
                    let _ = this.update(cx, |this, cx| {
                        if this.path.as_deref() == Some(&path) {
                            this.running.retain(|name| *name != what);
                            this.refresh(cx);
                        }
                    });
                    answer
                })
            }
        }
    }

    pub fn signature(&self, tag: &str) -> Option<&CommitSignatureCheck> {
        self.signatures.get(tag)
    }

    pub fn is_verifying(&self, tag: &str) -> bool {
        self.verifying.contains(tag)
    }

    /// Checks the signature of a tag and keeps the answer for its row.
    pub fn verify_tag(
        &mut self,
        tag: &str,
        cx: &mut Context<Self>,
    ) -> Task<Result<CommitSignatureCheck, String>> {
        self.verifying.insert(tag.to_string());
        cx.notify();
        let name = tag.to_string();
        let path = self.path.clone();
        let check = self.ask(
            {
                let name = name.clone();
                move |b, r| b.verify_tag_signature(r, &name)
            },
            cx,
        );
        cx.spawn(async move |this, cx| {
            let answer = check.await;
            // An error here means that the repository view is gone.
            let _ = this.update(cx, |this, cx| {
                if this.path == path {
                    this.verifying.remove(&name);
                    match &answer {
                        Ok(check) => this.signatures.insert(name, check.clone()),
                        Err(_) => this.signatures.remove(&name),
                    };
                    cx.notify();
                }
            });
            answer
        })
    }

    pub fn auto_fetch(&self) -> remotes::AutoFetch {
        match &self.path {
            Some(path) => remotes::auto_fetch(&*self.prefs, path),
            None => remotes::AutoFetch::default(),
        }
    }

    pub fn auto_fetch_error(&self) -> Option<&str> {
        self.auto_fetch_error.as_deref()
    }

    pub fn set_auto_fetch(
        &mut self,
        setting: remotes::AutoFetch,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let path = self.path.clone().ok_or(NO_REPOSITORY)?;
        remotes::set_auto_fetch(&*self.prefs, &path, setting)?;
        self.auto_fetch_error = None;
        self.schedule_auto_fetch(cx);
        cx.notify();
        Ok(())
    }

    /// Fetches the open repository every so often. It waits its turn: nothing
    /// is fetched while something else runs.
    fn schedule_auto_fetch(&mut self, cx: &mut Context<Self>) {
        let setting = self.auto_fetch();
        if !setting.enabled {
            self.auto_fetch = Task::ready(());
            return;
        }
        let every = Duration::from_secs(u64::from(setting.minutes) * 60);
        self.auto_fetch = cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(every).await;
            let fetch = this.update(cx, |this, cx| {
                let path = this.path.clone().filter(|_| !this.is_busy())?;
                Some(this.act(&path, "fetch", |b, r| b.fetch(r, None, None), cx))
            });
            let answer = match fetch {
                Ok(Some(fetch)) => fetch.await,
                Ok(None) => continue,
                Err(_) => return,
            };
            let error = match answer {
                Ok(Outcome::Done(_) | Outcome::Refused(Refusal::Cancelled(_))) => None,
                Ok(Outcome::Refused(refusal)) => Some(refusal.message().to_string()),
                Err(why) => Some(why),
            };
            let kept = this.update(cx, |this, cx| {
                this.auto_fetch_error = error;
                cx.notify();
            });
            if kept.is_err() {
                return;
            }
        });
    }
}
