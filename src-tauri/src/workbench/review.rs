//! The workbench half of the agent-output review gate: which run an attempt
//! branch belongs to, what has been decided about the range it would land, and
//! recording a person's decision. The Git half and the gate itself are in
//! `harness::review`.
//!
//! Reviews are `change_review` / `merge_unreviewed` decisions in the run's own
//! `work_decisions` (dc-store `feat/change-review-decisions`). Both are
//! host-raised: the renderer cannot create them (`decisions.create` is
//! host-only), and this module creates and decides one in a single step, on
//! the person's explicit action, so there is never an undecided review for an
//! agent or a stale window to find.

use crate::ai::PreReviewFinding;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use super::reconcile::{walk, HELD};
use super::{query, WorkbenchError, WorkbenchState};

/// The run states in which an attempt has ended and its branch can no longer
/// move under a review (dc-store `runs::TERMINAL`).
const ENDED: [&str; 3] = ["exited", "failed", "cancelled"];

/// A review lasts as long as the store allows a host decision to.
const REVIEW_TTL_SECS: u64 = 30 * 24 * 60 * 60;

/// Upper bound on decisions read for one run: the store's own per-run total.
const MAX_DECISIONS: usize = 2048;

/// The store a guarded Git action consults. Production reads the profile at
/// its default path; a test points the thread it runs on at its own profile.
pub(crate) fn store() -> WorkbenchState {
    #[cfg(test)]
    if let Some(path) = TEST_PROFILE.with(|slot| slot.borrow().clone()) {
        return WorkbenchState::for_profile(&path);
    }
    WorkbenchState::default()
}

#[cfg(test)]
thread_local! {
    static TEST_PROFILE: std::cell::RefCell<Option<std::path::PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// Points [`store`] at `path` on this thread until the guard drops.
#[cfg(test)]
pub(crate) fn use_test_profile(path: &std::path::Path) -> impl Drop {
    TEST_PROFILE.with(|slot| *slot.borrow_mut() = Some(path.to_path_buf()));
    std::mem::DropGuard::new((), |()| TEST_PROFILE.with(|slot| *slot.borrow_mut() = None))
}

/// The newest run whose recorded branch is `refs/heads/<branch>`, held or
/// ended, or `None` when no run names that branch.
pub(crate) fn attempt_run(
    state: &WorkbenchState,
    branch: &str,
) -> Result<Option<Value>, WorkbenchError> {
    let head_ref = format!("refs/heads/{branch}");
    let mut newest: Option<Value> = None;
    for run_state in ENDED.iter().chain(HELD.iter()) {
        let complete = walk(state, run_state, true, |run| {
            if run["head_ref"].as_str() == Some(head_ref.as_str()) {
                let created = run["created_at"].as_i64().unwrap_or(i64::MIN);
                let newer = newest
                    .as_ref()
                    .is_none_or(|best| created > best["created_at"].as_i64().unwrap_or(i64::MIN));
                if newer {
                    newest = Some(run.clone());
                }
                return false;
            }
            true
        })?;
        if !complete {
            return Err(WorkbenchError::new(
                "too_many_runs",
                format!("too many {run_state} runs are recorded to find the one for {branch}"),
            ));
        }
    }
    Ok(newest)
}

/// Whether a run has ended, so its range can be reviewed.
pub(crate) fn ended(run: &Value) -> bool {
    ENDED.contains(&run["state"].as_str().unwrap_or(""))
}

/// What has been decided about landing `head_oid` from a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ReviewStatus {
    /// A person approved exactly this range.
    Approved { note: Option<String> },
    /// A person chose to land exactly this range unreviewed, and said why.
    Overridden { note: String },
    /// A person asked for changes to this range.
    ChangesRequested { note: Option<String> },
    /// A person refused this range.
    Denied { note: Option<String> },
    /// Something was approved, but not this tip: the branch moved since.
    Stale { reviewed_head: String },
    /// Nothing was decided about this range.
    Unreviewed,
}

/// Reads the run's review decisions and classifies them against `head_oid`.
///
/// A refusal of the exact range outranks an approval of it — the two cannot
/// coexist for one head, since the store allows one decision per kind per head
/// per run, but an override and a refusal can, and the refusal is the more
/// recent judgement on what was reviewed.
pub(crate) fn review_of(
    state: &WorkbenchState,
    run_id: &str,
    head_oid: &str,
) -> Result<ReviewStatus, WorkbenchError> {
    let mut decisions = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut input = json!({"run_id": run_id, "limit": 100});
        if let Some(cursor) = &cursor {
            input["cursor"] = json!(cursor);
        }
        let page = state.with_store(|store| query(store, "decisions.list", &input.to_string()))?;
        for item in page["items"].as_array().into_iter().flatten() {
            if matches!(
                item["kind"].as_str(),
                Some("change_review" | "merge_unreviewed")
            ) {
                decisions.push(item.clone());
            }
        }
        if decisions.len() > MAX_DECISIONS {
            return Err(WorkbenchError::new(
                "too_many_decisions",
                "more decisions are recorded for this run than the store allows",
            ));
        }
        match page["next_cursor"].as_str() {
            Some(next) if page["has_more"] == true => cursor = Some(next.to_owned()),
            _ => break,
        }
    }
    let head_of = |item: &Value| -> Option<String> {
        serde_json::from_str::<Value>(item["payload"].as_str()?)
            .ok()?
            .get("head_oid")?
            .as_str()
            .map(str::to_owned)
    };
    let note = |item: &Value| item["answer"].as_str().map(str::to_owned);
    let decided = |item: &&Value| item["state"] == "decided";

    let here: Vec<&Value> = decisions
        .iter()
        .filter(|item| head_of(item).as_deref() == Some(head_oid))
        .filter(decided)
        .collect();
    let review = here.iter().find(|item| item["kind"] == "change_review");
    match review.map(|item| (item["decision"].as_str().unwrap_or(""), note(item))) {
        Some(("request_changes", note)) => return Ok(ReviewStatus::ChangesRequested { note }),
        Some(("deny", note)) => return Ok(ReviewStatus::Denied { note }),
        Some(("approve", note)) => return Ok(ReviewStatus::Approved { note }),
        _ => {}
    }
    if let Some(item) = here
        .iter()
        .find(|item| item["kind"] == "merge_unreviewed" && item["decision"] == "allow_once")
    {
        return Ok(ReviewStatus::Overridden {
            note: note(item).unwrap_or_default(),
        });
    }
    if let Some(reviewed_head) = decisions
        .iter()
        .filter(decided)
        .filter(|item| item["kind"] == "change_review" && item["decision"] == "approve")
        .filter_map(head_of)
        .next_back()
    {
        return Ok(ReviewStatus::Stale { reviewed_head });
    }
    Ok(ReviewStatus::Unreviewed)
}

/// Records a person's decision on landing `payload`'s range from `run`.
///
/// `decision` is `approve`, `request_changes` or `deny` (a `change_review`),
/// or `merge_unreviewed` (an override, which the store requires a note for).
pub(crate) fn record(
    state: &WorkbenchState,
    run: &Value,
    payload: &Value,
    decision: &str,
    note: Option<&str>,
) -> Result<Value, WorkbenchError> {
    let (kind, stored_decision) = match decision {
        "approve" | "request_changes" | "deny" => ("change_review", decision),
        "merge_unreviewed" => ("merge_unreviewed", "allow_once"),
        other => {
            return Err(WorkbenchError::new(
                "invalid_input",
                format!("unknown review decision {other:?}"),
            ))
        }
    };
    let head = payload["head_oid"].as_str().unwrap_or_default();
    let run_id = run["id"].as_str().unwrap_or_default();
    let text = payload.to_string();
    let digest = crate::tool_install::release::bytes_sha256_hex(text.as_bytes())
        .map_err(|e| WorkbenchError::new("store_error", e.into_message()))?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default();
    let short = |s: &str, n: usize| {
        s.chars()
            .filter(char::is_ascii_alphanumeric)
            .take(n)
            .collect::<String>()
    };
    let id = format!(
        "{}-{}-{}",
        short(kind, 6),
        short(run_id, 24),
        short(head, 16)
    );
    let create = json!({
        "id": id,
        "request_id": format!("{id}-create"),
        "expected_revision": 0,
        "run_id": run_id,
        "owner_id": run["owner_id"],
        "session_id": run["session_id"],
        "provider_thread_id": "host",
        "provider_turn_id": kind,
        "protocol_request_id": head,
        "kind": kind,
        "payload": text,
        "payload_digest": digest,
        "deadline": now + REVIEW_TTL_SECS,
    });
    // One id per (kind, run, head), as the store allows one such decision.
    // A retry after a decide that failed finds the decision pending and
    // finishes it; one already decided is refused rather than overwritten.
    let existing =
        state.with_store(|store| query(store, "decisions.get", &json!({"id": id}).to_string()));
    match existing {
        Ok(found) if found["item"]["state"] == "pending" => {}
        Ok(found) => {
            return Err(WorkbenchError::new(
                "already_decided",
                format!(
                    "this range was already decided ({}); a new review needs a new commit",
                    found["item"]["decision"].as_str().unwrap_or("unknown")
                ),
            ))
        }
        Err(error) if error.code == "not_found" => {
            state.with_store(|store| query(store, "decisions.create", &create.to_string()))?;
        }
        Err(error) => return Err(error),
    }
    let mut decide = json!({
        "id": id,
        "request_id": format!("{id}-decide"),
        "expected_revision": 1,
        "payload_digest": digest,
        "decision": stored_decision,
    });
    if let Some(note) = note.map(str::trim).filter(|note| !note.is_empty()) {
        decide["answer"] = json!(note);
    }
    state.with_store(|store| query(store, "decisions.decide", &decide.to_string()))
}

/// Lifecycle status of an automated background pre-review for a commit range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreReviewStatus {
    Queued,
    Running,
    Completed,
    Failed,
    Stale,
}

/// Persisted automated pre-review report keyed by `(run_id, base_oid, head_oid)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptPreReview {
    pub run_id: String,
    pub base_oid: String,
    pub head_oid: String,
    pub status: PreReviewStatus,
    pub summary: Option<String>,
    pub findings: Vec<PreReviewFinding>,
    pub model: Option<String>,
    pub warnings: Vec<String>,
    pub error: Option<String>,
    pub updated_at_ms: u64,
}

const PRE_REVIEW_DIR: &str = "pre-reviews";
const MAX_CACHED_RANGES_PER_RUN: usize = 8;
const MAX_PENDING_PRE_REVIEWS: usize = 32;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct RunPreReviewCache {
    entries: Vec<AttemptPreReview>,
}

fn now_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or_default()
}

fn pre_review_file(state: &WorkbenchState, run_id: &str) -> Result<PathBuf, String> {
    if !super::is_record_id(run_id) {
        return Err(format!("invalid run id for pre-review cache: {run_id:?}"));
    }
    let profile = state.profile_path().map_err(|e| e.message)?;
    let parent = profile
        .parent()
        .ok_or_else(|| "invalid workbench profile path".to_string())?;
    Ok(parent.join(PRE_REVIEW_DIR).join(format!("{run_id}.json")))
}

fn load_run_cache(state: &WorkbenchState, run_id: &str) -> RunPreReviewCache {
    let Ok(path) = pre_review_file(state, run_id) else {
        return RunPreReviewCache::default();
    };
    let Ok(bytes) = std::fs::read(&path) else {
        return RunPreReviewCache::default();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

fn save_run_cache(
    state: &WorkbenchState,
    run_id: &str,
    cache: &RunPreReviewCache,
) -> Result<(), String> {
    let path = pre_review_file(state, run_id)?;
    let dir = path
        .parent()
        .ok_or_else(|| "pre-review cache has no parent directory".to_string())?;
    std::fs::create_dir_all(dir).map_err(|e| format!("could not create pre-review dir: {e}"))?;
    let payload = serde_json::to_vec(cache)
        .map_err(|e| format!("could not serialize pre-review cache: {e}"))?;
    let tmp = dir.join(format!(
        ".{run_id}.{}.{}.tmp",
        std::process::id(),
        now_epoch_ms()
    ));
    std::fs::write(&tmp, &payload).map_err(|e| format!("could not write pre-review temp: {e}"))?;
    std::fs::rename(&tmp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("could not persist pre-review cache: {e}")
    })?;
    Ok(())
}

fn upsert_pre_review(state: &WorkbenchState, entry: AttemptPreReview) -> Result<(), String> {
    let mut cache = load_run_cache(state, &entry.run_id);
    cache
        .entries
        .retain(|e| !(e.base_oid == entry.base_oid && e.head_oid == entry.head_oid));
    cache.entries.push(entry.clone());
    if cache.entries.len() > MAX_CACHED_RANGES_PER_RUN {
        let drop_count = cache.entries.len() - MAX_CACHED_RANGES_PER_RUN;
        cache.entries.drain(0..drop_count);
    }
    save_run_cache(state, &entry.run_id, &cache)
}

/// Reads the persisted pre-review for `(run_id, base_oid, head_oid)`.
///
/// Returns the exact cached report when `(base_oid, head_oid)` matches.
/// When only a report for an earlier commit exists, returns a `Stale` record
/// with zero findings so outdated findings are never attached to new commits.
pub(crate) fn read_pre_review_for_range(
    state: &WorkbenchState,
    run_id: &str,
    base_oid: &str,
    head_oid: &str,
) -> Option<AttemptPreReview> {
    let cache = load_run_cache(state, run_id);
    if let Some(exact) = cache
        .entries
        .iter()
        .rev()
        .find(|e| e.base_oid == base_oid && e.head_oid == head_oid)
    {
        return Some(exact.clone());
    }
    let previous = cache.entries.last()?;
    let prev_short: String = previous.head_oid.chars().take(12).collect();
    let head_short: String = head_oid.chars().take(12).collect();
    Some(AttemptPreReview {
        run_id: run_id.to_string(),
        base_oid: base_oid.to_string(),
        head_oid: head_oid.to_string(),
        status: PreReviewStatus::Stale,
        summary: Some(format!(
            "Previous pre-review covered {prev_short} and is stale for {head_short}."
        )),
        findings: Vec::new(),
        model: previous.model.clone(),
        warnings: Vec::new(),
        error: None,
        updated_at_ms: previous.updated_at_ms,
    })
}

/// A queued background pre-review job for one attempt commit range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PreReviewJob {
    pub run_id: String,
    pub repo_path: PathBuf,
    pub branch: String,
    pub base_oid: String,
    pub head_oid: String,
}

#[cfg(test)]
type PreReviewExecutor =
    Arc<dyn Fn(&PreReviewJob) -> Result<crate::ai::PreReviewGeneration, String> + Send + Sync>;

#[derive(Default)]
struct QueueInner {
    active: Option<PreReviewJob>,
    pending: VecDeque<PreReviewJob>,
    latest_head_by_run: HashMap<String, String>,
    worker_running: bool,
    #[cfg(test)]
    active_count: usize,
    #[cfg(test)]
    max_observed_active: usize,
    #[cfg(test)]
    executor: Option<PreReviewExecutor>,
}

/// Bounded single-flight background queue for attempt pre-reviews.
///
/// Guarantees at most one active scan per workspace so local models are never
/// oversubscribed, cancels superseded queued jobs when `head_oid` moves, and
/// discards in-flight results if the worktree disappears or `head_oid` advances
/// before completion.
#[derive(Default)]
pub(crate) struct PreReviewQueue {
    inner: Mutex<QueueInner>,
}

impl PreReviewQueue {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub(crate) fn set_test_executor(&self, executor: PreReviewExecutor) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.executor = Some(executor);
    }

    #[cfg(test)]
    pub(crate) fn max_observed_active(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .max_observed_active
    }

    #[cfg(test)]
    pub(crate) fn wait_until_idle(&self, timeout: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let idle = {
                let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                !guard.worker_running && guard.active.is_none() && guard.pending.is_empty()
            };
            if idle {
                return true;
            }
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// Records a newer `head_oid` for `run_id`, cancelling any superseded queued
    /// jobs and preventing an in-flight scan of an older tip from persisting.
    pub(crate) fn note_head(&self, run_id: &str, head_oid: &str) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .latest_head_by_run
            .insert(run_id.to_string(), head_oid.to_string());
        guard
            .pending
            .retain(|job| !(job.run_id == run_id && job.head_oid != head_oid));
    }

    /// Enqueues a pre-review job if not already active/pending for the exact range
    /// (unless `force` is true). Spawns the single workspace worker when idle.
    pub(crate) fn enqueue(self: &Arc<Self>, state: WorkbenchState, job: PreReviewJob, force: bool) {
        let should_spawn = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .latest_head_by_run
                .insert(job.run_id.clone(), job.head_oid.clone());
            // Cancel any superseded queued jobs for this run.
            guard.pending.retain(|existing| {
                !(existing.run_id == job.run_id && existing.head_oid != job.head_oid)
            });

            let same_active = guard.active.as_ref().is_some_and(|a| {
                a.run_id == job.run_id && a.base_oid == job.base_oid && a.head_oid == job.head_oid
            });
            let same_pending = guard.pending.iter().any(|p| {
                p.run_id == job.run_id && p.base_oid == job.base_oid && p.head_oid == job.head_oid
            });
            if !force && (same_active || same_pending) {
                return;
            }

            if !same_pending {
                while guard.pending.len() >= MAX_PENDING_PRE_REVIEWS {
                    guard.pending.pop_front();
                }
                guard.pending.push_back(job.clone());
            }

            let spawn = !guard.worker_running;
            if spawn {
                guard.worker_running = true;
            }
            spawn
        };

        // Persist queued status immediately so UI reflects live state.
        let _ = upsert_pre_review(
            &state,
            AttemptPreReview {
                run_id: job.run_id.clone(),
                base_oid: job.base_oid.clone(),
                head_oid: job.head_oid.clone(),
                status: PreReviewStatus::Queued,
                summary: None,
                findings: Vec::new(),
                model: None,
                warnings: Vec::new(),
                error: None,
                updated_at_ms: now_epoch_ms(),
            },
        );

        if should_spawn {
            let queue = Arc::clone(self);
            let _ = std::thread::Builder::new()
                .name("waylode-pre-review".into())
                .spawn(move || queue.run_worker(state));
        }
    }

    fn is_superseded(&self, job: &PreReviewJob) -> bool {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .latest_head_by_run
            .get(&job.run_id)
            .is_some_and(|latest| latest != &job.head_oid)
    }

    fn run_worker(self: Arc<Self>, state: WorkbenchState) {
        loop {
            let next_job = {
                let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                let popped = guard.pending.pop_front();
                match popped {
                    Some(job) => {
                        guard.active = Some(job.clone());
                        #[cfg(test)]
                        {
                            guard.active_count += 1;
                            if guard.active_count > guard.max_observed_active {
                                guard.max_observed_active = guard.active_count;
                            }
                        }
                        Some(job)
                    }
                    None => {
                        guard.active = None;
                        guard.worker_running = false;
                        None
                    }
                }
            };

            let Some(job) = next_job else {
                break;
            };

            if !self.is_superseded(&job) && worktree_still_at_head(&job) {
                let _ = upsert_pre_review(
                    &state,
                    AttemptPreReview {
                        run_id: job.run_id.clone(),
                        base_oid: job.base_oid.clone(),
                        head_oid: job.head_oid.clone(),
                        status: PreReviewStatus::Running,
                        summary: None,
                        findings: Vec::new(),
                        model: None,
                        warnings: Vec::new(),
                        error: None,
                        updated_at_ms: now_epoch_ms(),
                    },
                );

                let outcome = self.execute_job(&state, &job);

                // Discard in-flight results if superseded, deleted, or moved before completion.
                if !self.is_superseded(&job) && worktree_still_at_head(&job) {
                    let record = match outcome {
                        Ok(gen) => AttemptPreReview {
                            run_id: job.run_id.clone(),
                            base_oid: job.base_oid.clone(),
                            head_oid: job.head_oid.clone(),
                            status: PreReviewStatus::Completed,
                            summary: Some(gen.summary),
                            findings: gen.findings,
                            model: if gen.model.is_empty() {
                                None
                            } else {
                                Some(gen.model)
                            },
                            warnings: gen.warnings,
                            error: None,
                            updated_at_ms: now_epoch_ms(),
                        },
                        Err(err) => AttemptPreReview {
                            run_id: job.run_id.clone(),
                            base_oid: job.base_oid.clone(),
                            head_oid: job.head_oid.clone(),
                            status: PreReviewStatus::Failed,
                            summary: None,
                            findings: Vec::new(),
                            model: None,
                            warnings: Vec::new(),
                            error: Some(err),
                            updated_at_ms: now_epoch_ms(),
                        },
                    };
                    let _ = upsert_pre_review(&state, record);
                }
            }

            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.active = None;
            #[cfg(test)]
            {
                guard.active_count = guard.active_count.saturating_sub(1);
            }
        }
    }

    fn execute_job(
        &self,
        state: &WorkbenchState,
        job: &PreReviewJob,
    ) -> Result<crate::ai::PreReviewGeneration, String> {
        #[cfg(test)]
        {
            let maybe_exec = self
                .inner
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .executor
                .clone();
            if let Some(exec) = maybe_exec {
                return exec(job);
            }
        }
        execute_pre_review_live(state, job)
    }
}

fn worktree_still_at_head(job: &PreReviewJob) -> bool {
    if !job.repo_path.exists() {
        return false;
    }
    let ref_spec = format!("refs/heads/{}^{{commit}}", job.branch);
    crate::engine::git_cli::git_text(&job.repo_path, &["rev-parse", "--verify", &ref_spec])
        .map(|out| out.trim() == job.head_oid)
        .unwrap_or(false)
}

fn resolve_pre_review_route(
    state: &WorkbenchState,
) -> Result<(crate::ai::Route, Option<String>), String> {
    #[cfg(feature = "gui")]
    {
        crate::commands::assist::route_for(None, None, state).map_err(|e| e.into_message())
    }
    #[cfg(not(feature = "gui"))]
    {
        let _ = state;
        Ok((crate::ai::Route::Local(None), None))
    }
}

fn execute_pre_review_live(
    state: &WorkbenchState,
    job: &PreReviewJob,
) -> Result<crate::ai::PreReviewGeneration, String> {
    let repo_str = job.repo_path.to_string_lossy().to_string();
    let range_spec = format!("{}..{}", job.base_oid, job.head_oid);
    let diff = crate::engine::git_cli::git_text(
        &job.repo_path,
        &[
            "-c",
            "core.quotepath=off",
            "diff",
            "--unified=3",
            &range_spec,
        ],
    )
    .map_err(|e| e.into_message())?;

    let (route, route_warning) = resolve_pre_review_route(state)?;
    let mut result = crate::ai::pre_review_diff(
        &repo_str,
        &job.branch,
        &job.base_oid,
        &job.head_oid,
        &diff,
        None,
        route,
    )
    .map_err(|e| e.into_message())?;
    if let Some(warning) = route_warning {
        result.warnings.insert(0, warning);
    }
    Ok(result)
}

/// Called when an agent attempt finishes. If the repository has automatic
/// pre-review enabled and the attempt committed changes (`head_oid != base_oid`),
/// enqueues a background pre-review job.
pub(crate) fn maybe_enqueue_for_ended_run(state: &WorkbenchState, run_id: &str) {
    let Ok(resp) = state.request("runs.get", &json!({"id": run_id}).to_string()) else {
        return;
    };
    let run = &resp["item"];
    if !ended(run) {
        return;
    }
    let Some(branch) = run["head_ref"]
        .as_str()
        .and_then(|r| r.strip_prefix("refs/heads/"))
        .filter(|b| b.starts_with(crate::harness::review::ATTEMPT_BRANCH_PREFIX))
        .map(str::to_string)
    else {
        return;
    };
    let Some(base_oid) = run["head_oid"].as_str().map(str::to_string) else {
        return;
    };
    let Some(cwd) = run["cwd"].as_str() else {
        return;
    };
    let repo = Path::new(cwd);
    let Ok(common_dir) = crate::harness::review::common_dir(repo) else {
        return;
    };
    if !crate::tool_config::pre_review_enabled(&common_dir).unwrap_or(false) {
        return;
    }
    let Ok(tip) = crate::engine::git_cli::git_text(
        repo,
        &[
            "rev-parse",
            "--verify",
            &format!("refs/heads/{branch}^{{commit}}"),
        ],
    ) else {
        return;
    };
    let head_oid = tip.trim().to_string();
    if head_oid.is_empty() || head_oid == base_oid {
        return;
    }
    let queue = state.pre_review_queue();
    queue.note_head(run_id, &head_oid);
    if let Some(existing) = read_pre_review_for_range(state, run_id, &base_oid, &head_oid) {
        if matches!(
            existing.status,
            PreReviewStatus::Completed | PreReviewStatus::Running | PreReviewStatus::Queued
        ) {
            return;
        }
    }
    queue.enqueue(
        state.clone(),
        PreReviewJob {
            run_id: run_id.to_string(),
            repo_path: repo.to_path_buf(),
            branch,
            base_oid,
            head_oid,
        },
        false,
    );
}

/// One attempt's review, as its task panel shows it.
#[derive(Debug, Clone, Serialize)]
pub struct AttemptReview {
    pub run_id: String,
    pub branch: String,
    pub base_oid: String,
    pub head_oid: String,
    pub files_changed: u64,
    /// Whether the attempt has ended, so its range can be decided.
    pub ended: bool,
    pub review: ReviewStatus,
    /// Whether the review gate applies to this repository; `None` with
    /// `gate_error` set when that could not be read.
    pub gate_on: Option<bool>,
    pub gate_error: Option<String>,
    /// Whether automatic background pre-review is enabled for this repository.
    pub pre_review_on: Option<bool>,
    /// Persisted or in-flight automated pre-review for `(run_id, base_oid, head_oid)`.
    pub pre_review: Option<AttemptPreReview>,
}

/// Reads one attempt's review — and, with `decision`, records the person's
/// decision on its current range first.
pub(crate) fn attempt_review(
    state: &WorkbenchState,
    run_id: &str,
    decision: Option<(&str, Option<&str>)>,
) -> Result<AttemptReview, CommandError> {
    let run = state
        .request("runs.get", &json!({"id": run_id}).to_string())
        .map_err(|e| e.message)?["item"]
        .clone();
    let branch = run["head_ref"]
        .as_str()
        .and_then(|r| r.strip_prefix("refs/heads/"))
        .filter(|b| b.starts_with(crate::harness::review::ATTEMPT_BRANCH_PREFIX))
        .ok_or("this attempt did not run on its own attempt branch, so it has no range to review")?
        .to_string();
    let base = run["head_oid"]
        .as_str()
        .ok_or("this attempt recorded no starting commit")?
        .to_string();
    let cwd = run["cwd"]
        .as_str()
        .ok_or("this attempt recorded no checkout")?;
    let repo = std::path::Path::new(cwd);
    let tip = crate::engine::git_cli::git_text(
        repo,
        &[
            "rev-parse",
            "--verify",
            &format!("refs/heads/{branch}^{{commit}}"),
        ],
    )?
    .trim()
    .to_string();
    let repository = run["repository_id"].as_str().unwrap_or_default();
    let payload = crate::harness::review::review_payload(repo, repository, &branch, &base, &tip)?;
    if let Some((decision, note)) = decision {
        if !ended(&run) {
            return Err(
                "this attempt has not ended; its commits can be reviewed once it has".into(),
            );
        }
        record(state, &run, &payload, decision, note).map_err(|e| e.message)?;
    }
    let review = review_of(state, run_id, &tip).map_err(|e| e.message)?;
    let common_dir = crate::harness::review::common_dir(repo);
    let gate = common_dir
        .as_ref()
        .map_err(Clone::clone)
        .and_then(|dir| crate::tool_config::review_gate_enabled(dir).map_err(CommandError::from));
    let pre_review_on = common_dir
        .as_ref()
        .ok()
        .and_then(|dir| crate::tool_config::pre_review_enabled(dir).ok());

    let run_ended = ended(&run);
    let queue = state.pre_review_queue();
    queue.note_head(run_id, &tip);
    let mut pre_review = read_pre_review_for_range(state, run_id, &base, &tip);

    // If auto pre-review is enabled for an ended attempt with commits and there is
    // no current completed/queued/running/failed scan for this exact range, enqueue it.
    if run_ended
        && tip != base
        && pre_review_on == Some(true)
        && matches!(
            pre_review.as_ref().map(|p| p.status),
            None | Some(PreReviewStatus::Stale)
        )
    {
        queue.enqueue(
            state.clone(),
            PreReviewJob {
                run_id: run_id.to_string(),
                repo_path: repo.to_path_buf(),
                branch: branch.clone(),
                base_oid: base.clone(),
                head_oid: tip.clone(),
            },
            false,
        );
        pre_review = read_pre_review_for_range(state, run_id, &base, &tip);
    }

    Ok(AttemptReview {
        run_id: run_id.to_string(),
        branch,
        base_oid: base,
        head_oid: tip,
        files_changed: payload["files_changed"].as_u64().unwrap_or_default(),
        ended: run_ended,
        review,
        gate_on: gate.as_ref().ok().copied(),
        gate_error: gate.err().map(CommandError::into_message),
        pre_review_on,
        pre_review,
    })
}

/// Explicitly queues a fresh background pre-review for `run_id`'s current commit range.
pub(crate) fn retry_pre_review(
    state: &WorkbenchState,
    run_id: &str,
) -> Result<AttemptReview, CommandError> {
    let current = attempt_review(state, run_id, None)?;
    if !current.ended {
        return Err("this attempt has not ended; pre-review runs once it has".into());
    }
    if current.head_oid == current.base_oid {
        return Err("this attempt has not committed any changes to pre-review".into());
    }
    let run = state
        .request("runs.get", &json!({"id": run_id}).to_string())
        .map_err(|e| e.message)?["item"]
        .clone();
    let cwd = run["cwd"]
        .as_str()
        .ok_or("this attempt recorded no checkout")?;
    let queue = state.pre_review_queue();
    queue.enqueue(
        state.clone(),
        PreReviewJob {
            run_id: current.run_id.clone(),
            repo_path: PathBuf::from(cwd),
            branch: current.branch.clone(),
            base_oid: current.base_oid.clone(),
            head_oid: current.head_oid.clone(),
        },
        true,
    );
    attempt_review(state, run_id, None)
}

/// Marks one finding (or all findings when `finding_id` is `None`) as
/// acknowledged/unacknowledged on the cached pre-review for `run_id`'s current range.
pub(crate) fn acknowledge_pre_review(
    state: &WorkbenchState,
    run_id: &str,
    finding_id: Option<&str>,
    acknowledged: bool,
) -> Result<AttemptReview, CommandError> {
    let current = attempt_review(state, run_id, None)?;
    let mut cache = load_run_cache(state, run_id);
    let entry = cache
        .entries
        .iter_mut()
        .rev()
        .find(|e| e.base_oid == current.base_oid && e.head_oid == current.head_oid)
        .ok_or("no completed pre-review exists for this commit range")?;
    if entry.status != PreReviewStatus::Completed {
        return Err("only findings on a completed pre-review can be acknowledged".into());
    }
    let mut matched = false;
    for finding in &mut entry.findings {
        if finding_id.is_none() || finding_id == Some(finding.id.as_str()) {
            finding.acknowledged = acknowledged;
            matched = true;
        }
    }
    if finding_id.is_some() && !matched {
        return Err("the requested pre-review finding was not found".into());
    }
    entry.updated_at_ms = now_epoch_ms();
    save_run_cache(state, run_id, &cache).map_err(CommandError::plain)?;
    attempt_review(state, run_id, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::git_cli::git_text;
    use crate::harness::review as gate;
    use std::path::Path;
    use std::sync::Arc;

    const BRANCH: &str = "gitpulse/fix-1234abcd";

    fn git(root: &Path, args: &[&str]) -> String {
        let mut all = vec![
            "-c",
            "user.name=Review Test",
            "-c",
            "user.email=review@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ];
        all.extend_from_slice(args);
        git_text(root, &all).unwrap().trim().to_string()
    }

    fn commit(root: &Path, name: &str) -> String {
        std::fs::write(root.join(name), name).unwrap();
        git(root, &["add", name]);
        git(root, &["commit", "-q", "-m", name]);
        git(root, &["rev-parse", "HEAD"])
    }

    /// An attempt that ran on `BRANCH`, committed, and ended; the checkout is
    /// back on `main` with the attempt's commits not yet landed.
    fn ended_attempt(root: &Path, state: &WorkbenchState) -> (Value, String) {
        crate::engine::git_cli::git_global(&["init", "-q", "-b", "main", root.to_str().unwrap()])
            .unwrap();
        crate::test_support::trust_repo(root);
        commit(root, "base.txt");
        git(root, &["switch", "-q", "-c", BRANCH]);
        state
            .register(root.to_str().unwrap(), "repo", "register")
            .unwrap();
        state.request("items.put", &json!({"id":"task","request_id":"task","expected_revision":0,"title":"Fix it","description":"d","repository_ids":["repo"],"primary_repository_id":"repo"}).to_string()).unwrap();
        state.request("runs.prepare_terminal", &json!({"id":"attempt","request_id":"prepare","task_id":"task","source_revision":1,"repository_id":"repo","repository_revision":1,"provider":"claude","permission_mode":"ask","repo_path":root}).to_string()).unwrap();
        let store = |method: &str, input: Value| {
            state
                .with_store(|store| query(store, method, &input.to_string()))
                .unwrap()
        };
        let owner = "native-1-1-1";
        store(
            "runs.claim",
            json!({"id":"attempt","request_id":"claim","expected_revision":1,"owner_id":owner,"session_id":"session"}),
        );
        let pid = std::process::id();
        let birth = crate::workbench::process_birth::read(pid).unwrap();
        store(
            "runs.started",
            json!({"id":"attempt","request_id":"started","expected_revision":2,"owner_id":owner,"session_id":"session","process_id":pid,"process_start":birth}),
        );
        store(
            "runs.finish",
            json!({"id":"attempt","request_id":"finish","expected_revision":3,"owner_id":owner,"session_id":"session","outcome":"exited","reason":"done","exit_code":0}),
        );
        let tip = commit(root, "agent.txt");
        git(root, &["switch", "-q", "main"]);
        let run = attempt_run(state, BRANCH)
            .unwrap()
            .expect("the attempt's run");
        assert_eq!(run["state"], "exited", "{run}");
        (run, tip)
    }

    fn payload(root: &Path, run: &Value, tip: &str) -> Value {
        gate::review_payload(root, "repo", BRANCH, run["head_oid"].as_str().unwrap(), tip).unwrap()
    }

    /// The acceptance case: with the gate on, an attempt nobody reviewed
    /// cannot be merged — not by name, not squashed, not cherry-picked by id —
    /// and the refusal is GitPulse's, before the harness is asked.
    #[test]
    fn an_unreviewed_attempt_cannot_be_merged() {
        let config_lock = crate::test_support::env::env_serial();
        let config = tempfile::tempdir().unwrap();
        let _env = crate::test_support::env::bind_env(&config_lock)
            .set(
                crate::tool_config::TOOL_CONFIG_ENV,
                config.path().join("tools.json"),
            )
            .invalidating(crate::tool_config::invalidate_cache);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let profile = dir.path().join("profile.sqlite");
        let _profile = use_test_profile(&profile);
        let state = WorkbenchState(Arc::new(super::super::Inner {
            path: Some(profile.clone()),
            ..super::super::Inner::default()
        }));
        let (run, tip) = ended_attempt(&root, &state);
        let repo = root.to_str().unwrap();
        crate::tool_config::set_review_gate(Some(&gate::common_dir(&root).unwrap()), Some(true))
            .unwrap();

        let refused = crate::harness::guard_command(repo, &["git", "merge", "--no-edit", BRANCH])
            .expect_err("an unreviewed attempt was allowed to merge");
        assert!(refused.contains(gate::RULE_UNREVIEWED), "{refused}");
        assert!(refused.contains("Blocked by GitPulse"), "{refused}");
        for argv in [
            vec!["git", "merge", "--squash", BRANCH],
            vec!["git", "merge", "--ff-only", &tip],
            vec!["git", "cherry-pick", "--no-edit", &tip],
        ] {
            let verdict = gate::gate(repo, &argv).expect_err("unreviewed landing allowed");
            assert_eq!(verdict.rule, gate::RULE_UNREVIEWED, "{argv:?}");
        }
        // Branches that are not attempts, and resuming a merge, are not judged.
        git(&root, &["branch", "feature"]);
        assert!(gate::gate(repo, &["git", "merge", "feature"]).is_ok());
        assert!(gate::gate(repo, &["git", "merge", "--abort"]).is_ok());

        // Approved: exactly this range lands.
        record(
            &state,
            &run,
            &payload(&root, &run, &tip),
            "approve",
            Some("looks right"),
        )
        .unwrap();
        assert_eq!(
            review_of(&state, "attempt", &tip).unwrap(),
            ReviewStatus::Approved {
                note: Some("looks right".into())
            }
        );
        gate::gate(repo, &["git", "merge", "--no-edit", BRANCH]).expect("an approved range lands");

        // The branch moves after approval: stale, not approved.
        git(&root, &["switch", "-q", BRANCH]);
        let moved = commit(&root, "more.txt");
        git(&root, &["switch", "-q", "main"]);
        let stale = gate::gate(repo, &["git", "merge", BRANCH])
            .expect_err("a moved branch landed on an old approval");
        assert_eq!(stale.rule, gate::RULE_STALE, "{}", stale.reason);

        // Changes requested on the new tip: refused with the note.
        record(
            &state,
            &run,
            &payload(&root, &run, &moved),
            "request_changes",
            Some("add a test"),
        )
        .unwrap();
        let asked =
            gate::gate(repo, &["git", "merge", BRANCH]).expect_err("changes were requested");
        assert_eq!(asked.rule, gate::RULE_REFUSED);
        assert!(asked.reason.contains("add a test"), "{}", asked.reason);
        // A decided range cannot be decided again; a new commit is a new range.
        assert_eq!(
            record(&state, &run, &payload(&root, &run, &moved), "approve", None)
                .unwrap_err()
                .code,
            "already_decided"
        );

        // An explicit, explained override lands an unreviewed range.
        git(&root, &["switch", "-q", BRANCH]);
        let third = commit(&root, "third.txt");
        git(&root, &["switch", "-q", "main"]);
        assert!(
            record(
                &state,
                &run,
                &payload(&root, &run, &third),
                "merge_unreviewed",
                None
            )
            .is_err(),
            "an override needs a reason"
        );
        record(
            &state,
            &run,
            &payload(&root, &run, &third),
            "merge_unreviewed",
            Some("hotfix, reviewed on call"),
        )
        .unwrap();
        gate::gate(repo, &["git", "merge", BRANCH]).expect("an explained override lands");

        // Off for this repository: nothing is judged.
        git(&root, &["switch", "-q", BRANCH]);
        commit(&root, "fourth.txt");
        git(&root, &["switch", "-q", "main"]);
        assert!(gate::gate(repo, &["git", "merge", BRANCH]).is_err());
        crate::tool_config::set_review_gate(Some(&gate::common_dir(&root).unwrap()), Some(false))
            .unwrap();
        assert!(gate::gate(repo, &["git", "merge", BRANCH]).is_ok());
    }

    #[test]
    fn pre_review_caches_by_range_invalidates_on_head_advance_and_acknowledges() {
        let config_lock = crate::test_support::env::env_serial();
        let config = tempfile::tempdir().unwrap();
        let _env = crate::test_support::env::bind_env(&config_lock)
            .set(
                crate::tool_config::TOOL_CONFIG_ENV,
                config.path().join("tools.json"),
            )
            .invalidating(crate::tool_config::invalidate_cache);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let profile = dir.path().join("profile.sqlite");
        let _profile = use_test_profile(&profile);
        let state = WorkbenchState(Arc::new(super::super::Inner {
            path: Some(profile.clone()),
            ..super::super::Inner::default()
        }));
        let (_run, tip1) = ended_attempt(&root, &state);
        let common = gate::common_dir(&root).unwrap();
        crate::tool_config::set_pre_review_gate(Some(&common), Some(true)).unwrap();

        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls_ref = Arc::clone(&calls);
        let queue = state.pre_review_queue();
        queue.set_test_executor(Arc::new(move |job| {
            let n = calls_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            Ok(crate::ai::PreReviewGeneration {
                summary: format!("Scan #{n} for {}", &job.head_oid[..8]),
                findings: vec![PreReviewFinding {
                    id: "finding-1".into(),
                    file_path: "agent.txt".into(),
                    line: 1,
                    end_line: None,
                    severity: crate::ai::PreReviewSeverity::Critical,
                    title: format!("Issue on {}", &job.head_oid[..8]),
                    detail: "Check bounds.".into(),
                    acknowledged: false,
                }],
                model: "test-model".into(),
                warnings: Vec::new(),
                elapsed_ms: 5,
                diff_truncated: false,
            })
        }));

        // First open enqueues and runs background pre-review.
        let first = attempt_review(&state, "attempt", None).unwrap();
        assert_eq!(first.pre_review_on, Some(true));
        assert!(queue.wait_until_idle(std::time::Duration::from_secs(5)));
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);

        // Re-opening at the same (run_id, base_oid, head_oid) serves cached report with 0 repeat model calls.
        let cached = attempt_review(&state, "attempt", None).unwrap();
        let report = cached.pre_review.expect("cached pre-review");
        assert_eq!(report.status, PreReviewStatus::Completed);
        assert_eq!(report.head_oid, tip1);
        assert_eq!(report.findings.len(), 1);
        assert!(!report.findings[0].acknowledged);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);

        // Acknowledge finding persists across reads.
        let acked = acknowledge_pre_review(&state, "attempt", Some("finding-1"), true).unwrap();
        assert!(acked.pre_review.unwrap().findings[0].acknowledged);

        // Advancing head_oid invalidates prior pre-review and never attaches old findings to new commit.
        git(&root, &["switch", "-q", BRANCH]);
        let tip2 = commit(&root, "agent2.txt");
        git(&root, &["switch", "-q", "main"]);

        // Before auto-enqueue runs, reading raw cache directly yields Stale with 0 findings.
        let stale = read_pre_review_for_range(&state, "attempt", &first.base_oid, &tip2).unwrap();
        assert_eq!(stale.status, PreReviewStatus::Stale);
        assert!(stale.findings.is_empty());

        // Reading attempt_review triggers a fresh scan for tip2.
        let _ = attempt_review(&state, "attempt", None).unwrap();
        assert!(queue.wait_until_idle(std::time::Duration::from_secs(5)));
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        let fresh = attempt_review(&state, "attempt", None).unwrap();
        let fresh_report = fresh.pre_review.unwrap();
        assert_eq!(fresh_report.status, PreReviewStatus::Completed);
        assert_eq!(fresh_report.head_oid, tip2);
        assert!(fresh_report.findings[0].title.contains(&tip2[..8]));
    }

    #[test]
    fn pre_review_queue_enforces_single_flight_concurrency_and_discards_superseded() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let profile = dir.path().join("profile.sqlite");
        let _profile = use_test_profile(&profile);
        let state = WorkbenchState(Arc::new(super::super::Inner {
            path: Some(profile.clone()),
            ..super::super::Inner::default()
        }));
        let (run, tip1) = ended_attempt(&root, &state);
        let base_oid = run["head_oid"].as_str().unwrap().to_string();

        let queue = state.pre_review_queue();
        queue.set_test_executor(Arc::new(|job| {
            std::thread::sleep(std::time::Duration::from_millis(40));
            Ok(crate::ai::PreReviewGeneration {
                summary: format!("Done {}", &job.head_oid[..8]),
                findings: Vec::new(),
                model: "test-model".into(),
                warnings: Vec::new(),
                elapsed_ms: 40,
                diff_truncated: false,
            })
        }));

        // Enqueue two jobs back-to-back to verify concurrency stays at 1.
        queue.enqueue(
            state.clone(),
            PreReviewJob {
                run_id: "attempt".into(),
                repo_path: root.clone(),
                branch: BRANCH.into(),
                base_oid: base_oid.clone(),
                head_oid: tip1.clone(),
            },
            true,
        );
        // Advance head while first job is in flight; its result must be discarded.
        git(&root, &["switch", "-q", BRANCH]);
        let tip2 = commit(&root, "agent-next.txt");
        git(&root, &["switch", "-q", "main"]);
        queue.enqueue(
            state.clone(),
            PreReviewJob {
                run_id: "attempt".into(),
                repo_path: root.clone(),
                branch: BRANCH.into(),
                base_oid: base_oid.clone(),
                head_oid: tip2.clone(),
            },
            false,
        );

        assert!(queue.wait_until_idle(std::time::Duration::from_secs(5)));
        assert_eq!(queue.max_observed_active(), 1);
        let tip2_report = read_pre_review_for_range(&state, "attempt", &base_oid, &tip2).unwrap();
        assert_eq!(tip2_report.status, PreReviewStatus::Completed);
        assert_eq!(tip2_report.head_oid, tip2);
    }
}
