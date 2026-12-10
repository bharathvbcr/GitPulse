//! Carries CI results on an agent's branch to its task.
//!
//! An agent that pushes `gitpulse/<task>-<id>` and walks away is waiting on a
//! workflow nobody is looking at. This watcher polls GitHub Actions for the
//! repositories that have such a branch, and when a run it saw moving settles
//! it tells the store with `signals.record`. The store makes one inbox notice
//! of it (`run_ci_passed`, `run_ci_failed`, `run_ci_cancelled`) and the
//! existing native notification coordinator delivers that notice: this module
//! has no delivery code and posts nothing itself. A failure also leaves a log
//! block on the task (workflow, run URL, head commit, conclusion; never the
//! run's output) the way a held verification does.
//!
//! The rules, each pinned by a test:
//! - **What is watched.** A run that is live, or ended within
//!   [`FINISHED_WINDOW_SECS`], whose branch is an attempt branch
//!   (`refs/heads/gitpulse/…` or `refs/heads/mavi/…`). A repository is polled only while it has such a
//!   run, and a finished CI run is attributed to an attempt only by the branch
//!   GitHub says it ran on. Never by commit: an attempt's recorded commit is
//!   where it started, so CI on it is the base branch's own. A signal's branch
//!   is the run's, and a record that would name any other is refused.
//! - **One decision.** What counts as a finish is `github::outcome`: the same
//!   classifier and the same baseline the Remote panel reads. A run already
//!   settled when first seen is history, and `cancelled` is its own kind.
//! - **Trust first.** A repository the user has not trusted is never polled and
//!   is reported as untrusted, not as a `gh` problem.
//! - **Bounded.** At most [`POLLS_PER_SWEEP`] repositories are asked per sweep,
//!   at most [`MAX_CALLS`] `gh` calls per [`CALL_WINDOW`] in all, a failing
//!   repository backs off up to [`BACKOFF_MAX`], and the retry queue holds
//!   [`MAX_RETRY`] results.
//! - **Honest.** `gh` missing or unauthenticated, an untrusted repository, a
//!   spent call budget and a capped listing are each their own state in
//!   [`RepoStatus`] ([`WatchState`] and `capped`); none of them reads as "no
//!   CI". A listing that turns capped is also logged once, as a warning. A
//!   result that could not be recorded is retried and then logged, never
//!   dropped silently.
//! - **Idempotent.** The store de-duplicates on (task, source, run, conclusion),
//!   so a re-poll answers `recorded: false` and writes neither a second notice
//!   nor a second log block.
//!
//! Security: this adds a reader of GitHub (through the existing `gh` loader and
//! its trust gate) and a writer of one store method, `signals.record`, which
//! is host-only: the renderer cannot forge a CI verdict through the generic
//! request path (see `WorkbenchState::request`). Nothing here widens what can
//! run, and a signal carries no authority over a task, a run or a proposal.

use super::intake;
use super::{query, WorkbenchError, WorkbenchState};
use crate::github::ci_watch_playbook::{
    CiAutoFixPlaybook, CiFailureEvent, CiFixLaneLaunchSpec, CiPlaybookEngine, PlaybookEvaluation,
};
use crate::github::forge::{ForgeKind, ForgeRepoRef};
use crate::github::outcome::{Finished, RunOutcome};
use crate::github::GitHubRunsReport;
use dc_store::Store;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// A run that ended this long ago is no longer waited on.
pub(crate) const FINISHED_WINDOW_SECS: i64 = 2 * 60 * 60;
/// How often a repository with a run in flight is asked.
pub(crate) const ACTIVE_POLL: Duration = Duration::from_secs(30);
/// How often a watched repository with nothing in flight is asked.
pub(crate) const IDLE_POLL: Duration = Duration::from_secs(120);
/// The longest a failing repository waits between asks.
pub(crate) const BACKOFF_MAX: Duration = Duration::from_secs(600);
/// Repositories asked in one sweep.
pub(crate) const POLLS_PER_SWEEP: usize = 2;
/// `gh` calls the watcher makes across all repositories in one [`CALL_WINDOW`].
pub(crate) const MAX_CALLS: usize = 40;
pub(crate) const CALL_WINDOW: Duration = Duration::from_secs(600);
/// Results acted on per sweep.
const FINISH_BATCH: usize = 32;
/// Results kept for another try after a store write failed.
pub(crate) const MAX_RETRY: usize = 64;
/// Writes tried before a result is given up on and logged.
const MAX_ATTEMPTS: u8 = 3;
/// Run pages read per sweep, 200 runs each, newest first.
const MAX_PAGES: usize = 3;
const SWEEP_PERIOD: Duration = Duration::from_secs(5);
const RELAXED_SWEEP_PERIOD: Duration = Duration::from_secs(30);
/// Hard size cap on `.gitpulse/ci-watch.json` (read only for trusted repos).
const MAX_REPO_CONFIG_BYTES: usize = 64 * 1024;
/// Bounded queue of push-triggered wake notifications waiting for the next sweep.
const MAX_PUSH_WAKE_QUEUE: usize = 64;
/// Bounded queue of reviewable playbook proposals awaiting explicit user approval.
const MAX_PENDING_PROPOSALS: usize = 32;

/// Per-repository opt-in CI watcher configuration loaded from
/// `.gitpulse/ci-watch.json` for trusted repositories.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RepoWatchConfig {
    /// When true, active task runs on standard (non-`refs/heads/gitpulse/`)
    /// branches are watched and matched by exact branch name. Commit-based
    /// attribution remains strictly forbidden.
    #[serde(default)]
    pub watch_standard_branches: bool,
    /// Opt-in declarative auto-fix playbooks evaluated on settled CI failures
    /// for trusted repositories. Emits reviewable [`CiFixLaneLaunchSpec`]
    /// proposals only and never launches an agent lane automatically.
    #[serde(default)]
    pub playbooks: Vec<CiAutoFixPlaybook>,
}

/// Reads `.gitpulse/ci-watch.json` from a **trusted** repository root.
/// Refuses symlinks, non-regular files, and files over [`MAX_REPO_CONFIG_BYTES`].
pub(crate) fn load_repo_watch_config(checkout: &str) -> RepoWatchConfig {
    let path = Path::new(checkout).join(".gitpulse").join("ci-watch.json");
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(_) => return RepoWatchConfig::default(),
    };
    if !meta.file_type().is_file() || meta.len() > MAX_REPO_CONFIG_BYTES as u64 {
        log::warn!(
            target: "workbench",
            "ci watch {checkout}: refusing .gitpulse/ci-watch.json (not a regular file under {MAX_REPO_CONFIG_BYTES} bytes)"
        );
        return RepoWatchConfig::default();
    }
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(error) => {
            log::warn!(target: "workbench", "ci watch {checkout}: could not read .gitpulse/ci-watch.json: {error}");
            return RepoWatchConfig::default();
        }
    };
    match serde_json::from_str(&raw) {
        Ok(config) => config,
        Err(error) => {
            log::warn!(target: "workbench", "ci watch {checkout}: invalid .gitpulse/ci-watch.json: {error}");
            RepoWatchConfig::default()
        }
    }
}

/// Push-triggered wake channel connecting local `git push` commands to the
/// background watcher loop.
struct PushWakeSignal {
    queue: Mutex<VecDeque<String>>,
    cvar: Condvar,
}

impl PushWakeSignal {
    fn new() -> Self {
        Self {
            queue: Mutex::new(VecDeque::new()),
            cvar: Condvar::new(),
        }
    }

    fn push(&self, checkout: String) {
        let mut queue = self
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if queue.len() >= MAX_PUSH_WAKE_QUEUE {
            queue.pop_front();
        }
        queue.push_back(checkout);
        self.cvar.notify_one();
    }

    fn take_all(&self) -> Vec<String> {
        let mut queue = self
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        queue.drain(..).collect()
    }

    fn wait_timeout(&self, timeout: Duration) {
        let queue = self
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !queue.is_empty() {
            return;
        }
        let _ = self.cvar.wait_timeout(queue, timeout);
    }
}

fn push_wake_signal() -> &'static PushWakeSignal {
    static SIGNAL: OnceLock<PushWakeSignal> = OnceLock::new();
    SIGNAL.get_or_init(PushWakeSignal::new)
}

/// Resolves a pushed worktree or repository path to its canonical main checkout
/// path so it matches `Candidate::checkout`.
fn canonical_checkout_for_push(repo_path: &str) -> String {
    let path = Path::new(repo_path);
    if let Ok(common) = crate::engine::git_cli::git_text(
        path,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    ) {
        let common_path = Path::new(common.trim());
        if common_path.file_name().and_then(|n| n.to_str()) == Some(".git") {
            if let Some(parent) = common_path.parent() {
                if let Ok(canon) = parent.canonicalize() {
                    if let Some(s) = canon.to_str() {
                        return s.to_owned();
                    }
                }
                if let Some(s) = parent.to_str() {
                    return s.to_owned();
                }
            }
        }
    }
    path.canonicalize()
        .ok()
        .and_then(|p| p.to_str().map(str::to_owned))
        .unwrap_or_else(|| repo_path.to_owned())
}

/// Notifies the CI watcher that a local `git push` succeeded for `repo_path`.
/// Wakes the background loop immediately so the next sweep resets `next_due`
/// for the repository (while still honoring `MAX_CALLS` and failure backoff).
pub(crate) fn notify_push(repo_path: &str) {
    let checkout = canonical_checkout_for_push(repo_path);
    push_wake_signal().push(checkout);
}

fn host_proposals() -> &'static Mutex<VecDeque<CiFixLaneLaunchSpec>> {
    static PROPOSALS: OnceLock<Mutex<VecDeque<CiFixLaneLaunchSpec>>> = OnceLock::new();
    PROPOSALS.get_or_init(|| Mutex::new(VecDeque::new()))
}

const ATTEMPT_PREFIXES: &[&str] = &["refs/heads/gitpulse/", "refs/heads/mavi/"];

fn is_attempt_ref(head_ref: &str) -> bool {
    ATTEMPT_PREFIXES
        .iter()
        .any(|prefix| head_ref.starts_with(prefix))
}

/// A run the watcher is following: where it works and what CI should say about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Candidate {
    pub run_id: String,
    pub task_id: String,
    /// The branch the attempt works on, without `refs/heads/`.
    pub branch: Option<String>,
    /// The branch is an attempt branch (`refs/heads/gitpulse/…`). By default
    /// only these are matched by branch name and make a repository worth
    /// polling; repositories with `watch_standard_branches` enabled also watch
    /// active task runs on standard named branches.
    pub attempt: bool,
    /// The repository's main checkout, which outlives the attempt's worktree.
    pub checkout: String,
}

impl Candidate {
    /// Whether this candidate makes its repository eligible for polling and
    /// branch-name matching under `watch_standard_branches`.
    pub(crate) fn watchable(&self, watch_standard_branches: bool) -> bool {
        self.attempt
            || (watch_standard_branches && self.branch.as_deref().is_some_and(|b| !b.is_empty()))
    }
}

/// Whether a run still deserves watching, and what it is, from a `runs.list` item.
///
/// Live is the store's own definition of an active attempt. A finished one
/// stays for [`FINISHED_WINDOW_SECS`] after it finished, since an agent pushes
/// and exits and the workflow outlives it.
pub(crate) fn candidate_of(run: &Value, now: i64) -> Option<Candidate> {
    let state = run["state"].as_str()?;
    let live = match state {
        "starting" | "running" | "unresolved" => true,
        // A launch that was prepared and never claimed before it expired never
        // ran an agent, so it has no branch of its own to wait on.
        "prepared" if run["expires_at"].as_i64().is_some_and(|at| at > now) => true,
        "prepared" => return None,
        _ => false,
    };
    if !live {
        let ended = run["finished_at"]
            .as_i64()
            .or_else(|| run["updated_at"].as_i64())?;
        if now.saturating_sub(ended) > FINISHED_WINDOW_SECS {
            return None;
        }
    }
    let head_ref = run["head_ref"].as_str();
    let branch = head_ref
        .and_then(|name| name.strip_prefix("refs/heads/"))
        .map(str::to_owned);
    let common = Path::new(run["git_common_dir"].as_str()?);
    let checkout = match common.file_name().and_then(|name| name.to_str()) {
        Some(".git") => common.parent()?.to_str()?.to_owned(),
        _ => run["cwd"].as_str()?.to_owned(),
    };
    Some(Candidate {
        run_id: run["id"].as_str()?.to_owned(),
        task_id: run["task_id"].as_str()?.to_owned(),
        attempt: head_ref.is_some_and(is_attempt_ref),
        branch,
        checkout,
    })
}

/// The runs worth watching, newest first, and whether more were left unread.
fn watch_set(store: &Store, now: i64) -> Result<(Vec<Candidate>, bool), WorkbenchError> {
    let mut found = Vec::new();
    let mut cursor: Option<String> = None;
    let mut more = false;
    for page_number in 0..MAX_PAGES {
        let mut input = json!({"newest": true, "limit": 200});
        if let Some(cursor) = &cursor {
            input["cursor"] = json!(cursor);
        }
        let page = query(store, "runs.list", &input.to_string())?;
        let items = page["items"]
            .as_array()
            .ok_or_else(|| WorkbenchError::new("protocol_error", "Invalid run page."))?;
        found.extend(items.iter().filter_map(|run| candidate_of(run, now)));
        more = page["has_more"] == true;
        match page["next_cursor"].as_str() {
            Some(next) if more && page_number + 1 < MAX_PAGES => cursor = Some(next.into()),
            _ => break,
        }
    }
    Ok((found, more))
}

/// The attempt a finished CI run belongs to: the one whose branch is the
/// branch the forge says the run ran on.
///
/// Never by commit. A run's `head_oid` is the commit the attempt *started*
/// from, not a tip it pushed, so CI on that commit is the base branch's own
/// (main's push run, say) and is nobody's result here. The store holds no
/// attempt tip, so branch is the only honest key.
#[cfg(test)]
pub(crate) fn matching<'a>(
    candidates: &'a [Candidate],
    run: &crate::github::WorkflowRunInfo,
) -> Option<&'a Candidate> {
    matching_with_options(candidates, run, false)
}

/// Variant of [`matching`] that honors a repository's opt-in
/// `watch_standard_branches` setting while keeping commit-based attribution
/// strictly forbidden.
pub(crate) fn matching_with_options<'a>(
    candidates: &'a [Candidate],
    run: &crate::github::WorkflowRunInfo,
    watch_standard_branches: bool,
) -> Option<&'a Candidate> {
    if run.head_branch.is_empty() {
        return None;
    }
    candidates.iter().find(|candidate| {
        candidate.watchable(watch_standard_branches)
            && candidate.branch.as_deref() == Some(run.head_branch.as_str())
    })
}

/// How long a repository that failed `failures` times in a row waits.
pub(crate) fn backoff(failures: u32) -> Duration {
    let doubled = IDLE_POLL.saturating_mul(1u32 << failures.min(8));
    doubled.min(BACKOFF_MAX)
}

/// Everything the watcher reads from outside the store. Tests supply their own.
pub(crate) trait Backend {
    /// `Ok(false)` is "not trusted"; `Err` is "could not tell".
    fn trusted(&self, checkout: &str) -> Result<bool, String>;
    /// The forge remote the checkout names, read from git and never from the
    /// forge API, so a finish can be attributed before this watcher has asked
    /// the repository itself. `Ok(None)` is "the repository has no supported
    /// forge remote"; `Err` is "could not tell". Each costs a `git` process,
    /// so the caller asks rarely.
    fn remote(&self, checkout: &str) -> Result<Option<ForgeRepoRef>, String>;
    /// One CI listing for the repository at `checkout`, routed by `remote`'s
    /// [`ForgeKind`]. It folds a checked report into the shared baseline
    /// (`github::outcome`) before it returns.
    fn runs(&self, checkout: &str, remote: Option<&ForgeRepoRef>) -> GitHubRunsReport;
    /// Per-repository opt-in CI watch configuration (standard-branch matching
    /// and opt-in playbooks). Implementations must enforce repository trust
    /// before reading repository-local config.
    fn repo_config(&self, checkout: &str) -> RepoWatchConfig {
        let _ = checkout;
        RepoWatchConfig::default()
    }
    /// Drains repository checkout paths that received a local `git push` since
    /// the last sweep.
    fn take_pushed_repos(&self) -> Vec<String> {
        Vec::new()
    }
    /// Fetches bounded raw failure logs for a settled CI failure when an
    /// opt-in playbook is enabled on a trusted repository. Returns empty string
    /// when unavailable.
    fn failure_log(
        &self,
        checkout: &str,
        remote: Option<&ForgeRepoRef>,
        run: &crate::github::WorkflowRunInfo,
    ) -> String {
        let _ = (checkout, remote, run);
        String::new()
    }
    /// Records a reviewable [`CiFixLaneLaunchSpec`] proposal for explicit user
    /// approval. Must never launch an agent lane automatically.
    fn emit_playbook_proposal(&self, candidate: &Candidate, spec: &CiFixLaneLaunchSpec) {
        let _ = (candidate, spec);
    }
    /// The finishes the baseline has seen since the last call, oldest first.
    fn take_finished(&self, max: usize) -> Vec<Finished>;
    /// Finishes that were lost because nobody drained them in time.
    fn dropped(&self) -> u64;
    /// Tells the notification coordinator something new is pending.
    fn wake(&self);
    fn now(&self) -> Instant;
    fn unix_now(&self) -> i64;
    fn cancelled(&self) -> bool;
}

/// Why a repository is in the state it is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WatchState {
    /// Found, not asked yet.
    Waiting,
    /// Asked, and the listing was read.
    Watching,
    /// `gh` is missing, not signed in, rate limited or failing. Not "no CI".
    Unavailable,
    /// The repository is not trusted, so it was not asked.
    Untrusted,
    /// Whether the repository is trusted could not be read.
    TrustUnknown,
    /// The call budget for this window is spent; the ask is deferred.
    Throttled,
    /// The checkout is gone, so there is nowhere to ask from.
    NoCheckout,
    /// The repository has no GitHub remote, so there is no CI to read. That is
    /// a fact about the repository, not a fault, and nothing is asked.
    NoRemote,
}

/// What the watcher can say about one repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct RepoStatus {
    pub checkout: String,
    pub state: WatchState,
    /// Why, in words; empty while watching normally.
    pub reason: String,
    /// The listing was cut short, so a run may have been missed: one that was
    /// moving and fell off the end can no longer be followed.
    pub capped: bool,
}

struct Repo {
    /// Host-qualified `{host}/{full_path}` once git or a listing has said so.
    remote: Option<String>,
    /// Classified forge remote (`GitHub`, `GitLab`, `Bitbucket`) once git has said so.
    remote_ref: Option<ForgeRepoRef>,
    /// Whether this repository opts into watching standard (non-`gitpulse/`) task branches.
    watch_standard_branches: bool,
    /// Not before this is the remote read from git again. A repository whose
    /// remote could not be found would otherwise cost a process every sweep.
    remote_retry: Instant,
    next_due: Instant,
    failures: u32,
    moving: bool,
    status: RepoStatus,
}

impl Repo {
    fn forge_kind(&self) -> ForgeKind {
        self.remote_ref
            .as_ref()
            .map(|r| r.kind)
            .unwrap_or(ForgeKind::GitHub)
    }
}

/// What a sweep did, for the log line and for tests.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Report {
    pub polled: usize,
    pub recorded: usize,
    pub already_recorded: usize,
    pub unmatched: usize,
    pub failed: usize,
    /// Repositories whose listing turned capped this sweep (it was complete, or
    /// unread, the time before).
    pub newly_capped: usize,
    /// Reviewable playbook auto-fix proposals emitted this sweep (never auto-launched).
    pub proposals: usize,
}

#[derive(Debug, Clone)]
struct Pending {
    finished: Finished,
    attempts: u8,
}

/// The run table as last read. It is up to `MAX_PAGES` × 200 run bodies and
/// nothing in it changes second by second, so it is read on the beat of a
/// busy repository's ask ([`ACTIVE_POLL`]) while finishes are acted on every sweep.
struct WatchSet {
    read_at: Instant,
    candidates: Vec<Candidate>,
    capped: bool,
}

/// The watcher's memory between sweeps.
#[derive(Default)]
pub(crate) struct Watcher {
    watch: Option<WatchSet>,
    repos: HashMap<String, Repo>,
    calls: VecDeque<Instant>,
    retry: VecDeque<Pending>,
    /// Per-checkout stateful playbook engines (preserving retry budgets,
    /// cooldowns, and head-SHA deduplication across sweeps).
    playbooks: HashMap<String, CiPlaybookEngine>,
    /// Bounded queue of reviewable playbook proposals emitted by this watcher.
    pending_proposals: VecDeque<CiFixLaneLaunchSpec>,
    /// Finishes dropped upstream, as of the last sweep, so a change is reported once.
    dropped_seen: u64,
    /// Whether the watch set was cut off by the page bound, as of the last sweep.
    watch_capped: bool,
    /// What Diagnostics was last told (`None` until the first report), so a
    /// health that has not changed is not re-recorded on every wake: each
    /// `note_degraded` logs an error and counts one more failure.
    reported: Option<Option<String>>,
}

/// The subsystem name Diagnostics lists while CI cannot be read.
const SUBSYSTEM: &str = "ci-watch";

/// The feature id Settings → Features turns this watcher off by.
const FEATURE_ID: &str = "bg:ci-watch";

/// Diagnostics' reason while the watcher is turned off.
const TURNED_OFF: &str = "turned off in Settings → Features; CI results are not being watched";

impl Watcher {
    /// True when the last cached watch set has no candidate runs to track
    /// (or no watch set has been loaded yet) and no finished results are queued
    /// for retry.
    pub(crate) fn watch_set_is_empty(&self) -> bool {
        self.watch
            .as_ref()
            .is_none_or(|set| set.candidates.is_empty())
            && self.retry.is_empty()
    }

    /// Why CI results cannot currently be trusted to arrive, or `None`. A
    /// repository the user has not trusted is a choice and is not a fault;
    /// `gh` missing, signed out or failing, and a trust store that cannot be
    /// read, are faults, and Diagnostics lists them until they clear.
    pub(crate) fn fault(&self) -> Option<String> {
        let faults: Vec<&RepoStatus> = self
            .repos
            .values()
            .map(|repo| &repo.status)
            .filter(|status| {
                matches!(
                    status.state,
                    WatchState::Unavailable | WatchState::TrustUnknown
                )
            })
            .collect();
        let first = faults.iter().min_by(|a, b| a.checkout.cmp(&b.checkout))?;
        Some(format!(
            "CI results cannot be read for {} repositor{}: {}",
            faults.len(),
            if faults.len() == 1 { "y" } else { "ies" },
            first.reason
        ))
    }

    /// What Diagnostics lists for the watcher: that the person turned it off,
    /// which is neither healthy nor a fault of CI, or else [`Self::fault`].
    pub(crate) fn health(&self, enabled: bool) -> Option<String> {
        if enabled {
            self.fault()
        } else {
            Some(TURNED_OFF.into())
        }
    }

    /// Hands [`Self::health`] to Diagnostics when it changed since the last report.
    fn report_health(&mut self, enabled: bool) {
        let health = self.health(enabled);
        if self.reported.as_ref() == Some(&health) {
            return;
        }
        match &health {
            Some(reason) => crate::supervisor::note_degraded(SUBSYSTEM, reason),
            None => crate::supervisor::note_recovered(SUBSYSTEM),
        }
        self.reported = Some(health);
    }

    /// One wake of the loop, without the sleep: a sweep when the watcher is on
    /// and a profile is open, and a health report either way. Reporting only
    /// beside an open profile left "turned off" listed in Diagnostics after
    /// the watcher was turned back on while no profile could be opened.
    pub(crate) fn tick(
        &mut self,
        enabled: bool,
        store: Option<&Store>,
        backend: &dyn Backend,
    ) -> Option<Report> {
        let report = store.and_then(|open| self.sweep_if_enabled(enabled, open, backend));
        self.report_health(enabled);
        report
    }

    /// [`Self::sweep`] unless the person turned the watcher off, in which
    /// case no repository is asked and `gh` is never run.
    pub(crate) fn sweep_if_enabled(
        &mut self,
        enabled: bool,
        store: &Store,
        backend: &dyn Backend,
    ) -> Option<Report> {
        enabled.then(|| self.sweep(store, backend))
    }

    /// One pass: find what to watch, ask the repositories that are due, and act
    /// on what finished. Never panics on a bad run: each result's failure is
    /// that result's only.
    pub(crate) fn sweep(&mut self, store: &Store, backend: &dyn Backend) -> Report {
        let mut report = Report::default();
        if backend.cancelled() {
            return report;
        }
        let now = backend.now();
        let pushed: HashSet<String> = backend.take_pushed_repos().into_iter().collect();
        let set = match self.watch.take() {
            Some(set)
                if pushed.is_empty()
                    && now.saturating_duration_since(set.read_at) < ACTIVE_POLL =>
            {
                set
            }
            _ => match watch_set(store, backend.unix_now()) {
                Ok((candidates, capped)) => WatchSet {
                    read_at: now,
                    candidates,
                    capped,
                },
                Err(error) => {
                    log::warn!(target: "workbench", "ci watch could not list runs: {}", error.message);
                    return report;
                }
            },
        };
        let (candidates, capped) = (&set.candidates, set.capped);
        if capped != self.watch_capped {
            self.watch_capped = capped;
            if capped {
                log::warn!(target: "workbench", "ci watch read {MAX_PAGES} pages of runs and more remain; older runs are not watched");
            }
        }
        let by_checkout = group_by_checkout(candidates);
        let mut standard_branch_opts: HashMap<String, bool> = HashMap::new();
        for (checkout, runs) in &by_checkout {
            let watch_standard = if matches!(backend.trusted(checkout), Ok(true)) {
                backend.repo_config(checkout).watch_standard_branches
            } else {
                false
            };
            standard_branch_opts.insert(checkout.clone(), watch_standard);
            if runs.iter().any(|run| run.watchable(watch_standard)) {
                let entry = self.repos.entry(checkout.clone()).or_insert_with(|| Repo {
                    remote: None,
                    remote_ref: None,
                    watch_standard_branches: watch_standard,
                    remote_retry: now,
                    next_due: now,
                    failures: 0,
                    moving: false,
                    status: RepoStatus {
                        checkout: checkout.clone(),
                        state: WatchState::Waiting,
                        reason: String::new(),
                        capped: false,
                    },
                });
                entry.watch_standard_branches = watch_standard;
            }
        }
        // The panel's poll can fold a finish into the shared baseline before
        // this watcher has asked the repository, so which repository a finish
        // belongs to is read from git, not learned from our own listing. That
        // read is a process, so it is made for a trusted checkout only and not
        // more often than once per idle period.
        for (checkout, repo) in &mut self.repos {
            if repo.remote.is_none() && repo.remote_retry <= now {
                Self::find_remote(checkout, repo, backend, now);
            }
        }
        // A repository that lost its last watched branch is no longer watched.
        self.repos.retain(|checkout, _| {
            let watch_standard = standard_branch_opts.get(checkout).copied().unwrap_or(false);
            by_checkout
                .get(checkout)
                .is_some_and(|runs| runs.iter().any(|run| run.watchable(watch_standard)))
        });
        // Push-triggered wakeup: reset `next_due` for pushed repositories while
        // respecting failure backoff, throttling, and trust/remote states.
        for checkout in &pushed {
            if let Some(repo) = self.repos.get_mut(checkout) {
                if repo.failures == 0
                    && matches!(
                        repo.status.state,
                        WatchState::Waiting | WatchState::Watching
                    )
                {
                    repo.next_due = now;
                }
            }
        }
        let mut due: Vec<String> = self
            .repos
            .iter()
            .filter(|(_, repo)| {
                repo.next_due <= now
                    && !(repo.status.state == WatchState::NoRemote && repo.remote.is_none())
            })
            .map(|(checkout, _)| checkout.clone())
            .collect();
        due.sort_by(|a, b| {
            let a_pushed = pushed.contains(a);
            let b_pushed = pushed.contains(b);
            b_pushed.cmp(&a_pushed).then_with(|| a.cmp(b))
        });
        for checkout in due.into_iter().take(POLLS_PER_SWEEP) {
            if backend.cancelled() {
                self.watch = Some(set);
                return report;
            }
            if self.poll(&checkout, backend, now, &mut report) {
                report.polled += 1;
            }
        }
        self.act(store, backend, &set.candidates, &mut report);
        self.watch = Some(set);
        report
    }

    /// Reads the repository's supported forge remote (GitHub, GitLab, or
    /// Bitbucket) from git, if the checkout is trusted. Whatever the answer,
    /// the next read is an idle period away.
    fn find_remote(checkout: &str, repo: &mut Repo, backend: &dyn Backend, now: Instant) {
        repo.remote_retry = now + IDLE_POLL;
        if !Path::new(checkout).is_dir() || !matches!(backend.trusted(checkout), Ok(true)) {
            return;
        }
        match backend.remote(checkout) {
            Ok(Some(found)) => {
                repo.remote = Some(found.repository_key());
                repo.remote_ref = Some(found);
                if repo.status.state == WatchState::NoRemote {
                    repo.status.state = WatchState::Waiting;
                    repo.status.reason = String::new();
                    repo.next_due = now;
                }
            }
            Ok(None) => {
                if repo.status.state != WatchState::NoRemote {
                    log::info!(target: "workbench", "ci watch {checkout}: the repository has no supported forge remote");
                }
                repo.remote_ref = None;
                repo.status.state = WatchState::NoRemote;
                repo.status.reason =
                    "the repository has no supported GitHub, GitLab, or Bitbucket remote, so there is no CI to read"
                        .into();
                repo.status.capped = false;
                repo.next_due = now + IDLE_POLL;
            }
            // Could not tell: the listing's own error will say more if it comes to that.
            Err(error) => {
                log::warn!(target: "workbench", "ci watch {checkout}: the git remote could not be read: {error}");
            }
        }
    }

    /// Asks one repository, unless it must not be asked. True when a forge call ran.
    fn poll(
        &mut self,
        checkout: &str,
        backend: &dyn Backend,
        now: Instant,
        tally: &mut Report,
    ) -> bool {
        let Some(repo) = self.repos.get_mut(checkout) else {
            return false;
        };
        let forge_label = repo.forge_kind().label();
        let defer = |repo: &mut Repo, state: WatchState, reason: String, wait: Duration| {
            if repo.status.state != state {
                log::warn!(target: "workbench", "ci watch {checkout}: {state:?}: {reason}");
            }
            repo.status.state = state;
            repo.status.reason = reason;
            repo.next_due = now + wait;
        };
        if !Path::new(checkout).is_dir() {
            defer(
                repo,
                WatchState::NoCheckout,
                "the repository's checkout no longer exists".into(),
                IDLE_POLL,
            );
            return false;
        }
        match backend.trusted(checkout) {
            Ok(true) => {}
            Ok(false) => {
                defer(
                    repo,
                    WatchState::Untrusted,
                    format!("the repository is not trusted, so {forge_label} was not asked"),
                    IDLE_POLL,
                );
                return false;
            }
            Err(error) => {
                defer(
                    repo,
                    WatchState::TrustUnknown,
                    format!("whether the repository is trusted could not be read: {error}"),
                    IDLE_POLL,
                );
                return false;
            }
        }
        while self
            .calls
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) >= CALL_WINDOW)
        {
            self.calls.pop_front();
        }
        if self.calls.len() >= MAX_CALLS {
            defer(
                repo,
                WatchState::Throttled,
                format!(
                    "{MAX_CALLS} CI forge calls were made in the last {} minutes",
                    CALL_WINDOW.as_secs() / 60
                ),
                ACTIVE_POLL,
            );
            return false;
        }
        self.calls.push_back(now);
        let remote_ref = repo.remote_ref.clone();
        let report = backend.runs(checkout, remote_ref.as_ref());
        if !report.owner.is_empty() {
            let host = if report.host.is_empty() {
                remote_ref
                    .as_ref()
                    .map(|r| r.host.as_str())
                    .unwrap_or("github.com")
            } else {
                report.host.as_str()
            };
            repo.remote = Some(crate::github::outcome::repository_key_parts(
                host,
                &report.owner,
                &report.repo,
            ));
        }
        if report.checked {
            repo.failures = 0;
            // Any run in flight in the repository keeps the ask frequent, not
            // only the attempt's: which run belongs to whom is settled when it
            // finishes. The call budget bounds the cost of a busy repository.
            repo.moving = report
                .runs
                .iter()
                .any(|run| run.outcome == RunOutcome::InFlight);
            repo.status.state = WatchState::Watching;
            repo.status.reason = String::new();
            if report.truncated && !repo.status.capped {
                tally.newly_capped += 1;
                log::warn!(target: "workbench", "ci watch {checkout}: the run listing is capped; a run that was moving and fell off the end can no longer be followed");
            }
            repo.status.capped = report.truncated;
            repo.next_due = now + if repo.moving { ACTIVE_POLL } else { IDLE_POLL };
        } else {
            repo.failures = repo.failures.saturating_add(1);
            let reason = report
                .error
                .clone()
                .unwrap_or_else(|| format!("{forge_label} could not be read"));
            defer(
                repo,
                WatchState::Unavailable,
                reason,
                backoff(repo.failures),
            );
        }
        true
    }

    /// Record what finished and attribute it to the attempt it belongs to.
    fn act(
        &mut self,
        store: &Store,
        backend: &dyn Backend,
        candidates: &[Candidate],
        report: &mut Report,
    ) {
        let dropped = backend.dropped();
        if dropped != self.dropped_seen {
            log::warn!(target: "workbench", "ci watch lost {} finished run(s): results were not drained fast enough", dropped - self.dropped_seen);
            self.dropped_seen = dropped;
        }
        let mut work: Vec<Pending> = self.retry.drain(..).collect();
        work.extend(
            backend
                .take_finished(FINISH_BATCH)
                .into_iter()
                .map(|finished| Pending {
                    finished,
                    attempts: 0,
                }),
        );
        let mut woke = false;
        // A finish is only recorded for a repository that is trusted *now*:
        // the shared baseline also folds in the panel's own listings, so a
        // finish can exist for a repository this watcher would not have asked.
        let mut admitted: HashMap<String, bool> = HashMap::new();
        for mut item in work {
            let mut matched: Option<(Candidate, ForgeKind, Option<ForgeRepoRef>)> = None;
            for (checkout, repo) in &self.repos {
                if repo.remote.as_deref() != Some(item.finished.repository.as_str()) {
                    continue;
                }
                let trusted = *admitted
                    .entry(checkout.clone())
                    .or_insert_with(|| matches!(backend.trusted(checkout), Ok(true)));
                if !trusted {
                    continue;
                }
                let checkout_candidates: Vec<Candidate> = candidates
                    .iter()
                    .filter(|c| &c.checkout == checkout)
                    .cloned()
                    .collect();
                if let Some(candidate) = matching_with_options(
                    &checkout_candidates,
                    &item.finished.run,
                    repo.watch_standard_branches,
                ) {
                    matched = Some((
                        candidate.clone(),
                        repo.forge_kind(),
                        repo.remote_ref.clone(),
                    ));
                    break;
                }
            }
            let Some((candidate, forge, remote_ref)) = matched else {
                report.unmatched += 1;
                continue;
            };
            match record(store, &candidate, &item.finished.run, forge) {
                Ok(Recorded::New) => {
                    report.recorded += 1;
                    woke = true;
                    if item.finished.run.outcome == RunOutcome::Failed {
                        self.evaluate_playbooks(
                            store,
                            backend,
                            &candidate,
                            remote_ref.as_ref(),
                            &item.finished.run,
                            report,
                        );
                    }
                }
                Ok(Recorded::Repeat) => report.already_recorded += 1,
                Ok(Recorded::Unrecordable(why)) => {
                    report.failed += 1;
                    log::warn!(target: "workbench", "ci watch could not record run {} for task {}: {why}", item.finished.run.id, candidate.task_id);
                }
                Err(error) => {
                    item.attempts += 1;
                    if item.attempts < MAX_ATTEMPTS && self.retry.len() < MAX_RETRY {
                        self.retry.push_back(item);
                    } else {
                        report.failed += 1;
                        log::warn!(target: "workbench", "ci watch gave up recording run {} for task {}: {}: {}", item.finished.run.id, candidate.task_id, error.code, error.message);
                    }
                }
            }
        }
        if woke {
            backend.wake();
        }
    }

    /// Evaluates opt-in playbooks for a newly recorded CI failure on a trusted
    /// repository, attaching the sanitized framed log snippet to the task and
    /// emitting a reviewable [`CiFixLaneLaunchSpec`] proposal without ever
    /// launching an agent lane automatically.
    fn evaluate_playbooks(
        &mut self,
        store: &Store,
        backend: &dyn Backend,
        candidate: &Candidate,
        remote_ref: Option<&ForgeRepoRef>,
        run: &crate::github::WorkflowRunInfo,
        report: &mut Report,
    ) {
        if !matches!(backend.trusted(&candidate.checkout), Ok(true)) {
            return;
        }
        let config = backend.repo_config(&candidate.checkout);
        if !config.playbooks.iter().any(|pb| pb.enabled) {
            return;
        }
        let workflow = workflow_name_of(run);
        // Workflow-level runs do not carry a stable per-job check name (`run.title`
        // is the per-commit display title), so use the workflow name as the stable
        // check identifier for playbook matching, cooldowns, and retry budgets.
        let check = workflow.clone();
        let raw_log = backend.failure_log(&candidate.checkout, remote_ref, run);
        let event = CiFailureEvent {
            repo_path: candidate.checkout.clone(),
            run_id: run.id,
            workflow_name: workflow,
            check_name: check,
            branch: run.head_branch.clone(),
            head_sha: run.head_sha.clone(),
            conclusion: run.conclusion.trim().to_ascii_lowercase(),
            outcome: run.outcome,
            run_url: run.url.clone(),
            raw_log,
            observed_at_secs: backend.unix_now().max(0) as u64,
        };
        let engine = self
            .playbooks
            .entry(candidate.checkout.clone())
            .or_default();
        engine.playbooks = config.playbooks;
        if let PlaybookEvaluation::Trigger(spec) = engine.evaluate(&event) {
            let block = playbook_proposal_block(&spec, intake::now_millis());
            if let Err(error) = leave_block(store, &candidate.task_id, &block) {
                log::warn!(
                    target: "workbench",
                    "ci watch generated playbook proposal {} for task {} but could not write its log block: {}",
                    spec.playbook_id,
                    candidate.task_id,
                    error.message
                );
            }
            if self.pending_proposals.len() >= MAX_PENDING_PROPOSALS {
                self.pending_proposals.pop_front();
            }
            self.pending_proposals.push_back((*spec).clone());
            backend.emit_playbook_proposal(candidate, &spec);
            report.proposals += 1;
        }
    }
}

fn group_by_checkout(candidates: &[Candidate]) -> HashMap<String, Vec<Candidate>> {
    let mut grouped: HashMap<String, Vec<Candidate>> = HashMap::new();
    for candidate in candidates {
        grouped
            .entry(candidate.checkout.clone())
            .or_default()
            .push(candidate.clone());
    }
    grouped
}

/// What the store did with one result.
#[derive(Debug, PartialEq, Eq)]
enum Recorded {
    New,
    Repeat,
    /// The result cannot be expressed as a signal (a field the store would
    /// refuse), and sending it again would not change that.
    Unrecordable(String),
}

static REQUESTS: AtomicU64 = AtomicU64::new(0);

/// A request id no earlier call used. The store's own de-duplication is by the
/// result, not the request, so a fresh id per attempt is right.
fn fresh_request_id() -> String {
    format!(
        "ci-{}-{}",
        intake::now_millis(),
        REQUESTS.fetch_add(1, Ordering::Relaxed)
    )
}

fn conclusion_ok(conclusion: &str) -> bool {
    !conclusion.is_empty()
        && conclusion.len() <= 32
        && conclusion
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
}

fn kind_of(outcome: RunOutcome) -> Option<&'static str> {
    match outcome {
        RunOutcome::Passed => Some("ci_passed"),
        RunOutcome::Failed => Some("ci_failed"),
        RunOutcome::Cancelled => Some("ci_cancelled"),
        _ => None,
    }
}

fn workflow_name_of(run: &crate::github::WorkflowRunInfo) -> String {
    if run.name.trim().is_empty() {
        "workflow".to_owned()
    } else {
        run.name
            .chars()
            .filter(|c| !c.is_control())
            .take(200)
            .collect()
    }
}

/// The log block a failure leaves on the task. Names the workflow, the run, the
/// commit and the conclusion; it never carries raw un-sanitized output.
pub(crate) fn failure_block(
    branch: &str,
    workflow: &str,
    run: &crate::github::WorkflowRunInfo,
    forge: ForgeKind,
    at_ms: i64,
) -> String {
    let line = |value: &str| {
        value
            .chars()
            .filter(|c| !c.is_control())
            .collect::<String>()
    };
    format!(
        "--- CI failed on {} ({}) ---\nworkflow: {}\nconclusion: {}\nrun: {}\nhead: {}\nThis is {}'s result for the attempt's branch; open the run for its output.",
        line(branch),
        intake::timestamp(at_ms),
        line(workflow),
        line(&run.conclusion),
        line(&run.url),
        line(&run.head_sha),
        forge.label(),
    )
}

/// The sanitized, framed log block an opt-in playbook proposal attaches to a
/// task for review before explicit user approval.
pub(crate) fn playbook_proposal_block(spec: &CiFixLaneLaunchSpec, at_ms: i64) -> String {
    format!(
        "--- CI auto-fix proposal ({}) ---\nplaybook: {}\ntitle: {}\nlauncher: {}\nattempt: {} (remaining retries: {})\nstatus: awaiting_approval (no agent lane launched automatically)\n{}",
        intake::timestamp(at_ms),
        spec.playbook_id,
        spec.task_title,
        spec.launcher,
        spec.attempt_number,
        spec.remaining_retries,
        spec.snippet.framed_text,
    )
}

/// The agent attempt a checkout is the worktree of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Attempt {
    pub task_id: String,
    pub run_id: String,
    pub branch: String,
}

/// The attempt whose working directory is `checkout` and whose branch is
/// `branch`, if the store holds one. Any state, any age: a person may run CI
/// in an attempt's worktree long after the agent left. Newest first, bounded
/// by [`MAX_PAGES`]; an attempt older than that is unknown, which is not the
/// same as "not an attempt", and is the caller's to report.
pub(crate) fn attempt_in(
    store: &Store,
    checkout: &Path,
    branch: &str,
) -> Result<Option<Attempt>, WorkbenchError> {
    let head_ref = format!("refs/heads/{branch}");
    if !is_attempt_ref(&head_ref) {
        return Ok(None);
    }
    let root = checkout
        .canonicalize()
        .unwrap_or_else(|_| checkout.to_path_buf());
    let mut cursor: Option<String> = None;
    for _ in 0..MAX_PAGES {
        let mut input = json!({"newest": true, "limit": 200});
        if let Some(cursor) = &cursor {
            input["cursor"] = json!(cursor);
        }
        let page = query(store, "runs.list", &input.to_string())?;
        let items = page["items"]
            .as_array()
            .ok_or_else(|| WorkbenchError::new("protocol_error", "Invalid run page."))?;
        for run in items {
            let (Some(cwd), Some(id), Some(task)) = (
                run["cwd"].as_str(),
                run["id"].as_str(),
                run["task_id"].as_str(),
            ) else {
                continue;
            };
            let cwd = Path::new(cwd);
            let cwd = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
            if run["head_ref"].as_str() == Some(head_ref.as_str()) && cwd.starts_with(&root) {
                return Ok(Some(Attempt {
                    task_id: task.to_owned(),
                    run_id: id.to_owned(),
                    branch: branch.to_owned(),
                }));
            }
        }
        match page["next_cursor"].as_str() {
            Some(next) if page["has_more"] == true => cursor = Some(next.into()),
            _ => break,
        }
    }
    Ok(None)
}

/// The attempt `repo_path` is the worktree of, for CI:local. `Ok(None)` when it
/// is not one: no attempt branch checked out, or no task profile yet. A profile
/// is never created by asking.
pub(crate) fn attempt_of(
    host: &WorkbenchState,
    repo_path: &str,
) -> Result<Option<Attempt>, WorkbenchError> {
    let local = intake::resolve(repo_path)?;
    let branch = match crate::engine::git_cli::git_text(
        Path::new(&local.path),
        &["symbolic-ref", "--short", "-q", "HEAD"],
    ) {
        Ok(branch) => branch.trim().to_owned(),
        // A detached HEAD is not on an attempt branch.
        Err(_) => return Ok(None),
    };
    if branch.is_empty() || !host.profile_path()?.exists() {
        return Ok(None);
    }
    host.with_store(|store| attempt_in(store, Path::new(&local.path), &branch))
}

/// Tell the store that a local CI run on an attempt's checkout finished.
/// `Ok(true)` when it made a new notice. The commit is the one the run's
/// verification note attests, so the signal never describes a tree the run did
/// not test.
pub(crate) fn record_local(
    host: &WorkbenchState,
    attempt: &Attempt,
    kind: &str,
    conclusion: &str,
    head_sha: &str,
) -> Result<bool, WorkbenchError> {
    let input = json!({
        "request_id": fresh_request_id(),
        "run_id": attempt.run_id,
        "task_id": attempt.task_id,
        "source": "ci_local",
        "external_id": head_sha,
        "kind": kind,
        "conclusion": conclusion,
        "workflow": "ci.local",
        "branch": attempt.branch,
        "head_sha": head_sha,
    });
    let answer = host.with_store(|store| query(store, "signals.record", &input.to_string()))?;
    let recorded = answer["recorded"] == true;
    if recorded {
        host.wake_notifications();
    }
    Ok(recorded)
}

/// Tell the store, and on a new failure leave the log block.
fn record(
    store: &Store,
    candidate: &Candidate,
    run: &crate::github::WorkflowRunInfo,
    forge: ForgeKind,
) -> Result<Recorded, WorkbenchError> {
    let Some(kind) = kind_of(run.outcome) else {
        return Ok(Recorded::Unrecordable(format!(
            "a {:?} run is not a result",
            run.outcome
        )));
    };
    let conclusion = run.conclusion.trim().to_ascii_lowercase();
    if !conclusion_ok(&conclusion) {
        return Ok(Recorded::Unrecordable(format!(
            "conclusion {:?} is not one the store accepts",
            run.conclusion
        )));
    }
    let head_sha = run.head_sha.trim().to_ascii_lowercase();
    if ![40, 64].contains(&head_sha.len()) || !head_sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(Recorded::Unrecordable(format!(
            "{} reported no usable head commit for the run",
            forge.label()
        )));
    }
    // The branch is what the forge reported for the run, and it has to be the
    // attempt's: a signal must never name a branch the run was not on.
    let branch = run.head_branch.clone();
    if branch.is_empty() || candidate.branch.as_deref() != Some(branch.as_str()) {
        return Ok(Recorded::Unrecordable(format!(
            "the run ran on {:?}, not on the attempt's branch {:?}",
            run.head_branch, candidate.branch
        )));
    }
    let workflow = workflow_name_of(run);
    let mut input = json!({
        "request_id": fresh_request_id(),
        "run_id": candidate.run_id,
        "task_id": candidate.task_id,
        "source": forge.source_id(),
        "external_id": run.id.to_string(),
        "kind": kind,
        "conclusion": conclusion,
        "workflow": workflow,
        "branch": branch,
        "head_sha": head_sha,
    });
    if run.url.starts_with("https://")
        && !run.url.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        input["url"] = json!(run.url);
    }
    let answer = query(store, "signals.record", &input.to_string())?;
    if answer["recorded"] != true {
        return Ok(Recorded::Repeat);
    }
    if run.outcome == RunOutcome::Failed {
        let block = failure_block(&branch, &workflow, run, forge, intake::now_millis());
        if let Err(error) = leave_block(store, &candidate.task_id, &block) {
            // The notice exists; only the card's log is missing. Retrying the
            // signal would find it recorded and skip the block, so say so here.
            log::warn!(target: "workbench", "ci watch recorded the failure of task {} but could not write its log block: {}", candidate.task_id, error.message);
        }
    }
    Ok(Recorded::New)
}

/// Append `block` to the task's logs, re-reading the card when a person saved
/// it in between.
fn leave_block(store: &Store, task_id: &str, block: &str) -> Result<(), WorkbenchError> {
    for _ in 0..3 {
        let item = intake::get_item(store, task_id)?
            .ok_or_else(|| WorkbenchError::new("not_found", "The task no longer exists."))?;
        let revision = item["revision"].as_i64().unwrap_or_default();
        match intake::annotate_task(store, task_id, revision, None, block) {
            Ok(_) => return Ok(()),
            Err(error) if error.code == "revision_conflict" => continue,
            Err(error) => return Err(error),
        }
    }
    Err(WorkbenchError::new(
        "revision_conflict",
        "The task kept changing while its log was written.",
    ))
}

/// The live backend: multi-forge discovery and polling through the existing
/// forge layer, trust through the repository trust gate, push wakeups, the
/// clock, and the host's notification coordinator.
pub(crate) struct HostBackend(pub WorkbenchState);

impl Backend for HostBackend {
    fn trusted(&self, checkout: &str) -> Result<bool, String> {
        crate::repository_trust::inspect(checkout)
            // The CI watch runs `gh` or forge API calls in the checkout, which
            // an inert repository does not cover: it needs a person's approval.
            .map(|preview| preview.scope.runs_code())
            .map_err(|error| error.into_message())
    }
    fn remote(&self, checkout: &str) -> Result<Option<ForgeRepoRef>, String> {
        crate::github::forge::discover_forge_remote(checkout)
            .map(|found| {
                // Only GitHub, GitLab and Bitbucket CI is watched (the vendored
                // `dc-store` signal sources); Gitea/Forgejo stay `NoRemote`.
                found.filter(|r| {
                    matches!(
                        r.kind,
                        ForgeKind::GitHub | ForgeKind::GitLab | ForgeKind::Bitbucket
                    )
                })
            })
            .map_err(|error| error.into_message())
    }
    fn runs(&self, checkout: &str, remote: Option<&ForgeRepoRef>) -> GitHubRunsReport {
        let discovered;
        let target = match remote {
            Some(found) => Some(found),
            None => match crate::github::forge::discover_forge_remote(checkout) {
                Ok(found) => {
                    discovered = found;
                    discovered.as_ref()
                }
                Err(_) => None,
            },
        };
        match target.map(|r| r.kind) {
            Some(ForgeKind::GitLab)
            | Some(ForgeKind::Bitbucket)
            | Some(ForgeKind::Gitea)
            | Some(ForgeKind::Forgejo) => {
                crate::github::forge::watch_forge_pipelines_report(target.expect("target present"))
            }
            Some(ForgeKind::GitHub) | None => {
                // Not the panel's loader: that one moves the panel's own baseline.
                crate::github::watch_workflow_runs_report(checkout)
            }
        }
    }
    fn repo_config(&self, checkout: &str) -> RepoWatchConfig {
        if !matches!(self.trusted(checkout), Ok(true)) {
            return RepoWatchConfig::default();
        }
        load_repo_watch_config(checkout)
    }
    fn take_pushed_repos(&self) -> Vec<String> {
        push_wake_signal().take_all()
    }
    fn failure_log(
        &self,
        checkout: &str,
        remote: Option<&ForgeRepoRef>,
        run: &crate::github::WorkflowRunInfo,
    ) -> String {
        if !matches!(self.trusted(checkout), Ok(true)) {
            return String::new();
        }
        let discovered;
        let target = match remote {
            Some(found) => Some(found),
            None => match crate::github::forge::discover_forge_remote(checkout) {
                Ok(found) => {
                    discovered = found;
                    discovered.as_ref()
                }
                Err(_) => None,
            },
        };
        let Some(repo) = target else {
            return String::new();
        };
        match crate::github::forge::fetch_forge_failed_pipeline_log(repo, run.id) {
            Ok(log_text) => log_text,
            Err(error) => {
                log::warn!(
                    target: "workbench",
                    "ci watch {checkout}: could not fetch failed log for run {}: {}",
                    run.id,
                    error.into_message()
                );
                String::new()
            }
        }
    }
    fn emit_playbook_proposal(&self, candidate: &Candidate, spec: &CiFixLaneLaunchSpec) {
        let mut guard = host_proposals()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.len() >= MAX_PENDING_PROPOSALS {
            guard.pop_front();
        }
        guard.push_back(spec.clone());
        log::info!(
            target: "workbench",
            "ci watch emitted reviewable playbook proposal '{}' for task {} (attempt {}, launcher '{}'); awaiting explicit user approval",
            spec.playbook_id,
            candidate.task_id,
            spec.attempt_number,
            spec.launcher
        );
    }
    fn take_finished(&self, max: usize) -> Vec<Finished> {
        crate::github::outcome::with_observer(|observer| observer.take_pending(max))
    }
    fn dropped(&self) -> u64 {
        crate::github::outcome::with_observer(|observer| observer.dropped())
    }
    fn wake(&self) {
        self.0.wake_notifications();
    }
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn unix_now(&self) -> i64 {
        intake::now_millis() / 1000
    }
    fn cancelled(&self) -> bool {
        self.0.check_open().is_err()
    }
}

/// The watcher's own connection to the profile owned by `host`, kept only as
/// long as the file at `host.profile_path()` is still the same inode it opened.
/// If `workbench.sqlite` is restored or replaced on disk, the stale handle is
/// dropped and reopened cleanly through `host.open_existing_upgraded()`.
pub(crate) fn watcher_store<'a>(
    host: &WorkbenchState,
    held: &'a mut Option<(Store, super::store_probe::FileId)>,
) -> Option<&'a Store> {
    let current = host
        .profile_path()
        .ok()
        .as_deref()
        .and_then(super::store_probe::FileId::at);
    if held.as_ref().is_some_and(|(_, opened)| {
        current
            .as_ref()
            .is_none_or(|current| opened.replaced_by(current))
    }) {
        *held = None;
    }
    if held.is_none() {
        let identity = current?;
        match host.open_existing_upgraded() {
            Ok(Some(store)) => *held = Some((store, identity)),
            Ok(None) => {}
            Err(error) => {
                log::warn!(
                    target: "workbench",
                    "ci watch could not open profile: {}: {}",
                    error.code,
                    error.message
                );
            }
        }
    }
    held.as_ref().map(|(store, _)| store)
}

/// Opens (or reuses) the watcher's profile store only when CI watch is enabled.
/// When disabled, drops any held handle immediately and skips `watcher_store()`.
pub(crate) fn watcher_store_if_enabled<'a>(
    enabled: bool,
    host: &WorkbenchState,
    held: &'a mut Option<(Store, super::store_probe::FileId)>,
) -> Option<&'a Store> {
    if !enabled {
        *held = None;
        return None;
    }
    watcher_store(host, held)
}

/// Selects the sleep duration between CI watch sweeps.
///
/// Stretches from 5 seconds to 30 seconds when disabled, or when the app is
/// hibernated/hidden and the watch set has no runs to follow.
pub(crate) fn sweep_sleep_period(
    enabled: bool,
    hibernated: bool,
    on_screen: bool,
    watch_set_empty: bool,
) -> Duration {
    if !enabled || ((hibernated || !on_screen) && watch_set_empty) {
        RELAXED_SWEEP_PERIOD
    } else {
        SWEEP_PERIOD
    }
}

/// Start the watcher thread. A thread that fails to start costs automatic CI
/// news only: the Remote panel still shows runs.
pub(crate) fn install(host: WorkbenchState) {
    if let Err(error) = crate::supervisor::spawn_service("workbench-ci-watch", move || {
        let backend = HostBackend(host.clone());
        let mut watcher = Watcher::default();
        // Its own connection, like the verification driver's: a sweep waits on
        // `gh`, and the board's reads must not queue behind that.
        let mut held: Option<(Store, super::store_probe::FileId)> = None;
        while host.check_open().is_ok() {
            let enabled = crate::tool_config::feature_enabled(FEATURE_ID);
            let open = watcher_store_if_enabled(enabled, &host, &mut held);
            let report = watcher.tick(enabled, open, &backend);
            if let Some(report) = report.filter(|report| *report != Report::default()) {
                log::info!(target: "workbench", "ci watch: {report:?}");
            }
            let sleep_for = sweep_sleep_period(
                enabled,
                crate::sysload::sampler::is_app_hibernated(),
                super::external_changes::is_main_window_on_screen(),
                watcher.watch_set_is_empty(),
            );
            // A push wakes the sweep early; otherwise it sleeps the adaptive period.
            push_wake_signal().wait_timeout(sleep_for);
        }
    }) {
        log::warn!(target: "workbench", "ci watch did not start: {error}");
    }
}

#[cfg(test)]
#[path = "ci_watch_tests.rs"]
mod tests;

#[cfg(test)]
mod watcher_store_tests {
    use super::*;

    #[test]
    fn watcher_store_reopens_when_profile_inode_is_replaced_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workbench.sqlite");
        let host = WorkbenchState::for_profile(&path);
        // Seed initial profile and verify watcher opens it.
        host.board_request("items.list", r#"{"limit":1,"query":""}"#)
            .unwrap();
        let mut held = None;
        assert!(watcher_store(&host, &mut held).is_some());
        assert!(held.is_some());

        // Replacing or removing the profile on disk while `host` holds it open
        // is a Unix move: Windows refuses to rename over or delete an open
        // SQLite file (Access is denied), so the profile cannot change under a
        // live host there and there is nothing to reopen.
        #[cfg(unix)]
        {
            let first_id = held.as_ref().unwrap().1;

            // Replace profile on disk with a freshly created database (distinct inode).
            let replacement = dir.path().join("replacement.sqlite");
            let replacement_host = WorkbenchState::for_profile(&replacement);
            replacement_host
                .board_request("items.list", r#"{"limit":1,"query":""}"#)
                .unwrap();
            drop(replacement_host);
            for suffix in ["-wal", "-shm"] {
                let mut companion = path.clone().into_os_string();
                companion.push(suffix);
                let _ = std::fs::remove_file(companion);
            }
            std::fs::rename(&replacement, &path).unwrap();

            assert!(watcher_store(&host, &mut held).is_some());
            let second_id = held.as_ref().unwrap().1;
            assert!(
                first_id.replaced_by(&second_id),
                "watcher_store must track and reopen the replacement inode"
            );

            // Removing the profile drops the held handle cleanly.
            std::fs::remove_file(&path).unwrap();
            assert!(watcher_store(&host, &mut held).is_none());
            assert!(held.is_none());
        }
    }

    #[test]
    fn disabled_ci_watch_skips_watcher_store_and_drops_held_handle() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workbench.sqlite");
        let host = WorkbenchState::for_profile(&path);
        host.board_request("items.list", r#"{"limit":1,"query":""}"#)
            .unwrap();

        // While disabled from the start, watcher_store is skipped and nothing is opened.
        let mut held = None;
        assert!(watcher_store_if_enabled(false, &host, &mut held).is_none());
        assert!(held.is_none());

        // Enabling opens and caches the store.
        assert!(watcher_store_if_enabled(true, &host, &mut held).is_some());
        assert!(held.is_some());

        // Disabling drops the held handle immediately and skips watcher_store.
        assert!(watcher_store_if_enabled(false, &host, &mut held).is_none());
        assert!(held.is_none());
    }

    #[test]
    fn sweep_sleep_period_relaxes_when_disabled_or_hibernated_with_empty_watch_set() {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                crate::sysload::sampler::set_app_hibernated(false);
            }
        }
        let _reset = Reset;

        let watcher = Watcher::default();
        assert!(watcher.watch_set_is_empty());

        // Disabled always stretches to 30s, even while active and on-screen.
        assert_eq!(
            sweep_sleep_period(false, false, true, false),
            RELAXED_SWEEP_PERIOD
        );

        // Active & on-screen uses normal 5s cadence.
        crate::sysload::sampler::set_app_hibernated(false);
        assert_eq!(
            sweep_sleep_period(
                true,
                crate::sysload::sampler::is_app_hibernated(),
                true,
                watcher.watch_set_is_empty(),
            ),
            SWEEP_PERIOD
        );

        // Hibernated with empty watch_set stretches to 30s.
        crate::sysload::sampler::set_app_hibernated(true);
        assert_eq!(
            sweep_sleep_period(
                true,
                crate::sysload::sampler::is_app_hibernated(),
                true,
                watcher.watch_set_is_empty(),
            ),
            RELAXED_SWEEP_PERIOD
        );

        // Hidden (off-screen) with empty watch_set stretches to 30s.
        assert_eq!(
            sweep_sleep_period(true, false, false, true),
            RELAXED_SWEEP_PERIOD
        );

        // Hibernated/hidden with non-empty watch_set keeps normal 5s cadence.
        assert_eq!(sweep_sleep_period(true, true, false, false), SWEEP_PERIOD);

        // Waking from hibernation restores normal 5s cadence.
        crate::sysload::sampler::set_app_hibernated(false);
        assert_eq!(
            sweep_sleep_period(
                true,
                crate::sysload::sampler::is_app_hibernated(),
                true,
                watcher.watch_set_is_empty(),
            ),
            SWEEP_PERIOD
        );
    }
}
