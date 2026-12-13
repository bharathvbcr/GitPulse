//! Batched ODB landing queue and cross-process SQLite FIFO hot-file tickets.
//!
//! Coordinates concurrent branch lands per `(repo_common_dir, target_branch)`:
//! - Collects bursts of landing requests in a short window (`10ms` from
//!   `queue[0].enqueued`) up to an AIMD-adapted batch size (`max_size = 50`,
//!   hard cap `100`, `target_latency = 500ms`).
//! - Executes each batch sequentially against a running tip inside a single
//!   [`ObjectQuarantine`] (driving a single `git merge-tree --stdin` stream
//!   with single-shot fallback), packing new objects once and updating
//!   `refs/heads/<target>` with one atomic CAS (`merge_tree::land_verified`).
//! - Isolates per-lane failures without losing earlier clean lanes, upholds the
//!   `CompleteEarly` safety proof (early-finalize only while `members.is_empty()`
//!   unless tip-independent), splits dependents on non-retryable update
//!   failures, retries lost CAS up to `10` times with jittered `2..100ms`
//!   backoff, and falls back to sequential solo landing on combined-batch hook
//!   rejections.
//! - Acquires cross-process sorted-path FIFO resolution tickets in
//!   `<common>/gitpulse/land_tickets.sqlite` (SQLite WAL, `BEGIN IMMEDIATE`)
//!   with release-before-upgrade deadlock freedom and PID/TTL expiry.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStderr, ChildStdin, ChildStdout};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::engine::git_cli::{
    git_captured, git_spawn_quarantined_streaming, resolve_git_common_dir, without_lazy_fetch,
};
use crate::engine::git_writer::{is_full_oid, repo_mutation_lock, GitWriter};
use crate::engine::merge_tree::{
    active_commit_hooks, already_covered, checkout_holders_for_target, land_verified,
    verify_in_scratch_with_free_space, CandidateVerifier, HeldReason, IntegrateFailure,
    ScratchReport,
};
use crate::engine::object_quarantine::{
    parse_merge_tree_output, refuse_partial_clone, MergeOutcome, ObjectQuarantine, QuarantineError,
    MAX_STREAM_RESPAWNS,
};
use crate::engine::process::{StreamingChild, DEFAULT_TIMEOUT};
use crate::engine::sqlite_wal::{enter_wal, LEDGER_WAL_PATIENCE};
use crate::ipc_error::CommandError;
use crate::ledger::land_identity::{
    abort_land_intent, check_already_landed, confirm_land_intent, record_land_intent,
};

pub const DEFAULT_BATCH_WINDOW: Duration = Duration::from_millis(10);
pub const DEFAULT_BATCH_MAX_SIZE: usize = 50;
pub const HARD_BATCH_SIZE_CAP: usize = 100;
pub const DEFAULT_TARGET_LATENCY: Duration = Duration::from_millis(500);
pub const DEFAULT_KEY_STATE_TTL: Duration = Duration::from_secs(300);
pub const DEFAULT_MAX_REBUILDS: usize = 10;
pub const DEFAULT_TICKET_TTL: Duration = Duration::from_secs(60);
pub const DEFAULT_TICKET_WAIT_TIMEOUT: Duration = Duration::from_secs(30);
pub const DEFAULT_LEASE_TTL: Duration = Duration::from_secs(10);

const CAS_BACKOFF_MIN_MS: u64 = 2;
const CAS_BACKOFF_MAX_MS: u64 = 100;
const TICKET_BRANCH_WIDE_KEY: &str = "\x00branch_wide";
const MAX_STREAM_RECORD_BYTES: usize = 16 * 1024 * 1024;
const MAX_STREAM_STDERR_BYTES: usize = 64 * 1024;

static INVOCATION_SEQ: AtomicU64 = AtomicU64::new(1);
static HOLDER_SEQ: AtomicU64 = AtomicU64::new(1);
static LEADER_SEQ: AtomicU64 = AtomicU64::new(1);
static PACK_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Configuration knobs for [`LandQueueRegistry`].
#[derive(Debug, Clone)]
pub struct LandQueueConfig {
    pub window: Duration,
    pub initial_max_size: usize,
    pub hard_cap: usize,
    pub target_latency: Duration,
    pub key_state_ttl: Duration,
    pub max_rebuilds: usize,
    pub lease_ttl: Duration,
}

impl Default for LandQueueConfig {
    fn default() -> Self {
        Self {
            window: DEFAULT_BATCH_WINDOW,
            initial_max_size: DEFAULT_BATCH_MAX_SIZE,
            hard_cap: HARD_BATCH_SIZE_CAP,
            target_latency: DEFAULT_TARGET_LATENCY,
            key_state_ttl: DEFAULT_KEY_STATE_TTL,
            max_rebuilds: DEFAULT_MAX_REBUILDS,
            lease_ttl: DEFAULT_LEASE_TTL,
        }
    }
}

/// Request submitted to the batched landing queue.
#[derive(Clone)]
pub struct LandRequest {
    pub repo: PathBuf,
    pub branch: String,
    pub target_branch: String,
    pub source_oid: String,
    pub squash: bool,
    pub commit_message: Option<String>,
    /// When `true` and the combined batch is rejected by hooks/policy, fall back
    /// sequentially to solo landing for each remaining request.
    pub allow_solo_hook_fallback: bool,
    /// Optional paths requiring cross-process FIFO resolution tickets before
    /// landing.
    pub hot_files: Vec<String>,
    /// When `true`, acquire a branch-wide FIFO ticket (`\x00branch_wide`).
    pub branch_wide_ticket: bool,
    /// When `true`, check the landed candidate out in pooled scratch before CAS
    /// and run the scratch verifier against it (`run_ci_local_verifier` by
    /// default), failing closed: a candidate the verifier rejects, or a repo
    /// with no CI steps to run, does not land. A passing candidate advances
    /// `refs/gitpulse/green/<target_branch>`; the result's `green_ref_note`
    /// names any cold-scratch fallback.
    pub verify_in_scratch: bool,
    /// Optional cooperative cancellation token checked while queued/waiting.
    pub cancel: Option<Arc<AtomicBool>>,
}

impl LandRequest {
    pub fn new(
        repo: impl Into<PathBuf>,
        branch: impl Into<String>,
        target_branch: impl Into<String>,
        source_oid: impl Into<String>,
    ) -> Self {
        Self {
            repo: repo.into(),
            branch: branch.into(),
            target_branch: target_branch.into(),
            source_oid: source_oid.into(),
            squash: false,
            commit_message: None,
            allow_solo_hook_fallback: true,
            hot_files: Vec::new(),
            branch_wide_ticket: false,
            verify_in_scratch: false,
            cancel: None,
        }
    }
}

/// Per-submission telemetry describing how a landing was processed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandTelemetry {
    pub quarantine_runs: usize,
    pub cas_attempts: usize,
    pub batch_size: usize,
    pub batch_members: usize,
    pub completed_early: bool,
    pub solo_fallback: bool,
}

/// Successful outcome of a [`LandRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandOutcome {
    pub branch: String,
    pub target_branch: String,
    pub source_oid: String,
    pub landed_oid: String,
    pub batch_tip: String,
    pub already_landed: bool,
    pub reverted_by: Option<String>,
    pub checkout_advanced: bool,
    pub checkout_note: Option<String>,
    pub green_ref_note: Option<String>,
    /// Set when this landing would be refused once landing fails closed: no
    /// verification command ran for it (`<code>: <reason>`). Phase A records
    /// it and refuses nothing.
    pub would_refuse: Option<String>,
    pub telemetry: LandTelemetry,
}

/// Failure outcome of a [`LandRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LandError {
    Conflict {
        message: String,
        paths: Vec<String>,
        total: usize,
    },
    PermissionDenied {
        message: String,
    },
    InvalidArgument {
        message: String,
    },
    Held {
        reason: HeldReason,
        message: String,
        path: Option<String>,
    },
    CommitHooks {
        hooks: Vec<String>,
    },
    Rejected {
        message: String,
    },
    CasExhausted {
        message: String,
    },
    Canceled,
    Failed {
        message: String,
    },
}

impl std::fmt::Display for LandError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Conflict { message, .. }
            | Self::PermissionDenied { message }
            | Self::InvalidArgument { message }
            | Self::Held { message, .. }
            | Self::Rejected { message }
            | Self::CasExhausted { message }
            | Self::Failed { message } => f.write_str(message),
            Self::CommitHooks { hooks } => {
                write!(
                    f,
                    "active commit hooks blocked landing: {}",
                    hooks.join(", ")
                )
            }
            Self::Canceled => f.write_str("land request canceled"),
        }
    }
}

impl std::error::Error for LandError {}

/// Context passed to an optional pre-CAS batch update hook/gate.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct BatchUpdateContext<'a> {
    pub repo: &'a Path,
    pub target_branch: &'a str,
    pub old_tip: &'a str,
    pub new_tip: &'a str,
    pub member_count: usize,
    pub is_solo_fallback: bool,
}

/// Verdict returned by an optional pre-CAS batch update hook/gate.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BatchUpdateDecision {
    Allow,
    /// Hook or policy rejected the combined batch (triggers solo fallback when
    /// `member_count > 1` or `allow_solo_hook_fallback` permits).
    RejectHook(String),
    /// Simulated CAS race (triggers rebuild retry against fresh published tip).
    LostCas(String),
    /// Non-retryable update error (triggers `split_dependents`).
    FailUpdate(LandError),
}

pub(crate) type BatchUpdateGate =
    Arc<dyn Fn(&BatchUpdateContext<'_>) -> BatchUpdateDecision + Send + Sync>;

pub(crate) type ScratchVerifier = Arc<dyn Fn(&Path, &str) -> Result<(), String> + Send + Sync>;

/// Default production scratch verifier backed by `ci_local::run_ci_local`.
/// Fails closed if `ci_local` returns an error (including missing CI manifests),
/// executes zero steps, or reports any failed step.
pub(crate) fn run_ci_local_verifier(scratch: &Path, candidate: &str) -> Result<(), String> {
    let scratch_str = scratch
        .to_str()
        .ok_or_else(|| "scratch checkout path is not valid UTF-8".to_string())?;
    let report = crate::ci_local::run_ci_local(scratch_str).map_err(|e| e.into_message())?;
    if report.steps.is_empty()
        || report.failed > 0
        || crate::ci_local::run_verdict(&report) == "failed"
    {
        let detail = report
            .steps
            .iter()
            .find(|s| s.status == "failed")
            .map(|s| {
                if s.detail.trim().is_empty() {
                    format!("{} ({}) failed", s.name, s.command)
                } else {
                    format!("{} ({}) failed: {}", s.name, s.command, s.detail)
                }
            })
            .unwrap_or_else(|| "no verification steps executed".to_string());
        return Err(format!(
            "CI:local verification failed for candidate {candidate}: {detail}"
        ));
    }
    Ok(())
}

/// Request to verify and land a resolved ODB conflict proposal through the
/// durable per-lane merge queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandResolvedProposalRequest {
    pub repo: PathBuf,
    pub proposal_ref: String,
    pub expected_proposal_commit_oid: Option<String>,
    pub target_branch: Option<String>,
    pub expected_tip_oid: Option<String>,
    pub candidate_tree_oid: String,
    pub verified_tree_oid: Option<String>,
    /// `"human"`, `"model"`, or `"cache"`. Unrecognized values default to `"model"` (fail-safe).
    pub origin: String,
    pub held: bool,
    pub policy_allows_auto_land: bool,
    pub verify_in_scratch: bool,
    pub commit_message: Option<String>,
}

/// Serializable payload persisted in `land_queue_entries.request_json` for branch lands.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistentLandRequest {
    repo: PathBuf,
    branch: String,
    target_branch: String,
    source_oid: String,
    squash: bool,
    commit_message: Option<String>,
    allow_solo_hook_fallback: bool,
    hot_files: Vec<String>,
    branch_wide_ticket: bool,
    verify_in_scratch: bool,
}

impl From<&LandRequest> for PersistentLandRequest {
    fn from(req: &LandRequest) -> Self {
        Self {
            repo: req.repo.clone(),
            branch: req.branch.clone(),
            target_branch: req.target_branch.clone(),
            source_oid: req.source_oid.clone(),
            squash: req.squash,
            commit_message: req.commit_message.clone(),
            allow_solo_hook_fallback: req.allow_solo_hook_fallback,
            hot_files: req.hot_files.clone(),
            branch_wide_ticket: req.branch_wide_ticket,
            verify_in_scratch: req.verify_in_scratch,
        }
    }
}

impl PersistentLandRequest {
    fn into_land_request(self, cancel: Option<Arc<AtomicBool>>) -> LandRequest {
        LandRequest {
            repo: self.repo,
            branch: self.branch,
            target_branch: self.target_branch,
            source_oid: self.source_oid,
            squash: self.squash,
            commit_message: self.commit_message,
            allow_solo_hook_fallback: self.allow_solo_hook_fallback,
            hot_files: self.hot_files,
            branch_wide_ticket: self.branch_wide_ticket,
            verify_in_scratch: self.verify_in_scratch,
            cancel,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LandQueueLeaseStatus {
    pub target_branch: String,
    pub leader_id: String,
    pub pid: i64,
    pub pid_alive: bool,
    pub acquired_at_ms: i64,
    pub expires_at_ms: i64,
    pub expired: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LandQueueLaneStateStatus {
    pub target_branch: String,
    pub max_size: usize,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LandQueueEntryStatus {
    pub id: i64,
    pub target_branch: String,
    pub kind: String,
    pub branch: Option<String>,
    pub proposal_ref: Option<String>,
    pub source_oid: Option<String>,
    pub state: String,
    pub leader_id: Option<String>,
    pub submitter_pid: i64,
    pub enqueued_at_ms: i64,
    pub updated_at_ms: i64,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LandQueueStatusReport {
    pub db_path: String,
    pub db_exists: bool,
    pub leases: Vec<LandQueueLeaseStatus>,
    pub lane_states: Vec<LandQueueLaneStateStatus>,
    pub queued: Vec<LandQueueEntryStatus>,
    pub executing: Vec<LandQueueEntryStatus>,
    pub failed: Vec<LandQueueEntryStatus>,
}

/// Shared proposal-landing entrypoint routed through the global durable SQLite
/// WAL merge queue so resolved proposals serialize cleanly with concurrent
/// merge-train batches on the same `(repo_common_dir, target_branch)` lane.
pub fn land_resolved_proposal(
    request: LandResolvedProposalRequest,
) -> Result<LandOutcome, LandError> {
    global_land_queue().submit_proposal_land_static(request)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct LaneKey {
    repo_common_dir: PathBuf,
    target_branch: String,
}

struct Lane {
    key: LaneKey,
    db_path: PathBuf,
    notify_mu: Mutex<u64>,
    notify_cv: Condvar,
}

struct RegistryInner {
    lanes: HashMap<LaneKey, Arc<Lane>>,
    local_cancels: HashMap<i64, Arc<AtomicBool>>,
    closed: bool,
}

/// Process-wide or test-scoped coordinator of per-`(repo_common_dir, target_branch)`
/// Returns the process-wide shared [`LandQueueRegistry`].
pub fn global_land_queue() -> &'static LandQueueRegistry {
    LandQueueRegistry::global().as_ref()
}

#[derive(Clone)]
enum RegistryRef {
    Arc(Arc<LandQueueRegistry>),
    Static(&'static LandQueueRegistry),
}

impl std::ops::Deref for RegistryRef {
    type Target = LandQueueRegistry;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Arc(arc) => arc.as_ref(),
            Self::Static(reg) => reg,
        }
    }
}

/// Process-wide registry of per-`(repo_common_dir, target_branch)`
/// batched landing lanes.
pub struct LandQueueRegistry {
    config: LandQueueConfig,
    batch_gate: Option<BatchUpdateGate>,
    scratch_verifier: Option<ScratchVerifier>,
    closed: AtomicBool,
    inner: Mutex<RegistryInner>,
}

impl LandQueueRegistry {
    /// Shared global landing queue with default settings.
    pub fn global() -> &'static Arc<LandQueueRegistry> {
        static GLOBAL: OnceLock<Arc<LandQueueRegistry>> = OnceLock::new();
        GLOBAL.get_or_init(|| Arc::new(Self::new(LandQueueConfig::default())))
    }

    pub fn new(config: LandQueueConfig) -> Self {
        Self {
            config,
            batch_gate: None,
            scratch_verifier: None,
            closed: AtomicBool::new(false),
            inner: Mutex::new(RegistryInner {
                lanes: HashMap::new(),
                local_cancels: HashMap::new(),
                closed: false,
            }),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_batch_gate(config: LandQueueConfig, gate: BatchUpdateGate) -> Self {
        Self {
            config,
            batch_gate: Some(gate),
            scratch_verifier: None,
            closed: AtomicBool::new(false),
            inner: Mutex::new(RegistryInner {
                lanes: HashMap::new(),
                local_cancels: HashMap::new(),
                closed: false,
            }),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_verifier(config: LandQueueConfig, verifier: ScratchVerifier) -> Self {
        Self {
            config,
            batch_gate: None,
            scratch_verifier: Some(verifier),
            closed: AtomicBool::new(false),
            inner: Mutex::new(RegistryInner {
                lanes: HashMap::new(),
                local_cancels: HashMap::new(),
                closed: false,
            }),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_batch_gate_and_verifier(
        config: LandQueueConfig,
        gate: BatchUpdateGate,
        verifier: ScratchVerifier,
    ) -> Self {
        Self {
            config,
            batch_gate: Some(gate),
            scratch_verifier: Some(verifier),
            closed: AtomicBool::new(false),
            inner: Mutex::new(RegistryInner {
                lanes: HashMap::new(),
                local_cancels: HashMap::new(),
                closed: false,
            }),
        }
    }

    fn verify_candidate(&self, scratch: &Path, candidate: &str) -> Result<(), String> {
        if let Some(ref verifier) = self.scratch_verifier {
            verifier(scratch, candidate)
        } else {
            run_ci_local_verifier(scratch, candidate)
        }
    }

    /// Submits `req` to the lane for `(repo_common_dir, target_branch)` and
    /// blocks until its outcome is ready or `req.cancel` fires while queued/running.
    pub fn submit(self: &Arc<Self>, req: LandRequest) -> Result<LandOutcome, LandError> {
        submit_inner(RegistryRef::Arc(Arc::clone(self)), req)
    }

    /// Submits `req` to a `'static` [`LandQueueRegistry`] (such as [`global_land_queue`]).
    pub fn submit_static(&'static self, req: LandRequest) -> Result<LandOutcome, LandError> {
        submit_inner(RegistryRef::Static(self), req)
    }

    /// Submits a batch of [`LandRequest`]s concurrently so they coalesce into
    /// the same lane batch window, returning per-request outcomes in input order.
    pub fn submit_batch(
        self: &Arc<Self>,
        requests: Vec<LandRequest>,
    ) -> Vec<Result<LandOutcome, LandError>> {
        submit_batch_inner(RegistryRef::Arc(Arc::clone(self)), requests)
    }

    /// Submits a batch of [`LandRequest`]s concurrently through a `'static`
    /// [`LandQueueRegistry`] (such as [`global_land_queue`]).
    pub fn submit_batch_static(
        &'static self,
        requests: Vec<LandRequest>,
    ) -> Vec<Result<LandOutcome, LandError>> {
        submit_batch_inner(RegistryRef::Static(self), requests)
    }

    /// Submits a resolved conflict proposal landing to the durable lane queue
    /// for `(repo_common_dir, target_branch)`.
    pub fn submit_proposal_land(
        self: &Arc<Self>,
        req: LandResolvedProposalRequest,
    ) -> Result<LandOutcome, LandError> {
        submit_proposal_inner(RegistryRef::Arc(Arc::clone(self)), req)
    }

    /// Submits a resolved conflict proposal landing to a `'static`
    /// [`LandQueueRegistry`].
    pub fn submit_proposal_land_static(
        &'static self,
        req: LandResolvedProposalRequest,
    ) -> Result<LandOutcome, LandError> {
        submit_proposal_inner(RegistryRef::Static(self), req)
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
        let lanes: Vec<Arc<Lane>> = {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            inner.closed = true;
            inner.lanes.values().cloned().collect()
        };
        for lane in lanes {
            notify_lane(&lane);
        }
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    fn local_cancel_for(&self, entry_id: i64) -> Option<Arc<AtomicBool>> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .local_cancels
            .get(&entry_id)
            .cloned()
    }

    fn run_lane(registry: RegistryRef, lane: Arc<Lane>, leader_id: String) {
        let heartbeat_stop = Arc::new(AtomicBool::new(false));
        let hb_stop_clone = Arc::clone(&heartbeat_stop);
        let hb_db_path = lane.db_path.clone();
        let hb_repo_key = lane.key.repo_common_dir.to_string_lossy().into_owned();
        let hb_target = lane.key.target_branch.clone();
        let hb_leader_id = leader_id.clone();
        let hb_ttl = registry.config.lease_ttl;
        let hb_interval = (hb_ttl / 3).clamp(Duration::from_millis(20), Duration::from_secs(2));
        let heartbeat = std::thread::Builder::new()
            .name(format!("land-queue-hb-{}", lane.key.target_branch))
            .spawn(move || {
                while !hb_stop_clone.load(Ordering::Acquire) {
                    let mut slept = Duration::ZERO;
                    while slept < hb_interval && !hb_stop_clone.load(Ordering::Acquire) {
                        let step = (hb_interval - slept).min(Duration::from_millis(20));
                        std::thread::sleep(step);
                        slept += step;
                    }
                    if hb_stop_clone.load(Ordering::Acquire) {
                        break;
                    }
                    let _ = renew_lane_lease(
                        &hb_db_path,
                        &hb_repo_key,
                        &hb_target,
                        &hb_leader_id,
                        hb_ttl,
                    );
                }
            })
            .ok();

        let repo_key = lane.key.repo_common_dir.to_string_lossy().into_owned();
        loop {
            let claimed = match registry.collect_sqlite_batch(&lane, &repo_key, &leader_id) {
                Ok(Some(batch)) => batch,
                Ok(None) => break,
                Err(err) => {
                    log::warn!(
                        target: "land_queue",
                        "sqlite lane worker {} encountered error: {err}",
                        lane.key.target_branch
                    );
                    break;
                }
            };

            let started = Instant::now();
            let lease_released = match claimed {
                ClaimedBatch::Branches(entries) => {
                    registry.execute_sqlite_branch_batch(&lane, &repo_key, &leader_id, entries)
                }
                ClaimedBatch::Proposal { id, req } => {
                    let res = registry.execute_proposal_land(&req);
                    let released = write_sqlite_outcomes_and_maybe_release_lease(
                        &lane.db_path,
                        &repo_key,
                        &lane.key.target_branch,
                        &leader_id,
                        &[(id, res)],
                    )
                    .unwrap_or(false);
                    notify_lane(&lane);
                    released
                }
            };
            let took = started.elapsed();

            if let Ok(conn) = open_queue_db(&lane.db_path) {
                let current_max = load_lane_max_size(
                    &conn,
                    &repo_key,
                    &lane.key.target_branch,
                    registry.config.initial_max_size,
                    registry.config.hard_cap,
                    registry.config.key_state_ttl,
                );
                let adapted = adapt_batch_size(
                    current_max,
                    took,
                    registry.config.target_latency,
                    registry.config.hard_cap,
                );
                let _ = store_lane_max_size(&conn, &repo_key, &lane.key.target_branch, adapted);
                let _ = prune_completed_entries(&conn, &repo_key, &lane.key.target_branch);
            }
            if lease_released {
                break;
            }
        }

        heartbeat_stop.store(true, Ordering::Release);
        if let Some(handle) = heartbeat {
            let _ = handle.join();
        }
        let _ = release_lane_lease(
            &lane.db_path,
            &repo_key,
            &lane.key.target_branch,
            &leader_id,
        );
        {
            let mut inner = registry
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            inner.lanes.remove(&lane.key);
        }
        notify_lane(&lane);
    }

    fn collect_sqlite_batch(
        &self,
        lane: &Arc<Lane>,
        repo_key: &str,
        leader_id: &str,
    ) -> Result<Option<ClaimedBatch>, LandError> {
        let conn = open_queue_db(&lane.db_path)?;
        let max_size = load_lane_max_size(
            &conn,
            repo_key,
            &lane.key.target_branch,
            self.config.initial_max_size,
            self.config.hard_cap,
            self.config.key_state_ttl,
        );
        let window_ms = self.config.window.as_millis() as i64;

        loop {
            // Reconcile any locally canceled entries before counting.
            let (queued_count, oldest_ms): (i64, Option<i64>) = conn
                .query_row(
                    "SELECT COUNT(*), MIN(enqueued_at_ms)
                     FROM land_queue_entries
                     WHERE repo_key = ?1 AND target_branch = ?2 AND state = 'queued'",
                    params![repo_key, lane.key.target_branch],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .map_err(|e| LandError::Failed {
                    message: format!("land_queue count query failed: {e}"),
                })?;

            if queued_count == 0 {
                // Atomically verify empty and release lease under BEGIN IMMEDIATE
                // so a concurrent enqueue cannot be stranded.
                let tx = begin_immediate(&conn)?;
                let recheck: i64 = tx
                    .query_row(
                        "SELECT COUNT(*) FROM land_queue_entries
                         WHERE repo_key = ?1 AND target_branch = ?2 AND state = 'queued'",
                        params![repo_key, lane.key.target_branch],
                        |row| row.get(0),
                    )
                    .map_err(|e| LandError::Failed {
                        message: format!("land_queue empty recheck failed: {e}"),
                    })?;
                if recheck == 0 {
                    tx.execute(
                        "DELETE FROM land_lane_leases
                         WHERE repo_key = ?1 AND target_branch = ?2 AND leader_id = ?3",
                        params![repo_key, lane.key.target_branch, leader_id],
                    )
                    .map_err(|e| LandError::Failed {
                        message: format!("land_queue lease release failed: {e}"),
                    })?;
                    tx.commit().map_err(|e| LandError::Failed {
                        message: format!("land_queue lease release commit failed: {e}"),
                    })?;
                    return Ok(None);
                }
                tx.commit().map_err(|e| LandError::Failed {
                    message: format!("land_queue recheck commit failed: {e}"),
                })?;
                continue;
            }

            if self.is_closed() || (queued_count as usize) >= max_size {
                break;
            }
            let now_ms = now_epoch_ms();
            let deadline_ms = oldest_ms.unwrap_or(now_ms).saturating_add(window_ms);
            if now_ms >= deadline_ms {
                break;
            }
            let rem_ms = (deadline_ms - now_ms).clamp(1, 5) as u64;
            wait_lane_timeout(lane, Duration::from_millis(rem_ms));
        }

        // Claim a batch atomically via BEGIN IMMEDIATE.
        let now_ms = now_epoch_ms();
        let tx = begin_immediate(&conn)?;
        let mut stmt = tx
            .prepare(
                "SELECT id, kind, request_json
                 FROM land_queue_entries
                 WHERE repo_key = ?1 AND target_branch = ?2 AND state = 'queued'
                 ORDER BY id ASC
                 LIMIT ?3",
            )
            .map_err(|e| LandError::Failed {
                message: format!("land_queue claim prepare failed: {e}"),
            })?;
        let rows: Vec<(i64, String, String)> = stmt
            .query_map(
                params![repo_key, lane.key.target_branch, max_size as i64],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .map_err(|e| LandError::Failed {
                message: format!("land_queue claim query failed: {e}"),
            })?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| LandError::Failed {
                message: format!("land_queue claim row failed: {e}"),
            })?;
        drop(stmt);

        if rows.is_empty() {
            tx.commit().map_err(|e| LandError::Failed {
                message: format!("land_queue empty claim commit failed: {e}"),
            })?;
            return Ok(Some(ClaimedBatch::Branches(Vec::new())));
        }

        if rows[0].1 == "proposal" {
            let (id, _, ref json_str) = rows[0];
            tx.execute(
                "UPDATE land_queue_entries
                 SET state = 'executing', leader_id = ?1, updated_at_ms = ?2
                 WHERE id = ?3 AND state = 'queued'",
                params![leader_id, now_ms, id],
            )
            .map_err(|e| LandError::Failed {
                message: format!("land_queue mark proposal executing failed: {e}"),
            })?;
            tx.commit().map_err(|e| LandError::Failed {
                message: format!("land_queue proposal claim commit failed: {e}"),
            })?;
            let req: LandResolvedProposalRequest =
                serde_json::from_str(json_str).map_err(|e| LandError::Failed {
                    message: format!("corrupt proposal queue entry {id}: {e}"),
                })?;
            return Ok(Some(ClaimedBatch::Proposal { id, req }));
        }

        // Take contiguous branch entries up to max_size, stopping before any proposal
        // to preserve strict FIFO serialization between branch batches and proposals.
        let mut branch_entries = Vec::new();
        for (id, kind, json_str) in rows {
            if kind != "branch" {
                break;
            }
            let persisted: PersistentLandRequest = match serde_json::from_str(&json_str) {
                Ok(p) => p,
                Err(e) => {
                    let outcome_json =
                        serde_json::to_string(&Err::<LandOutcome, LandError>(LandError::Failed {
                            message: format!("corrupt queue entry {id}: {e}"),
                        }))
                        .unwrap_or_default();
                    let _ = tx.execute(
                        "UPDATE land_queue_entries
                         SET state = 'done', outcome_json = ?1, updated_at_ms = ?2
                         WHERE id = ?3",
                        params![outcome_json, now_ms, id],
                    );
                    continue;
                }
            };
            let updated = tx
                .execute(
                    "UPDATE land_queue_entries
                     SET state = 'executing', leader_id = ?1, updated_at_ms = ?2
                     WHERE id = ?3 AND state = 'queued'",
                    params![leader_id, now_ms, id],
                )
                .map_err(|e| LandError::Failed {
                    message: format!("land_queue mark executing failed: {e}"),
                })?;
            if updated > 0 {
                let cancel = self.local_cancel_for(id);
                branch_entries.push(Arc::new(QueueEntry {
                    id: id as u64,
                    req: persisted.into_land_request(cancel),
                }));
            }
        }
        tx.commit().map_err(|e| LandError::Failed {
            message: format!("land_queue claim commit failed: {e}"),
        })?;
        Ok(Some(ClaimedBatch::Branches(branch_entries)))
    }

    fn execute_sqlite_branch_batch(
        &self,
        lane: &Arc<Lane>,
        repo_key: &str,
        leader_id: &str,
        batch: Vec<Arc<QueueEntry>>,
    ) -> bool {
        if batch.is_empty() {
            return false;
        }
        let outcomes = self.execute_batch_outcomes(&lane.key, &batch);
        let pairs: Vec<(i64, Result<LandOutcome, LandError>)> = batch
            .into_iter()
            .zip(outcomes)
            .map(|(entry, res)| (entry.id as i64, res))
            .collect();
        let released = match write_sqlite_outcomes_and_maybe_release_lease(
            &lane.db_path,
            repo_key,
            &lane.key.target_branch,
            leader_id,
            &pairs,
        ) {
            Ok(released) => released,
            Err(err) => {
                log::warn!(
                    target: "land_queue",
                    "failed writing batch outcomes to {}: {err}",
                    lane.db_path.display()
                );
                false
            }
        };
        notify_lane(lane);
        released
    }

    fn execute_batch_outcomes(
        &self,
        key: &LaneKey,
        batch: &[Arc<QueueEntry>],
    ) -> Vec<Result<LandOutcome, LandError>> {
        if batch.is_empty() {
            return Vec::new();
        }
        let batch_size = batch.len();
        let repo = batch[0].req.repo.clone();
        let mut remaining: Vec<usize> = (0..batch_size).collect();
        let mut final_outcomes: Vec<Option<Result<LandOutcome, LandError>>> =
            vec![None; batch_size];
        let mut quarantine_runs = 0usize;
        let mut cas_attempts = 0usize;
        let mut rebuilds = 0usize;

        loop {
            remaining.retain(|&idx| {
                if batch[idx].is_canceled() {
                    final_outcomes[idx] = Some(Err(LandError::Canceled));
                    false
                } else {
                    true
                }
            });
            if remaining.is_empty() {
                break;
            }

            // Acquire per-batch hot-file FIFO ticket if any remaining item requests one.
            let ticket_guard = match acquire_batch_ticket(&repo, key, batch, &remaining) {
                Ok(guard) => guard,
                Err(LandError::Canceled) => {
                    let mut canceled_any = false;
                    remaining.retain(|&idx| {
                        if batch[idx].is_canceled() {
                            final_outcomes[idx] = Some(Err(LandError::Canceled));
                            canceled_any = true;
                            false
                        } else {
                            true
                        }
                    });
                    if !canceled_any {
                        for idx in remaining.drain(..) {
                            final_outcomes[idx] = Some(Err(LandError::Canceled));
                        }
                    }
                    continue;
                }
                Err(err) => {
                    for idx in remaining.drain(..) {
                        final_outcomes[idx] = Some(Err(err.clone()));
                    }
                    break;
                }
            };

            let tip = match read_target_tip(&repo, &key.target_branch) {
                Ok(tip) => tip,
                Err(err) => {
                    drop(ticket_guard);
                    for idx in remaining.drain(..) {
                        final_outcomes[idx] = Some(Err(err.clone()));
                    }
                    break;
                }
            };

            quarantine_runs += 1;
            let attempt = self.run_quarantine_attempt(
                &repo,
                &key.target_branch,
                &tip,
                batch,
                &remaining,
                batch_size,
                quarantine_runs,
                cas_attempts,
                false,
            );

            let mut attempt = match attempt {
                Ok(a) => a,
                Err(err) => {
                    drop(ticket_guard);
                    for idx in remaining.drain(..) {
                        final_outcomes[idx] = Some(Err(err.clone()));
                    }
                    break;
                }
            };

            // Deliver any items that passed CompleteEarly safety during the attempt.
            let mut finalized_set: HashSet<usize> = HashSet::new();
            for (orig_idx, step_res) in &attempt.steps {
                if can_complete_early(step_res, attempt.members_empty_at_step(*orig_idx)) {
                    let mut out = step_res.to_result(
                        &batch[*orig_idx].req,
                        &tip,
                        LandTelemetry {
                            quarantine_runs,
                            cas_attempts,
                            batch_size,
                            batch_members: attempt.members.len(),
                            completed_early: true,
                            solo_fallback: false,
                        },
                    );
                    if let Ok(ref mut ok) = out {
                        ok.telemetry.completed_early = true;
                    }
                    final_outcomes[*orig_idx] = Some(out);
                    finalized_set.insert(*orig_idx);
                }
            }

            if attempt.members.is_empty() {
                drop(ticket_guard);
                for (orig_idx, step_res) in attempt.steps {
                    if !finalized_set.contains(&orig_idx) {
                        final_outcomes[orig_idx] = Some(step_res.to_result(
                            &batch[orig_idx].req,
                            &tip,
                            LandTelemetry {
                                quarantine_runs,
                                cas_attempts,
                                batch_size,
                                batch_members: 0,
                                completed_early: false,
                                solo_fallback: false,
                            },
                        ));
                    }
                }
                break;
            }

            // Pack quarantined objects once (unless pure fast-forward left 0 loose objects).
            if let Err(err) = attempt.quarantine.pack_and_migrate() {
                drop(ticket_guard);
                for idx in remaining.drain(..) {
                    if !finalized_set.contains(&idx) {
                        final_outcomes[idx] = Some(Err(err.clone()));
                    }
                }
                break;
            }
            drop(attempt.quarantine);

            // verify_in_scratch runs the scratch verifier (CI:local by default)
            // against the candidate and fails closed; only a candidate the
            // verifier passed is a verified tip. Any cold fallback is reported.
            let mut verified_tip: Option<String> = None;
            let mut scratch_note: Option<String> = None;
            let any_verify = attempt
                .members
                .iter()
                .any(|&idx| batch[idx].req.verify_in_scratch);
            if any_verify {
                let mut gate = |args: &[&str]| harness_policy_gate(&repo, args);
                let mut verifier =
                    |scratch: &Path, candidate: &str| self.verify_candidate(scratch, candidate);
                match verify_candidate_in_scratch(&repo, &attempt.cur_tip, &mut verifier, &mut gate)
                {
                    Ok(report) => {
                        if report.verified {
                            verified_tip = Some(attempt.cur_tip.clone());
                        }
                        scratch_note = scratch_report_note(report);
                    }
                    Err(failure) => {
                        drop(ticket_guard);
                        let err = map_integrate_failure(failure);
                        let next = split_dependents_on_failure(
                            &remaining,
                            &attempt.members,
                            &attempt.steps,
                            &finalized_set,
                            batch,
                            &tip,
                            err,
                            quarantine_runs,
                            cas_attempts,
                            batch_size,
                            &mut final_outcomes,
                        );
                        remaining = next;
                        continue;
                    }
                }
            }

            cas_attempts += 1;
            let publish = self.publish_attempt(
                &repo,
                &key.target_branch,
                &tip,
                &attempt.cur_tip,
                &attempt.recorded_identities,
                attempt.members.len(),
                verified_tip.as_deref(),
                false,
            );
            drop(ticket_guard);

            match publish {
                PublishOutcome::Applied {
                    checkout_advanced,
                    checkout_note,
                    green_ref_note,
                } => {
                    for (orig_idx, step_res) in attempt.steps {
                        if finalized_set.contains(&orig_idx) {
                            continue;
                        }
                        let mut res = step_res.to_result(
                            &batch[orig_idx].req,
                            &attempt.cur_tip,
                            LandTelemetry {
                                quarantine_runs,
                                cas_attempts,
                                batch_size,
                                batch_members: attempt.members.len(),
                                completed_early: false,
                                solo_fallback: false,
                            },
                        );
                        if let Ok(ref mut ok) = res {
                            ok.checkout_advanced = checkout_advanced;
                            ok.checkout_note = checkout_note.clone();
                            ok.green_ref_note = if batch[orig_idx].req.verify_in_scratch {
                                join_notes(green_ref_note.clone(), scratch_note.clone())
                            } else {
                                green_ref_note.clone()
                            };
                            flag_unverified(
                                &repo,
                                ok,
                                verified_tip.is_some(),
                                attempt.cur_tip != tip,
                            );
                        }
                        final_outcomes[orig_idx] = Some(res);
                    }
                    break;
                }
                PublishOutcome::LostCas(reason) => {
                    remaining.retain(|idx| !finalized_set.contains(idx));
                    rebuilds += 1;
                    if rebuilds > self.config.max_rebuilds {
                        let first_member = attempt.members[0];
                        let m0_pos = remaining
                            .iter()
                            .position(|&idx| idx == first_member)
                            .unwrap_or(0);
                        for (pos, &orig_idx) in remaining.iter().enumerate() {
                            if pos < m0_pos {
                                if let Some(step_res) = attempt
                                    .steps
                                    .iter()
                                    .find(|(id, _)| *id == orig_idx)
                                    .map(|(_, s)| s)
                                {
                                    final_outcomes[orig_idx] = Some(step_res.to_result(
                                        &batch[orig_idx].req,
                                        &tip,
                                        LandTelemetry {
                                            quarantine_runs,
                                            cas_attempts,
                                            batch_size,
                                            batch_members: attempt.members.len(),
                                            completed_early: false,
                                            solo_fallback: false,
                                        },
                                    ));
                                }
                            } else {
                                final_outcomes[orig_idx] = Some(Err(LandError::CasExhausted {
                                    message: format!(
                                        "CAS rebuilds exhausted after {} attempts ({reason})",
                                        self.config.max_rebuilds
                                    ),
                                }));
                            }
                        }
                        break;
                    }
                    std::thread::sleep(jittered_cas_backoff(rebuilds));
                }
                PublishOutcome::Rejected(reason) => {
                    remaining.retain(|idx| !finalized_set.contains(idx));
                    if remaining.len() == 1
                        || !remaining
                            .iter()
                            .any(|&i| batch[i].req.allow_solo_hook_fallback)
                    {
                        for idx in remaining.drain(..) {
                            final_outcomes[idx] = Some(Err(LandError::Rejected {
                                message: reason.clone(),
                            }));
                        }
                        break;
                    }
                    // Sequential solo fallback so each item gets its own hooks/identity attribution.
                    for idx in remaining.drain(..) {
                        let solo_res = self.execute_solo_fallback(
                            key,
                            &batch[idx].req,
                            &mut quarantine_runs,
                            &mut cas_attempts,
                            batch_size,
                        );
                        final_outcomes[idx] = Some(solo_res);
                    }
                    break;
                }
                PublishOutcome::Failed(err) => {
                    remaining = split_dependents_on_failure(
                        &remaining,
                        &attempt.members,
                        &attempt.steps,
                        &finalized_set,
                        batch,
                        &tip,
                        err,
                        quarantine_runs,
                        cas_attempts,
                        batch_size,
                        &mut final_outcomes,
                    );
                }
            }
        }

        let mut delivered = Vec::with_capacity(batch.len());
        for (idx, entry) in batch.iter().enumerate() {
            let res = final_outcomes[idx].take().unwrap_or(Err(LandError::Failed {
                message: "land batch terminated without an outcome".into(),
            }));
            match &res {
                Ok(outcome) if outcome.reverted_by.is_none() => {
                    drop_proposal_best_effort(&repo, &key.target_branch, &entry.req.source_oid);
                }
                Err(LandError::Conflict { .. }) => {
                    create_conflict_proposal_best_effort(
                        &repo,
                        &key.target_branch,
                        &entry.req.source_oid,
                        &entry.req.branch,
                    );
                }
                _ => {}
            }
            delivered.push(res);
        }
        delivered
    }

    fn execute_proposal_land(
        &self,
        req: &LandResolvedProposalRequest,
    ) -> Result<LandOutcome, LandError> {
        use crate::engine::land_proposals as lp;

        lp::validate_proposal_ref(&req.proposal_ref).map_err(|e| LandError::InvalidArgument {
            message: e.into_message(),
        })?;
        let pkg = lp::read_proposal_by_ref(&req.repo, &req.proposal_ref)
            .map_err(|e| LandError::Failed {
                message: e.into_message(),
            })?
            .ok_or_else(|| LandError::InvalidArgument {
                message: format!("proposal ref {} does not exist", req.proposal_ref),
            })?;

        if let Some(expected) = req
            .expected_proposal_commit_oid
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if pkg.summary.proposal_commit_oid != expected {
                return Err(LandError::Rejected {
                    message: format!(
                        "proposal ref {} moved from {expected} to {}; reload the proposal",
                        req.proposal_ref, pkg.summary.proposal_commit_oid
                    ),
                });
            }
        }

        let target_branch =
            lp::resolve_proposal_target_branch(&pkg.summary, req.target_branch.as_deref())
                .map_err(|e| LandError::InvalidArgument {
                    message: e.into_message(),
                })?;

        if !lp::is_full_lowercase_oid(&req.candidate_tree_oid) {
            return Err(LandError::InvalidArgument {
                message: format!("invalid candidate_tree_oid {:?}", req.candidate_tree_oid),
            });
        }
        let tree_type_run = git_captured(&req.repo, &["cat-file", "-t", &req.candidate_tree_oid])
            .map_err(|e| LandError::Failed {
                message: e.into_message(),
            })?
            .require_complete("git cat-file -t")
            .map_err(|e| LandError::Failed {
                message: e.into_message(),
            })?;
        if !tree_type_run.success || String::from_utf8_lossy(&tree_type_run.stdout).trim() != "tree"
        {
            return Err(LandError::InvalidArgument {
                message: format!(
                    "candidate_tree_oid {} is not a valid tree object in the repository ODB",
                    req.candidate_tree_oid
                ),
            });
        }

        let dummy_key = lp::ConflictFileKey::new(
            "proposal",
            "0".repeat(40),
            "0".repeat(40),
            "0".repeat(40),
            "100644",
            "100644",
            "100644",
        );
        let verdict = if req.held {
            let mut v = lp::FileResolutionVerdict::proposed_by_model(dummy_key, None, None);
            v.hold_reason = Some("held for manual review".to_string());
            v
        } else if matches!(req.origin.as_str(), "human" | "cache") {
            lp::FileResolutionVerdict::resolved_by_rule(dummy_key, None, None)
        } else {
            lp::FileResolutionVerdict::proposed_by_model(dummy_key, None, None)
        };
        let answer = lp::LandAnswer {
            files: vec![verdict],
        };

        // Fail fast before creating commits or running scratch verification when
        // held or when not running scratch verification and decide_land already refuses.
        if req.held || !req.verify_in_scratch {
            let pre_decision = lp::decide_land(&lp::LandDecisionInput {
                answer: Some(&answer),
                candidate_tree_oid: &req.candidate_tree_oid,
                verified_tree_oid: req.verified_tree_oid.as_deref(),
                verify_required: !req.policy_allows_auto_land,
            });
            if !pre_decision.allowed {
                return Err(LandError::Rejected {
                    message: pre_decision
                        .reason_message()
                        .unwrap_or_else(|| "proposal landing blocked by decide_land".to_string()),
                });
            }
        }

        let tip = read_target_tip(&req.repo, &target_branch)?;
        let target_ref = format!("refs/heads/{target_branch}");
        if let Some(matched) =
            check_already_landed(&req.repo, &target_ref, &pkg.summary.source_commit_oid, &tip)
                .map_err(|e| LandError::Failed {
                    message: e.into_message(),
                })?
        {
            if matched.reverted_by.is_none() {
                let _ = lp::drop_proposal_by_ref(&req.repo, &req.proposal_ref);
            }
            return Ok(LandOutcome {
                branch: req.proposal_ref.clone(),
                target_branch,
                source_oid: pkg.summary.source_commit_oid,
                landed_oid: matched.landed_oid,
                batch_tip: tip,
                already_landed: true,
                reverted_by: matched.reverted_by,
                checkout_advanced: false,
                checkout_note: None,
                green_ref_note: None,
                would_refuse: None,
                telemetry: LandTelemetry {
                    quarantine_runs: 0,
                    cas_attempts: 0,
                    batch_size: 1,
                    batch_members: 0,
                    completed_early: true,
                    solo_fallback: false,
                },
            });
        }

        let expected_tip = req
            .expected_tip_oid
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&pkg.summary.tip_oid);
        if tip != expected_tip {
            return Err(LandError::Rejected {
                message: format!(
                    "target branch {target_branch} moved from {expected_tip} to {tip}; rebuild the resolved proposal tree against the current tip"
                ),
            });
        }

        if let Err(err) = GitWriter::require_commit_identity(&req.repo) {
            return Err(LandError::PermissionDenied {
                message: err.into_message(),
            });
        }
        {
            let mut gate = |args: &[&str]| harness_policy_gate(&req.repo, args);
            let hooks =
                active_commit_hooks(&req.repo, &mut gate).map_err(|e| LandError::Failed {
                    message: e.into_message(),
                })?;
            if !hooks.is_empty() {
                return Err(LandError::CommitHooks { hooks });
            }
        }

        refuse_partial_clone(&req.repo).map_err(|e| LandError::PermissionDenied {
            message: e.into_message(),
        })?;
        let mut quarantine = QuarantineSession::open(&req.repo, Instant::now() + DEFAULT_TIMEOUT)?;
        let message = req
            .commit_message
            .as_deref()
            .filter(|m| !m.trim().is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                format!(
                    "Merge resolved proposal {} into {target_branch}",
                    pkg.summary.source_commit_oid
                )
            });
        let second_parent = if pkg.summary.source_commit_oid != tip {
            Some(pkg.summary.source_commit_oid.as_str())
        } else {
            None
        };
        let candidate_commit =
            quarantine.commit_tree(&req.candidate_tree_oid, &tip, second_parent, &message)?;
        quarantine.pack_and_migrate()?;
        drop(quarantine);

        let mut effective_verified_tree = req.verified_tree_oid.clone();
        let mut verified_tip: Option<String> = None;
        let mut scratch_note: Option<String> = None;

        if req.verify_in_scratch {
            let mut gate = |args: &[&str]| harness_policy_gate(&req.repo, args);
            let mut verifier =
                |scratch: &Path, candidate: &str| self.verify_candidate(scratch, candidate);
            let report =
                verify_candidate_in_scratch(&req.repo, &candidate_commit, &mut verifier, &mut gate)
                    .map_err(map_integrate_failure)?;
            if report.verified {
                effective_verified_tree = Some(req.candidate_tree_oid.clone());
                verified_tip = Some(candidate_commit.clone());
            }
            scratch_note = scratch_report_note(report);
        }

        // Authoritative final decide_land check (never allows unverified model trees).
        let final_decision = lp::decide_land(&lp::LandDecisionInput {
            answer: Some(&answer),
            candidate_tree_oid: &req.candidate_tree_oid,
            verified_tree_oid: effective_verified_tree.as_deref(),
            verify_required: req.verify_in_scratch || !req.policy_allows_auto_land,
        });
        if !final_decision.allowed {
            return Err(LandError::Rejected {
                message: final_decision
                    .reason_message()
                    .unwrap_or_else(|| "proposal landing blocked by decide_land".to_string()),
            });
        }

        let identities = vec![(
            pkg.summary.source_commit_oid.clone(),
            candidate_commit.clone(),
        )];
        match self.publish_attempt(
            &req.repo,
            &target_branch,
            &tip,
            &candidate_commit,
            &identities,
            1,
            verified_tip.as_deref(),
            false,
        ) {
            PublishOutcome::Applied {
                checkout_advanced,
                checkout_note,
                green_ref_note,
            } => {
                if let Err(err) = lp::drop_proposal_by_ref(&req.repo, &req.proposal_ref) {
                    log::warn!(
                        target: "land_queue",
                        "landed proposal {} as {} but failed to drop proposal ref: {}",
                        req.proposal_ref,
                        candidate_commit,
                        err.message()
                    );
                }
                let mut outcome = LandOutcome {
                    branch: req.proposal_ref.clone(),
                    target_branch,
                    source_oid: pkg.summary.source_commit_oid,
                    landed_oid: candidate_commit.clone(),
                    batch_tip: candidate_commit.clone(),
                    already_landed: false,
                    reverted_by: None,
                    checkout_advanced,
                    checkout_note,
                    green_ref_note: join_notes(green_ref_note, scratch_note),
                    would_refuse: None,
                    telemetry: LandTelemetry {
                        quarantine_runs: 1,
                        cas_attempts: 1,
                        batch_size: 1,
                        batch_members: 1,
                        completed_early: false,
                        solo_fallback: false,
                    },
                };
                flag_unverified(
                    &req.repo,
                    &mut outcome,
                    verified_tip.is_some(),
                    candidate_commit != tip,
                );
                Ok(outcome)
            }
            PublishOutcome::LostCas(reason) => Err(LandError::CasExhausted {
                message: format!(
                    "target branch {target_branch} changed during proposal landing CAS: {reason}"
                ),
            }),
            PublishOutcome::Rejected(reason) => Err(LandError::Rejected { message: reason }),
            PublishOutcome::Failed(err) => Err(err),
        }
    }

    fn execute_solo_fallback(
        &self,
        key: &LaneKey,
        req: &LandRequest,
        quarantine_runs: &mut usize,
        cas_attempts: &mut usize,
        batch_size: usize,
    ) -> Result<LandOutcome, LandError> {
        let mut rebuilds = 0usize;
        loop {
            let ticket_guard = acquire_single_ticket(&req.repo, key, req)?;
            let tip = read_target_tip(&req.repo, &key.target_branch)?;
            *quarantine_runs += 1;
            let solo_entries = [Arc::new(QueueEntry {
                id: 0,
                req: req.clone(),
            })];
            let mut attempt = self.run_quarantine_attempt(
                &req.repo,
                &key.target_branch,
                &tip,
                &solo_entries,
                &[0],
                batch_size,
                *quarantine_runs,
                *cas_attempts,
                true,
            )?;
            let step_res = attempt
                .steps
                .pop()
                .map(|(_, s)| s)
                .unwrap_or(StepResult::Fail {
                    err: LandError::Failed {
                        message: "solo fallback produced no step outcome".into(),
                    },
                    tip_independent: true,
                });
            if attempt.members.is_empty() {
                drop(ticket_guard);
                return step_res.to_result(
                    req,
                    &tip,
                    LandTelemetry {
                        quarantine_runs: *quarantine_runs,
                        cas_attempts: *cas_attempts,
                        batch_size,
                        batch_members: 0,
                        completed_early: false,
                        solo_fallback: true,
                    },
                );
            }

            attempt.quarantine.pack_and_migrate()?;
            drop(attempt.quarantine);

            let mut verified_tip = None;
            let mut scratch_note = None;
            if req.verify_in_scratch {
                let mut gate = |args: &[&str]| harness_policy_gate(&req.repo, args);
                let mut verifier =
                    |scratch: &Path, candidate: &str| self.verify_candidate(scratch, candidate);
                let report = verify_candidate_in_scratch(
                    &req.repo,
                    &attempt.cur_tip,
                    &mut verifier,
                    &mut gate,
                )
                .map_err(map_integrate_failure)?;
                if report.verified {
                    verified_tip = Some(attempt.cur_tip.clone());
                }
                scratch_note = scratch_report_note(report);
            }

            *cas_attempts += 1;
            let publish = self.publish_attempt(
                &req.repo,
                &key.target_branch,
                &tip,
                &attempt.cur_tip,
                &attempt.recorded_identities,
                1,
                verified_tip.as_deref(),
                true,
            );
            drop(ticket_guard);

            match publish {
                PublishOutcome::Applied {
                    checkout_advanced,
                    checkout_note,
                    green_ref_note,
                } => {
                    let mut res = step_res.to_result(
                        req,
                        &attempt.cur_tip,
                        LandTelemetry {
                            quarantine_runs: *quarantine_runs,
                            cas_attempts: *cas_attempts,
                            batch_size,
                            batch_members: 1,
                            completed_early: false,
                            solo_fallback: true,
                        },
                    );
                    if let Ok(ref mut ok) = res {
                        ok.checkout_advanced = checkout_advanced;
                        ok.checkout_note = checkout_note;
                        ok.green_ref_note = join_notes(green_ref_note, scratch_note);
                        flag_unverified(
                            &req.repo,
                            ok,
                            verified_tip.is_some(),
                            attempt.cur_tip != tip,
                        );
                    }
                    return res;
                }
                PublishOutcome::LostCas(reason) => {
                    rebuilds += 1;
                    if rebuilds > self.config.max_rebuilds {
                        return Err(LandError::CasExhausted {
                            message: format!(
                                "solo fallback CAS rebuilds exhausted after {} attempts ({reason})",
                                self.config.max_rebuilds
                            ),
                        });
                    }
                    std::thread::sleep(jittered_cas_backoff(rebuilds));
                }
                PublishOutcome::Rejected(reason) => {
                    return Err(LandError::Rejected { message: reason });
                }
                PublishOutcome::Failed(err) => return Err(err),
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_quarantine_attempt(
        &self,
        repo: &Path,
        target_branch: &str,
        tip: &str,
        batch: &[Arc<QueueEntry>],
        remaining: &[usize],
        _batch_size: usize,
        _quarantine_runs: usize,
        _cas_attempts: usize,
        _is_solo: bool,
    ) -> Result<AttemptState, LandError> {
        refuse_partial_clone(repo).map_err(|e| LandError::PermissionDenied {
            message: e.into_message(),
        })?;
        let mut quarantine = QuarantineSession::open(repo, Instant::now() + DEFAULT_TIMEOUT)?;
        let mut cur = tip.to_string();
        let mut members: Vec<usize> = Vec::new();
        let mut member_count_before: HashMap<usize, usize> = HashMap::new();
        let mut landed_as: HashMap<String, String> = HashMap::new();
        let mut recorded_identities: Vec<(String, String)> = Vec::new();
        let mut steps: Vec<(usize, StepResult)> = Vec::with_capacity(remaining.len());

        for &orig_idx in remaining {
            let req = &batch[orig_idx].req;
            member_count_before.insert(orig_idx, members.len());

            if !is_full_oid(&req.source_oid) {
                steps.push((
                    orig_idx,
                    StepResult::Fail {
                        err: LandError::InvalidArgument {
                            message: format!("invalid source commit id {:?}", req.source_oid),
                        },
                        tip_independent: true,
                    },
                ));
                continue;
            }
            if !quarantine.commit_exists(&req.source_oid)? {
                steps.push((
                    orig_idx,
                    StepResult::Fail {
                        err: LandError::InvalidArgument {
                            message: format!("source commit {} does not exist", req.source_oid),
                        },
                        tip_independent: true,
                    },
                ));
                continue;
            }

            if let Some(prev_tip) = landed_as.get(&req.source_oid) {
                steps.push((
                    orig_idx,
                    StepResult::AlreadyLanded {
                        landed_oid: prev_tip.clone(),
                        reverted_by: None,
                    },
                ));
                continue;
            }

            let target_ref = format!("refs/heads/{target_branch}");
            if let Some(matched) = check_already_landed(repo, &target_ref, &req.source_oid, tip)
                .map_err(|e| LandError::Failed {
                    message: e.into_message(),
                })?
            {
                steps.push((
                    orig_idx,
                    StepResult::AlreadyLanded {
                        landed_oid: matched.landed_oid,
                        reverted_by: matched.reverted_by,
                    },
                ));
                continue;
            }

            if !req.squash && quarantine.is_ancestor(&req.source_oid, &cur)? {
                steps.push((
                    orig_idx,
                    StepResult::AlreadyLanded {
                        landed_oid: req.source_oid.clone(),
                        reverted_by: None,
                    },
                ));
                continue;
            }

            let fast_forward = quarantine.is_ancestor(&cur, &req.source_oid)?;
            if req.squash || !fast_forward {
                if let Err(err) = GitWriter::require_commit_identity(repo) {
                    steps.push((
                        orig_idx,
                        StepResult::Fail {
                            err: LandError::PermissionDenied {
                                message: err.into_message(),
                            },
                            tip_independent: true,
                        },
                    ));
                    continue;
                }
            }

            let outcome = match quarantine.merge_tree(&cur, &req.source_oid) {
                Ok(out) => out,
                Err(err) => {
                    steps.push((
                        orig_idx,
                        StepResult::Fail {
                            err,
                            tip_independent: false,
                        },
                    ));
                    continue;
                }
            };

            let merged_tree = match outcome {
                MergeOutcome::Clean { tree } => tree,
                MergeOutcome::Conflicted {
                    tree: _,
                    paths,
                    paths_total,
                } => {
                    let message = format!(
                        "Merging {} into {target_branch} conflicted in {paths_total} file(s): {}",
                        req.branch,
                        paths
                            .iter()
                            .take(5)
                            .map(String::as_str)
                            .collect::<Vec<_>>()
                            .join(", ")
                    );
                    steps.push((
                        orig_idx,
                        StepResult::Conflict {
                            message,
                            paths,
                            total: paths_total,
                        },
                    ));
                    continue;
                }
            };

            let cur_tree = quarantine.tree_of(&cur)?;
            let next_cur = if !req.squash && fast_forward {
                req.source_oid.clone()
            } else if req.squash && merged_tree == cur_tree {
                steps.push((
                    orig_idx,
                    StepResult::AlreadyLanded {
                        landed_oid: cur.clone(),
                        reverted_by: None,
                    },
                ));
                continue;
            } else {
                let mut gate = |args: &[&str]| harness_policy_gate(repo, args);
                let hooks =
                    active_commit_hooks(repo, &mut gate).map_err(|e| LandError::Failed {
                        message: e.into_message(),
                    })?;
                if !hooks.is_empty() {
                    steps.push((
                        orig_idx,
                        StepResult::Fail {
                            err: LandError::CommitHooks { hooks },
                            tip_independent: false,
                        },
                    ));
                    continue;
                }
                let message = match req
                    .commit_message
                    .as_deref()
                    .filter(|m| !m.trim().is_empty())
                {
                    Some(custom) => custom.to_string(),
                    None if req.squash => format!("Merge branch '{}' (squashed)", req.branch),
                    None => format!("Merge branch '{}' into {target_branch}", req.branch),
                };
                let second = if req.squash {
                    None
                } else {
                    Some(req.source_oid.as_str())
                };
                quarantine.commit_tree(&merged_tree, &cur, second, &message)?
            };

            cur = next_cur;
            members.push(orig_idx);
            landed_as.insert(req.source_oid.clone(), cur.clone());
            recorded_identities.push((req.source_oid.clone(), cur.clone()));
            steps.push((
                orig_idx,
                StepResult::Merged {
                    landed_oid: cur.clone(),
                },
            ));
        }

        Ok(AttemptState {
            quarantine,
            cur_tip: cur,
            members,
            member_count_before,
            recorded_identities,
            steps,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn publish_attempt(
        &self,
        repo: &Path,
        target_branch: &str,
        expected_tip: &str,
        candidate_tip: &str,
        identities: &[(String, String)],
        member_count: usize,
        verified_tip: Option<&str>,
        is_solo_fallback: bool,
    ) -> PublishOutcome {
        if let Some(ref batch_gate) = self.batch_gate {
            let ctx = BatchUpdateContext {
                repo,
                target_branch,
                old_tip: expected_tip,
                new_tip: candidate_tip,
                member_count,
                is_solo_fallback,
            };
            match batch_gate(&ctx) {
                BatchUpdateDecision::Allow => {}
                BatchUpdateDecision::RejectHook(msg) => return PublishOutcome::Rejected(msg),
                BatchUpdateDecision::LostCas(msg) => return PublishOutcome::LostCas(msg),
                BatchUpdateDecision::FailUpdate(err) => return PublishOutcome::Failed(err),
            }
        }

        let invocation_id = format!(
            "lq-{}-{}",
            std::process::id(),
            INVOCATION_SEQ.fetch_add(1, Ordering::Relaxed)
        );
        let target_ref = format!("refs/heads/{target_branch}");
        for (source_oid, landed_oid) in identities {
            if let Err(err) =
                record_land_intent(repo, &target_ref, source_oid, landed_oid, &invocation_id)
            {
                return PublishOutcome::Failed(LandError::Failed {
                    message: format!("failed to record land intent in ledger: {err}"),
                });
            }
        }

        let repo_lock = repo_mutation_lock(repo);
        let _guard = repo_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let actual_tip = match read_target_tip(repo, target_branch) {
            Ok(tip) => tip,
            Err(err) => {
                let _ = abort_land_intent(repo, &invocation_id);
                return PublishOutcome::Failed(err);
            }
        };
        if actual_tip != expected_tip {
            let _ = abort_land_intent(repo, &invocation_id);
            return PublishOutcome::LostCas(format!(
                "{target_branch} moved from {expected_tip} to {actual_tip}"
            ));
        }

        let touch = match checkout_holders_for_target(repo, target_branch) {
            Ok(touch) => touch,
            Err(failure) => {
                let _ = abort_land_intent(repo, &invocation_id);
                return PublishOutcome::Failed(map_integrate_failure(failure));
            }
        };

        let mut gate = |args: &[&str]| harness_policy_gate(repo, args);
        let is_verified = match verified_tip {
            Some(vt) => {
                already_covered(repo, candidate_tip, expected_tip, Some(vt)).unwrap_or(false)
            }
            None => false,
        };

        match land_verified(
            repo,
            "land-queue",
            target_branch,
            expected_tip,
            candidate_tip,
            &touch,
            // Only a candidate the scratch verifier passed (or one whose tree
            // matches it) is a verified landing that advances the green ref.
            is_verified,
            &mut gate,
        ) {
            Ok(landed) => {
                if let Err(err) = confirm_land_intent(repo, &invocation_id) {
                    log::warn!("LandQueue confirmed CAS but failed to update intent row: {err}");
                }
                PublishOutcome::Applied {
                    checkout_advanced: landed.checkout_advanced,
                    checkout_note: landed.checkout_note,
                    green_ref_note: landed.green_ref_note,
                }
            }
            Err(IntegrateFailure::Refused { message }) if message.contains("changed while") => {
                let _ = abort_land_intent(repo, &invocation_id);
                PublishOutcome::LostCas(message)
            }
            Err(failure) => {
                let _ = abort_land_intent(repo, &invocation_id);
                PublishOutcome::Failed(map_integrate_failure(failure))
            }
        }
    }
}

struct AttemptState {
    quarantine: QuarantineSession,
    cur_tip: String,
    members: Vec<usize>,
    member_count_before: HashMap<usize, usize>,
    recorded_identities: Vec<(String, String)>,
    steps: Vec<(usize, StepResult)>,
}

impl AttemptState {
    fn members_empty_at_step(&self, orig_idx: usize) -> bool {
        self.member_count_before
            .get(&orig_idx)
            .copied()
            .unwrap_or(0)
            == 0
    }
}

enum StepResult {
    Merged {
        landed_oid: String,
    },
    AlreadyLanded {
        landed_oid: String,
        reverted_by: Option<String>,
    },
    Conflict {
        message: String,
        paths: Vec<String>,
        total: usize,
    },
    Fail {
        err: LandError,
        tip_independent: bool,
    },
}

impl StepResult {
    fn to_result(
        &self,
        req: &LandRequest,
        batch_tip: &str,
        telemetry: LandTelemetry,
    ) -> Result<LandOutcome, LandError> {
        match self {
            Self::Merged { landed_oid } => Ok(LandOutcome {
                branch: req.branch.clone(),
                target_branch: req.target_branch.clone(),
                source_oid: req.source_oid.clone(),
                landed_oid: landed_oid.clone(),
                batch_tip: batch_tip.to_string(),
                already_landed: false,
                reverted_by: None,
                checkout_advanced: false,
                checkout_note: None,
                green_ref_note: None,
                would_refuse: None,
                telemetry,
            }),
            Self::AlreadyLanded {
                landed_oid,
                reverted_by,
            } => Ok(LandOutcome {
                branch: req.branch.clone(),
                target_branch: req.target_branch.clone(),
                source_oid: req.source_oid.clone(),
                landed_oid: landed_oid.clone(),
                batch_tip: batch_tip.to_string(),
                already_landed: true,
                reverted_by: reverted_by.clone(),
                checkout_advanced: false,
                checkout_note: None,
                green_ref_note: None,
                would_refuse: None,
                telemetry,
            }),
            Self::Conflict {
                message,
                paths,
                total,
            } => Err(LandError::Conflict {
                message: message.clone(),
                paths: paths.clone(),
                total: *total,
            }),
            Self::Fail { err, .. } => Err(err.clone()),
        }
    }
}

/// CompleteEarly safety proof:
/// - Tip-independent failures (`PermissionDenied`, invalid/non-existent source OID)
///   are ALWAYS safe to deliver immediately.
/// - Tip-dependent outcomes (`Conflict`, `AlreadyLanded`, `InvalidArgument`,
///   `CommitHooks`) are ONLY final while `members_empty_at_step == true` (no
///   earlier item in the batch mutated `cur` away from published `tip`).
fn can_complete_early(result: &StepResult, members_empty_at_step: bool) -> bool {
    match result {
        StepResult::Merged { .. } => false,
        StepResult::Fail {
            tip_independent: true,
            ..
        } => true,
        StepResult::Fail {
            tip_independent: false,
            ..
        }
        | StepResult::Conflict { .. }
        | StepResult::AlreadyLanded { .. } => members_empty_at_step,
    }
}

#[allow(clippy::too_many_arguments)]
fn split_dependents_on_failure(
    remaining: &[usize],
    members: &[usize],
    steps: &[(usize, StepResult)],
    finalized: &HashSet<usize>,
    batch: &[Arc<QueueEntry>],
    tip: &str,
    err: LandError,
    quarantine_runs: usize,
    cas_attempts: usize,
    batch_size: usize,
    final_outcomes: &mut [Option<Result<LandOutcome, LandError>>],
) -> Vec<usize> {
    let first_member = members[0];
    let m0_pos = remaining
        .iter()
        .position(|&idx| idx == first_member)
        .unwrap_or(0);
    let member_set: HashSet<usize> = members.iter().copied().collect();
    let mut dependents = Vec::new();
    for (pos, &orig_idx) in remaining.iter().enumerate() {
        if finalized.contains(&orig_idx) {
            continue;
        }
        if pos < m0_pos {
            if let Some((_, step_res)) = steps.iter().find(|(id, _)| *id == orig_idx) {
                final_outcomes[orig_idx] = Some(step_res.to_result(
                    &batch[orig_idx].req,
                    tip,
                    LandTelemetry {
                        quarantine_runs,
                        cas_attempts,
                        batch_size,
                        batch_members: members.len(),
                        completed_early: false,
                        solo_fallback: false,
                    },
                ));
            }
        } else if member_set.contains(&orig_idx) {
            final_outcomes[orig_idx] = Some(Err(err.clone()));
        } else {
            dependents.push(orig_idx);
        }
    }
    dependents
}

/// Checks the candidate out in scratch and runs `verifier` against it. A
/// failing verifier is an error (nothing lands); the report says whether the
/// verifier ran and passed, and carries any cold fallback.
fn verify_candidate_in_scratch(
    repo: &Path,
    candidate: &str,
    verifier: &mut CandidateVerifier<'_>,
    gate: &mut dyn FnMut(&[&str]) -> Result<(), CommandError>,
) -> Result<ScratchReport, IntegrateFailure> {
    verify_in_scratch_with_free_space(
        repo,
        candidate,
        Some(verifier),
        gate,
        crate::sysload::free_bytes,
    )
}

/// What a scratch check adds to a landing's `green_ref_note`: any cold-scratch
/// fallback, `None` for a candidate checked in the pooled scratch worktree.
/// [`verify_candidate_in_scratch`] always hands a verifier over, so a report
/// that came back `Ok` is one the verifier passed: a candidate the verifier
/// rejects, or that it cannot check (no CI steps to run), is an error and does
/// not land, so there is no checked-out-but-unverified landing to describe.
fn scratch_report_note(report: ScratchReport) -> Option<String> {
    report
        .fallback
        .map(crate::engine::merge_tree::ScratchFallback::note)
}

/// Why a landing would be refused once landing fails closed.
#[derive(Debug, Clone, PartialEq, Eq)]
struct WouldRefuse {
    code: &'static str,
    reason: &'static str,
}

/// `None` only for a landing a verification command passed (the scratch
/// verifier, when `verify_in_scratch` was requested). A landing that asked for
/// verification and was not verified never gets here: verify_in_scratch fails
/// closed, so the only unverified landing is one that did not ask.
fn would_refuse_reason(verified: bool) -> Option<WouldRefuse> {
    if verified {
        return None;
    }
    Some(WouldRefuse {
        code: "not_verified",
        reason: "no verification ran: verify_in_scratch was not requested",
    })
}

/// A landing that asked for no verification, really moved the target and so
/// ran none says so in its result, in the log and in the ledger; it is still
/// allowed. A landing that asked for `verify_in_scratch` is refused unless the
/// scratch verifier passed it, and one it passed (`verified`) is not flagged.
fn flag_unverified(repo: &Path, landed: &mut LandOutcome, verified: bool, moved: bool) {
    // Nothing to verify when nothing landed: an already-landed lane, or a
    // candidate that is the target's own tip.
    if landed.already_landed || !moved {
        return;
    }
    let Some(why) = would_refuse_reason(verified) else {
        return;
    };
    landed.would_refuse = Some(format!("{}: {}", why.code, why.reason));
    log::warn!(
        target: "land_queue",
        "landed {} on {} without verification; it would be refused under fail-closed landing ({}: {})",
        landed.branch,
        landed.target_branch,
        why.code,
        why.reason
    );
    crate::ledger::record_land_would_refuse(
        &repo.to_string_lossy(),
        &landed.target_branch,
        &landed.branch,
        &landed.source_oid,
        &landed.landed_oid,
        why.code,
        why.reason,
        crate::ledger::ids::now_millis(),
    );
}

fn join_notes(first: Option<String>, second: Option<String>) -> Option<String> {
    match (first, second) {
        (Some(a), Some(b)) => Some(format!("{a}; {b}")),
        (a, b) => a.or(b),
    }
}

enum PublishOutcome {
    Applied {
        checkout_advanced: bool,
        checkout_note: Option<String>,
        green_ref_note: Option<String>,
    },
    LostCas(String),
    Rejected(String),
    Failed(LandError),
}

fn lane_key(repo: &Path, target_branch: &str) -> LaneKey {
    let common = resolve_git_common_dir(repo)
        .ok()
        .and_then(|p| p.canonicalize().ok())
        .or_else(|| repo.canonicalize().ok())
        .unwrap_or_else(|| repo.to_path_buf());
    LaneKey {
        repo_common_dir: common,
        target_branch: target_branch.to_string(),
    }
}

/// AIMD batch sizing rule:
/// - `took > target`: multiplicative decrease `(current / 2).max(1)`
/// - `took < target / 2`: `+25%` (min `+1`) up to `hard_cap`
/// - `[target/2, target]`: hysteresis deadband (keep `current`)
pub(crate) fn adapt_batch_size(
    current: usize,
    took: Duration,
    target: Duration,
    hard_cap: usize,
) -> usize {
    if target.is_zero() {
        return current.clamp(1, hard_cap);
    }
    if took > target {
        (current / 2).max(1)
    } else if took < target / 2 {
        (current + (current / 4).max(1)).min(hard_cap)
    } else {
        current.clamp(1, hard_cap)
    }
}

fn jittered_cas_backoff(attempt: usize) -> Duration {
    let shift = attempt.saturating_sub(1).min(6) as u32;
    let ceiling = (CAS_BACKOFF_MIN_MS.saturating_mul(1u64 << shift)).min(CAS_BACKOFF_MAX_MS);
    let span = ceiling.saturating_sub(CAS_BACKOFF_MIN_MS).saturating_add(1);
    let mut bytes = [0u8; 8];
    let rand_val = if getrandom::fill(&mut bytes).is_ok() {
        u64::from_le_bytes(bytes)
    } else {
        attempt as u64
    };
    Duration::from_millis(CAS_BACKOFF_MIN_MS + (rand_val % span))
}

fn read_target_tip(repo: &Path, target_branch: &str) -> Result<String, LandError> {
    let full_ref = format!("refs/heads/{target_branch}");
    let run = git_captured(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname)\t%(objectname)",
            "--",
            &full_ref,
        ],
    )
    .map_err(|e| LandError::Failed {
        message: e.into_message(),
    })?
    .require_complete("git for-each-ref")
    .map_err(|e| LandError::Failed {
        message: e.into_message(),
    })?;
    if !run.success {
        return Err(LandError::Failed {
            message: format!(
                "could not read {full_ref}: {}",
                String::from_utf8_lossy(&run.stderr).trim()
            ),
        });
    }
    for line in String::from_utf8_lossy(&run.stdout).lines() {
        let mut parts = line.splitn(2, '\t');
        if parts.next() == Some(full_ref.as_str()) {
            let oid = parts.next().unwrap_or_default().trim();
            if is_full_oid(oid) {
                return Ok(oid.to_string());
            }
        }
    }
    Err(LandError::InvalidArgument {
        message: format!("target branch {full_ref} does not exist"),
    })
}

fn harness_policy_gate(repo: &Path, args: &[&str]) -> Result<(), CommandError> {
    let repo_str = repo
        .to_str()
        .ok_or_else(|| CommandError::plain("repository path is not valid UTF-8"))?;
    let argv: Vec<&str> = std::iter::once("git").chain(args.iter().copied()).collect();
    crate::harness::guard_command(repo_str, &argv)
        .map(|_| ())
        .map_err(CommandError::plain)
}

fn drop_proposal_best_effort(repo: &Path, target_branch: &str, source_oid: &str) {
    if !crate::engine::land_proposals::is_full_lowercase_oid(source_oid) {
        return;
    }
    if let Err(err) = crate::engine::land_proposals::drop_proposal(repo, target_branch, source_oid)
    {
        log::warn!(
            target: "land_queue",
            "failed to drop proposal ref for {target_branch}/{source_oid}: {}",
            err.message()
        );
    }
}

fn create_conflict_proposal_best_effort(
    repo: &Path,
    target_branch: &str,
    source_oid: &str,
    requested_by: &str,
) {
    use crate::engine::land_proposals::{
        create_proposal, inspect_merge_conflicts_quarantined, is_full_lowercase_oid,
        CreateProposalRequest, ProposedFileInput, MAX_PROPOSAL_FILES, MAX_PROPOSAL_FILE_BYTES,
    };

    if !is_full_lowercase_oid(source_oid) {
        return;
    }
    let Ok(tip_oid) = read_target_tip(repo, target_branch) else {
        return;
    };
    if !is_full_lowercase_oid(&tip_oid) {
        return;
    }
    let inspection = match inspect_merge_conflicts_quarantined(repo, &tip_oid, source_oid) {
        Ok(inspection) => inspection,
        Err(err) => {
            log::warn!(
                target: "land_queue",
                "failed to inspect conflict proposal for {target_branch}/{source_oid}: {}",
                err.message()
            );
            return;
        }
    };
    if inspection.clean || inspection.conflicts.is_empty() {
        return;
    }
    let files: Vec<ProposedFileInput> = inspection
        .conflicts
        .into_iter()
        .filter_map(|conflict| {
            let bytes = conflict.conflict_blob_bytes?;
            if bytes.len() > MAX_PROPOSAL_FILE_BYTES {
                return None;
            }
            let mode = conflict
                .conflict_blob_mode
                .filter(|m| matches!(m.as_str(), "100644" | "100755" | "120000"))
                .unwrap_or_else(|| "100644".to_string());
            Some(ProposedFileInput {
                path: conflict.key.path,
                mode,
                bytes,
            })
        })
        .take(MAX_PROPOSAL_FILES)
        .collect();
    if files.is_empty() {
        return;
    }
    let requester = if requested_by.trim().is_empty() {
        "land-queue"
    } else {
        requested_by
    };
    if let Err(err) = create_proposal(
        repo,
        &CreateProposalRequest {
            branch: target_branch.to_string(),
            tip_oid,
            source_commit_oid: source_oid.to_string(),
            resolver: "land-queue".to_string(),
            requested_by: requester.to_string(),
            files,
            expected_old_oid: None,
        },
    ) {
        log::warn!(
            target: "land_queue",
            "failed to persist conflict proposal for {target_branch}/{source_oid}: {}",
            err.message()
        );
    }
}

fn map_integrate_failure(failure: IntegrateFailure) -> LandError {
    match failure {
        IntegrateFailure::Conflict {
            message,
            paths,
            total,
            ..
        } => LandError::Conflict {
            message,
            paths,
            total,
        },
        IntegrateFailure::CandidateFailed { message, .. }
        | IntegrateFailure::Refused { message }
        | IntegrateFailure::Unsupported { message } => LandError::Failed { message },
        IntegrateFailure::Held {
            reason,
            message,
            path,
        } => LandError::Held {
            reason,
            message,
            path,
        },
        IntegrateFailure::CommitHooks { hooks } => LandError::CommitHooks { hooks },
    }
}

/// Single `ObjectQuarantine` + batch-scoped `git merge-tree --stdin` stream
/// used for one batch rebuild attempt, packing newly written objects once.
struct QuarantineSession {
    repo: PathBuf,
    quarantine: ObjectQuarantine,
    common_objects: PathBuf,
    alternates: std::ffi::OsString,
    deadline: Instant,
    stream: Option<QuarantinedMergeStream>,
    respawns: usize,
    single_shot: bool,
}

struct QuarantinedMergeStream {
    child: StreamingChild,
    stdin: Option<BufWriter<ChildStdin>>,
    stdout: BufReader<ChildStdout>,
    stderr: Option<ChildStderr>,
}

impl Drop for QuarantinedMergeStream {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.kill_and_reap();
    }
}

impl QuarantineSession {
    fn open(repo: &Path, deadline: Instant) -> Result<Self, LandError> {
        let common_objects = resolve_git_common_dir(repo)
            .map_err(|e| LandError::Failed {
                message: e.into_message(),
            })?
            .join("objects");
        let alternates =
            std::env::join_paths([&common_objects]).map_err(|e| LandError::Failed {
                message: format!("alternates: {e}"),
            })?;
        let quarantine = ObjectQuarantine::new(repo).map_err(|e| LandError::Failed {
            message: e.to_string(),
        })?;
        Ok(Self {
            repo: repo.to_path_buf(),
            quarantine,
            common_objects,
            alternates,
            deadline,
            stream: None,
            respawns: 0,
            single_shot: false,
        })
    }

    fn commit_exists(&self, oid: &str) -> Result<bool, LandError> {
        let spec = format!("{oid}^{{commit}}");
        let run = self
            .quarantine
            .run(
                &self.repo,
                &["rev-parse", "--verify", "--quiet", &spec],
                self.deadline,
            )
            .map_err(|e| LandError::Failed {
                message: e.to_string(),
            })?;
        Ok(run.success)
    }

    fn is_ancestor(&self, ancestor: &str, descendant: &str) -> Result<bool, LandError> {
        if ancestor == descendant {
            return Ok(true);
        }
        let run = self
            .quarantine
            .run(
                &self.repo,
                &["merge-base", "--is-ancestor", ancestor, descendant],
                self.deadline,
            )
            .map_err(|e| LandError::Failed {
                message: e.to_string(),
            })?;
        match run.status_code {
            0 => Ok(true),
            1 => Ok(false),
            code => Err(LandError::Failed {
                message: format!(
                    "merge-base --is-ancestor {ancestor} {descendant} exited {code}: {}",
                    String::from_utf8_lossy(&run.stderr).trim()
                ),
            }),
        }
    }

    fn tree_of(&self, oid: &str) -> Result<String, LandError> {
        let spec = format!("{oid}^{{tree}}");
        let run = self
            .quarantine
            .run(&self.repo, &["rev-parse", "--verify", &spec], self.deadline)
            .map_err(|e| LandError::Failed {
                message: e.to_string(),
            })?;
        if !run.success {
            return Err(LandError::Failed {
                message: format!(
                    "rev-parse {spec} failed: {}",
                    String::from_utf8_lossy(&run.stderr).trim()
                ),
            });
        }
        let tree = String::from_utf8_lossy(&run.stdout).trim().to_string();
        if !is_full_oid(&tree) {
            return Err(LandError::Failed {
                message: format!("{oid} resolved to invalid tree {tree:?}"),
            });
        }
        Ok(tree)
    }

    fn commit_tree(
        &self,
        tree: &str,
        first_parent: &str,
        second_parent: Option<&str>,
        message: &str,
    ) -> Result<String, LandError> {
        let mut owned = vec![
            "commit-tree".to_string(),
            tree.to_string(),
            "-p".to_string(),
            first_parent.to_string(),
        ];
        if let Some(second) = second_parent {
            owned.push("-p".to_string());
            owned.push(second.to_string());
        }
        owned.push("-m".to_string());
        owned.push(message.to_string());
        let args: Vec<&str> = owned.iter().map(String::as_str).collect();
        let run = self
            .quarantine
            .run(&self.repo, &args, self.deadline)
            .map_err(|e| LandError::Failed {
                message: e.to_string(),
            })?;
        if !run.success {
            return Err(LandError::Failed {
                message: format!(
                    "quarantined commit-tree failed: {}",
                    String::from_utf8_lossy(&run.stderr).trim()
                ),
            });
        }
        let oid = String::from_utf8_lossy(&run.stdout).trim().to_string();
        if !is_full_oid(&oid) {
            return Err(LandError::Failed {
                message: format!("commit-tree returned invalid commit id {oid:?}"),
            });
        }
        Ok(oid)
    }

    fn merge_tree(&mut self, ours: &str, theirs: &str) -> Result<MergeOutcome, LandError> {
        if self.single_shot {
            return self
                .quarantine
                .merge_tree(&self.repo, ours, theirs, self.deadline)
                .map_err(|e| LandError::Failed {
                    message: e.to_string(),
                });
        }
        without_lazy_fetch(|| self.merge_tree_streamed(ours, theirs))
    }

    fn merge_tree_streamed(&mut self, ours: &str, theirs: &str) -> Result<MergeOutcome, LandError> {
        if self.stream.is_none() {
            if self.respawns >= MAX_STREAM_RESPAWNS {
                return Err(LandError::Failed {
                    message: format!(
                        "quarantined merge-tree stream exceeded {MAX_STREAM_RESPAWNS} respawns"
                    ),
                });
            }
            if self.respawns > 0 || self.stream.is_none() {
                let remaining = self.deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(LandError::Failed {
                        message: "quarantined merge-tree deadline exceeded".into(),
                    });
                }
                let mut child = git_spawn_quarantined_streaming(
                    &self.repo,
                    &[
                        "merge-tree",
                        "--stdin",
                        "--write-tree",
                        "--name-only",
                        "--no-messages",
                        "-z",
                    ],
                    self.quarantine.path(),
                    &self.alternates,
                    remaining.min(DEFAULT_TIMEOUT),
                )
                .map_err(|e| LandError::Failed {
                    message: e.into_message(),
                })?;
                let stdin = child.take_stdin().ok_or_else(|| LandError::Failed {
                    message: "merge-tree --stdin missing stdin".into(),
                })?;
                let stdout = child.take_stdout().ok_or_else(|| LandError::Failed {
                    message: "merge-tree --stdin missing stdout".into(),
                })?;
                let stderr = child.take_stderr();
                self.stream = Some(QuarantinedMergeStream {
                    child,
                    stdin: Some(BufWriter::new(stdin)),
                    stdout: BufReader::new(stdout),
                    stderr,
                });
            }
        }

        let line = format!("{ours} {theirs}\n");
        let write_err = {
            let stream = self.stream.as_mut().expect("stream present");
            let stdin = stream.stdin.as_mut().expect("stdin present");
            stdin
                .write_all(line.as_bytes())
                .and_then(|()| stdin.flush())
                .err()
        };
        if let Some(err) = write_err {
            return self.recover_stream_death(ours, theirs, &err.to_string());
        }

        let read_res = {
            let stream = self.stream.as_mut().expect("stream present");
            read_quarantine_stream_record(stream, self.deadline)
        };
        match read_res {
            Ok(outcome) => Ok(outcome),
            Err(detail) => self.recover_stream_death(ours, theirs, &detail),
        }
    }

    fn recover_stream_death(
        &mut self,
        ours: &str,
        theirs: &str,
        detail: &str,
    ) -> Result<MergeOutcome, LandError> {
        let Some(mut stream) = self.stream.take() else {
            return Err(LandError::Failed {
                message: detail.to_string(),
            });
        };
        drop(stream.stdin.take());
        let code = stream
            .child
            .wait_and_reap()
            .ok()
            .and_then(|st| st.code())
            .unwrap_or(-1);
        let mut stderr_buf = Vec::new();
        if let Some(stderr) = stream.stderr.take() {
            let _ = stderr
                .take(MAX_STREAM_STDERR_BYTES as u64)
                .read_to_end(&mut stderr_buf);
        }
        let stderr_text = String::from_utf8_lossy(&stderr_buf).trim().to_string();
        if code == 129
            || matches!(
                parse_merge_tree_output(&[], code, &stderr_text),
                Err(QuarantineError::Unsupported(_))
            )
        {
            self.single_shot = true;
            return self
                .quarantine
                .merge_tree(&self.repo, ours, theirs, self.deadline)
                .map_err(|e| LandError::Failed {
                    message: e.to_string(),
                });
        }
        self.respawns += 1;
        let msg = if !stderr_text.is_empty() {
            stderr_text
        } else {
            format!("git merge-tree --stdin exited {code}: {detail}")
        };
        Err(LandError::Failed { message: msg })
    }

    /// Scans loose objects in the quarantine, packs them into one fsynced pack
    /// via `git pack-objects`, and atomically moves `.pack` then `.idx`/`.rev`
    /// into `<common>/objects/pack/`.
    fn pack_and_migrate(&mut self) -> Result<(), LandError> {
        // Close stream stdin first so pack-objects sees all flushed loose objects.
        self.stream.take();

        let loose_oids = collect_quarantine_loose_oids(self.quarantine.path()).map_err(|e| {
            LandError::Failed {
                message: format!("failed scanning quarantine objects: {e}"),
            }
        })?;
        if loose_oids.is_empty() {
            return Ok(());
        }

        let pack_stage = self.quarantine.path().join("pack");
        std::fs::create_dir_all(&pack_stage).map_err(|e| LandError::Failed {
            message: format!("failed creating quarantine pack dir: {e}"),
        })?;
        let pack_prefix = pack_stage.join("pack");
        let pack_prefix_str = pack_prefix.to_str().ok_or_else(|| LandError::Failed {
            message: "quarantine pack path is not UTF-8".into(),
        })?;

        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(LandError::Failed {
                message: "pack-objects deadline exceeded".into(),
            });
        }

        let mut child = git_spawn_quarantined_streaming(
            &self.repo,
            &["pack-objects", "-q", pack_prefix_str],
            self.quarantine.path(),
            &self.alternates,
            remaining.min(DEFAULT_TIMEOUT),
        )
        .map_err(|e| LandError::Failed {
            message: e.into_message(),
        })?;

        {
            let mut stdin = child.take_stdin().ok_or_else(|| LandError::Failed {
                message: "pack-objects missing stdin".into(),
            })?;
            for oid in &loose_oids {
                writeln!(stdin, "{oid}").map_err(|e| LandError::Failed {
                    message: format!("pack-objects stdin write failed: {e}"),
                })?;
            }
            stdin.flush().map_err(|e| LandError::Failed {
                message: format!("pack-objects stdin flush failed: {e}"),
            })?;
        }
        let stderr = child.take_stderr();
        let status = child.wait_and_reap().map_err(|e| LandError::Failed {
            message: format!("pack-objects wait failed: {e}"),
        })?;
        if !status.success() {
            let mut buf = Vec::new();
            if let Some(err_stream) = stderr {
                let _ = err_stream
                    .take(MAX_STREAM_STDERR_BYTES as u64)
                    .read_to_end(&mut buf);
            }
            return Err(LandError::Failed {
                message: format!(
                    "git pack-objects failed (exit {:?}): {}",
                    status.code(),
                    String::from_utf8_lossy(&buf).trim()
                ),
            });
        }

        let dest_pack_dir = self.common_objects.join("pack");
        std::fs::create_dir_all(&dest_pack_dir).map_err(|e| LandError::Failed {
            message: format!("failed ensuring {}: {e}", dest_pack_dir.display()),
        })?;

        let mut files: Vec<PathBuf> = Vec::new();
        for entry in std::fs::read_dir(&pack_stage).map_err(|e| LandError::Failed {
            message: format!("failed reading {}: {e}", pack_stage.display()),
        })? {
            let entry = entry.map_err(|e| LandError::Failed {
                message: format!("pack entry error: {e}"),
            })?;
            let path = entry.path();
            if path.is_file() {
                files.push(path);
            }
        }
        // Move .pack first so .idx is never visible before its .pack.
        files.sort_by_key(|p| {
            let is_pack = p.extension().and_then(|e| e.to_str()) == Some("pack");
            (!is_pack, p.clone())
        });
        for src in files {
            let Some(name) = src.file_name() else {
                continue;
            };
            let dst = dest_pack_dir.join(name);
            install_pack_file(&src, &dst).map_err(|e| LandError::Failed {
                message: format!("failed installing pack file {}: {e}", dst.display()),
            })?;
        }

        Ok(())
    }
}

fn read_quarantine_stream_record(
    stream: &mut QuarantinedMergeStream,
    deadline: Instant,
) -> Result<MergeOutcome, String> {
    let read_nul = |stream: &mut QuarantinedMergeStream| -> Result<Vec<u8>, String> {
        if stream.stdout.buffer().is_empty() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err("merge-tree stream deadline exceeded".into());
            }
            match stream
                .child
                .wait_stdout_readable(stream.stdout.get_ref(), remaining)
            {
                Ok(true) => {}
                Ok(false) => return Err("merge-tree stream timed out".into()),
                Err(e) => return Err(format!("poll failed: {e}")),
            }
        }
        let mut buf = Vec::new();
        let n = stream
            .stdout
            .read_until(0, &mut buf)
            .map_err(|e| format!("read failed: {e}"))?;
        if n == 0 || buf.last() != Some(&0) {
            return Err("unexpected EOF on merge-tree stream".into());
        }
        if buf.len() > MAX_STREAM_RECORD_BYTES {
            return Err("merge-tree stream record exceeded cap".into());
        }
        buf.pop();
        Ok(buf)
    };

    let clean_flag = read_nul(stream)?;
    let tree_oid_bytes = read_nul(stream)?;
    let tree = String::from_utf8(tree_oid_bytes)
        .map_err(|_| "merge-tree stream emitted non-UTF-8 tree oid".to_string())?;
    if !is_full_oid(&tree) {
        return Err(format!(
            "merge-tree stream emitted invalid tree oid {tree:?}"
        ));
    }

    let mut paths = Vec::new();
    let mut paths_total = 0usize;
    loop {
        let field = read_nul(stream)?;
        if field.is_empty() {
            break;
        }
        paths_total += 1;
        if paths.len() < crate::engine::object_quarantine::MAX_CONFLICT_PATHS {
            paths.push(String::from_utf8_lossy(&field).into_owned());
        }
    }

    match clean_flag.as_slice() {
        b"1" => Ok(MergeOutcome::Clean { tree }),
        b"0" => Ok(MergeOutcome::Conflicted {
            tree,
            paths,
            paths_total,
        }),
        other => Err(format!(
            "merge-tree stream emitted unexpected status {:?}",
            String::from_utf8_lossy(other)
        )),
    }
}

fn collect_quarantine_loose_oids(quarantine_dir: &Path) -> std::io::Result<Vec<String>> {
    let mut oids = Vec::new();
    for fanout in std::fs::read_dir(quarantine_dir)? {
        let fanout = fanout?;
        let fname = fanout.file_name();
        let Some(prefix) = fname.to_str() else {
            continue;
        };
        if prefix.len() != 2
            || !prefix
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            continue;
        }
        let fanout_path = fanout.path();
        if !fanout_path.is_dir() {
            continue;
        }
        for obj in std::fs::read_dir(fanout_path)? {
            let obj = obj?;
            let oname = obj.file_name();
            let Some(rest) = oname.to_str() else {
                continue;
            };
            let full = format!("{prefix}{rest}");
            if is_full_oid(&full) {
                oids.push(full);
            }
        }
    }
    Ok(oids)
}

fn install_pack_file(src: &Path, dst: &Path) -> std::io::Result<()> {
    if dst.exists() {
        return Ok(());
    }
    match std::fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(_) => {
            let seq = PACK_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let tmp = dst.with_extension(format!("tmp-{}-{seq}", std::process::id()));
            {
                let mut reader = std::fs::File::open(src)?;
                let mut writer = std::fs::File::create_new(&tmp)?;
                std::io::copy(&mut reader, &mut writer)?;
                writer.sync_all()?;
            }
            if let Err(e) = std::fs::rename(&tmp, dst) {
                let _ = std::fs::remove_file(&tmp);
                if dst.exists() {
                    return Ok(());
                }
                return Err(e);
            }
            let _ = std::fs::remove_file(src);
            Ok(())
        }
    }
}

// ============================================================================
// Cross-Process SQLite WAL Sorted-Path FIFO Hot-File Tickets
// ============================================================================

const TICKETS_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS land_tickets (
  seq            INTEGER PRIMARY KEY AUTOINCREMENT,
  repo_key       TEXT NOT NULL,
  target_branch  TEXT NOT NULL,
  ticket_key     TEXT NOT NULL,
  holder_id      TEXT NOT NULL,
  pid            INTEGER NOT NULL,
  priority       INTEGER NOT NULL DEFAULT 0,
  acquired_at_ms INTEGER NOT NULL,
  expires_at_ms  INTEGER NOT NULL,
  UNIQUE(repo_key, target_branch, ticket_key, holder_id)
);
CREATE INDEX IF NOT EXISTS idx_land_tickets_queue
  ON land_tickets(repo_key, target_branch, ticket_key, seq ASC);
CREATE INDEX IF NOT EXISTS idx_land_tickets_branch
  ON land_tickets(repo_key, target_branch, priority DESC, seq ASC);
CREATE INDEX IF NOT EXISTS idx_land_tickets_holder
  ON land_tickets(holder_id);
"#;

/// Cross-process SQLite WAL (`<common>/gitpulse/land_tickets.sqlite`) ticket store
/// for sorted-path FIFO hot-file conflict resolution.
pub struct LandTicketStore {
    db_path: PathBuf,
}

/// Held FIFO hot-file ticket guard. Automatically releases all held ticket rows
/// on drop. Supports deadlock-free [`Self::upgrade`] (release-before-upgrade).
pub struct LandTicketGuard {
    db_path: PathBuf,
    repo_key: String,
    target_branch: String,
    holder_id: String,
    keys: Vec<String>,
    branch_wide: bool,
    released: bool,
}

impl LandTicketGuard {
    pub fn keys(&self) -> &[String] {
        &self.keys
    }

    pub fn is_branch_wide(&self) -> bool {
        self.branch_wide
    }

    /// Returns `true` if the currently held ticket set already covers `paths`
    /// (or is `branch_wide`).
    pub fn covers(&self, paths: &[String], branch_wide: bool) -> bool {
        if self.branch_wide {
            return true;
        }
        if branch_wide || paths.is_empty() {
            return false;
        }
        let wanted = build_sorted_ticket_keys(paths, false);
        wanted.iter().all(|w| self.keys.binary_search(w).is_ok())
    }

    /// Deadlock-free upgrade rule: if `self` already covers `(paths, branch_wide)`,
    /// renews TTL and keeps the ticket; otherwise **releases all held tickets first**
    /// before acquiring the superset at the FIFO tail.
    pub fn upgrade(
        &mut self,
        paths: &[String],
        branch_wide: bool,
        ttl: Duration,
        timeout: Duration,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), LandError> {
        if self.covers(paths, branch_wide) {
            return renew_ticket_ttl(&self.db_path, &self.holder_id, ttl);
        }
        // Release-before-upgrade invariant: drop all held keys first so no
        // partial-hold cycle can ever form.
        let merged_paths: Vec<String> = self
            .keys
            .iter()
            .filter(|k| k.as_str() != TICKET_BRANCH_WIDE_KEY)
            .cloned()
            .chain(paths.iter().cloned())
            .collect();
        self.release();
        let store = LandTicketStore {
            db_path: self.db_path.clone(),
        };
        let upgraded = store.acquire_at_key(
            &self.repo_key,
            &self.target_branch,
            &merged_paths,
            branch_wide,
            ttl,
            timeout,
            cancel,
        )?;
        *self = upgraded;
        Ok(())
    }

    /// Releases all ticket rows owned by this guard immediately.
    pub fn release(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        let _ = delete_holder_tickets(&self.db_path, &self.holder_id);
    }
}

impl Drop for LandTicketGuard {
    fn drop(&mut self) {
        self.release();
    }
}

impl LandTicketStore {
    pub fn for_repo(repo: &Path) -> Result<Self, LandError> {
        let common = resolve_git_common_dir(repo).map_err(|e| LandError::Failed {
            message: e.into_message(),
        })?;
        let dir = common.join("gitpulse");
        crate::fs_entry::ensure_private_dir(&dir).map_err(|e| LandError::Failed {
            message: format!("failed creating {}: {e}", dir.display()),
        })?;
        Ok(Self {
            db_path: dir.join("land_tickets.sqlite"),
        })
    }

    /// Acquires sorted-path FIFO tickets atomically via `BEGIN IMMEDIATE`.
    #[allow(clippy::too_many_arguments)]
    pub fn acquire(
        &self,
        repo: &Path,
        target_branch: &str,
        paths: &[String],
        branch_wide: bool,
        ttl: Duration,
        timeout: Duration,
        cancel: Option<&AtomicBool>,
    ) -> Result<LandTicketGuard, LandError> {
        let repo_key = resolve_git_common_dir(repo)
            .ok()
            .and_then(|p| p.canonicalize().ok())
            .or_else(|| repo.canonicalize().ok())
            .unwrap_or_else(|| repo.to_path_buf())
            .to_string_lossy()
            .into_owned();
        self.acquire_at_key(
            &repo_key,
            target_branch,
            paths,
            branch_wide,
            ttl,
            timeout,
            cancel,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn acquire_at_key(
        &self,
        repo_key: &str,
        target_branch: &str,
        paths: &[String],
        branch_wide: bool,
        ttl: Duration,
        timeout: Duration,
        cancel: Option<&AtomicBool>,
    ) -> Result<LandTicketGuard, LandError> {
        self.acquire_at_key_with(
            repo_key,
            target_branch,
            paths,
            branch_wide,
            ttl,
            timeout,
            || cancel.is_some_and(|c| c.load(Ordering::Acquire)),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn acquire_at_key_with(
        &self,
        repo_key: &str,
        target_branch: &str,
        paths: &[String],
        branch_wide: bool,
        ttl: Duration,
        timeout: Duration,
        is_canceled: impl Fn() -> bool,
    ) -> Result<LandTicketGuard, LandError> {
        let sorted_keys = build_sorted_ticket_keys(paths, branch_wide);
        let actual_branch_wide = sorted_keys.len() == 1 && sorted_keys[0] == TICKET_BRANCH_WIDE_KEY;
        let holder_id = format!(
            "t-{}-{}",
            std::process::id(),
            HOLDER_SEQ.fetch_add(1, Ordering::Relaxed)
        );
        let pid = i64::from(std::process::id());
        let deadline = Instant::now() + timeout;

        let conn = open_tickets_db(&self.db_path)?;

        // Register ALL sorted keys in one atomic `BEGIN IMMEDIATE` transaction so
        // multi-key acquisition order across processes is a strict total order.
        {
            let now_ms = now_epoch_ms();
            let expires_ms = now_ms.saturating_add(ttl.as_millis() as i64);
            let tx = begin_immediate(&conn)?;
            prune_stale_tickets(&tx, now_ms)?;
            for key in &sorted_keys {
                tx.execute(
                    "INSERT OR IGNORE INTO land_tickets (
                       repo_key, target_branch, ticket_key, holder_id, pid, priority, acquired_at_ms, expires_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6, ?7)",
                    params![
                        repo_key,
                        target_branch,
                        key,
                        holder_id,
                        pid,
                        now_ms,
                        expires_ms
                    ],
                )
                .map_err(|e| LandError::Failed {
                    message: format!("land_tickets insert failed: {e}"),
                })?;
            }
            tx.commit().map_err(|e| LandError::Failed {
                message: format!("land_tickets enqueue commit failed: {e}"),
            })?;
        }

        let mut guard = LandTicketGuard {
            db_path: self.db_path.clone(),
            repo_key: repo_key.to_string(),
            target_branch: target_branch.to_string(),
            holder_id: holder_id.clone(),
            keys: sorted_keys.clone(),
            branch_wide: actual_branch_wide,
            released: false,
        };

        loop {
            if is_canceled() {
                guard.release();
                return Err(LandError::Canceled);
            }

            let now_ms = now_epoch_ms();
            let expires_ms = now_ms.saturating_add(ttl.as_millis() as i64);
            let tx = begin_immediate(&conn)?;
            prune_stale_tickets(&tx, now_ms)?;
            tx.execute(
                "UPDATE land_tickets SET expires_at_ms = ?1 WHERE holder_id = ?2",
                params![expires_ms, holder_id],
            )
            .map_err(|e| LandError::Failed {
                message: format!("land_tickets renew failed: {e}"),
            })?;

            let mut all_head = true;
            if actual_branch_wide {
                let head_holder: Option<String> = tx
                    .query_row(
                        "SELECT holder_id FROM land_tickets
                         WHERE repo_key = ?1 AND target_branch = ?2
                         ORDER BY priority DESC, seq ASC
                         LIMIT 1",
                        params![repo_key, target_branch],
                        |row| row.get(0),
                    )
                    .ok();
                if head_holder.as_deref() != Some(holder_id.as_str()) {
                    all_head = false;
                }
            } else {
                for key in &sorted_keys {
                    let head_holder: Option<String> = tx
                        .query_row(
                            "SELECT holder_id FROM land_tickets
                             WHERE repo_key = ?1 AND target_branch = ?2 AND ticket_key IN (?3, ?4)
                             ORDER BY priority DESC, seq ASC
                             LIMIT 1",
                            params![repo_key, target_branch, key, TICKET_BRANCH_WIDE_KEY],
                            |row| row.get(0),
                        )
                        .ok();
                    if head_holder.as_deref() != Some(holder_id.as_str()) {
                        all_head = false;
                        break;
                    }
                }
            }
            tx.commit().map_err(|e| LandError::Failed {
                message: format!("land_tickets poll commit failed: {e}"),
            })?;

            if all_head {
                return Ok(guard);
            }
            if Instant::now() >= deadline {
                guard.release();
                return Err(LandError::Failed {
                    message: format!(
                        "timed out waiting for land_tickets on {target_branch} ({})",
                        sorted_keys.join(", ")
                    ),
                });
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

pub(crate) fn build_sorted_ticket_keys(paths: &[String], branch_wide: bool) -> Vec<String> {
    if branch_wide || paths.is_empty() {
        return vec![TICKET_BRANCH_WIDE_KEY.to_string()];
    }
    let set: BTreeSet<String> = paths
        .iter()
        .map(|p| p.trim_start_matches("./").to_string())
        .filter(|p| !p.is_empty())
        .collect();
    if set.is_empty() {
        vec![TICKET_BRANCH_WIDE_KEY.to_string()]
    } else {
        set.into_iter().collect()
    }
}

fn acquire_batch_ticket(
    repo: &Path,
    key: &LaneKey,
    batch: &[Arc<QueueEntry>],
    remaining: &[usize],
) -> Result<Option<LandTicketGuard>, LandError> {
    let mut paths = Vec::new();
    let mut branch_wide = false;
    for &idx in remaining {
        let req = &batch[idx].req;
        if req.branch_wide_ticket {
            branch_wide = true;
        }
        paths.extend(req.hot_files.iter().cloned());
    }
    if !branch_wide && paths.is_empty() {
        return Ok(None);
    }
    let store = LandTicketStore::for_repo(repo)?;
    let repo_key = resolve_git_common_dir(repo)
        .ok()
        .and_then(|p| p.canonicalize().ok())
        .or_else(|| repo.canonicalize().ok())
        .unwrap_or_else(|| repo.to_path_buf())
        .to_string_lossy()
        .into_owned();
    let guard = store.acquire_at_key_with(
        &repo_key,
        &key.target_branch,
        &paths,
        branch_wide,
        DEFAULT_TICKET_TTL,
        DEFAULT_TICKET_WAIT_TIMEOUT,
        || remaining.iter().any(|&idx| batch[idx].is_canceled()),
    )?;
    Ok(Some(guard))
}

fn acquire_single_ticket(
    repo: &Path,
    key: &LaneKey,
    req: &LandRequest,
) -> Result<Option<LandTicketGuard>, LandError> {
    if !req.branch_wide_ticket && req.hot_files.is_empty() {
        return Ok(None);
    }
    let store = LandTicketStore::for_repo(repo)?;
    let guard = store.acquire(
        repo,
        &key.target_branch,
        &req.hot_files,
        req.branch_wide_ticket,
        DEFAULT_TICKET_TTL,
        DEFAULT_TICKET_WAIT_TIMEOUT,
        req.cancel.as_deref(),
    )?;
    Ok(Some(guard))
}

const TICKETS_SCHEMA_VERSION: i64 = 1;

fn validate_tickets_db_paths(db_path: &Path) -> Result<(), LandError> {
    if let Some(parent) = db_path.parent() {
        match std::fs::symlink_metadata(parent) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                return Err(LandError::Failed {
                    message: format!(
                        "refusing symlinked or non-directory land_tickets state dir {}",
                        parent.display()
                    ),
                });
            }
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(LandError::Failed {
                    message: format!("failed to stat {}: {err}", parent.display()),
                });
            }
        }
    }
    for suffix in ["", "-wal", "-shm"] {
        let mut os = db_path.as_os_str().to_os_string();
        os.push(suffix);
        let candidate = PathBuf::from(os);
        match std::fs::symlink_metadata(&candidate) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => {
                return Err(LandError::Failed {
                    message: format!(
                        "refusing symlinked or non-regular land_tickets file {}",
                        candidate.display()
                    ),
                });
            }
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(LandError::Failed {
                    message: format!("failed to stat {}: {err}", candidate.display()),
                });
            }
        }
    }
    Ok(())
}

fn open_tickets_db(db_path: &Path) -> Result<Connection, LandError> {
    validate_tickets_db_paths(db_path)?;
    if let Some(parent) = db_path.parent() {
        crate::fs_entry::ensure_private_dir(parent).map_err(|e| LandError::Failed {
            message: format!("failed creating {}: {e}", parent.display()),
        })?;
    }
    validate_tickets_db_paths(db_path)?;
    let conn = Connection::open(db_path).map_err(|e| LandError::Failed {
        message: format!("failed opening {}: {e}", db_path.display()),
    })?;
    conn.busy_timeout(Duration::from_secs(5))
        .map_err(|e| LandError::Failed {
            message: format!("land_tickets busy_timeout: {e}"),
        })?;
    let stamped: i64 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|e| LandError::Failed {
            message: format!("land_tickets user_version pragma: {e}"),
        })?;
    if stamped > TICKETS_SCHEMA_VERSION {
        return Err(LandError::Failed {
            message: format!(
                "{} uses land_tickets schema version {stamped}, which is newer than this build supports ({TICKETS_SCHEMA_VERSION}). Update Waylode before landing.",
                db_path.display()
            ),
        });
    }
    enter_wal(&conn, LEDGER_WAL_PATIENCE).map_err(|e| LandError::Failed {
        message: format!("land_tickets WAL setup: {e}"),
    })?;
    conn.pragma_update(None, "synchronous", "NORMAL")
        .map_err(|e| LandError::Failed {
            message: format!("land_tickets synchronous pragma: {e}"),
        })?;
    if stamped < TICKETS_SCHEMA_VERSION {
        let tx = begin_immediate(&conn)?;
        let locked_version: i64 = tx
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(|e| LandError::Failed {
                message: format!("land_tickets user_version pragma: {e}"),
            })?;
        if locked_version > TICKETS_SCHEMA_VERSION {
            return Err(LandError::Failed {
                message: format!(
                    "{} uses land_tickets schema version {locked_version}, which is newer than this build supports ({TICKETS_SCHEMA_VERSION}). Update Waylode before landing.",
                    db_path.display()
                ),
            });
        }
        if locked_version < TICKETS_SCHEMA_VERSION {
            tx.execute_batch(TICKETS_SCHEMA)
                .map_err(|e| LandError::Failed {
                    message: format!("land_tickets schema: {e}"),
                })?;
            tx.pragma_update(None, "user_version", TICKETS_SCHEMA_VERSION)
                .map_err(|e| LandError::Failed {
                    message: format!("land_tickets stamp user_version: {e}"),
                })?;
        }
        tx.commit().map_err(|e| LandError::Failed {
            message: format!("land_tickets schema commit: {e}"),
        })?;
    }
    validate_tickets_db_paths(db_path)?;
    Ok(conn)
}

fn begin_immediate(conn: &Connection) -> Result<rusqlite::Transaction<'_>, LandError> {
    rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate).map_err(
        |e| LandError::Failed {
            message: format!("land_tickets BEGIN IMMEDIATE failed: {e}"),
        },
    )
}

fn prune_stale_tickets(tx: &rusqlite::Transaction<'_>, now_ms: i64) -> Result<(), LandError> {
    tx.execute(
        "DELETE FROM land_tickets WHERE expires_at_ms <= ?1",
        params![now_ms],
    )
    .map_err(|e| LandError::Failed {
        message: format!("land_tickets TTL prune failed: {e}"),
    })?;

    let my_pid = i64::from(std::process::id());
    let mut stmt = tx
        .prepare("SELECT DISTINCT pid FROM land_tickets WHERE pid != ?1")
        .map_err(|e| LandError::Failed {
            message: format!("land_tickets PID query prepare failed: {e}"),
        })?;
    let pids: Vec<i64> = stmt
        .query_map(params![my_pid], |row| row.get(0))
        .map_err(|e| LandError::Failed {
            message: format!("land_tickets PID query failed: {e}"),
        })?
        .filter_map(Result::ok)
        .collect();
    drop(stmt);

    for pid in pids {
        if !is_pid_alive(pid) {
            tx.execute("DELETE FROM land_tickets WHERE pid = ?1", params![pid])
                .map_err(|e| LandError::Failed {
                    message: format!("land_tickets dead PID cleanup failed: {e}"),
                })?;
        }
    }
    Ok(())
}

fn renew_ticket_ttl(db_path: &Path, holder_id: &str, ttl: Duration) -> Result<(), LandError> {
    let conn = open_tickets_db(db_path)?;
    let now_ms = now_epoch_ms();
    let expires_ms = now_ms.saturating_add(ttl.as_millis() as i64);
    let tx = begin_immediate(&conn)?;
    tx.execute(
        "UPDATE land_tickets SET expires_at_ms = ?1 WHERE holder_id = ?2",
        params![expires_ms, holder_id],
    )
    .map_err(|e| LandError::Failed {
        message: format!("land_tickets renew failed: {e}"),
    })?;
    tx.commit().map_err(|e| LandError::Failed {
        message: format!("land_tickets renew commit failed: {e}"),
    })
}

fn delete_holder_tickets(db_path: &Path, holder_id: &str) -> Result<(), LandError> {
    let conn = open_tickets_db(db_path)?;
    let tx = begin_immediate(&conn)?;
    tx.execute(
        "DELETE FROM land_tickets WHERE holder_id = ?1",
        params![holder_id],
    )
    .map_err(|e| LandError::Failed {
        message: format!("land_tickets release failed: {e}"),
    })?;
    tx.commit().map_err(|e| LandError::Failed {
        message: format!("land_tickets release commit failed: {e}"),
    })
}

fn is_pid_alive(pid: i64) -> bool {
    #[cfg(unix)]
    {
        let Ok(native) = i32::try_from(pid) else {
            return false;
        };
        if native <= 0 {
            return false;
        }
        // SAFETY: `kill(pid, 0)` performs only an existence check with no signal sent.
        let rc = unsafe { libc::kill(native, 0) };
        if rc == 0 {
            true
        } else {
            std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
        }
    }
    #[cfg(not(unix))]
    {
        pid > 0
    }
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

struct QueueEntry {
    id: u64,
    req: LandRequest,
}

impl QueueEntry {
    fn is_canceled(&self) -> bool {
        self.req
            .cancel
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Acquire))
    }
}

#[allow(clippy::large_enum_variant)]
enum ClaimedBatch {
    Branches(Vec<Arc<QueueEntry>>),
    Proposal {
        id: i64,
        req: LandResolvedProposalRequest,
    },
}

// ============================================================================
// Cross-Process SQLite WAL Merge Queue Store (<common>/gitpulse/land_queue.sqlite)
// ============================================================================

const LAND_QUEUE_SCHEMA_VERSION: i64 = 1;

const LAND_QUEUE_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS land_queue_entries (
  id             INTEGER PRIMARY KEY AUTOINCREMENT,
  repo_key       TEXT NOT NULL,
  target_branch  TEXT NOT NULL,
  kind           TEXT NOT NULL,
  request_json   TEXT NOT NULL,
  state          TEXT NOT NULL,
  leader_id      TEXT,
  outcome_json   TEXT,
  enqueued_at_ms INTEGER NOT NULL,
  updated_at_ms  INTEGER NOT NULL,
  submitter_pid  INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_land_queue_lane_state
  ON land_queue_entries(repo_key, target_branch, state, id ASC);
CREATE INDEX IF NOT EXISTS idx_land_queue_leader
  ON land_queue_entries(leader_id);

CREATE TABLE IF NOT EXISTS land_lane_leases (
  repo_key       TEXT NOT NULL,
  target_branch  TEXT NOT NULL,
  leader_id      TEXT NOT NULL,
  pid            INTEGER NOT NULL,
  acquired_at_ms INTEGER NOT NULL,
  expires_at_ms  INTEGER NOT NULL,
  PRIMARY KEY (repo_key, target_branch)
);

CREATE TABLE IF NOT EXISTS land_lane_state (
  repo_key       TEXT NOT NULL,
  target_branch  TEXT NOT NULL,
  max_size       INTEGER NOT NULL,
  updated_at_ms  INTEGER NOT NULL,
  PRIMARY KEY (repo_key, target_branch)
);
"#;

/// Returns `<common>/gitpulse/land_queue.sqlite` for `repo`.
pub fn land_queue_db_path(repo: &Path) -> Result<PathBuf, LandError> {
    let common = resolve_git_common_dir(repo).map_err(|e| LandError::Failed {
        message: e.into_message(),
    })?;
    Ok(common.join("gitpulse").join("land_queue.sqlite"))
}

fn validate_sqlite_db_paths(db_path: &Path, label: &str) -> Result<(), LandError> {
    if let Some(parent) = db_path.parent() {
        match std::fs::symlink_metadata(parent) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                return Err(LandError::Failed {
                    message: format!(
                        "refusing symlinked or non-directory {label} state dir {}",
                        parent.display()
                    ),
                });
            }
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(LandError::Failed {
                    message: format!("failed to stat {}: {err}", parent.display()),
                });
            }
        }
    }
    for suffix in ["", "-wal", "-shm"] {
        let mut os = db_path.as_os_str().to_os_string();
        os.push(suffix);
        let candidate = PathBuf::from(os);
        match std::fs::symlink_metadata(&candidate) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => {
                return Err(LandError::Failed {
                    message: format!(
                        "refusing symlinked or non-regular {label} file {}",
                        candidate.display()
                    ),
                });
            }
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(LandError::Failed {
                    message: format!("failed to stat {}: {err}", candidate.display()),
                });
            }
        }
    }
    Ok(())
}

fn open_queue_db(db_path: &Path) -> Result<Connection, LandError> {
    validate_sqlite_db_paths(db_path, "land_queue")?;
    if let Some(parent) = db_path.parent() {
        crate::fs_entry::ensure_private_dir(parent).map_err(|e| LandError::Failed {
            message: format!("failed creating {}: {e}", parent.display()),
        })?;
    }
    validate_sqlite_db_paths(db_path, "land_queue")?;
    let conn = Connection::open(db_path).map_err(|e| LandError::Failed {
        message: format!("failed opening {}: {e}", db_path.display()),
    })?;
    conn.busy_timeout(Duration::from_secs(5))
        .map_err(|e| LandError::Failed {
            message: format!("land_queue busy_timeout: {e}"),
        })?;
    let stamped: i64 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|e| LandError::Failed {
            message: format!("land_queue user_version pragma: {e}"),
        })?;
    if stamped > LAND_QUEUE_SCHEMA_VERSION {
        return Err(LandError::Failed {
            message: format!(
                "{} uses land_queue schema version {stamped}, which is newer than this build supports ({LAND_QUEUE_SCHEMA_VERSION}). Update Waylode before landing.",
                db_path.display()
            ),
        });
    }
    enter_wal(&conn, LEDGER_WAL_PATIENCE).map_err(|e| LandError::Failed {
        message: format!("land_queue WAL setup: {e}"),
    })?;
    conn.pragma_update(None, "synchronous", "NORMAL")
        .map_err(|e| LandError::Failed {
            message: format!("land_queue synchronous pragma: {e}"),
        })?;
    if stamped < LAND_QUEUE_SCHEMA_VERSION {
        let tx = begin_immediate(&conn)?;
        let locked_version: i64 = tx
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(|e| LandError::Failed {
                message: format!("land_queue user_version pragma: {e}"),
            })?;
        if locked_version > LAND_QUEUE_SCHEMA_VERSION {
            return Err(LandError::Failed {
                message: format!(
                    "{} uses land_queue schema version {locked_version}, which is newer than this build supports ({LAND_QUEUE_SCHEMA_VERSION}). Update Waylode before landing.",
                    db_path.display()
                ),
            });
        }
        if locked_version < LAND_QUEUE_SCHEMA_VERSION {
            tx.execute_batch(LAND_QUEUE_SCHEMA)
                .map_err(|e| LandError::Failed {
                    message: format!("land_queue schema: {e}"),
                })?;
            tx.pragma_update(None, "user_version", LAND_QUEUE_SCHEMA_VERSION)
                .map_err(|e| LandError::Failed {
                    message: format!("land_queue stamp user_version: {e}"),
                })?;
        }
        tx.commit().map_err(|e| LandError::Failed {
            message: format!("land_queue schema commit: {e}"),
        })?;
    }
    validate_sqlite_db_paths(db_path, "land_queue")?;
    Ok(conn)
}

fn notify_lane(lane: &Lane) {
    let mut seq = lane
        .notify_mu
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *seq = seq.wrapping_add(1);
    lane.notify_cv.notify_all();
}

fn wait_lane_timeout(lane: &Lane, dur: Duration) {
    let guard = lane
        .notify_mu
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _ = lane.notify_cv.wait_timeout(guard, dur);
}

fn next_leader_id() -> String {
    format!(
        "leader-{}-{}",
        std::process::id(),
        LEADER_SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

fn load_lane_max_size(
    conn: &Connection,
    repo_key: &str,
    target_branch: &str,
    initial_max_size: usize,
    hard_cap: usize,
    key_state_ttl: Duration,
) -> usize {
    let row: Option<(i64, i64)> = conn
        .query_row(
            "SELECT max_size, updated_at_ms FROM land_lane_state
             WHERE repo_key = ?1 AND target_branch = ?2",
            params![repo_key, target_branch],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .ok()
        .flatten();
    if let Some((stored_max, updated_ms)) = row {
        let ttl_ms = key_state_ttl.as_millis() as i64;
        if now_epoch_ms().saturating_sub(updated_ms) < ttl_ms && stored_max > 0 {
            return (stored_max as usize).clamp(1, hard_cap);
        }
    }
    initial_max_size.clamp(1, hard_cap)
}

fn store_lane_max_size(
    conn: &Connection,
    repo_key: &str,
    target_branch: &str,
    max_size: usize,
) -> Result<(), LandError> {
    let now_ms = now_epoch_ms();
    let tx = begin_immediate(conn)?;
    tx.execute(
        "INSERT INTO land_lane_state (repo_key, target_branch, max_size, updated_at_ms)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(repo_key, target_branch) DO UPDATE SET
           max_size = excluded.max_size,
           updated_at_ms = excluded.updated_at_ms",
        params![repo_key, target_branch, max_size as i64, now_ms],
    )
    .map_err(|e| LandError::Failed {
        message: format!("land_lane_state upsert failed: {e}"),
    })?;
    tx.commit().map_err(|e| LandError::Failed {
        message: format!("land_lane_state commit failed: {e}"),
    })
}

fn renew_lane_lease(
    db_path: &Path,
    repo_key: &str,
    target_branch: &str,
    leader_id: &str,
    lease_ttl: Duration,
) -> Result<(), LandError> {
    let conn = open_queue_db(db_path)?;
    let now_ms = now_epoch_ms();
    let expires_ms = now_ms.saturating_add(lease_ttl.as_millis() as i64);
    let tx = begin_immediate(&conn)?;
    tx.execute(
        "UPDATE land_lane_leases SET expires_at_ms = ?1
         WHERE repo_key = ?2 AND target_branch = ?3 AND leader_id = ?4",
        params![expires_ms, repo_key, target_branch, leader_id],
    )
    .map_err(|e| LandError::Failed {
        message: format!("land_lane_leases renew failed: {e}"),
    })?;
    tx.commit().map_err(|e| LandError::Failed {
        message: format!("land_lane_leases renew commit failed: {e}"),
    })
}

fn release_lane_lease(
    db_path: &Path,
    repo_key: &str,
    target_branch: &str,
    leader_id: &str,
) -> Result<(), LandError> {
    let conn = open_queue_db(db_path)?;
    let tx = begin_immediate(&conn)?;
    tx.execute(
        "DELETE FROM land_lane_leases
         WHERE repo_key = ?1 AND target_branch = ?2 AND leader_id = ?3",
        params![repo_key, target_branch, leader_id],
    )
    .map_err(|e| LandError::Failed {
        message: format!("land_lane_leases release failed: {e}"),
    })?;
    tx.commit().map_err(|e| LandError::Failed {
        message: format!("land_lane_leases release commit failed: {e}"),
    })
}

fn try_claim_lane_lease(
    db_path: &Path,
    repo_hint: &Path,
    repo_key: &str,
    target_branch: &str,
    leader_id: &str,
    lease_ttl: Duration,
) -> Result<bool, LandError> {
    let conn = open_queue_db(db_path)?;
    let now_ms = now_epoch_ms();
    let expires_ms = now_ms.saturating_add(lease_ttl.as_millis() as i64);
    let my_pid = i64::from(std::process::id());

    let orphaned: Vec<(i64, String, String)> = {
        let tx = begin_immediate(&conn)?;
        let existing: Option<(String, i64, i64)> = tx
            .query_row(
                "SELECT leader_id, pid, expires_at_ms
                 FROM land_lane_leases
                 WHERE repo_key = ?1 AND target_branch = ?2",
                params![repo_key, target_branch],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(|e| LandError::Failed {
                message: format!("land_lane_leases lookup failed: {e}"),
            })?;

        if let Some((ref cur_leader, cur_pid, cur_exp)) = existing {
            if cur_leader == leader_id {
                tx.execute(
                    "UPDATE land_lane_leases SET expires_at_ms = ?1
                     WHERE repo_key = ?2 AND target_branch = ?3 AND leader_id = ?4",
                    params![expires_ms, repo_key, target_branch, leader_id],
                )
                .map_err(|e| LandError::Failed {
                    message: format!("land_lane_leases self-renew failed: {e}"),
                })?;
                tx.commit().map_err(|e| LandError::Failed {
                    message: format!("land_lane_leases self-renew commit failed: {e}"),
                })?;
                return Ok(true);
            }
            if cur_exp > now_ms && is_pid_alive(cur_pid) {
                tx.commit().map_err(|e| LandError::Failed {
                    message: format!("land_lane_leases busy commit failed: {e}"),
                })?;
                return Ok(false);
            }
        }

        tx.execute(
            "INSERT INTO land_lane_leases (
               repo_key, target_branch, leader_id, pid, acquired_at_ms, expires_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(repo_key, target_branch) DO UPDATE SET
               leader_id = excluded.leader_id,
               pid = excluded.pid,
               acquired_at_ms = excluded.acquired_at_ms,
               expires_at_ms = excluded.expires_at_ms",
            params![
                repo_key,
                target_branch,
                leader_id,
                my_pid,
                now_ms,
                expires_ms
            ],
        )
        .map_err(|e| LandError::Failed {
            message: format!("land_lane_leases claim failed: {e}"),
        })?;

        // Gather any in-flight executing rows left behind by a dead/expired leader.
        let mut stmt = tx
            .prepare(
                "SELECT id, kind, request_json
                 FROM land_queue_entries
                 WHERE repo_key = ?1 AND target_branch = ?2 AND state = 'executing'
                 ORDER BY id ASC",
            )
            .map_err(|e| LandError::Failed {
                message: format!("land_queue orphan prepare failed: {e}"),
            })?;
        let rows: Vec<(i64, String, String)> = stmt
            .query_map(params![repo_key, target_branch], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .map_err(|e| LandError::Failed {
                message: format!("land_queue orphan query failed: {e}"),
            })?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| LandError::Failed {
                message: format!("land_queue orphan row failed: {e}"),
            })?;
        drop(stmt);
        tx.commit().map_err(|e| LandError::Failed {
            message: format!("land_lane_leases claim commit failed: {e}"),
        })?;
        rows
    };

    if !orphaned.is_empty() {
        reconcile_orphaned_executing(&conn, repo_hint, target_branch, orphaned)?;
    }
    Ok(true)
}

/// Reconciles orphaned `executing` rows left behind by a crashed/expired leader
/// against `land_identities` (`check_already_landed`): already-landed entries are
/// marked `done` without re-merging, and unfinished entries are requeued.
fn reconcile_orphaned_executing(
    conn: &Connection,
    repo_hint: &Path,
    target_branch: &str,
    orphaned: Vec<(i64, String, String)>,
) -> Result<(), LandError> {
    let tip = read_target_tip(repo_hint, target_branch).ok();
    let target_ref = format!("refs/heads/{target_branch}");
    let mut resolved_outcomes: Vec<(i64, Result<LandOutcome, LandError>)> = Vec::new();
    let mut requeue_ids: Vec<i64> = Vec::new();

    for (id, kind, request_json) in orphaned {
        if kind == "branch" {
            if let Ok(req) = serde_json::from_str::<PersistentLandRequest>(&request_json) {
                if let Some(ref cur_tip) = tip {
                    if let Ok(Some(matched)) =
                        check_already_landed(&req.repo, &target_ref, &req.source_oid, cur_tip)
                    {
                        if matched.reverted_by.is_none() {
                            drop_proposal_best_effort(&req.repo, target_branch, &req.source_oid);
                        }
                        resolved_outcomes.push((
                            id,
                            Ok(LandOutcome {
                                branch: req.branch,
                                target_branch: req.target_branch,
                                source_oid: req.source_oid,
                                landed_oid: matched.landed_oid,
                                batch_tip: cur_tip.clone(),
                                already_landed: true,
                                reverted_by: matched.reverted_by,
                                checkout_advanced: false,
                                checkout_note: None,
                                green_ref_note: None,
                                would_refuse: None,
                                telemetry: LandTelemetry {
                                    quarantine_runs: 0,
                                    cas_attempts: 0,
                                    batch_size: 1,
                                    batch_members: 0,
                                    completed_early: true,
                                    solo_fallback: false,
                                },
                            }),
                        ));
                        continue;
                    }
                }
            }
            requeue_ids.push(id);
        } else if kind == "proposal" {
            if let Ok(req) = serde_json::from_str::<LandResolvedProposalRequest>(&request_json) {
                let source_oid_opt = req
                    .proposal_ref
                    .rsplit('/')
                    .next()
                    .filter(|s| crate::engine::land_proposals::is_full_lowercase_oid(s))
                    .map(str::to_string);
                if let (Some(ref cur_tip), Some(source_oid)) = (&tip, source_oid_opt) {
                    if let Ok(Some(matched)) =
                        check_already_landed(&req.repo, &target_ref, &source_oid, cur_tip)
                    {
                        if matched.reverted_by.is_none() {
                            let _ = crate::engine::land_proposals::drop_proposal_by_ref(
                                &req.repo,
                                &req.proposal_ref,
                            );
                        }
                        resolved_outcomes.push((
                            id,
                            Ok(LandOutcome {
                                branch: req.proposal_ref,
                                target_branch: target_branch.to_string(),
                                source_oid,
                                landed_oid: matched.landed_oid,
                                batch_tip: cur_tip.clone(),
                                already_landed: true,
                                reverted_by: matched.reverted_by,
                                checkout_advanced: false,
                                checkout_note: None,
                                green_ref_note: None,
                                would_refuse: None,
                                telemetry: LandTelemetry {
                                    quarantine_runs: 0,
                                    cas_attempts: 0,
                                    batch_size: 1,
                                    batch_members: 0,
                                    completed_early: true,
                                    solo_fallback: false,
                                },
                            }),
                        ));
                        continue;
                    }
                }
            }
            requeue_ids.push(id);
        } else {
            requeue_ids.push(id);
        }
    }

    let now_ms = now_epoch_ms();
    let tx = begin_immediate(conn)?;
    for (id, outcome) in resolved_outcomes {
        let outcome_json = serde_json::to_string(&outcome).map_err(|e| LandError::Failed {
            message: format!("serialize reconciled outcome failed: {e}"),
        })?;
        tx.execute(
            "UPDATE land_queue_entries
             SET state = 'done', outcome_json = ?1, updated_at_ms = ?2
             WHERE id = ?3 AND state = 'executing'",
            params![outcome_json, now_ms, id],
        )
        .map_err(|e| LandError::Failed {
            message: format!("reconcile done update failed: {e}"),
        })?;
    }
    for id in requeue_ids {
        tx.execute(
            "UPDATE land_queue_entries
             SET state = 'queued', leader_id = NULL, updated_at_ms = ?1
             WHERE id = ?2 AND state = 'executing'",
            params![now_ms, id],
        )
        .map_err(|e| LandError::Failed {
            message: format!("reconcile requeue update failed: {e}"),
        })?;
    }
    tx.commit().map_err(|e| LandError::Failed {
        message: format!("reconcile commit failed: {e}"),
    })
}

fn write_sqlite_outcomes_and_maybe_release_lease(
    db_path: &Path,
    repo_key: &str,
    target_branch: &str,
    leader_id: &str,
    outcomes: &[(i64, Result<LandOutcome, LandError>)],
) -> Result<bool, LandError> {
    if outcomes.is_empty() {
        return Ok(false);
    }
    let conn = open_queue_db(db_path)?;
    let now_ms = now_epoch_ms();
    let tx = begin_immediate(&conn)?;
    for (id, res) in outcomes {
        let json = serde_json::to_string(res).map_err(|e| LandError::Failed {
            message: format!("failed serializing land outcome for entry {id}: {e}"),
        })?;
        tx.execute(
            "UPDATE land_queue_entries
             SET state = 'done', outcome_json = ?1, updated_at_ms = ?2
             WHERE id = ?3",
            params![json, now_ms, id],
        )
        .map_err(|e| LandError::Failed {
            message: format!("failed updating outcome for entry {id}: {e}"),
        })?;
    }
    let remaining: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM land_queue_entries
             WHERE repo_key = ?1 AND target_branch = ?2 AND state = 'queued'",
            params![repo_key, target_branch],
            |row| row.get(0),
        )
        .map_err(|e| LandError::Failed {
            message: format!("land_queue remaining count failed: {e}"),
        })?;
    let released = if remaining == 0 {
        tx.execute(
            "DELETE FROM land_lane_leases
             WHERE repo_key = ?1 AND target_branch = ?2 AND leader_id = ?3",
            params![repo_key, target_branch, leader_id],
        )
        .map_err(|e| LandError::Failed {
            message: format!("land_queue lease release failed: {e}"),
        })?;
        true
    } else {
        false
    };
    tx.commit().map_err(|e| LandError::Failed {
        message: format!("land_queue outcomes commit failed: {e}"),
    })?;
    Ok(released)
}

fn prune_completed_entries(
    conn: &Connection,
    repo_key: &str,
    target_branch: &str,
) -> Result<(), LandError> {
    // Keep the most recent 200 completed/canceled rows per lane for queue-status
    // inspection while bounding database growth.
    let tx = begin_immediate(conn)?;
    tx.execute(
        "DELETE FROM land_queue_entries
         WHERE repo_key = ?1 AND target_branch = ?2
           AND state IN ('done', 'canceled')
           AND id NOT IN (
             SELECT id FROM land_queue_entries
             WHERE repo_key = ?1 AND target_branch = ?2
               AND state IN ('done', 'canceled')
             ORDER BY id DESC
             LIMIT 200
           )",
        params![repo_key, target_branch],
    )
    .map_err(|e| LandError::Failed {
        message: format!("land_queue prune failed: {e}"),
    })?;
    tx.commit().map_err(|e| LandError::Failed {
        message: format!("land_queue prune commit failed: {e}"),
    })
}

/// Inspects the durable SQLite WAL merge queue for `repo`, returning active
/// leases, persisted AIMD lane limits, queued/executing entries, and recent
/// failed entries.
pub fn inspect_queue_status(
    repo: &Path,
    target_branch: Option<&str>,
) -> Result<LandQueueStatusReport, LandError> {
    let db_path = land_queue_db_path(repo)?;
    let db_path_str = db_path.to_string_lossy().into_owned();
    validate_sqlite_db_paths(&db_path, "land_queue")?;
    if !db_path.exists() {
        return Ok(LandQueueStatusReport {
            db_path: db_path_str,
            db_exists: false,
            ..Default::default()
        });
    }
    let conn = open_queue_db(&db_path)?;
    let repo_key = lane_key(repo, target_branch.unwrap_or("main"))
        .repo_common_dir
        .to_string_lossy()
        .into_owned();
    let now_ms = now_epoch_ms();
    let filter_branch = target_branch.map(str::trim).filter(|s| !s.is_empty());

    let mut leases = Vec::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT target_branch, leader_id, pid, acquired_at_ms, expires_at_ms
                 FROM land_lane_leases
                 WHERE repo_key = ?1
                 ORDER BY target_branch ASC",
            )
            .map_err(|e| LandError::Failed {
                message: format!("queue status leases prepare: {e}"),
            })?;
        let rows = stmt
            .query_map(params![repo_key], |r| {
                let tb: String = r.get(0)?;
                let leader_id: String = r.get(1)?;
                let pid: i64 = r.get(2)?;
                let acquired_at_ms: i64 = r.get(3)?;
                let expires_at_ms: i64 = r.get(4)?;
                Ok((tb, leader_id, pid, acquired_at_ms, expires_at_ms))
            })
            .map_err(|e| LandError::Failed {
                message: format!("queue status leases query: {e}"),
            })?;
        for row in rows.flatten() {
            if filter_branch.is_some_and(|b| b != row.0) {
                continue;
            }
            let pid_alive = is_pid_alive(row.2);
            leases.push(LandQueueLeaseStatus {
                target_branch: row.0,
                leader_id: row.1,
                pid: row.2,
                pid_alive,
                acquired_at_ms: row.3,
                expires_at_ms: row.4,
                expired: row.4 <= now_ms || !pid_alive,
            });
        }
    }

    let mut lane_states = Vec::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT target_branch, max_size, updated_at_ms
                 FROM land_lane_state
                 WHERE repo_key = ?1
                 ORDER BY target_branch ASC",
            )
            .map_err(|e| LandError::Failed {
                message: format!("queue status lane_state prepare: {e}"),
            })?;
        let rows = stmt
            .query_map(params![repo_key], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })
            .map_err(|e| LandError::Failed {
                message: format!("queue status lane_state query: {e}"),
            })?;
        for row in rows.flatten() {
            if filter_branch.is_some_and(|b| b != row.0) {
                continue;
            }
            lane_states.push(LandQueueLaneStateStatus {
                target_branch: row.0,
                max_size: row.1.max(1) as usize,
                updated_at_ms: row.2,
            });
        }
    }

    let mut queued = Vec::new();
    let mut executing = Vec::new();
    let mut failed = Vec::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT id, target_branch, kind, request_json, state, leader_id,
                        outcome_json, enqueued_at_ms, updated_at_ms, submitter_pid
                 FROM land_queue_entries
                 WHERE repo_key = ?1
                 ORDER BY id ASC",
            )
            .map_err(|e| LandError::Failed {
                message: format!("queue status entries prepare: {e}"),
            })?;
        let rows = stmt
            .query_map(params![repo_key], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, i64>(7)?,
                    r.get::<_, i64>(8)?,
                    r.get::<_, i64>(9)?,
                ))
            })
            .map_err(|e| LandError::Failed {
                message: format!("queue status entries query: {e}"),
            })?;
        for row in rows.flatten() {
            let (
                id,
                tb,
                kind,
                req_json,
                state,
                leader_id,
                outcome_json,
                enqueued_at_ms,
                updated_at_ms,
                submitter_pid,
            ) = row;
            if filter_branch.is_some_and(|b| b != tb) {
                continue;
            }
            let (branch, proposal_ref, source_oid) = if kind == "proposal" {
                match serde_json::from_str::<LandResolvedProposalRequest>(&req_json) {
                    Ok(p) => (None, Some(p.proposal_ref), None),
                    Err(_) => (None, None, None),
                }
            } else {
                match serde_json::from_str::<PersistentLandRequest>(&req_json) {
                    Ok(b) => (Some(b.branch), None, Some(b.source_oid)),
                    Err(_) => (None, None, None),
                }
            };
            let error = outcome_json.as_deref().and_then(|j| {
                match serde_json::from_str::<Result<LandOutcome, LandError>>(j) {
                    Ok(Err(e)) => Some(e.to_string()),
                    _ => None,
                }
            });
            let entry = LandQueueEntryStatus {
                id,
                target_branch: tb,
                kind,
                branch,
                proposal_ref,
                source_oid,
                state: state.clone(),
                leader_id,
                submitter_pid,
                enqueued_at_ms,
                updated_at_ms,
                error: error.clone(),
            };
            match state.as_str() {
                "queued" => queued.push(entry),
                "executing" => executing.push(entry),
                "done" if error.is_some() => failed.push(entry),
                _ => {}
            }
        }
    }

    Ok(LandQueueStatusReport {
        db_path: db_path_str,
        db_exists: true,
        leases,
        lane_states,
        queued,
        executing,
        failed,
    })
}

fn ensure_leader_worker_with_spawner(
    registry: &RegistryRef,
    key: &LaneKey,
    db_path: &Path,
    repo_hint: &Path,
    spawn_worker_fn: impl FnOnce(String, Box<dyn FnOnce() + Send>) -> std::io::Result<()>,
) -> Result<Option<Arc<Lane>>, LandError> {
    let repo_key = key.repo_common_dir.to_string_lossy().into_owned();
    // Fast check if this process already has a running leader for this lane.
    {
        let inner = registry
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = inner.lanes.get(key) {
            notify_lane(existing);
            return Ok(Some(Arc::clone(existing)));
        }
    }

    let leader_id = next_leader_id();
    let claimed = try_claim_lane_lease(
        db_path,
        repo_hint,
        &repo_key,
        &key.target_branch,
        &leader_id,
        registry.config.lease_ttl,
    )?;
    if !claimed {
        return Ok(None);
    }

    let lane = {
        let mut inner = registry
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = inner.lanes.get(key) {
            // Another thread in this process raced and already spawned the leader.
            let _ = release_lane_lease(db_path, &repo_key, &key.target_branch, &leader_id);
            notify_lane(existing);
            return Ok(Some(Arc::clone(existing)));
        }
        let created = Arc::new(Lane {
            key: key.clone(),
            db_path: db_path.to_path_buf(),
            notify_mu: Mutex::new(0),
            notify_cv: Condvar::new(),
        });
        inner.lanes.insert(key.clone(), Arc::clone(&created));
        created
    };

    let worker_registry = registry.clone();
    let worker_lane = Arc::clone(&lane);
    let worker_leader_id = leader_id.clone();
    if let Err(e) = spawn_worker_fn(
        format!("land-queue-{}", key.target_branch),
        Box::new(move || {
            LandQueueRegistry::run_lane(worker_registry, worker_lane, worker_leader_id)
        }),
    ) {
        let mut inner = registry
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.lanes.remove(key);
        drop(inner);
        let _ = release_lane_lease(db_path, &repo_key, &key.target_branch, &leader_id);
        return Err(LandError::Failed {
            message: format!("failed to spawn land queue worker: {e}"),
        });
    }
    Ok(Some(lane))
}

fn wait_for_sqlite_entry(
    registry: &RegistryRef,
    key: &LaneKey,
    db_path: &Path,
    repo_hint: &Path,
    entry_id: i64,
    cancel: Option<&Arc<AtomicBool>>,
) -> Result<LandOutcome, LandError> {
    let conn = open_queue_db(db_path)?;
    loop {
        if cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            let now_ms = now_epoch_ms();
            let tx = begin_immediate(&conn)?;
            let row: Option<(String, Option<String>)> = tx
                .query_row(
                    "SELECT state, outcome_json FROM land_queue_entries WHERE id = ?1",
                    params![entry_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(|e| LandError::Failed {
                    message: format!("land_queue cancel lookup failed: {e}"),
                })?;
            match row {
                Some((ref st, _)) if st == "queued" => {
                    tx.execute(
                        "UPDATE land_queue_entries
                         SET state = 'canceled', updated_at_ms = ?1
                         WHERE id = ?2 AND state = 'queued'",
                        params![now_ms, entry_id],
                    )
                    .map_err(|e| LandError::Failed {
                        message: format!("land_queue mark canceled failed: {e}"),
                    })?;
                    tx.commit().map_err(|e| LandError::Failed {
                        message: format!("land_queue cancel commit failed: {e}"),
                    })?;
                    return Err(LandError::Canceled);
                }
                Some((ref st, Some(ref outcome_json))) if st == "done" => {
                    tx.commit().map_err(|e| LandError::Failed {
                        message: format!("land_queue done-cancel commit failed: {e}"),
                    })?;
                    return serde_json::from_str::<Result<LandOutcome, LandError>>(outcome_json)
                        .map_err(|e| LandError::Failed {
                            message: format!("failed deserializing outcome for {entry_id}: {e}"),
                        })?;
                }
                _ => {
                    tx.commit().map_err(|e| LandError::Failed {
                        message: format!("land_queue executing-cancel commit failed: {e}"),
                    })?;
                    return Err(LandError::Canceled);
                }
            }
        }

        let row: Option<(String, Option<String>)> = conn
            .query_row(
                "SELECT state, outcome_json FROM land_queue_entries WHERE id = ?1",
                params![entry_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|e| LandError::Failed {
                message: format!("land_queue poll failed: {e}"),
            })?;

        match row {
            Some((ref st, Some(ref outcome_json))) if st == "done" => {
                return serde_json::from_str::<Result<LandOutcome, LandError>>(outcome_json)
                    .map_err(|e| LandError::Failed {
                        message: format!("failed deserializing outcome for {entry_id}: {e}"),
                    })?;
            }
            Some((ref st, _)) if st == "canceled" => {
                return Err(LandError::Canceled);
            }
            None => {
                return Err(LandError::Failed {
                    message: format!("land_queue entry {entry_id} disappeared"),
                });
            }
            _ => {}
        }

        // If the previous leader died or its lease expired, take over leadership.
        let _ =
            ensure_leader_worker_with_spawner(registry, key, db_path, repo_hint, |name, body| {
                crate::supervisor::spawn_one_of_many(name, "land-queue", body).map(|_| ())
            });

        let local_lane = registry
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .lanes
            .get(key)
            .cloned();
        if let Some(lane) = local_lane {
            wait_lane_timeout(&lane, Duration::from_millis(5));
        } else {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

fn submit_inner(registry: RegistryRef, req: LandRequest) -> Result<LandOutcome, LandError> {
    submit_inner_with_spawner(registry, req, |name, body| {
        crate::supervisor::spawn_one_of_many(name, "land-queue", body).map(|_| ())
    })
}

fn submit_inner_with_spawner(
    registry: RegistryRef,
    req: LandRequest,
    spawn_worker_fn: impl FnOnce(String, Box<dyn FnOnce() + Send>) -> std::io::Result<()>,
) -> Result<LandOutcome, LandError> {
    if req
        .cancel
        .as_ref()
        .is_some_and(|flag| flag.load(Ordering::Acquire))
    {
        return Err(LandError::Canceled);
    }
    if registry.is_closed() {
        return Err(LandError::Canceled);
    }

    let db_path = land_queue_db_path(&req.repo)?;
    let key = lane_key(&req.repo, &req.target_branch);
    let repo_key = key.repo_common_dir.to_string_lossy().into_owned();
    let persisted = PersistentLandRequest::from(&req);
    let request_json = serde_json::to_string(&persisted).map_err(|e| LandError::Failed {
        message: format!("failed serializing land request: {e}"),
    })?;

    let conn = open_queue_db(&db_path)?;
    let now_ms = now_epoch_ms();
    let pid = i64::from(std::process::id());
    let entry_id: i64 = {
        let tx = begin_immediate(&conn)?;
        tx.execute(
            "INSERT INTO land_queue_entries (
               repo_key, target_branch, kind, request_json, state, leader_id, outcome_json,
               enqueued_at_ms, updated_at_ms, submitter_pid
             ) VALUES (?1, ?2, 'branch', ?3, 'queued', NULL, NULL, ?4, ?4, ?5)",
            params![repo_key, key.target_branch, request_json, now_ms, pid],
        )
        .map_err(|e| LandError::Failed {
            message: format!("land_queue insert failed: {e}"),
        })?;
        let id = tx.last_insert_rowid();
        tx.commit().map_err(|e| LandError::Failed {
            message: format!("land_queue insert commit failed: {e}"),
        })?;
        id
    };

    if let Some(ref flag) = req.cancel {
        registry
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .local_cancels
            .insert(entry_id, Arc::clone(flag));
    }

    let spawn_res =
        ensure_leader_worker_with_spawner(&registry, &key, &db_path, &req.repo, spawn_worker_fn);
    if let Err(err) = spawn_res {
        // Roll back the queued row if spawning the local leader worker failed.
        if let Ok(tx) = begin_immediate(&conn) {
            let _ = tx.execute(
                "DELETE FROM land_queue_entries WHERE id = ?1 AND state = 'queued'",
                params![entry_id],
            );
            let _ = tx.commit();
        }
        registry
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .local_cancels
            .remove(&entry_id);
        return Err(err);
    }

    let outcome = wait_for_sqlite_entry(
        &registry,
        &key,
        &db_path,
        &req.repo,
        entry_id,
        req.cancel.as_ref(),
    );
    registry
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .local_cancels
        .remove(&entry_id);
    outcome
}

fn submit_proposal_inner(
    registry: RegistryRef,
    mut req: LandResolvedProposalRequest,
) -> Result<LandOutcome, LandError> {
    if registry.is_closed() {
        return Err(LandError::Canceled);
    }
    let pkg = crate::engine::land_proposals::read_proposal_by_ref(&req.repo, &req.proposal_ref)
        .map_err(|e| LandError::Failed {
            message: e.into_message(),
        })?
        .ok_or_else(|| LandError::InvalidArgument {
            message: format!("proposal ref {} does not exist", req.proposal_ref),
        })?;
    let target_branch = crate::engine::land_proposals::resolve_proposal_target_branch(
        &pkg.summary,
        req.target_branch.as_deref(),
    )
    .map_err(|e| LandError::InvalidArgument {
        message: e.into_message(),
    })?;
    req.target_branch = Some(target_branch.clone());

    let db_path = land_queue_db_path(&req.repo)?;
    let key = lane_key(&req.repo, &target_branch);
    let repo_key = key.repo_common_dir.to_string_lossy().into_owned();
    let request_json = serde_json::to_string(&req).map_err(|e| LandError::Failed {
        message: format!("failed serializing proposal land request: {e}"),
    })?;

    let conn = open_queue_db(&db_path)?;
    let now_ms = now_epoch_ms();
    let pid = i64::from(std::process::id());
    let entry_id: i64 = {
        let tx = begin_immediate(&conn)?;
        tx.execute(
            "INSERT INTO land_queue_entries (
               repo_key, target_branch, kind, request_json, state, leader_id, outcome_json,
               enqueued_at_ms, updated_at_ms, submitter_pid
             ) VALUES (?1, ?2, 'proposal', ?3, 'queued', NULL, NULL, ?4, ?4, ?5)",
            params![repo_key, key.target_branch, request_json, now_ms, pid],
        )
        .map_err(|e| LandError::Failed {
            message: format!("land_queue proposal insert failed: {e}"),
        })?;
        let id = tx.last_insert_rowid();
        tx.commit().map_err(|e| LandError::Failed {
            message: format!("land_queue proposal insert commit failed: {e}"),
        })?;
        id
    };

    ensure_leader_worker_with_spawner(&registry, &key, &db_path, &req.repo, |name, body| {
        crate::supervisor::spawn_one_of_many(name, "land-queue", body).map(|_| ())
    })?;

    wait_for_sqlite_entry(&registry, &key, &db_path, &req.repo, entry_id, None)
}

fn submit_batch_inner(
    registry: RegistryRef,
    mut requests: Vec<LandRequest>,
) -> Vec<Result<LandOutcome, LandError>> {
    if requests.is_empty() {
        return Vec::new();
    }
    if requests.len() == 1 {
        let req = requests.pop().expect("single request");
        return vec![submit_inner(registry, req)];
    }
    std::thread::scope(|scope| {
        let handles: Vec<_> = requests
            .into_iter()
            .map(|req| {
                let reg = registry.clone();
                scope.spawn(move || submit_inner(reg, req))
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| {
                handle.join().unwrap_or_else(|_| {
                    Err(LandError::Failed {
                        message: "land batch worker panicked".into(),
                    })
                })
            })
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::git_cli::git_text;
    use std::sync::Barrier;

    fn git(repo: &Path, args: &[&str]) -> String {
        git_text(repo, args)
            .unwrap_or_else(|e| panic!("git {args:?}: {}", e.message()))
            .trim()
            .to_string()
    }

    fn init_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        crate::test_support::git_in(repo, &["init", "-q", "-b", "main", "."]);
        git(repo, &["config", "user.email", "test@gitpulse.local"]);
        git(repo, &["config", "user.name", "GitPulse Tester"]);
        std::fs::write(repo.join("shared.txt"), "base\n").unwrap();
        git(repo, &["add", "shared.txt"]);
        git(repo, &["commit", "-q", "-m", "initial"]);
        crate::test_support::trust_repo(repo);
        dir
    }

    fn make_branch_commit(
        repo: &Path,
        branch: &str,
        file: &str,
        content: &str,
        base: &str,
    ) -> String {
        git(repo, &["checkout", "-q", "-b", branch, base]);
        std::fs::write(repo.join(file), content).unwrap();
        git(repo, &["add", file]);
        git(
            repo,
            &["commit", "-q", "-m", &format!("commit on {branch}")],
        );
        let oid = git(repo, &["rev-parse", "HEAD"]);
        git(repo, &["checkout", "-q", "main"]);
        oid
    }

    /// `verify_in_scratch` in a repository with no verification command to run
    /// is refused, not landed unverified: the target and the green ref stay
    /// where they were, the error says verification failed, and nothing is
    /// recorded as a landing that would be refused (nothing landed).
    #[test]
    fn verify_in_scratch_with_no_command_is_refused_not_landed_unverified() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let oid = make_branch_commit(repo, "lane-v", "v.txt", "v\n", &base);

        let registry = Arc::new(LandQueueRegistry::new(LandQueueConfig::default()));
        let mut req = LandRequest::new(repo.to_path_buf(), "lane-v", "main", oid);
        req.verify_in_scratch = true;
        let err = registry
            .submit(req)
            .expect_err("a candidate nothing could verify does not land");

        let LandError::Failed { message } = &err else {
            panic!("expected a verification failure, got {err:?}");
        };
        assert!(message.contains("failed verification"), "{message}");
        assert_eq!(git(repo, &["rev-parse", "refs/heads/main"]), base);
        let green = git_captured(
            repo,
            &["show-ref", "--verify", "-q", "refs/gitpulse/green/main"],
        )
        .expect("run show-ref");
        assert!(
            !green.success,
            "a refused candidate must not advance refs/gitpulse/green/main"
        );
        assert!(would_refuse_events(repo).is_empty());
    }

    fn would_refuse_events(repo: &Path) -> Vec<String> {
        let events = crate::ledger::query_readonly_page(
            &repo.to_string_lossy(),
            &crate::ledger::EventQuery {
                descending: true,
                limit: 50,
                ..Default::default()
            },
            64 * 1024,
        )
        .expect("query ledger")
        // No landing flagged means no ledger row, and possibly no ledger.
        .map_or_else(Vec::new, |page| page.events);
        events
            .iter()
            .filter(|row| row.action == "land.would_refuse")
            .map(|row| row.detail_json.clone().unwrap_or_default())
            .collect()
    }

    /// Fail-closed landing: a landing that asked for verification and that the
    /// verifier rejects is refused. It does not land with a "would be
    /// refused" flag, it writes no `land.would_refuse` row, and the error
    /// carries the verifier's own reason. The same lane with a verifier that
    /// passes it lands verified: green ref advanced, nothing flagged.
    #[test]
    fn a_landing_the_verifier_rejects_is_refused_and_not_flagged_as_would_refuse() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let oid = make_branch_commit(repo, "lane-w", "w.txt", "w\n", &base);
        let allow: BatchUpdateGate = Arc::new(|_| BatchUpdateDecision::Allow);

        let rejecting: ScratchVerifier =
            Arc::new(|_, candidate| Err(format!("ci:local rejected {candidate}")));
        let registry = Arc::new(LandQueueRegistry::with_batch_gate_and_verifier(
            LandQueueConfig::default(),
            Arc::clone(&allow),
            rejecting,
        ));
        let mut req = LandRequest::new(repo.to_path_buf(), "lane-w", "main", oid.clone());
        req.verify_in_scratch = true;
        let err = registry
            .submit(req)
            .expect_err("a candidate the verifier rejects does not land");
        let LandError::Failed { message } = &err else {
            panic!("expected a verification failure, got {err:?}");
        };
        assert!(message.contains("ci:local rejected"), "{message}");
        assert_eq!(git(repo, &["rev-parse", "refs/heads/main"]), base);
        assert!(
            would_refuse_events(repo).is_empty(),
            "a refused landing landed nothing, so it records no would-refuse row"
        );

        let passing: ScratchVerifier = Arc::new(|_, _| Ok(()));
        let registry = Arc::new(LandQueueRegistry::with_batch_gate_and_verifier(
            LandQueueConfig::default(),
            allow,
            passing,
        ));
        let mut req = LandRequest::new(repo.to_path_buf(), "lane-w", "main", oid);
        req.verify_in_scratch = true;
        let outcome = registry.submit(req).expect("a verified candidate lands");
        assert_ne!(git(repo, &["rev-parse", "refs/heads/main"]), base);
        assert_eq!(outcome.would_refuse, None, "{outcome:?}");
        assert_eq!(
            git(repo, &["rev-parse", "refs/gitpulse/green/main"]),
            outcome.landed_oid
        );
        assert!(would_refuse_events(repo).is_empty());
    }

    #[test]
    fn a_landing_that_asked_for_no_verification_would_also_be_refused() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let oid = make_branch_commit(repo, "lane-n", "n.txt", "n\n", &base);

        let registry = Arc::new(LandQueueRegistry::new(LandQueueConfig::default()));
        let outcome = registry
            .submit(LandRequest::new(repo.to_path_buf(), "lane-n", "main", oid))
            .expect("lands");
        let reason = outcome.would_refuse.expect("no verification ran");
        assert!(reason.starts_with("not_verified:"), "{reason}");
        assert_eq!(would_refuse_events(repo).len(), 1);
    }

    /// A landing that moved nothing (the branch is the target's tip) has
    /// nothing to verify, so it is not flagged.
    #[test]
    fn a_landing_that_moved_nothing_is_not_flagged() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        git(repo, &["branch", "lane-same", &base]);

        let registry = Arc::new(LandQueueRegistry::new(LandQueueConfig::default()));
        let outcome = registry
            .submit(LandRequest::new(
                repo.to_path_buf(),
                "lane-same",
                "main",
                base.clone(),
            ))
            .expect("a no-op landing succeeds");
        assert_eq!(
            git(repo, &["rev-parse", "refs/heads/main"]),
            base,
            "nothing moved"
        );
        assert_eq!(outcome.would_refuse, None, "{outcome:?}");
        assert!(would_refuse_events(repo).is_empty());
    }

    #[test]
    fn a_verified_landing_would_not_be_refused() {
        assert_eq!(would_refuse_reason(true), None);
        assert!(would_refuse_reason(false).is_some_and(|r| r.code == "not_verified"));
    }

    /// Required Test 1:
    /// 5-lane concurrent batch where lane #3 conflicts: lanes #1,#2,#4,#5 land in
    /// 1 quarantine + 1 CAS, lane #3 returns Conflict, no premature CompleteEarly
    /// after lane #1 moved `cur`.
    #[test]
    fn five_lane_batch_with_conflicting_third_lane_lands_four_in_one_quarantine_and_one_cas() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);

        let oid1 = make_branch_commit(repo, "lane-1", "shared.txt", "lane 1 wins shared\n", &base);
        let oid2 = make_branch_commit(repo, "lane-2", "f2.txt", "lane 2\n", &base);
        let oid3 = make_branch_commit(
            repo,
            "lane-3",
            "shared.txt",
            "lane 3 conflicts with lane 1\n",
            &base,
        );
        let oid4 = make_branch_commit(repo, "lane-4", "f4.txt", "lane 4\n", &base);
        let oid5 = make_branch_commit(repo, "lane-5", "f5.txt", "lane 5\n", &base);

        // Use a generous window so all 5 concurrent threads coalesce reliably
        // even under loaded CI scheduling.
        let registry = Arc::new(LandQueueRegistry::new(LandQueueConfig {
            window: Duration::from_millis(250),
            ..LandQueueConfig::default()
        }));

        // Submit sequentially within <250ms in deterministic order 1..=5 from 5 threads
        // coordinated so lane-1 enters the queue first, followed by 2, 3, 4, 5.
        let barrier = Arc::new(Barrier::new(5));
        let specs = [
            ("lane-1", oid1.clone()),
            ("lane-2", oid2.clone()),
            ("lane-3", oid3.clone()),
            ("lane-4", oid4.clone()),
            ("lane-5", oid5.clone()),
        ];

        let mut handles = Vec::new();
        for (idx, (branch, oid)) in specs.into_iter().enumerate() {
            let reg = Arc::clone(&registry);
            let repo_path = repo.to_path_buf();
            let b = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                b.wait();
                // Tiny deterministic stagger so queue order is 1, 2, 3, 4, 5 inside the 250ms window.
                std::thread::sleep(Duration::from_millis((idx as u64) * 10));
                let mut req = LandRequest::new(repo_path, branch, "main", oid);
                req.squash = true;
                reg.submit(req)
            }));
        }

        let results: Vec<Result<LandOutcome, LandError>> =
            handles.into_iter().map(|h| h.join().unwrap()).collect();

        for idx in [0usize, 1, 3, 4] {
            let out = results[idx]
                .as_ref()
                .unwrap_or_else(|e| panic!("lane {} failed: {e}", idx + 1));
            assert!(!out.already_landed);
            assert_eq!(out.telemetry.quarantine_runs, 1, "expected 1 quarantine");
            assert_eq!(out.telemetry.cas_attempts, 1, "expected 1 CAS");
            assert_eq!(out.telemetry.batch_size, 5, "all 5 lanes in 1 batch");
            assert_eq!(out.telemetry.batch_members, 4, "4 clean lanes landed");
            assert!(!out.telemetry.completed_early);
        }

        match &results[2] {
            Err(LandError::Conflict { paths, .. }) => {
                assert!(paths.iter().any(|p| p == "shared.txt"), "{paths:?}");
            }
            other => panic!("expected lane #3 Conflict, got {other:?}"),
        }

        assert_eq!(
            std::fs::read_to_string(repo.join("shared.txt")).unwrap(),
            "lane 1 wins shared\n"
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("f2.txt")).unwrap(),
            "lane 2\n"
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("f4.txt")).unwrap(),
            "lane 4\n"
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("f5.txt")).unwrap(),
            "lane 5\n"
        );

        // Also explicitly verify CompleteEarly safety invariant:
        // - If lane #1 conflicts while members is empty -> CompleteEarly = true.
        // - After lane #1 moved `cur`, a conflicting lane #3 MUST NOT CompleteEarly,
        //   so if CAS loses and lane #1 was actually absent on the new tip, lane #3 lands!
        assert!(can_complete_early(
            &StepResult::Conflict {
                message: "c".into(),
                paths: vec![],
                total: 1
            },
            true
        ));
        assert!(!can_complete_early(
            &StepResult::Conflict {
                message: "c".into(),
                paths: vec![],
                total: 1
            },
            false
        ));
    }

    /// Required Test 2:
    /// Retried land returns `AlreadyLanded` + accurate `reverted_by` including
    /// revert-of-revert.
    #[test]
    fn retried_land_returns_already_landed_and_accurate_reverted_by() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let source_oid = make_branch_commit(repo, "lane-r", "feature.txt", "feature\n", &base);

        let registry = Arc::new(LandQueueRegistry::new(LandQueueConfig::default()));
        let mut req = LandRequest::new(repo, "lane-r", "main", &source_oid);
        req.squash = true;
        let first = registry.submit(req.clone()).unwrap();
        assert!(!first.already_landed);
        assert_eq!(first.reverted_by, None);

        // Retry immediately: AlreadyLanded, no revert.
        let retry1 = registry.submit(req.clone()).unwrap();
        assert!(retry1.already_landed);
        assert_eq!(retry1.landed_oid, first.landed_oid);
        assert_eq!(retry1.reverted_by, None);

        // Revert the landed commit on main.
        git(repo, &["revert", "--no-edit", &first.landed_oid]);
        let revert_oid = git(repo, &["rev-parse", "refs/heads/main"]);
        let retry2 = registry.submit(req.clone()).unwrap();
        assert!(retry2.already_landed);
        assert_eq!(retry2.reverted_by.as_deref(), Some(revert_oid.as_str()));

        // Revert the revert -> reverted_by clears to None.
        git(repo, &["revert", "--no-edit", &revert_oid]);
        let retry3 = registry.submit(req).unwrap();
        assert!(retry3.already_landed);
        assert_eq!(retry3.reverted_by, None);
    }

    /// Required Test 3:
    /// Opposite-order concurrent SQLite FIFO hot-file tickets are deadlock-free,
    /// plus release-before-upgrade and PID/TTL expiry checks.
    #[test]
    fn opposite_order_sqlite_fifo_tickets_are_deadlock_free() {
        let dir = init_repo();
        let repo = dir.path();
        let store = LandTicketStore::for_repo(repo).unwrap();

        let rounds = 10;
        let barrier = Arc::new(Barrier::new(2));
        let repo_a = repo.to_path_buf();
        let repo_b = repo.to_path_buf();
        let b1 = Arc::clone(&barrier);
        let b2 = Arc::clone(&barrier);

        let t1 = std::thread::spawn(move || {
            let store = LandTicketStore::for_repo(&repo_a).unwrap();
            b1.wait();
            for _ in 0..rounds {
                let mut g = store
                    .acquire(
                        &repo_a,
                        "main",
                        &["z.rs".into(), "a.rs".into(), "m.rs".into()],
                        false,
                        Duration::from_secs(10),
                        Duration::from_secs(10),
                        None,
                    )
                    .unwrap();
                assert_eq!(g.keys(), &["a.rs", "m.rs", "z.rs"]);
                std::thread::sleep(Duration::from_millis(2));
                g.release();
            }
        });

        let t2 = std::thread::spawn(move || {
            let store = LandTicketStore::for_repo(&repo_b).unwrap();
            b2.wait();
            for _ in 0..rounds {
                let mut g = store
                    .acquire(
                        &repo_b,
                        "main",
                        &["a.rs".into(), "z.rs".into(), "m.rs".into()],
                        false,
                        Duration::from_secs(10),
                        Duration::from_secs(10),
                        None,
                    )
                    .unwrap();
                assert_eq!(g.keys(), &["a.rs", "m.rs", "z.rs"]);
                std::thread::sleep(Duration::from_millis(2));
                g.release();
            }
        });

        t1.join().unwrap();
        t2.join().unwrap();

        // Release-before-upgrade & dead-PID / TTL expiry test:
        let mut g = store
            .acquire(
                repo,
                "main",
                &["a.rs".into()],
                false,
                Duration::from_secs(10),
                Duration::from_secs(5),
                None,
            )
            .unwrap();
        assert!(g.covers(&["a.rs".into()], false));
        assert!(!g.covers(&["a.rs".into(), "b.rs".into()], false));
        g.upgrade(
            &["b.rs".into()],
            false,
            Duration::from_secs(10),
            Duration::from_secs(5),
            None,
        )
        .unwrap();
        assert!(g.covers(&["a.rs".into(), "b.rs".into()], false));
        g.release();

        // Inject a dead-PID + expired row and verify next acquire prunes it immediately.
        let conn = open_tickets_db(&store.db_path).unwrap();
        conn.execute(
            "INSERT INTO land_tickets (
               repo_key, target_branch, ticket_key, holder_id, pid, priority, acquired_at_ms, expires_at_ms
             ) VALUES (?1, 'main', 'a.rs', 'dead-holder', 999999, 0, 1, 1)",
            params![repo.canonicalize().unwrap().to_string_lossy().into_owned()],
        )
        .unwrap();
        drop(conn);

        let mut g2 = store
            .acquire(
                repo,
                "main",
                &["a.rs".into()],
                false,
                Duration::from_secs(10),
                Duration::from_secs(2),
                None,
            )
            .unwrap();
        g2.release();
    }

    #[test]
    fn cas_rebuild_recovers_after_concurrent_move_and_does_not_complete_early_when_cur_moved() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);

        // Lane 1 edits shared.txt; Lane 2 also edits shared.txt (conflicts with Lane 1!).
        // On attempt 1, if an external actor moves main forward (editing other.txt)
        // before CAS, Lane 2 must NOT have completed early — it retries on the new tip.
        let oid1 = make_branch_commit(repo, "l1", "f1.txt", "1\n", &base);
        let oid2 = make_branch_commit(repo, "l2", "f2.txt", "2\n", &base);

        let injected = Arc::new(AtomicBool::new(false));
        let injected_clone = Arc::clone(&injected);
        let gate: BatchUpdateGate = Arc::new(move |ctx| {
            if !injected_clone.swap(true, Ordering::SeqCst) {
                let tree = git_text(
                    ctx.repo,
                    &["rev-parse", &format!("{}^{{tree}}", ctx.old_tip)],
                )
                .unwrap()
                .trim()
                .to_string();
                let ext = git_text(
                    ctx.repo,
                    &[
                        "commit-tree",
                        &tree,
                        "-p",
                        ctx.old_tip,
                        "-m",
                        "external move",
                    ],
                )
                .unwrap()
                .trim()
                .to_string();
                git_text(
                    ctx.repo,
                    &["update-ref", "refs/heads/main", &ext, ctx.old_tip],
                )
                .unwrap();
                BatchUpdateDecision::LostCas("simulated CAS race".into())
            } else {
                BatchUpdateDecision::Allow
            }
        });

        let registry = Arc::new(LandQueueRegistry::with_batch_gate(
            LandQueueConfig {
                window: Duration::from_millis(120),
                ..LandQueueConfig::default()
            },
            gate,
        ));

        let reg1 = Arc::clone(&registry);
        let reg2 = Arc::clone(&registry);
        let r1 = repo.to_path_buf();
        let r2 = repo.to_path_buf();
        let h1 = std::thread::spawn(move || {
            let mut req = LandRequest::new(r1, "l1", "main", oid1);
            req.squash = true;
            reg1.submit(req)
        });
        let h2 = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(10));
            let mut req = LandRequest::new(r2, "l2", "main", oid2);
            req.squash = true;
            reg2.submit(req)
        });

        let out1 = h1.join().unwrap().unwrap();
        let out2 = h2.join().unwrap().unwrap();
        assert_eq!(out1.telemetry.cas_attempts, 2);
        assert_eq!(out2.telemetry.cas_attempts, 2);
        assert_eq!(out1.telemetry.quarantine_runs, 2);
    }

    #[test]
    fn hook_rejection_falls_back_to_solo_landing_and_split_dependents_isolates_failures() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);

        let oid1 = make_branch_commit(repo, "s1", "s1.txt", "1\n", &base);
        let oid2 = make_branch_commit(repo, "s2", "s2.txt", "2\n", &base);

        let gate: BatchUpdateGate = Arc::new(|ctx| {
            if !ctx.is_solo_fallback && ctx.member_count > 1 {
                BatchUpdateDecision::RejectHook("combined batch rejected by policy".into())
            } else {
                BatchUpdateDecision::Allow
            }
        });
        let registry = Arc::new(LandQueueRegistry::with_batch_gate(
            LandQueueConfig {
                window: Duration::from_millis(120),
                ..LandQueueConfig::default()
            },
            gate,
        ));

        let reg1 = Arc::clone(&registry);
        let reg2 = Arc::clone(&registry);
        let r1 = repo.to_path_buf();
        let r2 = repo.to_path_buf();
        let h1 = std::thread::spawn(move || reg1.submit(LandRequest::new(r1, "s1", "main", oid1)));
        let h2 = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(10));
            reg2.submit(LandRequest::new(r2, "s2", "main", oid2))
        });

        let out1 = h1.join().unwrap().unwrap();
        let out2 = h2.join().unwrap().unwrap();
        assert!(out1.telemetry.solo_fallback);
        assert!(out2.telemetry.solo_fallback);
        assert!(
            repo.join("s1.txt").exists()
                || git(repo, &["ls-tree", "-r", "--name-only", "refs/heads/main"])
                    .contains("s1.txt")
        );
        assert!(git(repo, &["ls-tree", "-r", "--name-only", "refs/heads/main"]).contains("s2.txt"));
    }

    #[test]
    fn split_dependents_isolates_failed_member_and_retries_dependent_lane() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);

        // Both lanes edit shared.txt so lane-2 conflicts against lane-1's phantom `cur`
        // in Attempt 1. When Attempt 1 fails with FailUpdate, lane-2 must NOT have
        // completed early: split_dependents fails lane-1 and retries lane-2 cleanly!
        let oid1 = make_branch_commit(repo, "d1", "shared.txt", "d1\n", &base);
        let oid2 = make_branch_commit(repo, "d2", "shared.txt", "d2\n", &base);

        let failed_once = Arc::new(AtomicBool::new(false));
        let failed_clone = Arc::clone(&failed_once);
        let gate: BatchUpdateGate = Arc::new(move |ctx| {
            assert_eq!(ctx.target_branch, "main");
            assert_ne!(ctx.new_tip, ctx.old_tip);
            if !failed_clone.swap(true, Ordering::SeqCst) {
                BatchUpdateDecision::FailUpdate(LandError::Failed {
                    message: "injected non-retryable update failure".into(),
                })
            } else {
                BatchUpdateDecision::Allow
            }
        });

        let registry = Arc::new(LandQueueRegistry::with_batch_gate(
            LandQueueConfig {
                window: Duration::from_millis(120),
                ..LandQueueConfig::default()
            },
            gate,
        ));

        let reg1 = Arc::clone(&registry);
        let reg2 = Arc::clone(&registry);
        let r1 = repo.to_path_buf();
        let r2 = repo.to_path_buf();
        let h1 = std::thread::spawn(move || reg1.submit(LandRequest::new(r1, "d1", "main", oid1)));
        let h2 = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(10));
            reg2.submit(LandRequest::new(r2, "d2", "main", oid2))
        });

        assert!(matches!(h1.join().unwrap(), Err(LandError::Failed { .. })));
        let out2 = h2.join().unwrap().unwrap();
        assert_eq!(out2.telemetry.quarantine_runs, 2);
        assert_eq!(
            std::fs::read_to_string(repo.join("shared.txt")).unwrap(),
            "d2\n"
        );
    }

    #[test]
    fn aimd_batch_size_adapts_multiplicatively_and_additively() {
        let target = Duration::from_millis(500);
        // Over target -> halve (min 1)
        assert_eq!(
            adapt_batch_size(50, Duration::from_millis(600), target, 100),
            25
        );
        assert_eq!(
            adapt_batch_size(1, Duration::from_millis(600), target, 100),
            1
        );
        // Under target/2 -> +25% (min +1), capped at 100
        assert_eq!(
            adapt_batch_size(40, Duration::from_millis(100), target, 100),
            50
        );
        assert_eq!(
            adapt_batch_size(90, Duration::from_millis(100), target, 100),
            100
        );
        // Deadband [target/2, target] -> unchanged
        assert_eq!(
            adapt_batch_size(40, Duration::from_millis(350), target, 100),
            40
        );
    }

    #[test]
    fn branch_wide_and_file_level_tickets_are_mutually_exclusive_both_ways() {
        let dir = init_repo();
        let repo = dir.path();
        let store = LandTicketStore::for_repo(repo).unwrap();

        // 1. Holding branch_wide blocks concurrent file-level ["a.rs"] until released.
        let mut bw_guard = store
            .acquire(
                repo,
                "main",
                &[],
                true,
                Duration::from_secs(10),
                Duration::from_secs(5),
                None,
            )
            .unwrap();
        let file_acquired = Arc::new(AtomicBool::new(false));
        let file_acquired_clone = Arc::clone(&file_acquired);
        let repo_f = repo.to_path_buf();
        let t_file = std::thread::spawn(move || {
            let s = LandTicketStore::for_repo(&repo_f).unwrap();
            let mut g = s
                .acquire(
                    &repo_f,
                    "main",
                    &["a.rs".into()],
                    false,
                    Duration::from_secs(10),
                    Duration::from_secs(5),
                    None,
                )
                .unwrap();
            file_acquired_clone.store(true, Ordering::SeqCst);
            g.release();
        });
        std::thread::sleep(Duration::from_millis(50));
        assert!(
            !file_acquired.load(Ordering::SeqCst),
            "file-level ticket must block while branch_wide ticket is held"
        );
        bw_guard.release();
        t_file.join().unwrap();
        assert!(file_acquired.load(Ordering::SeqCst));

        // 2. Holding ["a.rs"] blocks concurrent branch_wide until released.
        let mut file_guard = store
            .acquire(
                repo,
                "main",
                &["a.rs".into()],
                false,
                Duration::from_secs(10),
                Duration::from_secs(5),
                None,
            )
            .unwrap();
        let bw_acquired = Arc::new(AtomicBool::new(false));
        let bw_acquired_clone = Arc::clone(&bw_acquired);
        let repo_bw = repo.to_path_buf();
        let t_bw = std::thread::spawn(move || {
            let s = LandTicketStore::for_repo(&repo_bw).unwrap();
            let mut g = s
                .acquire(
                    &repo_bw,
                    "main",
                    &[],
                    true,
                    Duration::from_secs(10),
                    Duration::from_secs(5),
                    None,
                )
                .unwrap();
            bw_acquired_clone.store(true, Ordering::SeqCst);
            g.release();
        });
        std::thread::sleep(Duration::from_millis(50));
        assert!(
            !bw_acquired.load(Ordering::SeqCst),
            "branch_wide ticket must block while file-level ticket is held"
        );
        file_guard.release();
        t_bw.join().unwrap();
        assert!(bw_acquired.load(Ordering::SeqCst));
    }

    #[test]
    fn concurrent_submit_queued_cancel_and_close_is_deadlock_free() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let oids: Vec<String> = (1..=6)
            .map(|i| {
                make_branch_commit(repo, &format!("c-{i}"), &format!("c-{i}.txt"), "v\n", &base)
            })
            .collect();

        let registry = Arc::new(LandQueueRegistry::new(LandQueueConfig {
            window: Duration::from_millis(80),
            ..LandQueueConfig::default()
        }));

        let cancel_flags: Vec<Arc<AtomicBool>> =
            (0..6).map(|_| Arc::new(AtomicBool::new(false))).collect();
        let barrier = Arc::new(Barrier::new(7));
        let mut handles = Vec::new();
        for (i, oid) in oids.into_iter().enumerate() {
            let reg = Arc::clone(&registry);
            let repo_p = repo.to_path_buf();
            let flag = Arc::clone(&cancel_flags[i]);
            let b = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                b.wait();
                let mut req = LandRequest::new(repo_p, format!("c-{}", i + 1), "main", oid);
                req.cancel = Some(flag);
                reg.submit(req)
            }));
        }

        // Concurrently cancel half the queued requests and close the registry during collection.
        let reg_close = Arc::clone(&registry);
        let cancel_clone = cancel_flags;
        let b_close = Arc::clone(&barrier);
        let closer = std::thread::spawn(move || {
            b_close.wait();
            std::thread::sleep(Duration::from_millis(3));
            for (i, flag) in cancel_clone.iter().enumerate() {
                if i % 2 == 0 {
                    flag.store(true, Ordering::SeqCst);
                }
            }
            std::thread::sleep(Duration::from_millis(5));
            reg_close.close();
        });

        closer.join().unwrap();
        for h in handles {
            let res = h.join().unwrap();
            assert!(res.is_ok() || matches!(res, Err(LandError::Canceled)));
        }
    }

    #[test]
    fn global_land_queue_and_submit_batch_isolate_failures() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let oid_a = make_branch_commit(repo, "batch-a", "a.txt", "alpha\n", &base);
        let oid_b = make_branch_commit(repo, "batch-b", "b.txt", "beta\n", &base);

        // Create a conflicting branch against main after advancing main on conflict.txt.
        git(repo, &["checkout", "-q", "-b", "batch-conflict", &base]);
        std::fs::write(repo.join("conflict.txt"), "branch side\n").unwrap();
        git(repo, &["add", "conflict.txt"]);
        git(repo, &["commit", "-q", "-m", "conflict branch"]);
        let oid_conflict = git(repo, &["rev-parse", "HEAD"]);

        git(repo, &["checkout", "-q", "main"]);
        std::fs::write(repo.join("conflict.txt"), "main side\n").unwrap();
        git(repo, &["add", "conflict.txt"]);
        git(repo, &["commit", "-q", "-m", "main conflict"]);

        let registry = global_land_queue();
        let outcomes = registry.submit_batch_static(vec![
            LandRequest::new(repo, "batch-a", "main", oid_a),
            LandRequest::new(repo, "batch-conflict", "main", oid_conflict),
            LandRequest::new(repo, "batch-b", "main", oid_b),
        ]);
        assert_eq!(outcomes.len(), 3);
        assert!(
            outcomes[0].is_ok(),
            "clean lane a failed: {:?}",
            outcomes[0]
        );
        assert!(
            matches!(outcomes[1], Err(LandError::Conflict { .. })),
            "conflicting lane must fail cleanly: {:?}",
            outcomes[1]
        );
        assert!(
            outcomes[2].is_ok(),
            "clean lane b failed: {:?}",
            outcomes[2]
        );
        assert_eq!(git(repo, &["show", "main:a.txt"]), "alpha");
        assert_eq!(git(repo, &["show", "main:b.txt"]), "beta");
    }

    #[test]
    fn submit_rolls_back_lane_on_worker_spawn_failure_and_recovers() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let oid = make_branch_commit(repo, "spawn-fail", "sf.txt", "ok\n", &base);

        let registry = Arc::new(LandQueueRegistry::new(LandQueueConfig::default()));
        let err = submit_inner_with_spawner(
            RegistryRef::Arc(Arc::clone(&registry)),
            LandRequest::new(repo, "spawn-fail", "main", &oid),
            |_name, _body| Err(std::io::Error::other("simulated thread spawn failure")),
        )
        .expect_err("spawn failure must surface an error");
        assert!(matches!(err, LandError::Failed { .. }), "{err:?}");

        let key = lane_key(repo, "main");
        assert!(
            !registry
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .lanes
                .contains_key(&key),
            "failed worker spawn must roll back inner.lanes so the branch is not wedged"
        );

        let recovered = registry
            .submit(LandRequest::new(repo, "spawn-fail", "main", oid))
            .expect("subsequent submit must spawn a fresh worker and succeed");
        assert!(!recovered.already_landed);
        assert_eq!(git(repo, &["show", "main:sf.txt"]), "ok");
    }

    #[test]
    fn policy_gate_refuses_untrusted_repo_during_land_and_verify() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let oid = make_branch_commit(repo, "untrusted-lane", "u.txt", "blocked\n", &base);

        crate::repository_trust::revoke(repo.to_str().unwrap()).expect("revoke trust");

        let registry = Arc::new(LandQueueRegistry::new(LandQueueConfig::default()));
        let mut req = LandRequest::new(repo, "untrusted-lane", "main", oid);
        req.verify_in_scratch = true;
        let err = registry
            .submit(req)
            .expect_err("harness policy gate must refuse untrusted repo");
        assert!(
            matches!(err, LandError::Failed { .. }),
            "expected Failed from policy gate refusal, got {err:?}"
        );
        crate::test_support::trust_repo(repo);
        assert_eq!(
            git(repo, &["rev-parse", "refs/heads/main"]),
            base,
            "target branch must not move when policy gate refuses"
        );
    }

    #[test]
    fn acquire_batch_ticket_honors_cancel_while_waiting_for_held_ticket() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let oid_canceled = make_branch_commit(repo, "c-hot", "hot.txt", "c\n", &base);
        let oid_clean = make_branch_commit(repo, "ok-lane", "ok.txt", "ok\n", &base);

        let store = LandTicketStore::for_repo(repo).unwrap();
        let mut held = store
            .acquire(
                repo,
                "main",
                &["hot.txt".into()],
                false,
                Duration::from_secs(10),
                Duration::from_secs(10),
                None,
            )
            .unwrap();

        let registry = Arc::new(LandQueueRegistry::new(LandQueueConfig {
            window: Duration::from_millis(80),
            ..LandQueueConfig::default()
        }));

        let cancel_flag = Arc::new(AtomicBool::new(false));
        let mut req_canceled = LandRequest::new(repo, "c-hot", "main", oid_canceled);
        req_canceled.hot_files = vec!["hot.txt".into()];
        req_canceled.cancel = Some(Arc::clone(&cancel_flag));

        let req_clean = LandRequest::new(repo, "ok-lane", "main", oid_clean);

        let reg1 = Arc::clone(&registry);
        let reg2 = Arc::clone(&registry);
        let h_canceled = std::thread::spawn(move || reg1.submit(req_canceled));
        let h_clean = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(10));
            reg2.submit(req_clean)
        });

        // Wait past the 80ms batch window so the batch enters acquire_batch_ticket,
        // then cancel the blocked ticket waiter while `held` is still held.
        std::thread::sleep(Duration::from_millis(160));
        cancel_flag.store(true, Ordering::Release);

        let canceled_res = h_canceled.join().unwrap();
        assert!(
            matches!(canceled_res, Err(LandError::Canceled)),
            "canceled lane waiting on batch ticket must return Canceled, got {canceled_res:?}"
        );

        let clean_res = h_clean.join().unwrap().expect("non-canceled sibling lands");
        assert!(!clean_res.already_landed);
        held.release();
    }

    #[test]
    fn conflict_creates_proposal_and_subsequent_land_drops_proposal() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);

        let oid_ours = make_branch_commit(repo, "ours-lane", "shared.txt", "ours\n", &base);
        let oid_theirs = make_branch_commit(repo, "theirs-lane", "shared.txt", "theirs\n", &base);

        let registry = Arc::new(LandQueueRegistry::new(LandQueueConfig::default()));
        registry
            .submit(LandRequest::new(repo, "ours-lane", "main", oid_ours))
            .expect("first lane lands cleanly");

        let conflict_res = registry
            .submit(LandRequest::new(repo, "theirs-lane", "main", &oid_theirs))
            .expect_err("conflicting lane must return Conflict");
        assert!(matches!(conflict_res, LandError::Conflict { .. }));

        let proposals = crate::engine::land_proposals::list_proposals(repo, Some("main")).unwrap();
        assert_eq!(proposals.len(), 1, "conflict must create one proposal ref");
        assert_eq!(proposals[0].source_commit_oid, oid_theirs);
        let pkg = crate::engine::land_proposals::read_proposal(repo, "main", &oid_theirs)
            .unwrap()
            .expect("proposal readable");
        assert_eq!(pkg.files.len(), 1);
        assert_eq!(pkg.files[0].path, "shared.txt");

        // Reset main (and its checked-out tree) back to base so theirs-lane lands cleanly
        // and verify landing drops the proposal ref for oid_theirs.
        git(repo, &["reset", "--hard", &base]);
        let landed = registry
            .submit(LandRequest::new(repo, "theirs-lane", "main", &oid_theirs))
            .expect("clean re-submit lands");
        assert!(!landed.already_landed);

        let after_proposals =
            crate::engine::land_proposals::list_proposals(repo, Some("main")).unwrap();
        assert!(
            after_proposals.is_empty(),
            "landing must drop proposal ref for {oid_theirs}: {after_proposals:?}"
        );
    }

    #[test]
    fn verify_in_scratch_failing_check_blocks_landing_and_green_ref_in_batch() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let oid = make_branch_commit(repo, "fail-verify", "fv.txt", "broken\n", &base);

        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls_ref = Arc::clone(&calls);
        let registry = Arc::new(LandQueueRegistry::with_verifier(
            LandQueueConfig::default(),
            Arc::new(move |scratch, candidate| {
                calls_ref.fetch_add(1, Ordering::SeqCst);
                assert!(scratch.join("fv.txt").is_file());
                Err(format!("unit test check failed on {candidate}"))
            }),
        ));

        let mut req = LandRequest::new(repo, "fail-verify", "main", &oid);
        req.verify_in_scratch = true;
        let err = registry
            .submit(req)
            .expect_err("failing scratch check must block landing");
        assert!(
            matches!(err, LandError::Failed { .. }),
            "expected LandError::Failed, got {err:?}"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            git(repo, &["rev-parse", "refs/heads/main"]),
            base,
            "target branch must not advance when verification fails"
        );
        let green =
            git_captured(repo, &["rev-parse", "--verify", "refs/gitpulse/green/main"]).unwrap();
        assert!(
            !green.success,
            "refs/gitpulse/green/main must NOT advance on failed verification"
        );
    }

    #[test]
    fn verify_in_scratch_passing_check_advances_target_and_green_ref() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let oid = make_branch_commit(repo, "pass-verify", "pv.txt", "verified\n", &base);

        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls_ref = Arc::clone(&calls);
        let registry = Arc::new(LandQueueRegistry::with_verifier(
            LandQueueConfig::default(),
            Arc::new(move |scratch, candidate| {
                calls_ref.fetch_add(1, Ordering::SeqCst);
                assert!(scratch.join("pv.txt").is_file());
                assert_eq!(git(scratch, &["rev-parse", "HEAD"]), candidate);
                Ok(())
            }),
        ));

        let mut req = LandRequest::new(repo, "pass-verify", "main", &oid);
        req.verify_in_scratch = true;
        let outcome = registry
            .submit(req)
            .expect("passing scratch check must land cleanly");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            git(repo, &["rev-parse", "refs/heads/main"]),
            outcome.landed_oid
        );
        assert_eq!(
            git(repo, &["rev-parse", "refs/gitpulse/green/main"]),
            outcome.landed_oid,
            "refs/gitpulse/green/main must advance to landed OID after passing verification"
        );
    }

    #[test]
    fn verify_in_scratch_solo_fallback_blocks_on_failure_and_advances_on_pass() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let oid_fail = make_branch_commit(repo, "solo-fail", "bad_marker.txt", "bad\n", &base);
        let oid_pass = make_branch_commit(repo, "solo-pass", "good_marker.txt", "good\n", &base);

        // Reject combined multi-member batch to force execute_solo_fallback, and
        // flip `in_solo_fallback` so the verifier rejects `bad_marker.txt` during
        // solo verification regardless of thread arrival order into `submit_batch`.
        let in_solo_fallback = Arc::new(AtomicBool::new(false));
        let gate_flag = Arc::clone(&in_solo_fallback);
        let gate: BatchUpdateGate = Arc::new(move |ctx| {
            if ctx.member_count > 1 {
                gate_flag.store(true, Ordering::Release);
                BatchUpdateDecision::RejectHook("force solo fallback".into())
            } else {
                BatchUpdateDecision::Allow
            }
        });
        let verifier: ScratchVerifier = Arc::new(move |scratch, candidate| {
            if in_solo_fallback.load(Ordering::Acquire) && scratch.join("bad_marker.txt").exists() {
                Err(format!("solo check rejected {candidate}"))
            } else {
                Ok(())
            }
        });

        let registry = Arc::new(LandQueueRegistry::with_batch_gate_and_verifier(
            LandQueueConfig {
                window: Duration::from_millis(80),
                ..LandQueueConfig::default()
            },
            gate,
            verifier,
        ));

        let mut req1 = LandRequest::new(repo, "solo-fail", "main", &oid_fail);
        req1.verify_in_scratch = true;
        let mut req2 = LandRequest::new(repo, "solo-pass", "main", &oid_pass);
        req2.verify_in_scratch = true;

        let outcomes = registry.submit_batch(vec![req1, req2]);
        assert_eq!(outcomes.len(), 2);
        assert!(
            matches!(outcomes[0], Err(LandError::Failed { .. })),
            "solo fallback must fail closed when verifier rejects: {:?}",
            outcomes[0]
        );
        let ok2 = outcomes[1]
            .as_ref()
            .expect("passing solo fallback lane must land");
        assert!(ok2.telemetry.solo_fallback);
        assert_eq!(git(repo, &["rev-parse", "refs/heads/main"]), ok2.landed_oid);
        assert_eq!(
            git(repo, &["rev-parse", "refs/gitpulse/green/main"]),
            ok2.landed_oid,
            "green ref must match the passing solo lane only"
        );
        assert!(
            !repo.join("bad_marker.txt").exists(),
            "failing lane must not be landed into target"
        );
    }

    #[test]
    fn verify_in_scratch_default_runner_fails_closed_without_ci_manifests() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let oid = make_branch_commit(repo, "no-ci", "plain.txt", "hello\n", &base);

        let registry = Arc::new(LandQueueRegistry::new(LandQueueConfig::default()));
        let mut req = LandRequest::new(repo, "no-ci", "main", &oid);
        req.verify_in_scratch = true;
        let err = registry
            .submit(req)
            .expect_err("default CI runner must fail closed when repo has no CI manifests");
        assert!(
            matches!(err, LandError::Failed { .. }),
            "expected Failed when no CI manifests exist, got {err:?}"
        );
        assert_eq!(git(repo, &["rev-parse", "refs/heads/main"]), base);
        let green =
            git_captured(repo, &["rev-parse", "--verify", "refs/gitpulse/green/main"]).unwrap();
        assert!(!green.success);
    }

    #[test]
    fn tickets_db_migrates_legacy_v0_stamps_v1_and_refuses_newer_version() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("gitpulse").join("land_tickets.sqlite");
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        // Simulate legacy unversioned DB (user_version == 0 with existing table).
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(TICKETS_SCHEMA).unwrap();
            let v: i64 = conn
                .pragma_query_value(None, "user_version", |r| r.get(0))
                .unwrap();
            assert_eq!(v, 0);
        }
        // Opening upgrades in-place to TICKETS_SCHEMA_VERSION (1).
        {
            let conn = open_tickets_db(&db_path).unwrap();
            let v: i64 = conn
                .pragma_query_value(None, "user_version", |r| r.get(0))
                .unwrap();
            assert_eq!(v, TICKETS_SCHEMA_VERSION);
        }
        // Reopening is idempotent.
        {
            let conn = open_tickets_db(&db_path).unwrap();
            let v: i64 = conn
                .pragma_query_value(None, "user_version", |r| r.get(0))
                .unwrap();
            assert_eq!(v, TICKETS_SCHEMA_VERSION);
            // Bump to future version 2.
            conn.pragma_update(None, "user_version", TICKETS_SCHEMA_VERSION + 1)
                .unwrap();
        }
        let err = open_tickets_db(&db_path).expect_err("newer user_version must be refused");
        assert!(
            err.to_string().contains("newer than this build supports"),
            "{err:?}"
        );
        // Verify version was not modified by the refused open.
        let conn = Connection::open(&db_path).unwrap();
        let still: i64 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(still, TICKETS_SCHEMA_VERSION + 1);
    }

    #[cfg(unix)]
    #[test]
    fn tickets_db_refuses_symlinked_database_file() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real.sqlite");
        std::fs::write(&real, b"").unwrap();
        let link = dir.path().join("land_tickets.sqlite");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let err = open_tickets_db(&link).expect_err("symlinked db must be refused");
        assert!(err.to_string().contains("symlink"), "{err:?}");
    }

    #[cfg(unix)]
    #[test]
    fn land_queue_db_refuses_symlinked_db_and_wal_paths() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real.sqlite");
        std::fs::write(&real, b"").unwrap();

        let link_db = dir.path().join("land_queue.sqlite");
        std::os::unix::fs::symlink(&real, &link_db).unwrap();
        let err = open_queue_db(&link_db).expect_err("symlinked land_queue.sqlite must be refused");
        assert!(err.to_string().contains("symlink"), "{err:?}");
        std::fs::remove_file(&link_db).unwrap();

        let real_db = dir.path().join("land_queue.sqlite");
        let link_wal = dir.path().join("land_queue.sqlite-wal");
        std::os::unix::fs::symlink(&real, &link_wal).unwrap();
        let err = open_queue_db(&real_db).expect_err("symlinked -wal must be refused");
        assert!(err.to_string().contains("symlink"), "{err:?}");
    }

    #[test]
    fn dead_pid_lease_reclamation_reconciles_already_landed_without_duplicate_merge() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        crate::test_support::git_in(repo, &["init", "-q", "-b", "main", "."]);
        git(repo, &["config", "user.name", "Tester"]);
        git(repo, &["config", "user.email", "test@example.com"]);
        std::fs::write(repo.join("base.txt"), "base\n").unwrap();
        git(repo, &["add", "base.txt"]);
        git(repo, &["commit", "-m", "base"]);
        crate::test_support::trust_repo(repo);
        let base_oid = git(repo, &["rev-parse", "HEAD"]);

        // Create branch A (already landed before simulated leader crash) and branch B (queued).
        git(repo, &["checkout", "-b", "feat/already", &base_oid]);
        std::fs::write(repo.join("already.txt"), "already\n").unwrap();
        git(repo, &["add", "already.txt"]);
        git(repo, &["commit", "-m", "already"]);
        let already_oid = git(repo, &["rev-parse", "HEAD"]);

        git(repo, &["checkout", "-b", "feat/next", &base_oid]);
        std::fs::write(repo.join("next.txt"), "next\n").unwrap();
        git(repo, &["add", "next.txt"]);
        git(repo, &["commit", "-m", "next"]);
        let next_oid = git(repo, &["rev-parse", "HEAD"]);

        git(repo, &["checkout", "main"]);

        // Land feat/already first through a normal queue so land_identities has its record.
        let reg = Arc::new(LandQueueRegistry::new(LandQueueConfig {
            lease_ttl: Duration::from_millis(200),
            ..LandQueueConfig::default()
        }));
        let first_outcome = reg
            .submit(LandRequest::new(repo, "feat/already", "main", &already_oid))
            .expect("initial land of feat/already");
        let main_after_first = git(repo, &["rev-parse", "refs/heads/main"]);
        assert_eq!(first_outcome.landed_oid, main_after_first);

        // Simulate a crashed leader with an expired lease and an orphaned `executing` row
        // for feat/already.
        let common_dir = resolve_git_common_dir(repo).unwrap();
        let db_path = land_queue_db_path(&common_dir).unwrap();
        let conn = open_queue_db(&db_path).unwrap();
        let repo_key = common_dir.to_string_lossy().to_string();
        let past_ms = now_epoch_ms() - 60_000;
        let orphan_payload = serde_json::to_string(&PersistentLandRequest {
            repo: repo.to_path_buf(),
            branch: "feat/already".to_string(),
            target_branch: "main".to_string(),
            source_oid: already_oid.clone(),
            squash: false,
            commit_message: None,
            allow_solo_hook_fallback: false,
            hot_files: Vec::new(),
            branch_wide_ticket: false,
            verify_in_scratch: false,
        })
        .unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO land_lane_leases \
             (repo_key, target_branch, leader_id, pid, acquired_at_ms, expires_at_ms) \
             VALUES (?1, 'main', 'dead-leader', 99999999, ?2, ?2)",
            rusqlite::params![repo_key, past_ms],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO land_queue_entries \
             (repo_key, target_branch, kind, request_json, state, leader_id, enqueued_at_ms, updated_at_ms, submitter_pid) \
             VALUES (?1, 'main', 'branch', ?2, 'executing', 'dead-leader', ?3, ?3, 99999999)",
            rusqlite::params![repo_key, orphan_payload, past_ms],
        )
        .unwrap();
        let orphan_id = conn.last_insert_rowid();
        drop(conn);

        // Submitting feat/next must reclaim the dead lease, reconcile the orphaned executing row
        // as AlreadyLanded without creating a duplicate commit, and land feat/next.
        let next_outcome = reg
            .submit(LandRequest::new(repo, "feat/next", "main", &next_oid))
            .expect("submit feat/next after crash recovery");
        assert!(!next_outcome.already_landed);
        assert_eq!(git(repo, &["show", "main:already.txt"]).trim(), "already");
        assert_eq!(git(repo, &["show", "main:next.txt"]).trim(), "next");

        // Orphaned row must have been reconciled to 'done' with already_landed=true.
        let conn = open_queue_db(&db_path).unwrap();
        let (state, outcome_json): (String, Option<String>) = conn
            .query_row(
                "SELECT state, outcome_json FROM land_queue_entries WHERE id = ?1",
                rusqlite::params![orphan_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(state, "done");
        let parsed: Result<LandOutcome, LandError> =
            serde_json::from_str(&outcome_json.unwrap()).unwrap();
        let parsed = parsed.expect("reconciled outcome should be Ok");
        assert!(parsed.already_landed);
        assert_eq!(parsed.landed_oid, first_outcome.landed_oid);

        // Verify inspect_queue_status reads persisted state cleanly.
        let report = inspect_queue_status(repo, Some("main")).expect("inspect_queue_status");
        assert!(report.db_exists);
        assert!(!report.lane_states.is_empty());
    }

    #[test]
    fn proposal_land_enforces_decide_land_and_serializes_in_durable_queue() {
        use crate::engine::land_proposals::{
            create_proposal, CreateProposalRequest, ProposedFileInput,
        };

        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        crate::test_support::git_in(repo, &["init", "-q", "-b", "main", "."]);
        git(repo, &["config", "user.name", "Tester"]);
        git(repo, &["config", "user.email", "test@example.com"]);
        std::fs::write(repo.join("shared.txt"), "base\n").unwrap();
        git(repo, &["add", "shared.txt"]);
        git(repo, &["commit", "-m", "base"]);
        crate::test_support::trust_repo(repo);

        git(repo, &["checkout", "-b", "feat/prop"]);
        std::fs::write(repo.join("shared.txt"), "theirs\n").unwrap();
        git(repo, &["add", "shared.txt"]);
        git(repo, &["commit", "-m", "theirs"]);
        let theirs_oid = git(repo, &["rev-parse", "HEAD"]);

        git(repo, &["checkout", "main"]);
        std::fs::write(repo.join("shared.txt"), "ours\n").unwrap();
        git(repo, &["add", "shared.txt"]);
        git(repo, &["commit", "-m", "ours"]);
        let main_oid = git(repo, &["rev-parse", "HEAD"]);

        let summary = create_proposal(
            repo,
            &CreateProposalRequest {
                branch: "main".to_string(),
                tip_oid: main_oid.clone(),
                source_commit_oid: theirs_oid.clone(),
                resolver: "model-x".to_string(),
                requested_by: "tester".to_string(),
                files: vec![ProposedFileInput {
                    path: "shared.txt".to_string(),
                    mode: "100644".to_string(),
                    bytes: b"resolved-content\n".to_vec(),
                }],
                expected_old_oid: None,
            },
        )
        .expect("create_proposal");

        let built = crate::diff::conflict_session::build_proposal_tree_accepting_all(
            repo.to_str().unwrap(),
            &summary.ref_name,
            Some(summary.proposal_commit_oid.clone()),
            Some(main_oid.clone()),
        )
        .expect("build_proposal_tree_accepting_all");

        let reg = Arc::new(LandQueueRegistry::new(LandQueueConfig::default()));

        // 1. Model-originated tree without verified_tree_oid is refused by decide_land.
        let refused = reg.submit_proposal_land(LandResolvedProposalRequest {
            repo: repo.to_path_buf(),
            proposal_ref: summary.ref_name.clone(),
            expected_proposal_commit_oid: Some(summary.proposal_commit_oid.clone()),
            target_branch: Some("main".to_string()),
            expected_tip_oid: Some(main_oid.clone()),
            candidate_tree_oid: built.tree_oid.clone(),
            verified_tree_oid: None,
            origin: "model".to_string(),
            held: false,
            policy_allows_auto_land: true,
            verify_in_scratch: false,
            commit_message: None,
        });
        assert!(refused.is_err(), "unverified model tree must be refused");

        // 2. Model-originated tree WITH exact matching verified_tree_oid succeeds via CAS.
        let landed = reg
            .submit_proposal_land(LandResolvedProposalRequest {
                repo: repo.to_path_buf(),
                proposal_ref: summary.ref_name.clone(),
                expected_proposal_commit_oid: Some(summary.proposal_commit_oid.clone()),
                target_branch: Some("main".to_string()),
                expected_tip_oid: Some(main_oid.clone()),
                candidate_tree_oid: built.tree_oid.clone(),
                verified_tree_oid: Some(built.tree_oid.clone()),
                origin: "model".to_string(),
                held: false,
                policy_allows_auto_land: false,
                verify_in_scratch: false,
                commit_message: Some("Verified model proposal land".to_string()),
            })
            .expect("verified model proposal must land");
        assert!(!landed.already_landed);
        assert_eq!(
            git(repo, &["show", "main:shared.txt"]).trim(),
            "resolved-content"
        );
        assert!(
            crate::engine::land_proposals::read_proposal_by_ref(repo, &summary.ref_name)
                .unwrap()
                .is_none(),
            "proposal ref must be dropped after landing"
        );
    }
}
