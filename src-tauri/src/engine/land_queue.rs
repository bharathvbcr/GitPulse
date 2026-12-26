// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStderr, ChildStdin, ChildStdout};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

use crate::engine::conflict_resolver::{resolve_conflict_file_within, DevMapFallbackBudget};
use crate::engine::git_cli::{
    git_captured, git_spawn_quarantined_streaming, resolve_git_common_dir, without_lazy_fetch,
};
use crate::engine::git_writer::{
    apply_provenance_trailers, apply_provenance_trailers_with_enabled, is_full_oid,
    provenance_trailers_enabled, repo_mutation_lock, CommitSessionContext, GitWriter,
};
use crate::engine::land_proposals::{
    decide_land, inspect_merge_conflicts_in_quarantine, materialize_resolved_tree_in_quarantine,
    read_blob_from_quarantine, ConflictFileKey, ConflictVerdictCache, FileResolutionVerdict,
    LandAnswer, LandDecisionInput, ProposedFileInput, ScopedTreeVerificationCache,
};
use crate::engine::merge_tree::{
    active_commit_hooks, already_covered, checkout_holders_for_target, land_verified,
    verify_in_scratch_with_free_space_in_slot_and_alternates,
    verify_in_scratch_with_pool_capacity_and_alternates, CandidateVerifier, HeldReason,
    IntegrateFailure, ScratchReport, DEFAULT_SCRATCH_POOL_CAPACITY,
};
use crate::engine::object_quarantine::{
    parse_merge_tree_output, refuse_partial_clone, MergeOutcome, ObjectQuarantine, QuarantineError,
    MAX_STREAM_RESPAWNS,
};
use crate::engine::process::{BoundedRun, StreamingChild, DEFAULT_TIMEOUT};
use crate::engine::provenance::{
    read_commit_trailer_session, read_session_note, write_session_note, SessionEpisodeNote,
    ATTRIBUTION_TRAILER, SESSION_NOTES_REF,
};
use crate::engine::sqlite_wal::{enter_wal, LEDGER_WAL_PATIENCE};
use crate::harness::{GateArgv, HostRoute};
use crate::ipc_error::CommandError;
use crate::ledger::land_identity::{
    abort_land_intent, check_already_landed, confirm_land_intent, record_land_intent,
};
use crate::sysload::{FreeSpace, Reading, LOW_DISK_FLOOR};

pub const DEFAULT_BATCH_WINDOW: Duration = Duration::from_millis(10);
pub const DEFAULT_BATCH_MAX_SIZE: usize = 50;
pub const HARD_BATCH_SIZE_CAP: usize = 100;
pub const DEFAULT_TARGET_LATENCY: Duration = Duration::from_millis(500);
pub const DEFAULT_KEY_STATE_TTL: Duration = Duration::from_secs(300);
pub const DEFAULT_MAX_REBUILDS: usize = 10;
pub const DEFAULT_SPECULATIVE_TRAIN_DEPTH: usize = 2;
pub const MAX_SPECULATIVE_TRAIN_DEPTH: usize = 4;
pub const DEFAULT_TICKET_TTL: Duration = Duration::from_secs(60);
pub const DEFAULT_TICKET_WAIT_TIMEOUT: Duration = Duration::from_secs(30);
/// Default wall-clock budget in milliseconds for DevMap merge-queue planning inside a landing lane.
pub const DEFAULT_PLAN_BUDGET_MS: u64 = 2_000;
/// Tauri event name emitted on Land Queue speculative merge-train transitions.
pub const LAND_QUEUE_TRAIN_EVENT: &str = "land-queue-train-event";

/// Finished trains whose last state is kept for a panel that is opened later.
const MAX_FINISHED_TRAINS: usize = 64;
/// Minimum per-lane interval between identical high-frequency train status emissions.
pub const DEFAULT_TRAIN_EVENT_THROTTLE: Duration = Duration::from_millis(75);

/// Policy controlling how stacked child branches are handled after a parent
/// branch lands through the Land Queue.
///
/// Defaults to [`Self::Suggest`] so existing repositories never undergo
/// unexpected automatic history rewrites without opting into [`Self::Auto`].
///
/// Ordered by how much it does, so the lower of two modes is the careful one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PostLandRestackMode {
    /// Do not restack or generate post-land restack suggestions.
    Off,
    /// Persist child fork points in stack metadata and surface one-click
    /// restack actions without automatically rewriting child branches.
    #[default]
    Suggest,
    /// Automatically run policy-gated cascade restacking in topological order
    /// for clean child branches while skipping dirty or conflicting chains.
    Auto,
}

impl PostLandRestackMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Suggest => "suggest",
            Self::Auto => "auto",
        }
    }
}

/// Active speculative merge-train depth together with any host-governor or
/// low-disk clamp reason that reduced depth to `1`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveSpeculativeDepth {
    pub configured_depth: usize,
    pub effective_depth: usize,
    pub clamp_reason: Option<String>,
}

/// One visible slot in an active or recently completed speculative merge train.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandQueueTrainSlot {
    pub slot_index: usize,
    pub branches: Vec<String>,
    pub state: String,
    pub base_tip: Option<String>,
    pub candidate_tip: Option<String>,
}

/// Bounded event payload emitted on key Land Queue merge-train transitions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandQueueTrainEvent {
    pub repo_path: String,
    /// The Git directory that all worktrees of the repository share. A train belongs to
    /// it, whichever of their paths it was started from.
    pub repo_key: String,
    pub target_branch: String,
    pub transition: String,
    pub active: bool,
    pub effective_depth: usize,
    pub configured_depth: usize,
    pub governor_clamp_reason: Option<String>,
    pub speculative_train_hits: usize,
    pub train_invalidations: usize,
    pub bisection_steps: usize,
    pub tree_verify_cache_hits: usize,
    pub cas_attempts: usize,
    pub slots: Vec<LandQueueTrainSlot>,
    pub timestamp_ms: u64,
}

/// Read-only snapshot returned by `cmd_land_queue_status` to hydrate the
/// WorktreesPanel on mount or tab switch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandQueueStatusSnapshot {
    pub repo_path: String,
    /// The same as [`LandQueueTrainEvent::repo_key`].
    pub repo_key: String,
    pub target_branch: String,
    pub active: bool,
    pub transition: String,
    pub effective_depth: usize,
    pub configured_depth: usize,
    pub governor_clamp_reason: Option<String>,
    pub speculative_train_hits: usize,
    pub train_invalidations: usize,
    pub bisection_steps: usize,
    pub tree_verify_cache_hits: usize,
    pub cas_attempts: usize,
    pub slots: Vec<LandQueueTrainSlot>,
    pub post_land_restack_mode: String,
    pub timestamp_ms: u64,
}

/// Injectable event sink for [`LandQueueRegistry`] so desktop builds can emit
/// Tauri IPC events while headless binaries and unit tests run without a Tauri
/// runtime.
///
/// Events of one registry arrive one at a time and in order. A sink is told what
/// already happened: one that panics is logged and changes no landing. It must
/// not land anything itself.
pub trait TrainEventSink: Send + Sync {
    fn emit(&self, event: LandQueueTrainEvent);
}

/// No-op [`TrainEventSink`] for headless execution and unit tests.
#[derive(Debug, Default)]
pub struct NoopTrainEventSink;

impl TrainEventSink for NoopTrainEventSink {
    fn emit(&self, _event: LandQueueTrainEvent) {}
}

/// Most events waiting for a slow receiver.
const QUEUED_TRAIN_EVENTS: usize = 256;

/// Hands events to `receiver` on a thread of its own, in order. Events are sent
/// while a landing is under way and one at a time for every lane, so a receiver
/// that takes its time would hold all of them up.
///
/// When [`QUEUED_TRAIN_EVENTS`] are waiting, an old one is dropped: first one that
/// a newer event of the same lane replaces, so a lane's last state still arrives.
pub struct QueuedTrainEventSink {
    queue: Arc<TrainEventQueue>,
}

#[derive(Default)]
struct TrainEventQueue {
    waiting: Mutex<WaitingTrainEvents>,
    changed: Condvar,
}

#[derive(Default)]
struct WaitingTrainEvents {
    events: VecDeque<LandQueueTrainEvent>,
    closed: bool,
}

impl WaitingTrainEvents {
    fn push(&mut self, event: LandQueueTrainEvent) {
        if self.events.len() >= QUEUED_TRAIN_EVENTS {
            let lane = |e: &LandQueueTrainEvent| (e.repo_path.clone(), e.target_branch.clone());
            let mut last: HashMap<(String, String), usize> = HashMap::new();
            for (at, waiting) in self.events.iter().enumerate() {
                last.insert(lane(waiting), at);
            }
            last.insert(lane(&event), self.events.len());
            let replaced = self
                .events
                .iter()
                .enumerate()
                .position(|(at, waiting)| last.get(&lane(waiting)) != Some(&at));
            self.events.remove(replaced.unwrap_or(0));
        }
        self.events.push_back(event);
    }
}

impl QueuedTrainEventSink {
    pub fn new(receiver: Arc<dyn TrainEventSink>) -> std::io::Result<Self> {
        let queue = Arc::new(TrainEventQueue::default());
        let served = Arc::clone(&queue);
        crate::supervisor::spawn_one_of_many("train-events", "train-events", move || {
            while let Some(event) = served.next() {
                let sent = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    receiver.emit(event);
                }));
                if sent.is_err() {
                    log::error!(target: "land_queue", "the receiver of merge-train events panicked");
                }
            }
        })?;
        Ok(Self { queue })
    }
}

impl TrainEventQueue {
    /// Waits for the next event. `None` once the sink is gone and all were sent.
    fn next(&self) -> Option<LandQueueTrainEvent> {
        let mut waiting = self
            .waiting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            if let Some(event) = waiting.events.pop_front() {
                return Some(event);
            }
            if waiting.closed {
                return None;
            }
            waiting = self
                .changed
                .wait(waiting)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    fn change(&self, how: impl FnOnce(&mut WaitingTrainEvents)) {
        how(&mut self
            .waiting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner));
        self.changed.notify_one();
    }
}

impl TrainEventSink for QueuedTrainEventSink {
    fn emit(&self, event: LandQueueTrainEvent) {
        self.queue.change(|waiting| waiting.push(event));
    }
}

impl Drop for QueuedTrainEventSink {
    fn drop(&mut self) {
        self.queue.change(|waiting| waiting.closed = true);
    }
}

const CAS_BACKOFF_MIN_MS: u64 = 2;
const CAS_BACKOFF_MAX_MS: u64 = 100;
const MAX_CONFLICT_REPLANS: usize = 8;
const TICKET_BRANCH_WIDE_KEY: &str = "\x00branch_wide";
const MAX_STREAM_RECORD_BYTES: usize = 16 * 1024 * 1024;
const MAX_STREAM_STDERR_BYTES: usize = 64 * 1024;

static INVOCATION_SEQ: AtomicU64 = AtomicU64::new(1);
static HOLDER_SEQ: AtomicU64 = AtomicU64::new(1);
static PACK_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Policy controlling how `verify_in_scratch` handles DevMap-narrowed
/// (`"passed-affected"`) CI:local verdicts versus full-suite (`"passed"`) verdicts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ScratchVerificationPolicy {
    /// Accept passing DevMap-narrowed (`"passed-affected"`) verdicts for
    /// landing without advancing `refs/gitpulse/green/<target_branch>` (which
    /// still requires a full-suite pass).
    #[default]
    AcceptNarrowed,
    /// Run the narrowed affected-test screen first; if it passes with
    /// `"passed-affected"`, promote to a full-suite run before landing.
    PromoteToFullSuite,
    /// Require a full-suite (`"passed"`) verdict directly, skipping narrowed
    /// affected-test execution.
    RequireFullSuite,
}

impl ScratchVerificationPolicy {
    /// Parses a `.waylode/ci.toml` policy string into a [`ScratchVerificationPolicy`].
    pub fn parse_toml_str(raw: &str) -> Result<Self, String> {
        match raw.trim() {
            "accept_narrowed" => Ok(Self::AcceptNarrowed),
            "promote_to_full_suite" => Ok(Self::PromoteToFullSuite),
            "require_full_suite" => Ok(Self::RequireFullSuite),
            other => Err(format!(
                "invalid scratch_verification_policy `{other}` (expected accept_narrowed, promote_to_full_suite, or require_full_suite)"
            )),
        }
    }

    /// Canonical snake_case name used in `.waylode/ci.toml` and diagnostics.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AcceptNarrowed => "accept_narrowed",
            Self::PromoteToFullSuite => "promote_to_full_suite",
            Self::RequireFullSuite => "require_full_suite",
        }
    }
}

/// Policy controlling how `refs/gitpulse/green/<target_branch>` is handled
/// when a candidate passes DevMap-narrowed affected-test verification
/// (`"passed-affected"`) under [`ScratchVerificationPolicy::AcceptNarrowed`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NarrowedGreenRefPolicy {
    /// Advance `refs/gitpulse/green/<target_branch>` on verified narrowed
    /// passes and attach a provenance note naming the narrowed verdict.
    #[default]
    AdvanceGreenRef,
    /// Advance `refs/gitpulse/green-narrowed/<target_branch>` on verified
    /// narrowed passes while reserving `refs/gitpulse/green/<target_branch>`
    /// for full-suite passes.
    AdvanceNarrowedRef,
    /// Do not advance any green ref on narrowed passes (full-suite run required).
    SkipGreenRef,
}

impl NarrowedGreenRefPolicy {
    /// Canonical snake_case name used in diagnostics and provenance notes.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AdvanceGreenRef => "advance_green_ref",
            Self::AdvanceNarrowedRef => "advance_narrowed_ref",
            Self::SkipGreenRef => "skip_green_ref",
        }
    }
}

/// Outcome of a passing scratch verification run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScratchVerifyOutcome {
    /// The full test suite passed (`"passed"`). Advances `refs/gitpulse/green/<target_branch>`.
    FullSuitePassed,
    /// DevMap-narrowed affected tests passed (`"passed-affected"`) and were
    /// accepted under [`ScratchVerificationPolicy::AcceptNarrowed`]. Green-ref
    /// advancement is governed by [`NarrowedGreenRefPolicy`].
    NarrowedPassed,
}

impl ScratchVerifyOutcome {
    /// Returns `true` iff this outcome satisfies `policy`.
    ///
    /// `FullSuitePassed` satisfies all policies; `NarrowedPassed` satisfies
    /// only [`ScratchVerificationPolicy::AcceptNarrowed`] and is never
    /// promoted to satisfy `PromoteToFullSuite` or `RequireFullSuite`.
    pub fn satisfies(self, policy: ScratchVerificationPolicy) -> bool {
        match self {
            Self::FullSuitePassed => true,
            Self::NarrowedPassed => policy == ScratchVerificationPolicy::AcceptNarrowed,
        }
    }
}

/// Configuration knobs for [`LandQueueRegistry`].
#[derive(Debug, Clone)]
pub struct LandQueueConfig {
    pub window: Duration,
    pub initial_max_size: usize,
    pub hard_cap: usize,
    pub target_latency: Duration,
    pub key_state_ttl: Duration,
    pub max_rebuilds: usize,
    /// Default scratch verification policy when no per-branch override applies.
    pub scratch_verification_policy: ScratchVerificationPolicy,
    /// Explicit per-target-branch policy overrides (take precedence over
    /// `.waylode/ci.toml` `[land_queue]` overrides and `scratch_verification_policy`).
    pub target_branch_policies: HashMap<String, ScratchVerificationPolicy>,
    /// Policy controlling green-ref advancement when a narrowed affected-test
    /// pass (`"passed-affected"`) is accepted under
    /// [`ScratchVerificationPolicy::AcceptNarrowed`].
    pub narrowed_green_ref_policy: NarrowedGreenRefPolicy,
    /// Gates bounded speculative merge-train pipelining per
    /// `(repo_common_dir, target_branch)` lane. Defaults to `false` until
    /// benchmark results confirm improvement over the noise floor and the
    /// owner approves enabling by default.
    pub speculative_train_enabled: bool,
    /// Maximum speculative train slots (including the front batch). Clamped to
    /// `1..=MAX_SPECULATIVE_TRAIN_DEPTH` and dynamically bounded under the host
    /// load governor and `LOW_DISK_FLOOR`.
    pub speculative_train_depth: usize,
    /// Bounded wall-clock budget in milliseconds for `devmap_query::plan_merge_queue`.
    pub plan_budget_ms: u64,
    /// Maximum number of concurrent pooled scratch worktrees for parallel
    /// bisection and speculative lookahead (default `2`, minimum `1`).
    pub scratch_pool_capacity: usize,
    /// Minimum free disk bytes required to enable parallel scratch worktree
    /// bisection or speculative lookahead (defaults to `sysload::LOW_DISK_FLOOR`).
    pub parallel_bisect_min_free_bytes: u64,
    /// When `true`, spawns a bounded background worker to pre-merge and
    /// pre-verify the next queued prefix against the active batch's expected tip.
    pub speculative_lookahead: bool,
    /// Post-land stack restack policy (`off`, `suggest`, `auto`). Defaults to `suggest`.
    pub post_land_restack: PostLandRestackMode,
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
            scratch_verification_policy: ScratchVerificationPolicy::AcceptNarrowed,
            target_branch_policies: HashMap::new(),
            narrowed_green_ref_policy: NarrowedGreenRefPolicy::AdvanceGreenRef,
            speculative_train_enabled: false,
            speculative_train_depth: DEFAULT_SPECULATIVE_TRAIN_DEPTH,
            plan_budget_ms: DEFAULT_PLAN_BUDGET_MS,
            scratch_pool_capacity: DEFAULT_SCRATCH_POOL_CAPACITY,
            parallel_bisect_min_free_bytes: LOW_DISK_FLOOR,
            speculative_lookahead: false,
            post_land_restack: PostLandRestackMode::Suggest,
        }
    }
}

impl LandQueueConfig {
    /// Resolves the effective [`ScratchVerificationPolicy`] for `(repo, target_branch)`.
    ///
    /// Precedence:
    /// 1. Explicit `self.target_branch_policies` entry for `target_branch`.
    /// 2. Trusted `.waylode/ci.toml` `[land_queue]` per-branch override for
    ///    `target_branch`, then `[land_queue].scratch_verification_policy`.
    /// 3. `self.scratch_verification_policy`.
    ///
    /// Fails closed to [`ScratchVerificationPolicy::RequireFullSuite`] when
    /// `.waylode/ci.toml` exists in an untrusted repository or fails to parse,
    /// so untrusted repositories cannot weaken verification policy.
    pub fn resolve_verification_policy(
        &self,
        repo: &Path,
        target_branch: &str,
    ) -> ScratchVerificationPolicy {
        if let Some(&explicit) = self.target_branch_policies.get(target_branch) {
            return explicit;
        }
        match crate::ci_local::load_declarative_ci_config(repo) {
            Ok(Some(ci_cfg)) => {
                if let Some(lq) = ci_cfg.land_queue {
                    if let Some(&branch_policy) = lq.target_branch_policies.get(target_branch) {
                        return branch_policy;
                    }
                    if let Some(default_policy) = lq.scratch_verification_policy {
                        return default_policy;
                    }
                }
            }
            Ok(None) => {}
            Err(err) => {
                log::warn!(
                    target: "land_queue",
                    "failing closed to require_full_suite for {} on {}: {}",
                    repo.display(),
                    target_branch,
                    err.message()
                );
                return ScratchVerificationPolicy::RequireFullSuite;
            }
        }
        self.scratch_verification_policy
    }

    /// Resolves the effective `(speculative_train_enabled, speculative_train_depth)`
    /// for `repo`.
    ///
    /// Precedence:
    /// 1. Explicit `LandQueueConfig` settings (`self.speculative_train_enabled == true`
    ///    takes precedence over `.waylode/ci.toml`, and a non-default
    ///    `self.speculative_train_depth` takes precedence over `.waylode/ci.toml`).
    /// 2. Trusted `.waylode/ci.toml` `[land_queue]` keys (`speculative_train_enabled`,
    ///    `speculative_train_depth`).
    /// 3. Defaults (`false`, `1`).
    ///
    /// Fails closed to `(false, 1)` when `.waylode/ci.toml` exists in an untrusted
    /// repository or fails to parse, so untrusted repositories cannot force
    /// concurrent scratch worktrees.
    pub fn resolve_speculative_train_config(&self, repo: &Path) -> (bool, usize) {
        if self.speculative_train_enabled {
            return (
                true,
                self.speculative_train_depth
                    .clamp(1, MAX_SPECULATIVE_TRAIN_DEPTH),
            );
        }
        match crate::ci_local::load_declarative_ci_config(repo) {
            Ok(Some(ci_cfg)) => {
                if let Some(lq) = ci_cfg.land_queue {
                    if lq.speculative_train_enabled == Some(true) {
                        let depth =
                            if self.speculative_train_depth != DEFAULT_SPECULATIVE_TRAIN_DEPTH {
                                self.speculative_train_depth
                            } else {
                                lq.speculative_train_depth
                                    .unwrap_or(self.speculative_train_depth)
                            };
                        return (true, depth.clamp(1, MAX_SPECULATIVE_TRAIN_DEPTH));
                    }
                }
            }
            Ok(None) => {}
            Err(err) => {
                log::warn!(
                    target: "land_queue",
                    "failing closed speculative train config for {}: {}",
                    repo.display(),
                    err.message()
                );
                return (false, 1);
            }
        }
        (false, 1)
    }

    /// Returns `Some(reason)` if `target_branch` is protected and therefore
    /// refuses unverified (`verify_in_scratch == false`) landings.
    ///
    /// A branch is protected if:
    /// 1. It is listed in `deadbranch::default_protected_branches()`.
    /// 2. It has an explicit policy override in `self.target_branch_policies`.
    /// 3. `.waylode/ci.toml` `[land_queue]` lists it in `protected_branches` or
    ///    `target_branch_policies` / `branches`.
    /// 4. `.waylode/ci.toml` exists in an untrusted repository or fails to parse
    ///    (fail closed).
    pub fn protected_branch_reason(&self, repo: &Path, target_branch: &str) -> Option<String> {
        let normalized = normalize_branch_name(target_branch);
        if crate::engine::deadbranch::default_protected_branches()
            .iter()
            .any(|b| b == normalized)
        {
            return Some(format!(
                "unverified landing refused: target branch `{normalized}` is a default protected branch (verify_in_scratch is required)"
            ));
        }
        if self.target_branch_policies.contains_key(normalized) {
            return Some(format!(
                "unverified landing refused: target branch `{normalized}` has a configured verification policy (verify_in_scratch is required)"
            ));
        }
        match ci_toml_protected_branch_reason(repo, normalized) {
            Ok(Some(reason)) => Some(format!(
                "unverified landing refused: target branch `{normalized}` is {reason} (verify_in_scratch is required)"
            )),
            Ok(None) => None,
            Err(err) => {
                log::warn!(
                    target: "land_queue",
                    "failing closed on protected branch check for {} on {}: {}",
                    repo.display(),
                    normalized,
                    err.message()
                );
                Some(format!(
                    "unverified landing refused: failing closed because .waylode/ci.toml is untrusted or invalid ({})",
                    err.message()
                ))
            }
        }
    }
}

/// What `.waylode/ci.toml` `[land_queue]` protects for one checkout.
///
/// In a linked worktree the main checkout's file counts as well as the
/// worktree's own: a lane on a commit older than an entry would otherwise not
/// be bound by it.
pub(crate) struct CiProtection {
    /// Each file's section, with the main checkout's path for that one.
    files: Vec<(crate::ci_local::DeclarativeLandQueueConfig, Option<PathBuf>)>,
    ignore_case: bool,
}

impl CiProtection {
    /// `Err` when either file is there but untrusted, unreadable or invalid, so
    /// callers fail closed.
    pub(crate) fn load(repo: &Path) -> Result<Self, CommandError> {
        let mut files = Vec::new();
        let mut add = |checkout: &Path, main: Option<PathBuf>| -> Result<(), CommandError> {
            let config = crate::ci_local::load_declarative_ci_config(checkout)?;
            files.extend(config.and_then(|c| c.land_queue).map(|lq| (lq, main)));
            Ok(())
        };
        add(repo, None)?;
        let common_dir = common_dir_of_checkout(repo)?;
        // A `.git` directory belongs to the checkout around it; a bare
        // repository or a submodule's store has none.
        let main = common_dir
            .as_deref()
            .filter(|dir| dir.file_name().is_some_and(|name| name == ".git"))
            .and_then(Path::parent)
            .filter(|_| !repo.join(".git").is_dir());
        if let Some(main) = main {
            add(main, Some(main.to_path_buf())).map_err(|e| {
                e.wrap(|words| format!("in the main checkout {}: {words}", main.display()))
            })?;
        }
        Ok(Self {
            files,
            ignore_case: common_dir.as_deref().is_some_and(ignores_case),
        })
    }

    /// The entry that protects `branch` (`target_branch_policies` / `branches`
    /// or a `protected_branches` pattern), in words.
    pub(crate) fn reason(&self, branch: &str) -> Option<String> {
        let fold = |name: &str| {
            let name = normalize_branch_name(name.trim());
            if self.ignore_case {
                name.to_lowercase()
            } else {
                name.to_string()
            }
        };
        let branch = fold(branch);
        self.files.iter().find_map(|(lq, main)| {
            let entry = if lq.target_branch_policies.keys().any(|k| fold(k) == branch) {
                " branch policy"
            } else if lq
                .protected_branches
                .iter()
                .any(|pattern| branch_matches_pattern(&branch, &fold(pattern)))
            {
                ".protected_branches"
            } else {
                return None;
            };
            let place = main.as_ref().map_or(String::new(), |main| {
                format!(" in the main checkout {}", main.display())
            });
            Some(format!(
                "protected by .waylode/ci.toml [land_queue]{entry}{place}"
            ))
        })
    }

    /// The protected names written out in full, without the `*` patterns.
    pub(crate) fn plain_names(&self) -> impl Iterator<Item = &str> {
        self.files
            .iter()
            .flat_map(|(lq, _)| {
                lq.target_branch_policies
                    .keys()
                    .chain(&lq.protected_branches)
            })
            .map(|name| normalize_branch_name(name.trim()))
            .filter(|name| !name.is_empty() && !name.contains('*'))
    }
}

/// The common Git directory of a checkout, from metadata alone. `None` where
/// `repo` is not the root of one.
fn common_dir_of_checkout(repo: &Path) -> Result<Option<PathBuf>, CommandError> {
    let dot_git = repo.join(".git");
    if dot_git.is_dir() {
        return Ok(Some(dot_git));
    }
    if !dot_git.exists() {
        return Ok(None);
    }
    let (_, common) = crate::repository_trust::git_directories(repo)?;
    Ok(Some(common.canonicalize().unwrap_or(common)))
}

/// Whether the disk finds `HEAD` under another case. There `git branch -D MAIN`
/// deletes `main`.
fn ignores_case(common_dir: &Path) -> bool {
    common_dir.join("HEAD").exists() && common_dir.join("head").exists()
}

/// Whether two spellings of a branch name that differ only in case are one
/// branch in `repo`. A checkout that cannot be read counts as one, which
/// protects more rather than less.
pub(crate) fn branch_names_ignore_case(repo: &Path) -> bool {
    match common_dir_of_checkout(repo) {
        Ok(dir) => dir.as_deref().is_some_and(ignores_case),
        Err(_) => true,
    }
}

/// Checks whether `branch` is protected by `.waylode/ci.toml` `[land_queue]`
/// (`protected_branches` patterns or `target_branch_policies` / `branches`).
///
/// Returns `Ok(Some(reason))` when protected, `Ok(None)` when `.waylode/ci.toml`
/// is absent or does not protect `branch`, and `Err` when `.waylode/ci.toml`
/// exists in an untrusted repository or fails to parse so callers fail closed.
pub(crate) fn ci_toml_protected_branch_reason(
    repo: &Path,
    branch: &str,
) -> Result<Option<String>, CommandError> {
    Ok(CiProtection::load(repo)?.reason(branch))
}

fn normalize_branch_name(branch: &str) -> &str {
    branch.strip_prefix("refs/heads/").unwrap_or(branch)
}

fn branch_matches_pattern(branch: &str, pat: &str) -> bool {
    if pat.is_empty() {
        return false;
    }
    if !pat.contains('*') {
        return branch == pat;
    }
    let parts: Vec<&str> = pat.split('*').collect();
    let mut rest = branch;
    if let Some(first) = parts.first() {
        if !rest.starts_with(first) {
            return false;
        }
        rest = &rest[first.len()..];
    }
    if let Some(last) = parts.last() {
        let Some(before) = rest.strip_suffix(last) else {
            return false;
        };
        rest = before;
    }
    for mid in parts.iter().skip(1).take(parts.len().saturating_sub(2)) {
        if let Some(idx) = rest.find(mid) {
            rest = &rest[idx + mid.len()..];
        } else {
            return false;
        }
    }
    true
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
    /// Optional verified session provenance attached to commits published by
    /// this landing. When omitted, `LandQueue` checks whether `source_oid`
    /// already carries a recorded `SessionEpisodeNote` and attaches that
    /// session attribution to any newly created merge or squash commit SHA.
    pub session: Option<CommitSessionContext>,
    /// When set, land only as a fast-forward of the target from exactly this
    /// commit. A target that has moved on, back or elsewhere is refused, never
    /// merged, so what lands is exactly the range the caller had checked. Not
    /// with `squash`.
    pub only_from: Option<String>,
    /// Who asked, which decides whether Manvi is told these commands are
    /// Waylode's own. Unmarked unless the caller says otherwise.
    pub(crate) route: HostRoute,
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
            verify_in_scratch: true,
            cancel: None,
            session: None,
            only_from: None,
            route: HostRoute::Unmarked,
        }
    }
}

/// The route of commands run for a whole batch: the one its members share.
/// Requests that came different ways are judged together as unmarked, so a
/// landing never borrows another request's mark.
fn batch_route(batch: &[Arc<QueueEntry>]) -> HostRoute {
    let mut routes = batch.iter().map(|entry| entry.req.route);
    let first = routes.next().unwrap_or_default();
    if routes.all(|route| route == first) {
        first
    } else {
        HostRoute::Unmarked
    }
}

/// Per-submission telemetry describing how a landing was processed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LandTelemetry {
    pub quarantine_runs: usize,
    pub cas_attempts: usize,
    pub batch_size: usize,
    pub batch_members: usize,
    pub completed_early: bool,
    pub solo_fallback: bool,
    /// Binary bisection depth at which this submission was isolated/landed
    /// (`0` when landed in the initial full batch without bisection).
    pub bisection_depth: usize,
    /// Number of binary bisection splits performed before this submission
    /// resolved (`0` when the initial batch succeeded without bisection).
    pub bisection_steps: usize,
    /// Number of scratch verification runs skipped due to a scoped
    /// `(tree_oid, policy, runner_fingerprint)` pre-verify cache hit.
    pub tree_verify_cache_hits: usize,
    /// Number of speculative merge-train hits reused for this submission's batch.
    pub speculative_train_hits: usize,
    /// Number of speculative merge-train invalidations incurred before this
    /// submission's batch rebuilt cleanly against the fresh published tip.
    pub train_invalidations: usize,
    /// 0-based `CompatibleBatch` index assigned by `plan_merge_queue`, when planning succeeded.
    pub plan_batch_index: Option<usize>,
    /// Non-empty reason when merge-queue planning degraded and fell back to strict FIFO order.
    pub plan_degraded_reason: Option<String>,
}

/// Merge-queue planning metadata associated with a submitted landing request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LandPlanMeta {
    /// `true` when `devmap_query::plan_merge_queue` produced a verified plan for the batch.
    pub plan_applied: bool,
    /// 0-based `CompatibleBatch` index assigned to this lane when `plan_applied` is `true`.
    pub batch_index: Option<usize>,
    /// Reason planning degraded to strict FIFO ordering, if any.
    pub degraded_reason: Option<String>,
    /// Parked ODB conflict proposal ref (`refs/gitpulse/proposals/...`) created for this lane, if any.
    pub proposal_ref: Option<String>,
}

/// Delegates merge-queue planning to a parse-enabled backend:
/// 1. `devmap serve` Unix socket daemon (`merge_queue_plan`)
/// 2. `devmap merge-queue-plan --json` CLI
///
/// When the local DevMap SQLite store is missing or neither parse-enabled
/// backend succeeds, returns a degraded [`devmap_query::MergeQueuePlanReport`]
/// with `verified: false`, `status: "degraded"`, and a clear `degraded_reason`
/// instead of silently running the no-parse in-process planner.
fn delegate_merge_queue_plan(
    repo: &Path,
    targets: &[String],
    base_ref: Option<String>,
    base_head_sha: Option<String>,
    external_conflicts: Vec<devmap_query::ExternalConflictPair>,
    hot_files: BTreeMap<String, Vec<String>>,
    budget_ms: u64,
) -> devmap_query::MergeQueuePlanReport {
    let db_path = crate::codeintel::devmap_db_path(&repo.to_string_lossy());
    if !db_path.is_file() {
        return devmap_query::MergeQueuePlanReport::degraded(
            targets,
            base_head_sha,
            "DevMap SQLite store is missing; run devmap index to enable semantic merge-queue planning",
        );
    }

    let clamped_budget_ms = budget_ms.clamp(1, devmap_query::DEFAULT_MERGE_QUEUE_BUDGET_MS);
    let transport_timeout = Duration::from_millis(clamped_budget_ms.saturating_add(3_000))
        .min(crate::devmap::MERGE_QUEUE_PLAN_DEADLINE);

    let req = crate::devmap::MergeQueuePlanRequest {
        targets: targets.to_vec(),
        base_ref,
        limit: Some(devmap_query::DEFAULT_MERGE_QUEUE_DIAGNOSTICS_LIMIT),
        max_targets: Some(devmap_query::DEFAULT_MERGE_QUEUE_MAX_TARGETS),
        include_merge_tree: true,
        external_conflicts,
        hot_files,
        budget_ms: Some(clamped_budget_ms),
    };

    let serve_err = match crate::devmap::serve::merge_queue_plan(repo, &req, transport_timeout) {
        Ok(report) => return report,
        Err(err) => err.into_message(),
    };

    match crate::devmap::cli::merge_queue_plan(repo, &req, transport_timeout) {
        Ok(report) => report,
        Err(cli_err) => devmap_query::MergeQueuePlanReport::degraded(
            targets,
            base_head_sha,
            format!(
                "parse-enabled devmap merge-queue planner unavailable (daemon: {serve_err}; cli: {}); in-process AST parsing is disabled; falling back to FIFO order",
                cli_err.into_message()
            ),
        ),
    }
}

/// Read-only merge-queue planner shared by desktop IPC (`cmd_worktree_merge_queue_plan`)
/// and MCP (`waylode_merge_queue_plan`).
///
/// Validates repository path/git-safe trust and optional `target_branch`, then delegates
/// compatible-batch and merge-order planning to the parse-enabled `devmap serve` daemon
/// (falling back to `devmap merge-queue-plan --json`). When the DevMap SQLite store is
/// missing or neither parse-enabled backend is available, degrades cleanly to FIFO with
/// `verified: false` and a visible `degraded_reason` rather than mutating repository refs.
pub fn plan_merge_queue_report(
    repo_path: &str,
    target_branch: Option<&str>,
    targets: &[String],
    external_conflicts: Vec<devmap_query::ExternalConflictPair>,
    budget_ms: Option<u64>,
) -> Result<devmap_query::MergeQueuePlanReport, CommandError> {
    if targets.is_empty() {
        return Err("At least one target is required for merge-queue planning".into());
    }
    if targets.len() > 32 {
        return Err("At most 32 targets may be planned at once".into());
    }
    let repo = crate::engine::git_cli::validate_repo_git_safe(repo_path)?;
    let base_ref = match target_branch.map(str::trim).filter(|s| !s.is_empty()) {
        Some(name) => {
            crate::engine::git_writer::validate_ref_name(name)?;
            Some(name.to_string())
        }
        None => crate::engine::git_reader::compute_default_base(&repo)
            .checked()
            .ok()
            .and_then(|d| d.base.map(|(n, _)| n)),
    };

    let base_head_sha = base_ref
        .as_deref()
        .and_then(|b| {
            crate::engine::git_cli::git_text(
                &repo,
                &["rev-parse", "--verify", &format!("{b}^{{commit}}")],
            )
            .ok()
        })
        .or_else(|| {
            crate::engine::git_cli::git_text(&repo, &["rev-parse", "--verify", "HEAD"]).ok()
        })
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let mut report = delegate_merge_queue_plan(
        &repo,
        targets,
        base_ref,
        base_head_sha,
        external_conflicts,
        BTreeMap::new(),
        budget_ms.unwrap_or(2_000),
    );
    not_clean_when_folders_went_unmerged(&repo, targets, &mut report);
    Ok(report)
}

/// The planner has git merge the targets it knows a commit of. A worktree folder
/// stands for its uncommitted files too, so its pairs are compared by symbols and
/// added files only, and git can still call one a conflict. A plan that found
/// none is then not a clean one. Conflicts it did find stay as they are.
fn not_clean_when_folders_went_unmerged(
    repo: &Path,
    targets: &[String],
    report: &mut devmap_query::MergeQueuePlanReport,
) {
    if targets.len() < 2 || report.has_conflicts != Some(false) {
        return;
    }
    let folders: Vec<&str> = targets
        .iter()
        .map(String::as_str)
        .filter(|target| repo.join(target).is_dir())
        .collect();
    if folders.is_empty() {
        return;
    }
    report.status = "degraded".to_string();
    report.verified = false;
    report.has_conflicts = None;
    report.degraded_reason = Some(format!(
        "not checked with git merge-tree, because they are worktree folders and not commits: {}. \
         Name their branches to have git merge them",
        folders.join(", ")
    ));
}

/// Successful outcome of a [`LandRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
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

/// Request to verify, gate (`decide_land`), and atomically CAS-land a resolved
/// conflict proposal tree onto `target_branch` under the per-branch lane lock.
#[derive(Clone)]
pub struct ResolvedProposalLandRequest {
    pub repo: PathBuf,
    pub proposal_ref: String,
    pub target_branch: String,
    pub expected_proposal_commit_oid: Option<String>,
    pub expected_target_tip_oid: String,
    pub tree_oid: String,
    pub answer: crate::engine::land_proposals::LandAnswer,
    pub resolver: String,
    pub requested_by: String,
    pub commit_message: Option<String>,
    /// Originating session context for the conflict proposal's source work.
    pub session: Option<CommitSessionContext>,
    /// Resolver session context when an agent or user session resolved the conflict.
    pub resolver_session: Option<CommitSessionContext>,
    pub cancel: Option<Arc<AtomicBool>>,
    /// As [`LandRequest::route`].
    pub(crate) route: HostRoute,
}

/// Successful outcome of [`LandQueueRegistry::land_resolved_proposal`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedProposalLandOutcome {
    pub proposal_ref: String,
    pub target_branch: String,
    pub source_commit_oid: String,
    pub tree_oid: String,
    pub verified_tree_oid: String,
    pub landed_oid: String,
    pub green_ref_advanced: bool,
    pub green_ref_note: Option<String>,
    pub checkout_advanced: bool,
    pub checkout_note: Option<String>,
    pub proposal_dropped: bool,
    pub proposes: bool,
}

/// Failure outcome of a [`LandRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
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

/// A test's own policy gate: the route a command is asked with, and the command.
#[cfg(all(test, feature = "research-speculative-train"))]
type PolicyGate = Arc<dyn Fn(HostRoute, &GateArgv<'_>) -> Result<(), CommandError> + Send + Sync>;

pub(crate) type BatchUpdateGate =
    Arc<dyn Fn(&BatchUpdateContext<'_>) -> BatchUpdateDecision + Send + Sync>;

pub(crate) type ScratchVerifier = Arc<dyn Fn(&Path, &str) -> Result<(), String> + Send + Sync>;

#[cfg(test)]
pub(crate) type PolicyScratchVerifier = Arc<
    dyn Fn(
            &Path,
            &str,
            ScratchVerificationPolicy,
            Option<&crate::ci_local::PreResolvedTestManifest>,
        ) -> Result<ScratchVerifyOutcome, String>
        + Send
        + Sync,
>;

/// Per-branch change-impact footprint returned by DevMap for semantic batch
/// ordering (independent changes ahead of coupled changes).
#[derive(Debug, Clone, Default)]
pub(crate) struct BranchImpact {
    pub changed_files: HashSet<String>,
    pub impacted_nodes: HashSet<String>,
    pub affected_tests: HashSet<String>,
    pub blast_size: usize,
}

impl BranchImpact {
    fn coupled_with(&self, other: &Self) -> bool {
        !self.changed_files.is_disjoint(&other.changed_files)
            || !self.impacted_nodes.is_disjoint(&other.impacted_nodes)
            || !self.affected_tests.is_disjoint(&other.affected_tests)
            || !self.changed_files.is_disjoint(&other.impacted_nodes)
            || !self.impacted_nodes.is_disjoint(&other.changed_files)
    }
}

#[cfg(test)]
pub(crate) type DevMapImpactScorer =
    Arc<dyn Fn(&Path, &str, &str) -> Option<BranchImpact> + Send + Sync>;

/// Tests selected for a list of changed files, in place of the code map.
#[cfg(test)]
type TestSelector = fn(&[String]) -> Vec<String>;

/// Evaluates a completed [`CiLocalReport`] against `policy`.
///
/// - `"passed"` -> `Ok(ScratchVerifyOutcome::FullSuitePassed)` under all policies.
/// - `"passed-affected"` -> `Ok(ScratchVerifyOutcome::NarrowedPassed)` under
///   `AcceptNarrowed`; rejected under `RequireFullSuite` and `PromoteToFullSuite`.
/// - `"failed"` or zero executed steps -> `Err(...)`.
pub(crate) fn evaluate_ci_report(
    report: &crate::ci_local::CiLocalReport,
    candidate: &str,
    policy: ScratchVerificationPolicy,
) -> Result<ScratchVerifyOutcome, String> {
    let verdict = crate::ci_local::run_verdict(report);
    if report.steps.is_empty() || report.failed > 0 || verdict == "failed" {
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
    match verdict {
        "passed" => Ok(ScratchVerifyOutcome::FullSuitePassed),
        "passed-affected" => match policy {
            ScratchVerificationPolicy::AcceptNarrowed => Ok(ScratchVerifyOutcome::NarrowedPassed),
            ScratchVerificationPolicy::RequireFullSuite
            | ScratchVerificationPolicy::PromoteToFullSuite => Err(format!(
                "CI:local verification for candidate {candidate} produced narrowed verdict \"passed-affected\", which is rejected under policy {}",
                policy.as_str()
            )),
        },
        other => Err(format!(
            "CI:local verification for candidate {candidate} produced unexpected verdict \"{other}\""
        )),
    }
}

/// Effective per-`(repo, target_branch)` speculative merge-train and lookahead
/// settings resolved from host `ToolConfig` (for [`LandQueueRegistry::global`])
/// and trusted `.waylode/ci.toml` `[land_queue]` overrides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedSpeculativeSettings {
    pub speculative_train_enabled: bool,
    pub speculative_train_depth: usize,
    pub speculative_lookahead: bool,
}

/// Pre-resolves the DevMap affected-test manifest from `repo` using the changed
/// files between `base_tip` and `candidate_tip`. When `quarantine` is `Some`,
/// reads the diff inside the quarantine object environment without requiring
/// `candidate_tip` to exist in `<common>/objects`.
///
/// The code map answers for `base_tip` only while it describes that commit.
/// Otherwise the manifest asks for the full suite and says why.
fn pre_resolve_affected_manifest(
    repo: &Path,
    base_tip: &str,
    candidate_tip: &str,
    quarantine: Option<&QuarantineSession>,
) -> crate::ci_local::PreResolvedTestManifest {
    let seeds: Vec<String> = match quarantine {
        Some(q) => match q.diff_name_only(base_tip, candidate_tip) {
            Ok(files) => files,
            Err(_) => {
                return crate::ci_local::PreResolvedTestManifest::full_suite(
                    "could not diff base and candidate in quarantine to seed affected tests",
                );
            }
        },
        None => {
            let diff = git_captured(repo, &["diff", "--name-only", base_tip, candidate_tip])
                .and_then(|out| out.require_complete("git diff"));
            match diff {
                Ok(out) if out.success => String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(|l| l.replace('\\', "/"))
                    .collect(),
                _ => {
                    return crate::ci_local::PreResolvedTestManifest::full_suite(
                        "could not diff base and candidate to seed affected tests",
                    );
                }
            }
        }
    };
    if seeds.is_empty() {
        return crate::ci_local::PreResolvedTestManifest::full_suite(
            "no changed files between base and candidate",
        );
    }
    let repo_str = repo.to_string_lossy();
    let affected = crate::codeintel::affected_tests_on_base(
        &repo_str,
        &seeds,
        crate::codeintel::WalkBounds::default(),
        base_tip,
    );
    crate::ci_local::PreResolvedTestManifest { seeds, affected }
}

/// Default production scratch verifier backed by `ci_local::run_ci_local_with_manifest`.
/// Fails closed if `ci_local` returns an error (including missing CI manifests),
/// executes zero steps, reports any failed step, or produces a narrowed verdict
/// disallowed by `policy`.
///
/// Under [`ScratchVerificationPolicy::PromoteToFullSuite`], if the initial
/// narrowed screen passes with `"passed-affected"`, promotes immediately to a
/// full-suite run before returning.
pub(crate) fn run_ci_local_verifier_with_policy(
    scratch: &Path,
    candidate: &str,
    policy: ScratchVerificationPolicy,
    pre_resolved: Option<&crate::ci_local::PreResolvedTestManifest>,
) -> Result<ScratchVerifyOutcome, String> {
    let scratch_str = scratch
        .to_str()
        .ok_or_else(|| "scratch checkout path is not valid UTF-8".to_string())?;
    let report = crate::ci_local::run_ci_local_with_manifest(scratch_str, None, pre_resolved)
        .map_err(|e| e.into_message())?;
    if policy == ScratchVerificationPolicy::PromoteToFullSuite
        && crate::ci_local::run_verdict(&report) == "passed-affected"
    {
        let full_manifest = crate::ci_local::PreResolvedTestManifest::full_suite(
            "promoted from narrowed pass to full suite",
        );
        let full_report =
            crate::ci_local::run_ci_local_with_manifest(scratch_str, None, Some(&full_manifest))
                .map_err(|e| e.into_message())?;
        return evaluate_ci_report(
            &full_report,
            candidate,
            ScratchVerificationPolicy::RequireFullSuite,
        );
    }
    evaluate_ci_report(&report, candidate, policy)
}

/// Default production scratch verifier backed by `ci_local::run_ci_local`.
/// Fails closed if `ci_local` returns an error (including missing CI manifests),
/// executes zero steps, or reports any failed step.
pub(crate) fn run_ci_local_verifier(scratch: &Path, candidate: &str) -> Result<(), String> {
    run_ci_local_verifier_with_policy(
        scratch,
        candidate,
        ScratchVerificationPolicy::AcceptNarrowed,
        None,
    )
    .map(|_| ())
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct LaneKey {
    repo_common_dir: PathBuf,
    target_branch: String,
}

struct KeyState {
    max_size: usize,
    idle_since: Instant,
    conflict_cache: ConflictVerdictCache,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EntryState {
    Queued,
    Executing,
    Done,
}

struct QueueEntry {
    id: u64,
    req: LandRequest,
    enqueued: Instant,
    state: Mutex<EntryState>,
    outcome: Mutex<Option<Result<LandOutcome, LandError>>>,
    plan_meta: Mutex<LandPlanMeta>,
    done_cv: Condvar,
}

impl QueueEntry {
    fn is_canceled(&self) -> bool {
        self.req
            .cancel
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Acquire))
    }

    fn deliver(&self, res: Result<LandOutcome, LandError>, meta: LandPlanMeta) {
        let mut out = self
            .outcome
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if out.is_none() {
            *self
                .plan_meta
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = meta;
            *out = Some(res);
            let mut st = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *st = EntryState::Done;
            self.done_cv.notify_all();
        }
    }
}

#[cfg(feature = "research-speculative-train")]
struct SpeculativeJob {
    repo: PathBuf,
    base_tip: String,
    expected_next_tip: String,
    cancel_discard: Arc<AtomicBool>,
    in_flight: Arc<AtomicBool>,
    handle: Mutex<Option<std::thread::JoinHandle<()>>>,
}

#[cfg(feature = "research-speculative-train")]
#[derive(Default)]
struct ActiveSpeculationState {
    lookahead: Option<Arc<SpeculativeJob>>,
    train_stops: Vec<Arc<AtomicBool>>,
    /// Requests a speculative slot took off the queue and that may still wait
    /// for an outcome, so [`LaneWorkerGuard`] can answer them whichever slot or
    /// reclaimed batch holds them.
    taken: Vec<Arc<QueueEntry>>,
}

#[cfg(feature = "research-speculative-train")]
impl ActiveSpeculationState {
    fn take_from_queue(&mut self, batch: &[Arc<QueueEntry>]) {
        self.taken.retain(|entry| {
            *entry
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                != EntryState::Done
        });
        self.taken.extend(batch.iter().cloned());
    }
}

struct Lane {
    key: LaneKey,
    queue: Mutex<VecDeque<Arc<QueueEntry>>>,
    cv: Condvar,
    max_size: Mutex<usize>,
    conflict_cache: Mutex<ConflictVerdictCache>,
    #[cfg(feature = "research-speculative-train")]
    active_speculation: Mutex<ActiveSpeculationState>,
}

struct LaneTrainState {
    last_event: LandQueueTrainEvent,
    last_emitted_at: Option<Instant>,
    last_emitted_transition: Option<String>,
}

struct RegistryInner {
    lanes: HashMap<LaneKey, Arc<Lane>>,
    lane_exec_locks: HashMap<LaneKey, Arc<Mutex<()>>>,
    key_states: HashMap<LaneKey, KeyState>,
    train_states: HashMap<LaneKey, LaneTrainState>,
    closed: bool,
    next_entry_id: u64,
}

/// Process-wide or test-scoped coordinator of per-`(repo_common_dir, target_branch)`
/// Returns the process-wide shared [`LandQueueRegistry`].
pub fn global_land_queue() -> &'static LandQueueRegistry {
    LandQueueRegistry::global().as_ref()
}

/// Prunes old DevMap generations for `repo` while pinning every merge-base SHA
/// currently referenced by active entries in the global [`LandQueueRegistry`].
pub fn prune_devmap_generations_with_active_pins(
    repo: &Path,
    keep_generations: usize,
) -> Result<usize, String> {
    global_land_queue().prune_devmap_generations_for_repo(repo, keep_generations)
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

/// Trees that failed a check in one batch, by tree id alone. Passes are keyed by
/// policy and runner too ([`ScopedTreeVerificationCache`]); a failure must not be.
/// The runner fingerprint covers the selected tests, which shrink as the base
/// advances, so a narrower later check could pass a tree that is known to fail.
type FailedTrees = Mutex<HashMap<String, LandError>>;

/// The failure `tree_oid` already had in this batch, if it had one.
fn known_failure(failed_trees: &FailedTrees, tree_oid: Option<&str>) -> Option<LandError> {
    failed_trees
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(tree_oid?)
        .cloned()
        .map(|err| match err {
            LandError::Failed { message } => LandError::Failed {
                message: format!("the same content already failed in this batch: {message}"),
            },
            other => other,
        })
}

type LaneOutcome = Result<LandOutcome, LandError>;

/// Outcomes of one batch by position, delivered together when the batch ends. If
/// the worker panics first, the ones already known are delivered as they are,
/// before [`LaneWorkerGuard`] fails the rest: a lane that landed must not be
/// reported as failed.
struct BatchOutcomes {
    batch: Vec<Arc<QueueEntry>>,
    outcomes: Vec<Option<LaneOutcome>>,
}

impl BatchOutcomes {
    fn new(batch: &[Arc<QueueEntry>]) -> Self {
        Self {
            batch: batch.to_vec(),
            outcomes: vec![None; batch.len()],
        }
    }
}

impl std::ops::Deref for BatchOutcomes {
    type Target = [Option<LaneOutcome>];

    fn deref(&self) -> &Self::Target {
        &self.outcomes
    }
}

impl std::ops::DerefMut for BatchOutcomes {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.outcomes
    }
}

impl Drop for BatchOutcomes {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            return;
        }
        for (entry, outcome) in self.batch.iter().zip(&mut self.outcomes) {
            if let Some(outcome) = outcome.take() {
                entry.deliver(outcome, LandPlanMeta::default());
            }
        }
    }
}

/// Settles a lane whose worker thread is unwinding from a panic. Submitters wait
/// for an outcome only that thread delivers, and later submissions join its lane,
/// so without this both would wait forever.
struct LaneWorkerGuard<'a> {
    registry: &'a RegistryRef,
    lane: &'a Arc<Lane>,
    /// Lanes that have left the queue: the batch being worked on.
    batch: Vec<Arc<QueueEntry>>,
}

impl Drop for LaneWorkerGuard<'_> {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            // The lane was retired, so every outcome has been delivered.
            self.registry.train_ended(&self.lane.key);
            return;
        }
        // Speculative slots outlive this thread: stop them before taking the
        // queue they collect from.
        cancel_speculation_if_active(self.lane);
        // Lock order: `inner`, then `lane.queue`. Retiring the lane first makes
        // the next submission start a new worker.
        let mut inner = self
            .registry
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.lanes.remove(&self.lane.key);
        let queued = std::mem::take(
            &mut *self
                .lane
                .queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        drop(inner);
        #[cfg(feature = "research-speculative-train")]
        let taken = std::mem::take(
            &mut self
                .lane
                .active_speculation
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .taken,
        );
        #[cfg(not(feature = "research-speculative-train"))]
        let taken: [Arc<QueueEntry>; 0] = [];
        for entry in self.batch.iter().chain(&taken).chain(&queued) {
            entry.deliver(
                Err(LandError::Failed {
                    message: format!(
                        "The land queue worker for `{target}` stopped on an internal error, so this landing has no confirmed result. Check whether it is on `{target}`, then submit it again.",
                        target = self.lane.key.target_branch
                    ),
                }),
                LandPlanMeta::default(),
            );
        }
        self.registry.train_ended(&self.lane.key);
    }
}

/// Process-wide registry of per-`(repo_common_dir, target_branch)`
/// batched landing lanes.
pub struct LandQueueRegistry {
    config: LandQueueConfig,
    batch_gate: Option<BatchUpdateGate>,
    /// Answers in place of Manvi, for a test about what is asked.
    #[cfg(all(test, feature = "research-speculative-train"))]
    policy_gate: Option<PolicyGate>,
    scratch_verifier: Option<ScratchVerifier>,
    #[cfg(test)]
    policy_verifier: Option<PolicyScratchVerifier>,
    #[cfg(test)]
    free_space_override: Option<FreeSpace>,
    #[cfg(test)]
    shed_override: Option<Arc<dyn Fn() -> crate::sysload::Shed + Send + Sync>>,
    /// Stands in for `WAYLODE_RESEARCH_SPECULATIVE_TRAIN=1` in tests that run
    /// the Land Queue worker, so they neither hold the env serial across a
    /// landing nor change the process environment under parallel tests. It
    /// cannot turn speculation on in a build without the feature.
    #[cfg(test)]
    speculative_runtime_override: Option<bool>,
    #[cfg(test)]
    devmap_scorer: Option<DevMapImpactScorer>,
    #[cfg(test)]
    test_selector: Option<TestSelector>,
    /// When `true` (only on [`LandQueueRegistry::global`]), speculative settings
    /// read live host `tool_config::land_queue()` without process restart.
    use_runtime_config: bool,
    event_sink: RwLock<Option<Arc<dyn TrainEventSink>>>,
    event_throttle: Duration,
    /// Held while an event is recorded and sent, so that events arrive in order.
    event_order: Mutex<()>,
    closed: AtomicBool,
    inner: Mutex<RegistryInner>,
    #[cfg(test)]
    verdict_cache_hits: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    tree_cache_hits: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    parallel_bisect_runs: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    speculative_lookahead_runs: std::sync::atomic::AtomicUsize,
}

impl LandQueueRegistry {
    /// Shared global landing queue with default settings and live host/repo
    /// speculative config resolution.
    pub fn global() -> &'static Arc<LandQueueRegistry> {
        static GLOBAL: OnceLock<Arc<LandQueueRegistry>> = OnceLock::new();
        GLOBAL.get_or_init(|| {
            let mut reg = Self::new(LandQueueConfig::default());
            reg.use_runtime_config = true;
            Arc::new(reg)
        })
    }

    pub fn new(config: LandQueueConfig) -> Self {
        Self {
            config,
            batch_gate: None,
            #[cfg(all(test, feature = "research-speculative-train"))]
            policy_gate: None,
            scratch_verifier: None,
            #[cfg(test)]
            policy_verifier: None,
            #[cfg(test)]
            free_space_override: None,
            #[cfg(test)]
            shed_override: None,
            #[cfg(test)]
            speculative_runtime_override: None,
            #[cfg(test)]
            devmap_scorer: None,
            #[cfg(test)]
            test_selector: None,
            use_runtime_config: false,
            event_sink: RwLock::new(None),
            event_throttle: DEFAULT_TRAIN_EVENT_THROTTLE,
            event_order: Mutex::new(()),
            closed: AtomicBool::new(false),
            inner: Mutex::new(RegistryInner {
                lanes: HashMap::new(),
                lane_exec_locks: HashMap::new(),
                key_states: HashMap::new(),
                train_states: HashMap::new(),
                closed: false,
                next_entry_id: 1,
            }),
            #[cfg(test)]
            verdict_cache_hits: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            tree_cache_hits: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            parallel_bisect_runs: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            speculative_lookahead_runs: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Attaches or replaces the [`TrainEventSink`] used to emit live merge-train
    /// transitions. Safe to call at desktop startup or in tests without a Tauri
    /// runtime.
    pub fn set_event_sink(&self, sink: Option<Arc<dyn TrainEventSink>>) {
        let mut guard = self
            .event_sink
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = sink;
    }

    /// Builder helper to configure a [`TrainEventSink`] on a newly constructed
    /// registry.
    pub fn with_event_sink(self, sink: Arc<dyn TrainEventSink>) -> Self {
        self.set_event_sink(Some(sink));
        self
    }

    /// Builder helper to override the per-lane event throttle interval.
    pub fn with_event_throttle(mut self, throttle: Duration) -> Self {
        self.event_throttle = throttle;
        self
    }

    /// The person's own [`PostLandRestackMode`], lowered by the repository's.
    ///
    /// `.waylode/ci.toml` can turn restacking down, never up: it is written by
    /// whoever can push. One that cannot be read or is not trusted leaves at most
    /// [`PostLandRestackMode::Suggest`], and a personal "off" stays off.
    pub fn resolve_post_land_restack_mode(&self, repo: &Path) -> PostLandRestackMode {
        let personal = if self.use_runtime_config {
            crate::tool_config::personal_post_land_restack()
        } else {
            self.config.post_land_restack
        };
        let allowed = match crate::ci_local::load_declarative_ci_config(repo) {
            Ok(config) => config
                .and_then(|config| config.land_queue)
                .and_then(|queue| queue.post_land_restack)
                .unwrap_or(personal),
            Err(error) => {
                log::warn!(
                    target: "land_queue",
                    "no automatic restack in {}: {}",
                    repo.display(),
                    error.message()
                );
                PostLandRestackMode::Suggest
            }
        };
        personal.min(allowed)
    }

    /// Returns a read-only snapshot of the current (or most recent) merge-train
    /// state for `(repo, target_branch)`.
    pub fn status_snapshot(
        &self,
        repo: &Path,
        target_branch: Option<&str>,
    ) -> LandQueueStatusSnapshot {
        let common_dir = resolve_git_common_dir(repo)
            .ok()
            .and_then(|p| p.canonicalize().ok())
            .or_else(|| repo.canonicalize().ok())
            .unwrap_or_else(|| repo.to_path_buf());
        let resolved_target = target_branch
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                crate::engine::git_reader::compute_default_base(repo)
                    .checked()
                    .ok()
                    .and_then(|d| d.base.map(|(n, _)| n))
                    .unwrap_or_else(|| "main".to_string())
            });
        let depth_info = self.effective_speculative_depth_with_reason(repo, &resolved_target);
        let restack_mode = self.resolve_post_land_restack_mode(repo);
        let repo_key = common_dir.to_string_lossy().to_string();
        let key = LaneKey {
            repo_common_dir: common_dir,
            target_branch: resolved_target.clone(),
        };

        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let lane_active = inner.lanes.contains_key(&key);
        if let Some(state) = inner.train_states.get(&key) {
            let ev = &state.last_event;
            return LandQueueStatusSnapshot {
                repo_path: repo.to_string_lossy().to_string(),
                repo_key,
                target_branch: resolved_target,
                active: lane_active && ev.active,
                transition: if lane_active || !ev.active {
                    ev.transition.clone()
                } else {
                    "idle".to_string()
                },
                effective_depth: depth_info.effective_depth,
                configured_depth: depth_info.configured_depth,
                governor_clamp_reason: depth_info
                    .clamp_reason
                    .or_else(|| ev.governor_clamp_reason.clone()),
                speculative_train_hits: ev.speculative_train_hits,
                train_invalidations: ev.train_invalidations,
                bisection_steps: ev.bisection_steps,
                tree_verify_cache_hits: ev.tree_verify_cache_hits,
                cas_attempts: ev.cas_attempts,
                slots: if lane_active || !ev.active {
                    ev.slots.clone()
                } else {
                    Vec::new()
                },
                post_land_restack_mode: restack_mode.as_str().to_string(),
                timestamp_ms: ev.timestamp_ms,
            };
        }

        LandQueueStatusSnapshot {
            repo_path: repo.to_string_lossy().to_string(),
            repo_key,
            target_branch: resolved_target,
            active: lane_active,
            transition: "idle".to_string(),
            effective_depth: depth_info.effective_depth,
            configured_depth: depth_info.configured_depth,
            governor_clamp_reason: depth_info.clamp_reason,
            speculative_train_hits: 0,
            train_invalidations: 0,
            bisection_steps: 0,
            tree_verify_cache_hits: 0,
            cas_attempts: 0,
            slots: Vec::new(),
            post_land_restack_mode: restack_mode.as_str().to_string(),
            timestamp_ms: now_epoch_ms().max(0) as u64,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_train_transition(
        &self,
        key: &LaneKey,
        repo: &Path,
        transition: &str,
        active: bool,
        slots: Vec<LandQueueTrainSlot>,
        speculative_train_hits: usize,
        train_invalidations: usize,
        bisection_steps: usize,
        tree_verify_cache_hits: usize,
        cas_attempts: usize,
    ) {
        let depth_info = self.effective_speculative_depth_with_reason(repo, &key.target_branch);
        let event = LandQueueTrainEvent {
            repo_path: repo.to_string_lossy().to_string(),
            repo_key: key.repo_common_dir.to_string_lossy().to_string(),
            target_branch: key.target_branch.clone(),
            transition: transition.to_string(),
            active,
            effective_depth: depth_info.effective_depth,
            configured_depth: depth_info.configured_depth,
            governor_clamp_reason: depth_info.clamp_reason,
            speculative_train_hits,
            train_invalidations,
            bisection_steps,
            tree_verify_cache_hits,
            cas_attempts,
            slots,
            timestamp_ms: now_epoch_ms().max(0) as u64,
        };

        let is_milestone = matches!(
            transition,
            "published" | "idle" | "speculative_hit" | "invalidation" | "governor_clamp"
        );
        let _order = self
            .event_order
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let should_emit = {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let now = Instant::now();
            let entry = inner
                .train_states
                .entry(key.clone())
                .or_insert_with(|| LaneTrainState {
                    last_event: event.clone(),
                    last_emitted_at: None,
                    last_emitted_transition: None,
                });
            let throttled = !is_milestone
                && entry
                    .last_emitted_transition
                    .as_deref()
                    .is_some_and(|prev| prev == transition)
                && entry
                    .last_emitted_at
                    .is_some_and(|last| now.saturating_duration_since(last) < self.event_throttle);
            entry.last_event = event.clone();
            if !throttled {
                entry.last_emitted_at = Some(now);
                entry.last_emitted_transition = Some(transition.to_string());
            }
            !throttled
        };

        if should_emit {
            self.send_event(event);
        }
    }

    /// Hands `event` to the sink. A landing goes on whatever the sink does.
    pub(crate) fn send_event(&self, event: LandQueueTrainEvent) {
        let sink = self
            .event_sink
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let Some(sink) = sink else { return };
        let sent = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| sink.emit(event)));
        if sent.is_err() {
            log::error!(target: "land_queue", "the receiver of merge-train events panicked");
        }
    }

    /// Reports "idle" for a retired lane whose last event still says it is at
    /// work, as after a batch that failed. One that ended with a landing keeps
    /// saying so. Also forgets the oldest finished trains.
    fn train_ended(&self, key: &LaneKey) {
        let _order = self
            .event_order
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let idle = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let inner = &mut *guard;
            // A submission after the retirement started a new worker: the train is
            // that worker's now, and so is its end.
            let idle = if inner.lanes.contains_key(key) {
                None
            } else {
                inner.train_states.get_mut(key).and_then(|state| {
                    let event = &mut state.last_event;
                    if !event.active {
                        return None;
                    }
                    event.transition = "idle".to_string();
                    event.active = false;
                    event.slots.clear();
                    event.timestamp_ms = now_epoch_ms().max(0) as u64;
                    state.last_emitted_transition = Some(event.transition.clone());
                    state.last_emitted_at = Some(Instant::now());
                    Some(event.clone())
                })
            };
            let mut finished: Vec<(u64, LaneKey)> = inner
                .train_states
                .iter()
                .filter(|(key, _)| !inner.lanes.contains_key(*key))
                .map(|(key, state)| (state.last_event.timestamp_ms, key.clone()))
                .collect();
            if let Some(extra) = finished.len().checked_sub(MAX_FINISHED_TRAINS) {
                finished.sort_by_key(|(at, _)| *at);
                for (_, key) in finished.into_iter().take(extra) {
                    inner.train_states.remove(&key);
                }
            }
            idle
        };
        if let Some(event) = idle {
            self.send_event(event);
        }
    }

    /// Returns deduplicated merge-base SHAs for every queued or executing land
    /// entry targeting `repo`, so DevMap generation pruning can pin in-flight
    /// base generations while branches remain queued.
    pub fn active_merge_base_shas(&self, repo: &Path) -> Vec<String> {
        let common_dir = resolve_git_common_dir(repo)
            .ok()
            .and_then(|p| p.canonicalize().ok())
            .or_else(|| repo.canonicalize().ok())
            .unwrap_or_else(|| repo.to_path_buf());

        let matching_lanes: Vec<Arc<Lane>> = {
            let inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            inner
                .lanes
                .iter()
                .filter(|(key, _)| key.repo_common_dir == common_dir)
                .map(|(_, lane)| Arc::clone(lane))
                .collect()
        };

        let mut active_pairs: Vec<(String, String)> = Vec::new();
        for lane in matching_lanes {
            let q = lane
                .queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for entry in q.iter() {
                if entry.is_canceled() {
                    continue;
                }
                let state = *entry
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if state != EntryState::Done {
                    active_pairs.push((
                        entry.req.target_branch.clone(),
                        entry.req.source_oid.clone(),
                    ));
                }
            }
        }

        let mut pinned = Vec::new();
        let mut seen = HashSet::new();
        for (target_branch, source_oid) in active_pairs {
            let target_ref = format!("refs/heads/{target_branch}");
            if let Ok(mb) =
                crate::engine::git_cli::git_text(repo, &["merge-base", &target_ref, &source_oid])
            {
                let sha = mb.trim().to_string();
                if !sha.is_empty() && seen.insert(sha.clone()) {
                    pinned.push(sha);
                }
            }
        }
        pinned
    }

    /// Prunes old DevMap generations for `repo` via
    /// [`devmap_store::Store::prune_generations_keeping`], pinning every active
    /// Land Queue merge-base SHA so in-flight branches retain their base spans.
    pub fn prune_devmap_generations_for_repo(
        &self,
        repo: &Path,
        keep_generations: usize,
    ) -> Result<usize, String> {
        let canon = repo.canonicalize().unwrap_or_else(|_| repo.to_path_buf());
        let db_path = devmap_extract::paths::store_path(&canon);
        if !db_path.is_file() {
            return Ok(0);
        }
        let pinned = self.active_merge_base_shas(&canon);
        let pin_refs: Vec<&str> = pinned.iter().map(String::as_str).collect();
        let store = devmap_store::Store::open(&db_path)
            .map_err(|e| format!("failed to open DevMap store for pruning: {e}"))?;
        store
            .prune_generations_keeping(keep_generations, &pin_refs)
            .map_err(|e| format!("failed to prune DevMap generations: {e}"))
    }

    #[cfg(test)]
    pub(crate) fn with_verifier(config: LandQueueConfig, verifier: ScratchVerifier) -> Self {
        let mut reg = Self::new(config);
        reg.scratch_verifier = Some(verifier);
        reg
    }

    #[cfg(test)]
    pub(crate) fn with_batch_gate_and_verifier(
        config: LandQueueConfig,
        gate: BatchUpdateGate,
        verifier: ScratchVerifier,
    ) -> Self {
        let mut reg = Self::new(config);
        reg.batch_gate = Some(gate);
        reg.scratch_verifier = Some(verifier);
        reg
    }

    #[cfg(test)]
    pub(crate) fn with_policy_verifier(
        config: LandQueueConfig,
        verifier: PolicyScratchVerifier,
    ) -> Self {
        let mut reg = Self::new(config);
        reg.policy_verifier = Some(verifier);
        reg
    }

    #[cfg(test)]
    pub(crate) fn with_batch_gate_and_policy_verifier(
        config: LandQueueConfig,
        gate: BatchUpdateGate,
        verifier: PolicyScratchVerifier,
    ) -> Self {
        let mut reg = Self::new(config);
        reg.batch_gate = Some(gate);
        reg.policy_verifier = Some(verifier);
        reg
    }

    #[cfg(test)]
    pub(crate) fn with_free_space(mut self, free_space: FreeSpace) -> Self {
        self.free_space_override = Some(free_space);
        self
    }

    #[cfg(test)]
    pub(crate) fn with_shed_override<F>(mut self, shed: F) -> Self
    where
        F: Fn() -> crate::sysload::Shed + Send + Sync + 'static,
    {
        self.shed_override = Some(Arc::new(shed));
        self
    }

    #[cfg(test)]
    pub(crate) fn with_speculative_runtime_override(mut self, active: bool) -> Self {
        self.speculative_runtime_override = Some(active);
        self
    }

    #[cfg(all(test, feature = "research-speculative-train"))]
    fn with_policy_gate(mut self, gate: PolicyGate) -> Self {
        self.policy_gate = Some(gate);
        self
    }

    /// [`harness_policy_gate`] for a batch of this queue.
    fn ask_policy_gate(
        &self,
        route: HostRoute,
        repo: &Path,
        args: &GateArgv<'_>,
    ) -> Result<(), CommandError> {
        #[cfg(all(test, feature = "research-speculative-train"))]
        if let Some(gate) = &self.policy_gate {
            return gate(route, args);
        }
        harness_policy_gate(route, repo, args)
    }

    /// Whether the speculative train is compiled in and switched on at
    /// runtime (`research_runtime::is_speculative_train_active`).
    fn speculative_train_active(&self) -> bool {
        #[cfg(test)]
        if let Some(active) = self.speculative_runtime_override {
            return cfg!(feature = "research-speculative-train") && active;
        }
        crate::engine::research_runtime::is_speculative_train_active()
    }

    #[cfg(test)]
    pub(crate) fn with_devmap_scorer(mut self, scorer: DevMapImpactScorer) -> Self {
        self.devmap_scorer = Some(scorer);
        self
    }

    #[cfg(test)]
    fn with_test_selector(mut self, selector: TestSelector) -> Self {
        self.test_selector = Some(selector);
        self
    }

    /// Replaces the code map's selection when a test set its own.
    #[cfg(test)]
    fn select_tests(
        &self,
        mut manifest: crate::ci_local::PreResolvedTestManifest,
    ) -> crate::ci_local::PreResolvedTestManifest {
        if let Some(selector) = self.test_selector {
            let tests = selector(&manifest.seeds);
            let tests: Vec<&str> = tests.iter().map(String::as_str).collect();
            manifest.affected = crate::ci_local::ok_affected(&tests);
        }
        manifest
    }

    #[cfg(test)]
    pub(crate) fn verdict_cache_hits(&self) -> usize {
        self.verdict_cache_hits.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn tree_cache_hits(&self) -> usize {
        self.tree_cache_hits.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn parallel_bisect_runs(&self) -> usize {
        self.parallel_bisect_runs.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn speculative_lookahead_runs(&self) -> usize {
        self.speculative_lookahead_runs.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn cached_verdict_for(
        &self,
        repo: &Path,
        target_branch: &str,
        key: &crate::engine::land_proposals::ConflictFileKey,
    ) -> Option<crate::engine::land_proposals::FileResolutionVerdict> {
        let common_dir = resolve_git_common_dir(repo).ok()?;
        let lane_key = LaneKey {
            repo_common_dir: common_dir,
            target_branch: target_branch.to_string(),
        };
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(lane) = inner.lanes.get(&lane_key) {
            let cache = lane
                .conflict_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            return cache.get_current(key).cloned();
        }
        inner
            .key_states
            .get(&lane_key)?
            .conflict_cache
            .get_current(key)
            .cloned()
    }

    /// Runs the verifier on a scratch checkout. A verifier that panics is a
    /// failed check, so it is isolated like any other and stops no other lane.
    fn verify_candidate(
        &self,
        scratch: &Path,
        candidate: &str,
        policy: ScratchVerificationPolicy,
        pre_resolved: Option<&crate::ci_local::PreResolvedTestManifest>,
    ) -> Result<ScratchVerifyOutcome, String> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.run_verifier(scratch, candidate, policy, pre_resolved)
        }))
        .unwrap_or_else(|payload| {
            Err(format!(
                "the check panicked: {}",
                crate::supervisor::payload_text(payload.as_ref())
            ))
        })
    }

    fn run_verifier(
        &self,
        scratch: &Path,
        candidate: &str,
        policy: ScratchVerificationPolicy,
        pre_resolved: Option<&crate::ci_local::PreResolvedTestManifest>,
    ) -> Result<ScratchVerifyOutcome, String> {
        #[cfg(test)]
        if let Some(ref verifier) = self.policy_verifier {
            return verifier(scratch, candidate, policy, pre_resolved);
        }
        if let Some(ref verifier) = self.scratch_verifier {
            verifier(scratch, candidate).map(|()| ScratchVerifyOutcome::FullSuitePassed)
        } else {
            run_ci_local_verifier_with_policy(scratch, candidate, policy, pre_resolved)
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

    /// Submits a batch of [`LandRequest`]s concurrently and returns per-request
    /// outcomes paired with [`LandPlanMeta`] in original caller input order.
    pub fn submit_batch_with_plan(
        self: &Arc<Self>,
        requests: Vec<LandRequest>,
    ) -> Vec<(Result<LandOutcome, LandError>, LandPlanMeta)> {
        submit_batch_with_plan_inner(RegistryRef::Arc(Arc::clone(self)), requests)
    }

    /// Submits a batch of [`LandRequest`]s concurrently through a `'static`
    /// [`LandQueueRegistry`] and returns per-request outcomes paired with
    /// [`LandPlanMeta`] in original caller input order.
    pub fn submit_batch_with_plan_static(
        &'static self,
        requests: Vec<LandRequest>,
    ) -> Vec<(Result<LandOutcome, LandError>, LandPlanMeta)> {
        submit_batch_with_plan_inner(RegistryRef::Static(self), requests)
    }

    fn lane_exec_lock(&self, key: &LaneKey) -> Arc<Mutex<()>> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(
            inner
                .lane_exec_locks
                .entry(key.clone())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    /// Verifies, gates through [`crate::engine::land_proposals::decide_land`], and
    /// atomically CAS-lands a resolved conflict proposal tree onto `target_branch`.
    ///
    /// Executes strictly under the per-branch lane lock and an [`ObjectQuarantine`],
    /// never mutating the user's working tree or `.git/index`. Only advances
    /// `refs/gitpulse/green/<target_branch>` on a full-suite scratch verification pass,
    /// and drops the parked proposal ref only after CAS publication succeeds.
    pub fn land_resolved_proposal(
        &self,
        req: ResolvedProposalLandRequest,
    ) -> Result<ResolvedProposalLandOutcome, LandError> {
        use crate::engine::land_proposals::{
            branch_proposal_hash, decide_land, is_full_lowercase_oid, read_proposal_by_ref,
            validate_proposal_ref, validate_trailer_value, LandDecisionInput,
        };

        if self.is_closed() {
            return Err(LandError::Failed {
                message: "land queue is closed".into(),
            });
        }
        if req
            .cancel
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Acquire))
        {
            return Err(LandError::Canceled);
        }

        let target_branch = req
            .target_branch
            .strip_prefix("refs/heads/")
            .unwrap_or(&req.target_branch)
            .to_string();
        let expected_branch_hash =
            branch_proposal_hash(&target_branch).map_err(|e| LandError::InvalidArgument {
                message: e.into_message(),
            })?;
        validate_proposal_ref(&req.proposal_ref).map_err(|e| LandError::InvalidArgument {
            message: e.into_message(),
        })?;
        if !is_full_lowercase_oid(&req.tree_oid) {
            return Err(LandError::InvalidArgument {
                message: format!(
                    "resolved tree OID must be full lowercase hex, got {:?}",
                    req.tree_oid
                ),
            });
        }
        if !is_full_lowercase_oid(&req.expected_target_tip_oid) {
            return Err(LandError::InvalidArgument {
                message: format!(
                    "expected_target_tip_oid must be full lowercase hex, got {:?}",
                    req.expected_target_tip_oid
                ),
            });
        }
        let resolver =
            validate_trailer_value(&req.resolver).map_err(|e| LandError::InvalidArgument {
                message: format!("invalid Resolver trailer: {}", e.into_message()),
            })?;
        let requested_by =
            validate_trailer_value(&req.requested_by).map_err(|e| LandError::InvalidArgument {
                message: format!("invalid Requested-By trailer: {}", e.into_message()),
            })?;

        refuse_partial_clone(&req.repo).map_err(|e| LandError::Failed {
            message: e.into_message(),
        })?;

        let key = lane_key(&req.repo, &target_branch);
        let exec_lock = self.lane_exec_lock(&key);
        let _lane_guard = exec_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let mut ticket_req =
            LandRequest::new(&req.repo, &target_branch, &target_branch, &req.tree_oid);
        ticket_req.branch_wide_ticket = true;
        ticket_req.cancel = req.cancel.clone();
        let ticket_guard = acquire_single_ticket(&req.repo, &key, &ticket_req)?;

        let pkg = read_proposal_by_ref(&req.repo, &req.proposal_ref)
            .map_err(|e| LandError::Failed {
                message: e.into_message(),
            })?
            .ok_or_else(|| LandError::InvalidArgument {
                message: format!("proposal ref {} does not exist", req.proposal_ref),
            })?;

        if pkg.summary.branch_hash != expected_branch_hash {
            return Err(LandError::InvalidArgument {
                message: format!(
                    "proposal ref {} belongs to branch hash {}, which does not match target branch {} ({expected_branch_hash})",
                    req.proposal_ref, pkg.summary.branch_hash, target_branch
                ),
            });
        }

        if let Some(ref expected_proposal_oid) = req.expected_proposal_commit_oid {
            if pkg.summary.proposal_commit_oid != *expected_proposal_oid {
                return Err(LandError::CasExhausted {
                    message: format!(
                        "proposal ref {} moved from {expected_proposal_oid} to {}",
                        req.proposal_ref, pkg.summary.proposal_commit_oid
                    ),
                });
            }
        }

        let actual_tip = read_target_tip(&req.repo, &target_branch)?;
        if actual_tip != req.expected_target_tip_oid {
            return Err(LandError::CasExhausted {
                message: format!(
                    "target branch {target_branch} moved from {} to {actual_tip}",
                    req.expected_target_tip_oid
                ),
            });
        }

        // Fast-fail non-verification decide_land blockers (held files, unresolved files,
        // missing answer) before spawning a scratch checkout.
        let pre_decision = decide_land(&LandDecisionInput {
            answer: Some(&req.answer),
            candidate_tree_oid: &req.tree_oid,
            verified_tree_oid: Some(&req.tree_oid),
            verify_required: true,
        });
        if !pre_decision.allowed {
            return Err(LandError::Rejected {
                message: pre_decision
                    .reason_message()
                    .unwrap_or_else(|| "decide_land blocked resolved proposal".to_string()),
            });
        }

        let subject = req
            .commit_message
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("Merge resolved conflict proposal for {target_branch}"));
        let effective_session = resolve_proposal_session(
            &req.repo,
            &pkg.summary.source_commit_oid,
            req.session.as_ref(),
            req.resolver_session.as_ref(),
            resolver,
        );
        let raw_message =
            format!("{subject}\n\nResolver: {resolver}\nRequested-By: {requested_by}");
        let message = apply_provenance_trailers(
            &req.repo,
            &raw_message,
            effective_session.as_ref().map(|session| &session.context),
        );

        // The commit below runs no hook, so like any other landing it is refused
        // where one is set up. The proposal stays.
        let mut gate = |args: &GateArgv<'_>| harness_policy_gate(req.route, &req.repo, args);
        let hooks = active_commit_hooks(&req.repo, &mut gate).map_err(|e| LandError::Failed {
            message: e.into_message(),
        })?;
        if !hooks.is_empty() {
            return Err(LandError::CommitHooks { hooks });
        }

        let mut quarantine = QuarantineSession::open(&req.repo, Instant::now() + DEFAULT_TIMEOUT)?;
        if !quarantine.commit_exists(&pkg.summary.source_commit_oid)? {
            return Err(LandError::InvalidArgument {
                message: format!(
                    "proposal source commit {} does not exist",
                    pkg.summary.source_commit_oid
                ),
            });
        }
        let resolved_tree_check = quarantine.tree_of(&req.tree_oid)?;
        if resolved_tree_check != req.tree_oid {
            return Err(LandError::InvalidArgument {
                message: format!(
                    "resolved tree OID {} resolved to unexpected tree {resolved_tree_check}",
                    req.tree_oid
                ),
            });
        }
        let candidate_commit_oid = quarantine.commit_tree(
            &req.tree_oid,
            &actual_tip,
            Some(&pkg.summary.source_commit_oid),
            &message,
        )?;
        // Packed before verification, like an ordinary landing. The scratch
        // checkout's HEAD names this commit: while it existed only in the
        // quarantine, every git command in a verification step failed with "bad
        // object HEAD", and a crash left a worktree HEAD that broke `git gc`. A
        // landing that fails from here on leaves one pack behind. The scratch
        // checkout's HEAD keeps it reachable until that checkout is next used;
        // after that, gc can remove it.
        quarantine.pack_and_migrate()?;
        drop(quarantine);

        // Fail-closed scratch verification on the merge commit.
        let policy = self
            .config
            .resolve_verification_policy(&req.repo, &target_branch);
        let manifest = match policy {
            ScratchVerificationPolicy::RequireFullSuite => {
                crate::ci_local::PreResolvedTestManifest::full_suite(format!(
                    "branch `{target_branch}` policy requires full suite"
                ))
            }
            ScratchVerificationPolicy::AcceptNarrowed
            | ScratchVerificationPolicy::PromoteToFullSuite => {
                pre_resolve_affected_manifest(&req.repo, &actual_tip, &candidate_commit_oid, None)
            }
        };
        let mut verify_outcome: Option<ScratchVerifyOutcome> = None;
        let mut gate = |args: &GateArgv<'_>| harness_policy_gate(req.route, &req.repo, args);
        let mut verifier = |scratch: &Path, candidate: &str| {
            let outcome = self.verify_candidate(scratch, candidate, policy, Some(&manifest))?;
            verify_outcome = Some(outcome);
            Ok(())
        };
        let report = verify_candidate_in_scratch_in_slot(
            &req.repo,
            &candidate_commit_oid,
            0,
            &mut verifier,
            &mut gate,
        )
        .map_err(map_integrate_failure)?;

        if !report.verified {
            return Err(LandError::Rejected {
                message: "scratch verification did not verify the candidate commit".into(),
            });
        }

        let verified_tree_run = git_captured(
            &req.repo,
            &[
                "rev-parse",
                "--verify",
                &format!("{candidate_commit_oid}^{{tree}}"),
            ],
        )
        .map_err(|e| LandError::Failed {
            message: e.into_message(),
        })?
        .require_complete("git rev-parse")
        .map_err(|e| LandError::Failed {
            message: e.into_message(),
        })?;
        if !verified_tree_run.success {
            return Err(LandError::Failed {
                message: format!(
                    "failed to resolve verified tree for {candidate_commit_oid}: {}",
                    String::from_utf8_lossy(&verified_tree_run.stderr).trim()
                ),
            });
        }
        let verified_tree_oid = String::from_utf8_lossy(&verified_tree_run.stdout)
            .trim()
            .to_string();

        let decision = decide_land(&LandDecisionInput {
            answer: Some(&req.answer),
            candidate_tree_oid: &req.tree_oid,
            verified_tree_oid: Some(&verified_tree_oid),
            verify_required: true,
        });
        if !decision.allowed {
            return Err(LandError::Rejected {
                message: decision
                    .reason_message()
                    .unwrap_or_else(|| "decide_land blocked resolved proposal".to_string()),
            });
        }

        let green_ref_advanced =
            matches!(verify_outcome, Some(ScratchVerifyOutcome::FullSuitePassed));
        let verified_tip = green_ref_advanced.then_some(candidate_commit_oid.as_str());
        let mut scratch_note = scratch_report_note(report);
        if matches!(verify_outcome, Some(ScratchVerifyOutcome::NarrowedPassed)) {
            scratch_note = join_notes(
                scratch_note,
                Some(format!(
                    "narrowed verification passed (passed-affected); refs/gitpulse/green/{target_branch} not advanced (full suite required for green ref)"
                )),
            );
        }

        let identities = [(
            pkg.summary.source_commit_oid.clone(),
            candidate_commit_oid.clone(),
        )];
        let session_notes: Vec<(String, LandingSession)> = effective_session
            .into_iter()
            .map(|session| (candidate_commit_oid.clone(), session))
            .collect();
        let publish = self.publish_attempt(
            &req.repo,
            &target_branch,
            &actual_tip,
            &candidate_commit_oid,
            &identities,
            &session_notes,
            1,
            verified_tip,
            true,
            req.route,
        );
        drop(ticket_guard);

        match publish {
            PublishOutcome::Applied {
                checkout_advanced,
                checkout_note,
                green_ref_note,
            } => {
                let proposal_dropped = drop_proposal_best_effort(
                    &req.repo,
                    &target_branch,
                    &pkg.summary.source_commit_oid,
                );
                Ok(ResolvedProposalLandOutcome {
                    proposal_ref: pkg.summary.ref_name,
                    target_branch,
                    source_commit_oid: pkg.summary.source_commit_oid,
                    tree_oid: req.tree_oid,
                    verified_tree_oid,
                    landed_oid: candidate_commit_oid,
                    green_ref_advanced,
                    green_ref_note: join_notes(green_ref_note, scratch_note),
                    checkout_advanced,
                    checkout_note,
                    proposal_dropped,
                    proposes: decision.proposes,
                })
            }
            PublishOutcome::LostCas(msg) => Err(LandError::CasExhausted { message: msg }),
            PublishOutcome::Rejected(msg) => Err(LandError::Rejected { message: msg }),
            PublishOutcome::Failed(err) => Err(err),
        }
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
            cancel_speculation_if_active(&lane);
            let _q = lane
                .queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            lane.cv.notify_all();
        }
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    fn effective_free_space(&self) -> FreeSpace {
        #[cfg(test)]
        if let Some(f) = self.free_space_override {
            return f;
        }
        crate::sysload::free_bytes
    }

    /// Resolves effective speculative merge-train and lookahead settings for
    /// `(repo, target_branch)`.
    ///
    /// For [`LandQueueRegistry::global`], starts from live host settings in
    /// `tools.json` (`crate::tool_config::land_queue()`) so updates saved via
    /// IPC apply without restarting the process; for explicit test registries,
    /// starts from `self.config`. Trusted `.waylode/ci.toml` `[land_queue]`
    /// overrides apply on top. If `.waylode/ci.toml` exists in an untrusted
    /// repository or fails to parse, fails closed (`speculative_train_enabled =
    /// false`, `speculative_train_depth = 1`, `speculative_lookahead = false`).
    pub fn resolve_speculative_settings(
        &self,
        repo: &Path,
        target_branch: &str,
    ) -> ResolvedSpeculativeSettings {
        if !self.speculative_train_active() {
            return ResolvedSpeculativeSettings {
                speculative_train_enabled: false,
                speculative_train_depth: 1,
                speculative_lookahead: false,
            };
        }
        let mut resolved = if self.use_runtime_config {
            let host = crate::tool_config::land_queue();
            ResolvedSpeculativeSettings {
                speculative_train_enabled: host.speculative_train_enabled,
                speculative_train_depth: host
                    .speculative_train_depth
                    .clamp(1, MAX_SPECULATIVE_TRAIN_DEPTH),
                speculative_lookahead: host.speculative_lookahead,
            }
        } else {
            ResolvedSpeculativeSettings {
                speculative_train_enabled: self.config.speculative_train_enabled,
                speculative_train_depth: self
                    .config
                    .speculative_train_depth
                    .clamp(1, MAX_SPECULATIVE_TRAIN_DEPTH),
                speculative_lookahead: self.config.speculative_lookahead,
            }
        };

        match crate::ci_local::load_declarative_ci_config(repo) {
            Ok(Some(ci_cfg)) => {
                if let Some(lq) = ci_cfg.land_queue {
                    if let Some(enabled) = lq.speculative_train_enabled {
                        resolved.speculative_train_enabled = enabled;
                    }
                    if let Some(depth) = lq.speculative_train_depth {
                        resolved.speculative_train_depth =
                            depth.clamp(1, MAX_SPECULATIVE_TRAIN_DEPTH);
                    }
                    if let Some(lookahead) = lq.speculative_lookahead {
                        resolved.speculative_lookahead = lookahead;
                    }
                }
            }
            Ok(None) => {}
            Err(err) => {
                log::warn!(
                    target: "land_queue",
                    "failing closed speculative settings for {} on {}: {}",
                    repo.display(),
                    target_branch,
                    err.message()
                );
                resolved.speculative_train_enabled = false;
                resolved.speculative_train_depth = 1;
                resolved.speculative_lookahead = false;
            }
        }

        resolved.speculative_train_depth = resolved
            .speculative_train_depth
            .clamp(1, MAX_SPECULATIVE_TRAIN_DEPTH);
        resolved
    }

    fn is_load_shedding(&self) -> bool {
        #[cfg(test)]
        if let Some(ref override_fn) = self.shed_override {
            let shed = override_fn();
            return shed.background || shed.reactive;
        }
        crate::engine::process::is_shedding()
    }

    /// Returns `true` when scratch pool capacity, disk headroom, host load
    /// governor, and CPU parallelism allow concurrent scratch worktrees for
    /// parallel bisection or speculative lookahead. Degrades gracefully to
    /// sequential verification whenever any budget check fails.
    fn can_parallel_bisect(&self, repo: &Path) -> bool {
        if self.config.scratch_pool_capacity < 2 {
            return false;
        }
        if self.is_load_shedding() {
            return false;
        }
        let cpus = std::thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(1);
        if cpus < 2 {
            return false;
        }
        let probe_path = resolve_git_common_dir(repo).unwrap_or_else(|_| repo.to_path_buf());
        if let Reading::Value(free) =
            crate::engine::cow_clone::read_free(self.effective_free_space(), &probe_path)
        {
            if free < self.config.parallel_bisect_min_free_bytes {
                return false;
            }
        }
        true
    }

    /// Checks the scoped `(tree_oid, policy, runner_fingerprint)` cache before
    /// launching `verify_candidate_in_scratch`. On a cache hit, reuses the
    /// cached verdict without invoking the scratch verifier; on a miss, runs
    /// scratch verification inside the bounded worktree pool and populates the
    /// scoped cache on pass.
    ///
    /// A tree in `failed_trees` failed earlier in this batch and fails again,
    /// before any passed verdict is looked up. A check that could not run is not
    /// remembered.
    #[allow(clippy::too_many_arguments)]
    fn verify_or_reuse_cached_tree(
        &self,
        repo: &Path,
        target_branch: &str,
        base_tip: &str,
        candidate_tip: &str,
        candidate_tree_oid: Option<&str>,
        scoped_cache: &ScopedTreeVerificationCache,
        route: HostRoute,
        failed_trees: &FailedTrees,
    ) -> Result<ScratchVerifyResult, LandError> {
        if let Some(err) = known_failure(failed_trees, candidate_tree_oid) {
            return Err(err);
        }
        let policy = self.config.resolve_verification_policy(repo, target_branch);
        let manifest = match policy {
            ScratchVerificationPolicy::RequireFullSuite => {
                crate::ci_local::PreResolvedTestManifest::full_suite(format!(
                    "branch `{target_branch}` policy requires full suite"
                ))
            }
            ScratchVerificationPolicy::AcceptNarrowed
            | ScratchVerificationPolicy::PromoteToFullSuite => {
                let manifest = pre_resolve_affected_manifest(repo, base_tip, candidate_tip, None);
                #[cfg(test)]
                let manifest = self.select_tests(manifest);
                manifest
            }
        };
        let runner_fp = crate::ci_local::compute_runner_fingerprint(repo, Some(&manifest));

        if let Some(tree_oid) = candidate_tree_oid {
            if let Some(outcome) = scoped_cache.get(tree_oid, policy, &runner_fp) {
                #[cfg(test)]
                self.tree_cache_hits.fetch_add(1, Ordering::AcqRel);
                // Never advance refs/gitpulse/green/<target_branch> from a
                // cached NarrowedPassed outcome; only FullSuitePassed advances
                // the green ref on a cache hit.
                let (verified_tip, scratch_note) = if outcome
                    == ScratchVerifyOutcome::FullSuitePassed
                {
                    (Some(candidate_tip.to_string()), None)
                } else {
                    (
                            None,
                            Some(format!(
                                "narrowed verification cache hit (passed-affected); skipped refs/gitpulse/green/{target_branch} advancement"
                            )),
                        )
                };
                return Ok(ScratchVerifyResult {
                    verified_tip,
                    verified_tree_oid: Some(tree_oid.to_string()),
                    verify_outcome: Some(outcome),
                    scratch_note,
                    verify_scope: (policy, runner_fp),
                    cache_hit: true,
                });
            }
        }

        let mut verify_outcome: Option<ScratchVerifyOutcome> = None;
        let mut check_failed = false;
        let mut gate = |args: &GateArgv<'_>| self.ask_policy_gate(route, repo, args);
        let mut verifier = |scratch: &Path, candidate: &str| {
            let outcome = self
                .verify_candidate(scratch, candidate, policy, Some(&manifest))
                .inspect_err(|_| check_failed = true)?;
            verify_outcome = Some(outcome);
            Ok(())
        };
        match verify_candidate_in_scratch_pooled(
            repo,
            candidate_tip,
            &mut verifier,
            &mut gate,
            self.effective_free_space(),
            self.config.scratch_pool_capacity,
        ) {
            Ok(report) => {
                let mut verified_tree_oid: Option<String> = None;
                if report.verified {
                    if let (Some(tree_oid), Some(outcome)) = (candidate_tree_oid, verify_outcome) {
                        if scoped_cache
                            .insert(tree_oid, policy, &runner_fp, outcome)
                            .is_ok()
                        {
                            verified_tree_oid = Some(tree_oid.to_string());
                        }
                    }
                }
                let (verified_tip, scratch_note) = self.evaluate_verified_green_ref(
                    target_branch,
                    candidate_tip,
                    report,
                    verify_outcome,
                );
                Ok(ScratchVerifyResult {
                    verified_tip,
                    verified_tree_oid,
                    verify_outcome,
                    scratch_note,
                    verify_scope: (policy, runner_fp),
                    cache_hit: false,
                })
            }
            Err(failure) => {
                let err = map_integrate_failure(failure);
                if let Some(tree_oid) = candidate_tree_oid.filter(|_| check_failed) {
                    failed_trees
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .insert(tree_oid.to_string(), err.clone());
                }
                Err(err)
            }
        }
    }

    #[cfg(feature = "research-speculative-train")]
    fn arm_speculation(
        registry: &RegistryRef,
        lane: &Arc<Lane>,
        repo: &Path,
        base_tip: &str,
        expected_next_tip: &str,
    ) {
        let resolved = registry.resolve_speculative_settings(repo, &lane.key.target_branch);
        if !resolved.speculative_lookahead || !registry.can_parallel_bisect(repo) {
            return;
        }
        disarm_speculation(lane, true);
        let job = Arc::new(SpeculativeJob {
            repo: repo.to_path_buf(),
            base_tip: base_tip.to_string(),
            expected_next_tip: expected_next_tip.to_string(),
            cancel_discard: Arc::new(AtomicBool::new(false)),
            in_flight: Arc::new(AtomicBool::new(false)),
            handle: Mutex::new(None),
        });
        {
            let mut active = lane
                .active_speculation
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            active.lookahead = Some(job);
        }
        Self::maybe_spawn_speculative_worker(registry, lane);
    }

    #[cfg(feature = "research-speculative-train")]
    fn maybe_spawn_speculative_worker(registry: &RegistryRef, lane: &Arc<Lane>) {
        if registry.is_closed() {
            return;
        }
        let job = {
            let active = lane
                .active_speculation
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            active.lookahead.as_ref().cloned()
        };
        let Some(job) = job else {
            return;
        };
        if job.cancel_discard.load(Ordering::Acquire) {
            return;
        }
        let resolved = registry.resolve_speculative_settings(&job.repo, &lane.key.target_branch);
        if !resolved.speculative_lookahead || !registry.can_parallel_bisect(&job.repo) {
            return;
        }
        let max_size = *lane
            .max_size
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let snapshot: Vec<Arc<QueueEntry>> = {
            let q = lane
                .queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            q.iter()
                .take(max_size)
                .filter(|entry| {
                    if entry.is_canceled() {
                        return false;
                    }
                    let st = entry
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    *st == EntryState::Queued
                })
                .cloned()
                .collect()
        };
        if snapshot.is_empty() || !snapshot.iter().any(|e| e.req.verify_in_scratch) {
            return;
        }
        if job
            .in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }

        let worker_registry = registry.clone();
        let worker_lane = Arc::clone(lane);
        let worker_job = Arc::clone(&job);
        let thread_name = format!("land-speculate-{}", lane.key.target_branch);
        match crate::supervisor::spawn_one_of_many(thread_name, "land speculation", move || {
            worker_registry.run_speculative_prefix(&worker_lane, &worker_job, snapshot);
        }) {
            Ok(handle) => {
                let mut slot = job
                    .handle
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                *slot = Some(handle);
            }
            Err(_) => {
                job.in_flight.store(false, Ordering::Release);
            }
        }
    }

    #[cfg(not(feature = "research-speculative-train"))]
    #[inline]
    fn maybe_spawn_speculative_worker(_registry: &RegistryRef, _lane: &Arc<Lane>) {}

    #[cfg(feature = "research-speculative-train")]
    fn run_speculative_prefix(
        &self,
        lane: &Arc<Lane>,
        job: &Arc<SpeculativeJob>,
        snapshot: Vec<Arc<QueueEntry>>,
    ) {
        let spec_started = Instant::now();
        let mut soak_detail = std::collections::BTreeMap::new();
        let snapshot_len = snapshot.len();
        soak_detail.insert("snapshot_len".to_string(), serde_json::json!(snapshot_len));
        soak_detail.insert(
            "target_branch".to_string(),
            serde_json::json!(lane.key.target_branch),
        );
        let is_invalidated = |allow_expected_tip: bool| -> bool {
            if job.cancel_discard.load(Ordering::Acquire)
                || self.is_closed()
                || snapshot.iter().any(|e| e.is_canceled())
            {
                return true;
            }
            match read_target_tip(&job.repo, &lane.key.target_branch) {
                Ok(cur_tip) => {
                    cur_tip != job.base_tip
                        && !(allow_expected_tip && cur_tip == job.expected_next_tip)
                }
                Err(_) => true,
            }
        };

        if is_invalidated(true) {
            return;
        }

        let indices: Vec<usize> = (0..snapshot.len()).collect();
        let Ok(mut attempt) = self.run_quarantine_attempt(
            &job.repo,
            &lane.key.target_branch,
            &job.expected_next_tip,
            &lane.conflict_cache,
            &snapshot,
            &indices,
            snapshot.len(),
            0,
            0,
            false,
            // Nobody asked for this one: it is guesswork ahead of the queue.
            HostRoute::Unmarked,
        ) else {
            return;
        };

        if attempt.members.is_empty() || is_invalidated(true) {
            return;
        }

        // Keep speculative lookahead objects strictly isolated in the
        // quarantine directory — never call pack_and_migrate() here because
        // lookahead only warms the scoped tree verification cache and must
        // write zero objects into `<common>/objects/pack/`.
        attempt.quarantine.close_stream();

        let candidate_tree_oid = attempt
            .cur_tree_oid
            .clone()
            .or_else(|| attempt.quarantine.tree_of(&attempt.cur_tip).ok());
        let Some(tree_oid) = candidate_tree_oid else {
            return;
        };

        if is_invalidated(true) {
            return;
        }

        let policy = self
            .config
            .resolve_verification_policy(&job.repo, &lane.key.target_branch);
        let manifest = match policy {
            ScratchVerificationPolicy::RequireFullSuite => {
                crate::ci_local::PreResolvedTestManifest::full_suite(format!(
                    "branch `{}` policy requires full suite",
                    lane.key.target_branch
                ))
            }
            ScratchVerificationPolicy::AcceptNarrowed
            | ScratchVerificationPolicy::PromoteToFullSuite => pre_resolve_affected_manifest(
                &job.repo,
                &job.expected_next_tip,
                &attempt.cur_tip,
                Some(&attempt.quarantine),
            ),
        };
        let runner_fp = crate::ci_local::compute_runner_fingerprint(&job.repo, Some(&manifest));
        let scoped_cache = {
            let cache = lane
                .conflict_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cache.scoped_tree_cache()
        };
        if scoped_cache.get(&tree_oid, policy, &runner_fp).is_some() {
            return;
        }

        #[cfg(test)]
        self.speculative_lookahead_runs
            .fetch_add(1, Ordering::AcqRel);

        let mut verify_outcome: Option<ScratchVerifyOutcome> = None;
        let mut gate = |args: &GateArgv<'_>| {
            // As above: guesswork.
            harness_policy_gate(HostRoute::Unmarked, &job.repo, args)
        };
        let mut verifier = |scratch: &Path, candidate: &str| {
            let outcome = self.verify_candidate(scratch, candidate, policy, Some(&manifest))?;
            verify_outcome = Some(outcome);
            Ok(())
        };
        match verify_candidate_in_scratch_pooled_with_alternates(
            &job.repo,
            &attempt.cur_tip,
            Some(attempt.quarantine.path()),
            &mut verifier,
            &mut gate,
            self.effective_free_space(),
            self.config.scratch_pool_capacity,
        ) {
            Ok(report) => {
                if is_invalidated(true) {
                    return;
                }
                if report.verified {
                    if let Some(outcome) = verify_outcome {
                        let _ = scoped_cache.insert(&tree_oid, policy, &runner_fp, outcome);
                        let elapsed_ms =
                            u64::try_from(spec_started.elapsed().as_millis()).unwrap_or(0);
                        crate::engine::research_runtime::on_land_queue_speculative_event(
                            &job.repo,
                            "land_queue.speculative_lookahead",
                            "applied",
                            elapsed_ms,
                            0,
                            soak_detail,
                        );
                    }
                }
            }
            Err(err) => {
                if !is_invalidated(true) {
                    log_failed_speculative_check(
                        &lane.key.target_branch,
                        snapshot_len,
                        &map_integrate_failure(err).to_string(),
                    );
                }
            }
        }
        // Explicitly drop the quarantine after verification completes without
        // migrating objects into the live object store.
        drop(attempt.quarantine);
    }

    /// Computes the active speculative merge-train depth and any governor or
    /// low-disk clamp reason for `(repo, target_branch)`.
    pub fn effective_speculative_depth_with_reason(
        &self,
        repo: &Path,
        target_branch: &str,
    ) -> EffectiveSpeculativeDepth {
        let resolved = self.resolve_speculative_settings(repo, target_branch);
        if !resolved.speculative_train_enabled {
            return EffectiveSpeculativeDepth {
                configured_depth: 1,
                effective_depth: 1,
                clamp_reason: None,
            };
        }
        self.clamped_train_depth(repo, resolved.speculative_train_depth)
    }

    /// What is left of a train depth of `wanted` on this host now, and why.
    fn clamped_train_depth(&self, repo: &Path, wanted: usize) -> EffectiveSpeculativeDepth {
        let configured = wanted.clamp(1, MAX_SPECULATIVE_TRAIN_DEPTH);
        if configured <= 1 {
            return EffectiveSpeculativeDepth {
                configured_depth: 1,
                effective_depth: 1,
                clamp_reason: None,
            };
        }
        // Bound speculative concurrency under the host load governor so CPU
        // or memory pressure never spawns parallel scratch verifications.
        if self.is_load_shedding() {
            return EffectiveSpeculativeDepth {
                configured_depth: configured,
                effective_depth: 1,
                clamp_reason: Some(
                    "Host load governor shedding active (clamped to depth 1)".to_string(),
                ),
            };
        }
        // Bound speculative scratch worktrees under LOW_DISK_FLOOR.
        if let crate::sysload::Reading::Value(free) =
            crate::engine::cow_clone::read_free(self.effective_free_space(), repo)
        {
            if free < crate::sysload::LOW_DISK_FLOOR {
                return EffectiveSpeculativeDepth {
                    configured_depth: configured,
                    effective_depth: 1,
                    clamp_reason: Some(
                        "Free disk below LOW_DISK_FLOOR (clamped to depth 1)".to_string(),
                    ),
                };
            }
        }
        EffectiveSpeculativeDepth {
            configured_depth: configured,
            effective_depth: configured,
            clamp_reason: None,
        }
    }

    /// Computes the active speculative merge-train depth for `(repo,
    /// target_branch)`, combining resolved host/repository config with host
    /// load governor shedding and `LOW_DISK_FLOOR` headroom.
    pub fn effective_speculative_depth(&self, repo: &Path, target_branch: &str) -> usize {
        self.effective_speculative_depth_with_reason(repo, target_branch)
            .effective_depth
    }

    fn run_lane(registry: RegistryRef, lane: Arc<Lane>) {
        let mut guard = LaneWorkerGuard {
            registry: &registry,
            lane: &lane,
            batch: Vec::new(),
        };
        #[cfg(feature = "research-speculative-train")]
        let mut prefetched_spec: Option<SpeculativePrepared> = None;
        #[cfg(feature = "research-speculative-train")]
        let mut pipeline = SpeculativeTrainPipeline::new();

        loop {
            let started = Instant::now();
            #[cfg(feature = "research-speculative-train")]
            let outcome = if let Some(spec) = prefetched_spec.take() {
                let exec_lock = registry.lane_exec_lock(&lane.key);
                let _lane_guard = exec_lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                registry.execute_speculative_or_rebuild(&registry, &lane, spec, &mut pipeline)
            } else if let Some((batch, invalidations)) = pipeline.next_reclaimed() {
                guard.batch.clone_from(&batch);
                let exec_lock = registry.lane_exec_lock(&lane.key);
                let _lane_guard = exec_lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                registry.execute_batch_with_speculation(
                    &registry,
                    &lane,
                    batch,
                    0,
                    invalidations,
                    &mut pipeline,
                )
            } else {
                let Some(mut batch) = registry.collect_batch(&lane) else {
                    pipeline.abort_and_drain(&registry, &lane);
                    if pipeline.has_reclaimed() {
                        continue;
                    }
                    return;
                };
                guard.batch.clone_from(&batch);
                registry.order_batch_by_devmap(&lane.key, &mut batch);
                let exec_lock = registry.lane_exec_lock(&lane.key);
                let _lane_guard = exec_lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                registry.execute_batch_with_speculation(
                    &registry,
                    &lane,
                    batch,
                    0,
                    0,
                    &mut pipeline,
                )
            };
            #[cfg(not(feature = "research-speculative-train"))]
            let outcome = {
                let Some(mut batch) = registry.collect_batch(&lane) else {
                    disarm_speculation(&lane, true);
                    return;
                };
                guard.batch.clone_from(&batch);
                registry.order_batch_by_devmap(&lane.key, &mut batch);
                let exec_lock = registry.lane_exec_lock(&lane.key);
                let _lane_guard = exec_lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                registry.execute_batch_with_speculation(&registry, &lane, batch, 0, 0)
            };
            disarm_speculation(&lane, false);
            let took = started.elapsed();

            match outcome {
                BatchExecutionNext::None => {}
                #[cfg(feature = "research-speculative-train")]
                BatchExecutionNext::PromotedSpeculative(spec) => {
                    guard.batch.clone_from(&spec.batch);
                    prefetched_spec = Some(*spec);
                }
            }

            let mut max_size = lane
                .max_size
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *max_size = adapt_batch_size(
                *max_size,
                took,
                registry.config.target_latency,
                registry.config.hard_cap,
            );
        }
    }

    /// Attempts to drain a batch from `lane.queue` without retiring the lane if
    /// empty, waiting up to `stop_waiting`, `abort_flag`, or `window` for
    /// speculative coalescing. Canceled queued entries are skipped and delivered
    /// `LandError::Canceled` after releasing `lane.queue`.
    #[cfg(feature = "research-speculative-train")]
    fn collect_speculative_batch(
        &self,
        lane: &Arc<Lane>,
        abort_flag: &AtomicBool,
        stop_waiting: &AtomicBool,
    ) -> Option<Vec<Arc<QueueEntry>>> {
        let max_size = *lane
            .max_size
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut q = lane
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        loop {
            if abort_flag.load(Ordering::Acquire) || self.is_closed() {
                return None;
            }
            if stop_waiting.load(Ordering::Acquire) {
                if q.is_empty() {
                    return None;
                }
                break;
            }
            if q.is_empty() {
                let (guard, _) = lane
                    .cv
                    .wait_timeout(q, Duration::from_millis(5))
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                q = guard;
                continue;
            }
            // Do not speculatively pre-build batches that request cross-process
            // SQLite hot-file FIFO tickets; let them run strictly in-order.
            if q.iter()
                .take(max_size)
                .any(|e| e.req.branch_wide_ticket || !e.req.hot_files.is_empty())
            {
                return None;
            }
            if q.len() >= max_size {
                break;
            }
            let first_deadline = q[0].enqueued + self.config.window;
            let now = Instant::now();
            if now >= first_deadline {
                break;
            }
            let remaining = first_deadline
                .saturating_duration_since(now)
                .min(Duration::from_millis(5));
            let (guard, _) = lane
                .cv
                .wait_timeout(q, remaining)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            q = guard;
        }

        if abort_flag.load(Ordering::Acquire) || self.is_closed() {
            return None;
        }

        if q.iter()
            .take(max_size)
            .any(|e| e.req.branch_wide_ticket || !e.req.hot_files.is_empty())
        {
            return None;
        }

        let mut batch = Vec::with_capacity(max_size);
        let mut canceled_entries = Vec::new();
        while batch.len() < max_size {
            let Some(front) = q.front() else {
                break;
            };
            if front.req.branch_wide_ticket || !front.req.hot_files.is_empty() {
                break;
            }
            let Some(entry) = q.pop_front() else {
                break;
            };
            let mut st = entry
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *st == EntryState::Queued {
                *st = EntryState::Executing;
                if entry.is_canceled() {
                    canceled_entries.push(Arc::clone(&entry));
                } else {
                    batch.push(Arc::clone(&entry));
                }
            }
        }
        // Under the queue lock, so a request is always in one of the two.
        lane.active_speculation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take_from_queue(&batch);
        drop(q);
        for entry in canceled_entries {
            entry.deliver(Err(LandError::Canceled), LandPlanMeta::default());
        }
        if batch.is_empty() {
            None
        } else {
            Some(batch)
        }
    }

    /// Orders queued entries before batch assembly using DevMap blast-radius
    /// and affected-test signals so independent changes land ahead of coupled
    /// changes. Falls back cleanly to exact FIFO order when DevMap data is
    /// unavailable.
    fn order_batch_by_devmap(&self, key: &LaneKey, batch: &mut [Arc<QueueEntry>]) {
        if batch.len() <= 1 {
            return;
        }
        let repo = batch[0].req.repo.clone();
        #[cfg(test)]
        let has_test_scorer = self.devmap_scorer.is_some();
        #[cfg(not(test))]
        let has_test_scorer = false;
        if !has_test_scorer && !crate::codeintel::devmap_db_path(&repo.to_string_lossy()).is_file()
        {
            return;
        }
        let Ok(tip) = read_target_tip(&repo, &key.target_branch) else {
            return;
        };

        let mut impacts: Vec<Option<BranchImpact>> = Vec::with_capacity(batch.len());
        let mut any_available = false;
        for entry in batch.iter() {
            let impact = self.query_branch_impact(&repo, &tip, &entry.req);
            if impact.is_some() {
                any_available = true;
            }
            impacts.push(impact);
        }
        // Clean FIFO fallback when DevMap data is unavailable.
        if !any_available {
            return;
        }

        let n = batch.len();
        let mut coupling_degree = vec![0usize; n];
        let mut blast_sizes = vec![usize::MAX; n];
        for i in 0..n {
            if let Some(ref imp_i) = impacts[i] {
                blast_sizes[i] = imp_i.blast_size;
                for (j, imp_j_opt) in impacts.iter().enumerate() {
                    if i == j {
                        continue;
                    }
                    if let Some(ref imp_j) = imp_j_opt {
                        if imp_i.coupled_with(imp_j) {
                            coupling_degree[i] += 1;
                        }
                    }
                }
            } else {
                // Unknown impact is treated conservatively as coupled with
                // unknown blast so known-independent branches land ahead of it.
                coupling_degree[i] = n;
            }
        }

        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by_key(|&i| {
            (
                coupling_degree[i] > 0,
                coupling_degree[i],
                blast_sizes[i],
                i,
            )
        });

        let original: Vec<Arc<QueueEntry>> = batch.to_vec();
        for (dst, src_idx) in order.into_iter().enumerate() {
            batch[dst] = Arc::clone(&original[src_idx]);
        }
    }

    fn query_branch_impact(
        &self,
        repo: &Path,
        tip: &str,
        req: &LandRequest,
    ) -> Option<BranchImpact> {
        #[cfg(test)]
        if let Some(ref scorer) = self.devmap_scorer {
            return scorer(repo, tip, &req.source_oid);
        }
        query_branch_impact_devmap(repo, tip, &req.source_oid)
    }

    fn collect_batch(&self, lane: &Arc<Lane>) -> Option<Vec<Arc<QueueEntry>>> {
        let max_size = *lane
            .max_size
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut q = lane
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        loop {
            if q.is_empty() {
                // Retire lane inside the same lock hierarchy check when idle.
                drop(q);
                let mut inner = self
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let q2 = lane
                    .queue
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if q2.is_empty() {
                    let adapted = *lane
                        .max_size
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let conflict_cache = lane
                        .conflict_cache
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clone();
                    inner.lanes.remove(&lane.key);
                    inner.key_states.insert(
                        lane.key.clone(),
                        KeyState {
                            max_size: adapted,
                            idle_since: Instant::now(),
                            conflict_cache,
                        },
                    );
                    return None;
                }
                q = q2;
                continue;
            }

            if self.is_closed() || q.len() >= max_size {
                break;
            }
            let first_deadline = q[0].enqueued + self.config.window;
            let now = Instant::now();
            if now >= first_deadline {
                break;
            }
            let remaining = first_deadline.saturating_duration_since(now);
            let (guard, _) = lane
                .cv
                .wait_timeout(q, remaining)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            q = guard;
        }

        let drain_n = q.len().min(max_size);
        let mut batch = Vec::with_capacity(drain_n);
        for _ in 0..drain_n {
            if let Some(entry) = q.pop_front() {
                let mut st = entry
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if *st == EntryState::Queued {
                    *st = EntryState::Executing;
                    batch.push(Arc::clone(&entry));
                }
            }
        }
        Some(batch)
    }

    #[cfg(feature = "research-speculative-train")]
    fn execute_speculative_or_rebuild(
        &self,
        reg_ref: &RegistryRef,
        lane: &Arc<Lane>,
        spec: SpeculativePrepared,
        pipeline: &mut SpeculativeTrainPipeline,
    ) -> BatchExecutionNext {
        let SpeculativePrepared {
            batch,
            base_tip,
            prepared,
        } = spec;
        if batch.is_empty() {
            return BatchExecutionNext::None;
        }
        let repo = batch[0].req.repo.clone();
        let batch_len = batch.len();
        let record =
            |use_of_slot| record_speculative_train_event(&repo, lane, batch_len, use_of_slot);
        let actual_tip = read_target_tip(&repo, &lane.key.target_branch);
        let tip_matches = actual_tip.as_deref() == Ok(base_tip.as_str());

        if !tip_matches {
            // Front tip moved unexpectedly — invalidate and rebuild cleanly.
            let branches: Vec<String> = batch.iter().map(|e| e.req.branch.clone()).collect();
            self.emit_train_transition(
                &lane.key,
                &repo,
                "invalidation",
                true,
                vec![LandQueueTrainSlot {
                    slot_index: 0,
                    branches,
                    state: "invalidated".to_string(),
                    base_tip: Some(base_tip),
                    candidate_tip: None,
                }],
                0,
                1,
                0,
                0,
                0,
            );
            record(SlotUse::Rechecked("target_moved"));
            drop(prepared);
            pipeline.abort_and_drain(self, lane);
            return self.execute_batch_with_speculation(reg_ref, lane, batch, 0, 1, pipeline);
        }

        match prepared {
            SpeculativePrepOutcome::Ready(ready) => {
                let mut ready = *ready;
                // Never promote or migrate a speculative candidate if any member
                // was canceled while in flight; drop the quarantine, invalidate
                // downstream slots, and rebuild only the remaining active lanes.
                if batch.iter().any(|e| e.is_canceled()) {
                    record(SlotUse::Rechecked("canceled"));
                    drop(ready.quarantine);
                    pipeline.abort_and_drain(self, lane);
                    return self
                        .execute_batch_with_speculation(reg_ref, lane, batch, 0, 1, pipeline);
                }
                // Fast-path speculative hit: migrate quarantined objects only
                // now that the front batch has landed cleanly and this
                // candidate is being promoted for commit.
                let batch_size = batch.len();
                let mut final_outcomes = BatchOutcomes::new(&batch);
                let quarantine_runs = 1usize;
                let cas_attempts = 1usize;
                let speculative_hits = 1usize;
                let slot_branches: Vec<String> =
                    batch.iter().map(|e| e.req.branch.clone()).collect();
                self.emit_train_transition(
                    &lane.key,
                    &repo,
                    "speculative_hit",
                    true,
                    vec![LandQueueTrainSlot {
                        slot_index: 0,
                        branches: slot_branches.clone(),
                        state: "speculative_hit".to_string(),
                        base_tip: Some(base_tip.clone()),
                        candidate_tip: Some(ready.cur_tip.clone()),
                    }],
                    speculative_hits,
                    0,
                    0,
                    ready.tree_verify_cache_hits,
                    0,
                );

                let mut finalized_set: HashSet<usize> = HashSet::new();
                for (orig_idx, step_res) in &ready.steps {
                    if can_complete_early(
                        step_res,
                        ready
                            .member_count_before
                            .get(orig_idx)
                            .copied()
                            .unwrap_or(0)
                            == 0,
                    ) {
                        let mut out = step_res.to_result(
                            &batch[*orig_idx].req,
                            &base_tip,
                            LandTelemetry {
                                quarantine_runs,
                                cas_attempts: 0,
                                batch_size,
                                batch_members: ready.members.len(),
                                completed_early: true,
                                solo_fallback: false,
                                bisection_depth: 0,
                                bisection_steps: 0,
                                tree_verify_cache_hits: ready.tree_verify_cache_hits,
                                speculative_train_hits: speculative_hits,
                                train_invalidations: 0,
                                plan_batch_index: None,
                                plan_degraded_reason: None,
                            },
                        );
                        if let Ok(ref mut ok) = out {
                            ok.telemetry.completed_early = true;
                        }
                        final_outcomes[*orig_idx] = Some(out);
                        finalized_set.insert(*orig_idx);
                    }
                }

                if ready.members.is_empty() {
                    record(SlotUse::Applied);
                    drop(ready.quarantine);
                    for (orig_idx, step_res) in ready.steps {
                        if !finalized_set.contains(&orig_idx) {
                            final_outcomes[orig_idx] = Some(step_res.to_result(
                                &batch[orig_idx].req,
                                &base_tip,
                                LandTelemetry {
                                    quarantine_runs,
                                    cas_attempts: 0,
                                    batch_size,
                                    batch_members: 0,
                                    completed_early: false,
                                    solo_fallback: false,
                                    bisection_depth: 0,
                                    bisection_steps: 0,
                                    tree_verify_cache_hits: ready.tree_verify_cache_hits,
                                    speculative_train_hits: speculative_hits,
                                    train_invalidations: 0,
                                    plan_batch_index: None,
                                    plan_degraded_reason: None,
                                },
                            ));
                        }
                    }
                    let empty_auto_resolved: HashSet<usize> = HashSet::new();
                    deliver_batch_outcomes(
                        &repo,
                        &lane.key.target_branch,
                        &lane.conflict_cache,
                        &empty_auto_resolved,
                        batch,
                        final_outcomes,
                        vec![LandPlanMeta::default(); batch_size],
                        #[cfg(test)]
                        &self.verdict_cache_hits,
                    );
                    return pipeline.promote_head_or_invalidate(
                        reg_ref,
                        lane,
                        &repo,
                        Some(&base_tip),
                    );
                }

                if batch.iter().any(|e| e.is_canceled()) {
                    record(SlotUse::Rechecked("canceled"));
                    drop(ready.quarantine);
                    pipeline.abort_and_drain(self, lane);
                    return self
                        .execute_batch_with_speculation(reg_ref, lane, batch, 0, 1, pipeline);
                }

                if ready.quarantine.pack_and_migrate().is_err() {
                    record(SlotUse::Rechecked("objects_not_packed"));
                    drop(ready.quarantine);
                    self.emit_train_transition(
                        &lane.key,
                        &repo,
                        "invalidation",
                        true,
                        vec![LandQueueTrainSlot {
                            slot_index: 0,
                            branches: slot_branches,
                            state: "invalidated".to_string(),
                            base_tip: Some(base_tip),
                            candidate_tip: Some(ready.cur_tip),
                        }],
                        0,
                        1,
                        0,
                        ready.tree_verify_cache_hits,
                        0,
                    );
                    pipeline.abort_and_drain(self, lane);
                    return self
                        .execute_batch_with_speculation(reg_ref, lane, batch, 0, 1, pipeline);
                }
                drop(ready.quarantine);

                if batch.iter().any(|e| e.is_canceled()) {
                    record(SlotUse::Rechecked("canceled"));
                    pipeline.abort_and_drain(self, lane);
                    return self
                        .execute_batch_with_speculation(reg_ref, lane, batch, 0, 1, pipeline);
                }

                let publish = self.publish_attempt(
                    &repo,
                    &lane.key.target_branch,
                    &base_tip,
                    &ready.cur_tip,
                    &ready.recorded_identities,
                    &ready.recorded_sessions,
                    ready.members.len(),
                    ready.verified_tip.as_deref(),
                    false,
                    batch_route(&batch),
                );

                match publish {
                    PublishOutcome::Applied {
                        checkout_advanced,
                        checkout_note,
                        green_ref_note,
                    } => {
                        record(SlotUse::Applied);
                        let narrowed_note = self.apply_post_publish_narrowed_ref(
                            &repo,
                            &lane.key.target_branch,
                            &ready.cur_tip,
                            ready.verify_outcome,
                        );
                        let combined_scratch_note = join_notes(ready.scratch_note, narrowed_note);
                        for (orig_idx, step_res) in ready.steps {
                            if finalized_set.contains(&orig_idx) {
                                continue;
                            }
                            let mut res = step_res.to_result(
                                &batch[orig_idx].req,
                                &ready.cur_tip,
                                LandTelemetry {
                                    quarantine_runs,
                                    cas_attempts,
                                    batch_size,
                                    batch_members: ready.members.len(),
                                    completed_early: false,
                                    solo_fallback: false,
                                    bisection_depth: 0,
                                    bisection_steps: 0,
                                    tree_verify_cache_hits: ready.tree_verify_cache_hits,
                                    speculative_train_hits: speculative_hits,
                                    train_invalidations: 0,
                                    plan_batch_index: None,
                                    plan_degraded_reason: None,
                                },
                            );
                            if let Ok(ref mut ok) = res {
                                ok.checkout_advanced = checkout_advanced;
                                ok.checkout_note = checkout_note.clone();
                                ok.green_ref_note = if batch[orig_idx].req.verify_in_scratch {
                                    join_notes(
                                        green_ref_note.clone(),
                                        combined_scratch_note.clone(),
                                    )
                                } else {
                                    green_ref_note.clone()
                                };
                                flag_unverified(
                                    &repo,
                                    ok,
                                    ready.verified_tip.is_some()
                                        || matches!(
                                            ready.verify_outcome,
                                            Some(ScratchVerifyOutcome::NarrowedPassed)
                                        ),
                                    ready.cur_tip != base_tip,
                                );
                            }
                            final_outcomes[orig_idx] = Some(res);
                        }
                        let empty_auto_resolved: HashSet<usize> = HashSet::new();
                        self.emit_train_transition(
                            &lane.key,
                            &repo,
                            "published",
                            pipeline.holds_batches(),
                            vec![LandQueueTrainSlot {
                                slot_index: 0,
                                branches: slot_branches,
                                state: "published".to_string(),
                                base_tip: Some(base_tip),
                                candidate_tip: Some(ready.cur_tip.clone()),
                            }],
                            speculative_hits,
                            0,
                            0,
                            ready.tree_verify_cache_hits,
                            cas_attempts,
                        );
                        deliver_batch_outcomes(
                            &repo,
                            &lane.key.target_branch,
                            &lane.conflict_cache,
                            &empty_auto_resolved,
                            batch,
                            final_outcomes,
                            vec![LandPlanMeta::default(); batch_size],
                            #[cfg(test)]
                            &self.verdict_cache_hits,
                        );
                        pipeline.promote_head_or_invalidate(
                            reg_ref,
                            lane,
                            &repo,
                            Some(&ready.cur_tip),
                        )
                    }
                    // On LostCas, Rejected, or Failed during speculative publish,
                    // invalidate downstream slots and fall back cleanly to full bisecting execution.
                    PublishOutcome::LostCas(_)
                    | PublishOutcome::Rejected(_)
                    | PublishOutcome::Failed(_) => {
                        self.emit_train_transition(
                            &lane.key,
                            &repo,
                            "invalidation",
                            true,
                            vec![LandQueueTrainSlot {
                                slot_index: 0,
                                branches: slot_branches,
                                state: "invalidated".to_string(),
                                base_tip: Some(base_tip),
                                candidate_tip: Some(ready.cur_tip),
                            }],
                            0,
                            1,
                            0,
                            ready.tree_verify_cache_hits,
                            cas_attempts,
                        );
                        record(SlotUse::Rechecked("not_published"));
                        pipeline.abort_and_drain(self, lane);
                        self.execute_batch_with_speculation(reg_ref, lane, batch, 0, 1, pipeline)
                    }
                }
            }
            // If speculative prep failed (e.g. verification failure requiring
            // bisection or in-flight cancellation), invalidate downstream slots
            // and run the full bisecting path cleanly against base_tip.
            SpeculativePrepOutcome::NeedsFullExecution(why) => {
                record(SlotUse::Rechecked(why));
                let invalidations = usize::from(batch.iter().any(|e| e.is_canceled()));
                pipeline.abort_and_drain(self, lane);
                self.execute_batch_with_speculation(
                    reg_ref,
                    lane,
                    batch,
                    0,
                    invalidations,
                    pipeline,
                )
            }
        }
    }

    fn execute_batch_with_speculation(
        &self,
        reg_ref: &RegistryRef,
        lane: &Arc<Lane>,
        batch: Vec<Arc<QueueEntry>>,
        speculative_hits: usize,
        train_invalidations: usize,
        #[cfg(feature = "research-speculative-train")] pipeline: &mut SpeculativeTrainPipeline,
    ) -> BatchExecutionNext {
        #[cfg(not(feature = "research-speculative-train"))]
        let _ = reg_ref;
        if batch.is_empty() {
            return BatchExecutionNext::None;
        }
        let key = &lane.key;
        let conflict_cache = &lane.conflict_cache;
        let scoped_cache = {
            let cache = conflict_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cache.scoped_tree_cache()
        };
        let batch_size = batch.len();
        let repo = batch[0].req.repo.clone();
        let mut remaining_all: Vec<usize> = (0..batch_size).collect();
        let mut final_outcomes = BatchOutcomes::new(&batch);
        let failed_trees = FailedTrees::default();
        let mut lane_plan_meta: Vec<LandPlanMeta> = vec![LandPlanMeta::default(); batch_size];
        let mut external_conflicts: Vec<devmap_query::ExternalConflictPair> = Vec::new();
        let mut seen_conflict_pairs: BTreeSet<(String, String)> = BTreeSet::new();
        let mut conflict_replans = 0usize;
        let mut planned_groups: VecDeque<Vec<usize>> = VecDeque::new();
        let mut needs_plan = true;
        let mut plan_applied = false;
        let mut auto_resolved_attempted: HashSet<usize> = HashSet::new();
        let mut quarantine_runs = 0usize;
        let mut cas_attempts = 0usize;
        let mut bisection_steps = 0usize;
        let mut tree_verify_cache_hits = 0usize;
        #[cfg(feature = "research-speculative-train")]
        let mut front_succeeded_cleanly = false;
        #[cfg(feature = "research-speculative-train")]
        let mut front_published_tip: Option<String> = None;
        let depth_info = self.effective_speculative_depth_with_reason(&repo, &key.target_branch);
        #[cfg(feature = "research-speculative-train")]
        let allow_speculation = depth_info.effective_depth > 1
            && !pipeline.has_reclaimed()
            && !batch
                .iter()
                .any(|e| e.req.branch_wide_ticket || !e.req.hot_files.is_empty());
        let batch_branches: Vec<String> = batch.iter().map(|e| e.req.branch.clone()).collect();
        self.emit_train_transition(
            key,
            &repo,
            "slot_queued",
            true,
            vec![LandQueueTrainSlot {
                slot_index: 0,
                branches: batch_branches.clone(),
                state: "queued".to_string(),
                base_tip: None,
                candidate_tip: None,
            }],
            speculative_hits,
            train_invalidations,
            bisection_steps,
            tree_verify_cache_hits,
            cas_attempts,
        );
        if depth_info.clamp_reason.is_some() {
            self.emit_train_transition(
                key,
                &repo,
                "governor_clamp",
                true,
                vec![LandQueueTrainSlot {
                    slot_index: 0,
                    branches: batch_branches.clone(),
                    state: "queued".to_string(),
                    base_tip: None,
                    candidate_tip: None,
                }],
                speculative_hits,
                train_invalidations,
                bisection_steps,
                tree_verify_cache_hits,
                cas_attempts,
            );
        }

        while !remaining_all.is_empty() {
            remaining_all.retain(|&idx| {
                if final_outcomes[idx].is_some() {
                    false
                } else if batch[idx].is_canceled() {
                    final_outcomes[idx] = Some(Err(LandError::Canceled));
                    false
                } else {
                    true
                }
            });
            if remaining_all.is_empty() {
                break;
            }

            // Pre-publish enforcement: refuse unverified requests on protected
            // target branches before planning, quarantine, scratch verification, or CAS publication.
            let unverified_remaining: Vec<usize> = remaining_all
                .iter()
                .copied()
                .filter(|&idx| !batch[idx].req.verify_in_scratch)
                .collect();
            if !unverified_remaining.is_empty() {
                if let Some(reason) = self
                    .config
                    .protected_branch_reason(&repo, &key.target_branch)
                {
                    for idx in unverified_remaining {
                        final_outcomes[idx] = Some(Err(LandError::Rejected {
                            message: reason.clone(),
                        }));
                    }
                    remaining_all.retain(|&idx| final_outcomes[idx].is_none());
                    if remaining_all.is_empty() {
                        break;
                    }
                }
            }

            if needs_plan {
                let plan_tip = match read_target_tip(&repo, &key.target_branch) {
                    Ok(tip) => tip,
                    Err(err) => {
                        for idx in remaining_all.drain(..) {
                            final_outcomes[idx] = Some(Err(err.clone()));
                        }
                        break;
                    }
                };
                let planned = plan_remaining_lanes(
                    &repo,
                    &plan_tip,
                    &batch,
                    &remaining_all,
                    &external_conflicts,
                    self.config.plan_budget_ms,
                );
                plan_applied = planned.plan_applied;
                for &idx in &remaining_all {
                    lane_plan_meta[idx] = LandPlanMeta {
                        plan_applied: planned.plan_applied,
                        batch_index: planned.batch_indices.get(&idx).copied(),
                        degraded_reason: planned.degraded_reason.clone(),
                        proposal_ref: None,
                    };
                }
                planned_groups = planned.groups.into_iter().collect();
                needs_plan = false;
            }

            let Some(mut group) = planned_groups.pop_front() else {
                break;
            };
            group.retain(|&idx| final_outcomes[idx].is_none());
            if group.is_empty() {
                continue;
            }

            let mut pending: VecDeque<SubBatch> = VecDeque::new();
            pending.push_back(SubBatch {
                indices: group,
                bisection_depth: 0,
                from_hook_rejection: false,
                rebuilds: 0,
                pre_split_parallel: false,
            });
            let mut replan_requested = false;

            while let Some(mut sub) = pending.pop_front() {
                sub.indices.retain(|&idx| {
                    if final_outcomes[idx].is_some() {
                        false
                    } else if batch[idx].is_canceled() {
                        final_outcomes[idx] = Some(Err(LandError::Canceled));
                        false
                    } else {
                        true
                    }
                });
                if sub.indices.is_empty() {
                    continue;
                }

                if sub.pre_split_parallel && sub.indices.len() > 1 {
                    // A failed pair is checked in order instead: if the earlier
                    // lane passes, the pair's own tree is already in
                    // `failed_trees` and the later lane costs no check.
                    let failed_pair = sub.indices.len() == 2 && !sub.from_hook_rejection;
                    if !failed_pair && self.can_parallel_bisect(&repo) {
                        self.parallel_bisect_halves(
                            &repo,
                            key,
                            conflict_cache,
                            &scoped_cache,
                            &failed_trees,
                            &batch,
                            &sub.indices,
                            sub.bisection_depth,
                            sub.from_hook_rejection,
                            batch_size,
                            speculative_hits,
                            train_invalidations,
                            &lane_plan_meta,
                            &mut quarantine_runs,
                            &mut cas_attempts,
                            &mut bisection_steps,
                            &mut tree_verify_cache_hits,
                            &mut auto_resolved_attempted,
                            &mut pending,
                            &mut final_outcomes,
                        );
                    } else {
                        let mid = sub.indices.len() / 2;
                        let left = sub.indices[..mid].to_vec();
                        let right = sub.indices[mid..].to_vec();
                        bisection_steps += 1;
                        let next_depth = sub.bisection_depth + 1;
                        pending.push_front(SubBatch {
                            indices: right,
                            bisection_depth: next_depth,
                            from_hook_rejection: sub.from_hook_rejection,
                            rebuilds: 0,
                            pre_split_parallel: false,
                        });
                        pending.push_front(SubBatch {
                            indices: left,
                            bisection_depth: next_depth,
                            from_hook_rejection: sub.from_hook_rejection,
                            rebuilds: 0,
                            pre_split_parallel: false,
                        });
                    }
                    continue;
                }

                // Acquire per-batch hot-file FIFO ticket if any remaining item requests one.
                let ticket_guard = match acquire_batch_ticket(&repo, key, &batch, &sub.indices) {
                    Ok(guard) => guard,
                    Err(LandError::Canceled) => {
                        let mut canceled_any = false;
                        sub.indices.retain(|&idx| {
                            if batch[idx].is_canceled() {
                                final_outcomes[idx] = Some(Err(LandError::Canceled));
                                canceled_any = true;
                                false
                            } else {
                                true
                            }
                        });
                        if !canceled_any {
                            for idx in sub.indices.drain(..) {
                                final_outcomes[idx] = Some(Err(LandError::Canceled));
                            }
                        } else if !sub.indices.is_empty() {
                            pending.push_front(sub);
                        }
                        continue;
                    }
                    Err(err) => {
                        for idx in sub.indices.drain(..) {
                            final_outcomes[idx] = Some(Err(err.clone()));
                        }
                        continue;
                    }
                };

                let tip = match read_target_tip(&repo, &key.target_branch) {
                    Ok(tip) => tip,
                    Err(err) => {
                        drop(ticket_guard);
                        for idx in sub.indices.drain(..) {
                            final_outcomes[idx] = Some(Err(err.clone()));
                        }
                        continue;
                    }
                };

                quarantine_runs += 1;
                let is_solo = sub.from_hook_rejection && sub.indices.len() == 1;
                let attempt = self.run_quarantine_attempt(
                    &repo,
                    &key.target_branch,
                    &tip,
                    conflict_cache,
                    &batch,
                    &sub.indices,
                    batch_size,
                    quarantine_runs,
                    cas_attempts,
                    is_solo,
                    batch_route(&batch),
                );

                let mut attempt = match attempt {
                    Ok(a) => a,
                    Err(err) => {
                        drop(ticket_guard);
                        for idx in sub.indices.drain(..) {
                            final_outcomes[idx] = Some(Err(err.clone()));
                        }
                        continue;
                    }
                };

                // Feed back newly discovered inter-lane `git merge-tree` conflicts as
                // `ExternalConflictPair` inputs and replan before publishing so unaffected
                // lanes land in a conflict-free `CompatibleBatch`.
                if plan_applied
                    && conflict_replans < MAX_CONFLICT_REPLANS
                    && !attempt.discovered_conflicts.is_empty()
                {
                    let mut added_new_pair = false;
                    for pair in &attempt.discovered_conflicts {
                        let key_pair = canonical_conflict_pair(&pair.target_a, &pair.target_b);
                        if seen_conflict_pairs.insert(key_pair) {
                            external_conflicts.push(pair.clone());
                            added_new_pair = true;
                        }
                    }
                    if added_new_pair {
                        conflict_replans += 1;
                        drop(attempt);
                        drop(ticket_guard);
                        needs_plan = true;
                        replan_requested = true;
                        break;
                    }
                }

                // Deliver any items that passed CompleteEarly safety during the attempt.
                let mut finalized_set: HashSet<usize> = HashSet::new();
                for (orig_idx, step_res) in &attempt.steps {
                    if can_complete_early(step_res, attempt.members_empty_at_step(*orig_idx)) {
                        let meta = &lane_plan_meta[*orig_idx];
                        let mut out = step_res.to_result(
                            &batch[*orig_idx].req,
                            &tip,
                            LandTelemetry {
                                quarantine_runs,
                                cas_attempts,
                                batch_size,
                                batch_members: attempt.members.len(),
                                completed_early: true,
                                solo_fallback: sub.from_hook_rejection,
                                bisection_depth: sub.bisection_depth,
                                bisection_steps,
                                tree_verify_cache_hits,
                                speculative_train_hits: speculative_hits,
                                train_invalidations,
                                plan_batch_index: meta.batch_index,
                                plan_degraded_reason: meta.degraded_reason.clone(),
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
                            let meta = &lane_plan_meta[orig_idx];
                            final_outcomes[orig_idx] = Some(step_res.to_result(
                                &batch[orig_idx].req,
                                &tip,
                                LandTelemetry {
                                    quarantine_runs,
                                    cas_attempts,
                                    batch_size,
                                    batch_members: 0,
                                    completed_early: false,
                                    solo_fallback: sub.from_hook_rejection,
                                    bisection_depth: sub.bisection_depth,
                                    bisection_steps,
                                    tree_verify_cache_hits,
                                    speculative_train_hits: speculative_hits,
                                    train_invalidations,
                                    plan_batch_index: meta.batch_index,
                                    plan_degraded_reason: meta.degraded_reason.clone(),
                                },
                            ));
                        }
                    }
                    continue;
                }

                // Pack quarantined objects once (unless pure fast-forward left 0 loose objects).
                if let Err(err) = attempt.quarantine.pack_and_migrate() {
                    drop(ticket_guard);
                    for idx in sub.indices.drain(..) {
                        if !finalized_set.contains(&idx) {
                            final_outcomes[idx] = Some(Err(err.clone()));
                        }
                    }
                    continue;
                }
                drop(attempt.quarantine);

                // Launch bounded speculative train pipeline on top of the in-flight
                // candidate tip while the front full batch verifies.
                #[cfg(feature = "research-speculative-train")]
                if allow_speculation
                    && !pipeline.has_active_slots()
                    && !pipeline.has_reclaimed()
                    && sub.bisection_depth == 0
                    && pending.is_empty()
                    && planned_groups.is_empty()
                    && attempt.cur_tip != tip
                {
                    pipeline.spawn_root_slot(reg_ref, lane, &repo, &attempt.cur_tip);
                }

                // verify_in_scratch runs the scratch verifier (CI:local by default)
                // against the candidate and fails closed.
                //
                // Auto-resolved conflict merges ALWAYS run verify_in_scratch and
                // pass decide_land with exact tree-OID equality, even when the
                // caller opted out of LandRequest::verify_in_scratch.
                let has_auto_resolved = !attempt.auto_resolved_verdicts.is_empty();
                let candidate_tree_oid = attempt
                    .cur_tree_oid
                    .clone()
                    .or_else(|| read_commit_tree_oid(&repo, &attempt.cur_tip).ok());
                let mut verified_tip: Option<String> = None;
                let mut verified_tree_oid: Option<String> = None;
                let mut verify_outcome: Option<ScratchVerifyOutcome> = None;
                let mut scratch_note: Option<String> = None;
                let mut active_verify_scope: Option<(ScratchVerificationPolicy, String)> = None;
                // Opting out skips a check; it does not undo one that failed.
                let any_verify = has_auto_resolved
                    || attempt
                        .members
                        .iter()
                        .any(|&idx| batch[idx].req.verify_in_scratch)
                    || known_failure(&failed_trees, candidate_tree_oid.as_deref()).is_some();
                if any_verify {
                    #[cfg(feature = "research-speculative-train")]
                    if !allow_speculation {
                        Self::arm_speculation(reg_ref, lane, &repo, &tip, &attempt.cur_tip);
                    }
                    let member_branches: Vec<String> = attempt
                        .members
                        .iter()
                        .map(|&idx| batch[idx].req.branch.clone())
                        .collect();
                    self.emit_train_transition(
                        key,
                        &repo,
                        "pre_verifying",
                        true,
                        vec![LandQueueTrainSlot {
                            slot_index: 0,
                            branches: member_branches.clone(),
                            state: "pre_verifying".to_string(),
                            base_tip: Some(tip.clone()),
                            candidate_tip: Some(attempt.cur_tip.clone()),
                        }],
                        speculative_hits,
                        train_invalidations,
                        bisection_steps,
                        tree_verify_cache_hits,
                        cas_attempts,
                    );
                    match self.verify_or_reuse_cached_tree(
                        &repo,
                        &key.target_branch,
                        &tip,
                        &attempt.cur_tip,
                        candidate_tree_oid.as_deref(),
                        &scoped_cache,
                        batch_route(&batch),
                        &failed_trees,
                    ) {
                        Ok(res) => {
                            if res.cache_hit {
                                tree_verify_cache_hits += 1;
                            }
                            active_verify_scope = Some(res.verify_scope);
                            verified_tip = res.verified_tip;
                            verified_tree_oid = res.verified_tree_oid;
                            verify_outcome = res.verify_outcome;
                            scratch_note = res.scratch_note;
                        }
                        Err(err) => {
                            drop(ticket_guard);
                            #[cfg(feature = "research-speculative-train")]
                            pipeline.abort_and_drain(self, lane);
                            auto_resolved_attempted.extend(&attempt.auto_resolved_members);
                            if attempt.members.len() > 1 && self.can_parallel_bisect(&repo) {
                                finalize_prefix_and_queue_dependents(
                                    &sub,
                                    &attempt.members,
                                    &attempt.steps,
                                    &finalized_set,
                                    &batch,
                                    &tip,
                                    quarantine_runs,
                                    cas_attempts,
                                    batch_size,
                                    speculative_hits,
                                    train_invalidations,
                                    &lane_plan_meta,
                                    bisection_steps,
                                    tree_verify_cache_hits,
                                    &mut final_outcomes,
                                    &mut pending,
                                );
                                self.parallel_bisect_halves(
                                    &repo,
                                    key,
                                    conflict_cache,
                                    &scoped_cache,
                                    &failed_trees,
                                    &batch,
                                    &attempt.members,
                                    sub.bisection_depth,
                                    sub.from_hook_rejection,
                                    batch_size,
                                    speculative_hits,
                                    train_invalidations,
                                    &lane_plan_meta,
                                    &mut quarantine_runs,
                                    &mut cas_attempts,
                                    &mut bisection_steps,
                                    &mut tree_verify_cache_hits,
                                    &mut auto_resolved_attempted,
                                    &mut pending,
                                    &mut final_outcomes,
                                );
                            } else {
                                let prev_steps = bisection_steps;
                                bisect_or_fail_sub_batch(
                                    &sub,
                                    &attempt.members,
                                    &attempt.steps,
                                    &finalized_set,
                                    &batch,
                                    &tip,
                                    err,
                                    quarantine_runs,
                                    cas_attempts,
                                    batch_size,
                                    speculative_hits,
                                    train_invalidations,
                                    sub.from_hook_rejection,
                                    true,
                                    &lane_plan_meta,
                                    &mut bisection_steps,
                                    tree_verify_cache_hits,
                                    &mut final_outcomes,
                                    &mut pending,
                                );
                                if bisection_steps > prev_steps {
                                    self.emit_train_transition(
                                        key,
                                        &repo,
                                        "bisection_split",
                                        true,
                                        vec![LandQueueTrainSlot {
                                            slot_index: 0,
                                            branches: member_branches,
                                            state: "bisecting".to_string(),
                                            base_tip: Some(tip.clone()),
                                            candidate_tip: Some(attempt.cur_tip.clone()),
                                        }],
                                        speculative_hits,
                                        train_invalidations,
                                        bisection_steps,
                                        tree_verify_cache_hits,
                                        cas_attempts,
                                    );
                                }
                            }
                            continue;
                        }
                    }
                }

                if has_auto_resolved {
                    let answer = LandAnswer {
                        files: attempt.auto_resolved_verdicts.clone(),
                    };
                    let candidate_tree_str = candidate_tree_oid.as_deref().unwrap_or("");
                    let cached_verified = match (&verified_tree_oid, &active_verify_scope) {
                        (Some(oid), Some((policy, fp))) => {
                            let cache = conflict_cache
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            if cache.is_tree_verified(oid, *policy, fp) {
                                Some(oid.as_str())
                            } else {
                                None
                            }
                        }
                        _ => None,
                    };
                    let decision = decide_land(&LandDecisionInput {
                        answer: Some(&answer),
                        candidate_tree_oid: candidate_tree_str,
                        verified_tree_oid: cached_verified,
                        verify_required: true,
                    });
                    if !decision.allowed {
                        drop(ticket_guard);
                        #[cfg(feature = "research-speculative-train")]
                        pipeline.abort_and_drain(self, lane);
                        auto_resolved_attempted.extend(&attempt.auto_resolved_members);
                        let err = LandError::Failed {
                            message: decision.reason_message().unwrap_or_else(|| {
                                "decide_land blocked auto-resolved candidate".to_string()
                            }),
                        };
                        if attempt.members.len() > 1 && self.can_parallel_bisect(&repo) {
                            finalize_prefix_and_queue_dependents(
                                &sub,
                                &attempt.members,
                                &attempt.steps,
                                &finalized_set,
                                &batch,
                                &tip,
                                quarantine_runs,
                                cas_attempts,
                                batch_size,
                                speculative_hits,
                                train_invalidations,
                                &lane_plan_meta,
                                bisection_steps,
                                tree_verify_cache_hits,
                                &mut final_outcomes,
                                &mut pending,
                            );
                            self.parallel_bisect_halves(
                                &repo,
                                key,
                                conflict_cache,
                                &scoped_cache,
                                &failed_trees,
                                &batch,
                                &attempt.members,
                                sub.bisection_depth,
                                sub.from_hook_rejection,
                                batch_size,
                                speculative_hits,
                                train_invalidations,
                                &lane_plan_meta,
                                &mut quarantine_runs,
                                &mut cas_attempts,
                                &mut bisection_steps,
                                &mut tree_verify_cache_hits,
                                &mut auto_resolved_attempted,
                                &mut pending,
                                &mut final_outcomes,
                            );
                        } else {
                            bisect_or_fail_sub_batch(
                                &sub,
                                &attempt.members,
                                &attempt.steps,
                                &finalized_set,
                                &batch,
                                &tip,
                                err,
                                quarantine_runs,
                                cas_attempts,
                                batch_size,
                                speculative_hits,
                                train_invalidations,
                                sub.from_hook_rejection,
                                true,
                                &lane_plan_meta,
                                &mut bisection_steps,
                                tree_verify_cache_hits,
                                &mut final_outcomes,
                                &mut pending,
                            );
                        }
                        continue;
                    }
                }

                cas_attempts += 1;
                let publish = self.publish_attempt(
                    &repo,
                    &key.target_branch,
                    &tip,
                    &attempt.cur_tip,
                    &attempt.recorded_identities,
                    &attempt.recorded_sessions,
                    attempt.members.len(),
                    verified_tip.as_deref(),
                    sub.from_hook_rejection && attempt.members.len() == 1,
                    batch_route(&batch),
                );
                drop(ticket_guard);

                match publish {
                    PublishOutcome::Applied {
                        checkout_advanced,
                        checkout_note,
                        green_ref_note,
                    } => {
                        disarm_speculation(lane, false);
                        let published_branches: Vec<String> = attempt
                            .members
                            .iter()
                            .map(|&idx| batch[idx].req.branch.clone())
                            .collect();
                        let narrowed_note = self.apply_post_publish_narrowed_ref(
                            &repo,
                            &key.target_branch,
                            &attempt.cur_tip,
                            verify_outcome,
                        );
                        let combined_scratch_note = join_notes(scratch_note, narrowed_note);
                        if sub.bisection_depth == 0
                            && pending.is_empty()
                            && planned_groups.is_empty()
                        {
                            #[cfg(feature = "research-speculative-train")]
                            {
                                front_succeeded_cleanly = true;
                                front_published_tip = Some(attempt.cur_tip.clone());
                            }
                        }
                        for (orig_idx, step_res) in attempt.steps {
                            if finalized_set.contains(&orig_idx) {
                                continue;
                            }
                            let meta = &lane_plan_meta[orig_idx];
                            let mut res = step_res.to_result(
                                &batch[orig_idx].req,
                                &attempt.cur_tip,
                                LandTelemetry {
                                    quarantine_runs,
                                    cas_attempts,
                                    batch_size,
                                    batch_members: attempt.members.len(),
                                    completed_early: false,
                                    solo_fallback: sub.from_hook_rejection,
                                    bisection_depth: sub.bisection_depth,
                                    bisection_steps,
                                    tree_verify_cache_hits,
                                    speculative_train_hits: speculative_hits,
                                    train_invalidations,
                                    plan_batch_index: meta.batch_index,
                                    plan_degraded_reason: meta.degraded_reason.clone(),
                                },
                            );
                            if let Ok(ref mut ok) = res {
                                ok.checkout_advanced = checkout_advanced;
                                ok.checkout_note = checkout_note.clone();
                                ok.green_ref_note = if batch[orig_idx].req.verify_in_scratch {
                                    join_notes(
                                        green_ref_note.clone(),
                                        combined_scratch_note.clone(),
                                    )
                                } else {
                                    green_ref_note.clone()
                                };
                                flag_unverified(
                                    &repo,
                                    ok,
                                    verified_tip.is_some()
                                        || matches!(
                                            verify_outcome,
                                            Some(ScratchVerifyOutcome::NarrowedPassed)
                                        ),
                                    attempt.cur_tip != tip,
                                );
                            }
                            final_outcomes[orig_idx] = Some(res);
                        }
                        #[cfg(feature = "research-speculative-train")]
                        let train_goes_on = pipeline.holds_batches();
                        #[cfg(not(feature = "research-speculative-train"))]
                        let train_goes_on = false;
                        // Only now: the results are stored, whatever a receiver does.
                        self.emit_train_transition(
                            key,
                            &repo,
                            "published",
                            train_goes_on
                                || !remaining_all.is_empty()
                                    && (!pending.is_empty() || !planned_groups.is_empty()),
                            vec![LandQueueTrainSlot {
                                slot_index: 0,
                                branches: published_branches,
                                state: "published".to_string(),
                                base_tip: Some(tip.clone()),
                                candidate_tip: Some(attempt.cur_tip.clone()),
                            }],
                            speculative_hits,
                            train_invalidations,
                            bisection_steps,
                            tree_verify_cache_hits,
                            cas_attempts,
                        );
                    }
                    PublishOutcome::LostCas(reason) => {
                        #[cfg(feature = "research-speculative-train")]
                        pipeline.abort_and_drain(self, lane);
                        sub.indices.retain(|idx| !finalized_set.contains(idx));
                        sub.rebuilds += 1;
                        if sub.rebuilds > self.config.max_rebuilds {
                            let first_member = attempt.members[0];
                            let m0_pos = sub
                                .indices
                                .iter()
                                .position(|&idx| idx == first_member)
                                .unwrap_or(0);
                            for (pos, &orig_idx) in sub.indices.iter().enumerate() {
                                if pos < m0_pos {
                                    if let Some(step_res) = attempt
                                        .steps
                                        .iter()
                                        .find(|(id, _)| *id == orig_idx)
                                        .map(|(_, s)| s)
                                    {
                                        let meta = &lane_plan_meta[orig_idx];
                                        final_outcomes[orig_idx] = Some(step_res.to_result(
                                            &batch[orig_idx].req,
                                            &tip,
                                            LandTelemetry {
                                                quarantine_runs,
                                                cas_attempts,
                                                batch_size,
                                                batch_members: attempt.members.len(),
                                                completed_early: false,
                                                solo_fallback: sub.from_hook_rejection,
                                                bisection_depth: sub.bisection_depth,
                                                bisection_steps,
                                                tree_verify_cache_hits,
                                                speculative_train_hits: speculative_hits,
                                                train_invalidations,
                                                plan_batch_index: meta.batch_index,
                                                plan_degraded_reason: meta.degraded_reason.clone(),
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
                            continue;
                        }
                        std::thread::sleep(jittered_cas_backoff(sub.rebuilds));
                        pending.push_front(sub);
                    }
                    PublishOutcome::Rejected(reason) => {
                        #[cfg(feature = "research-speculative-train")]
                        pipeline.abort_and_drain(self, lane);
                        let allow_bisect = attempt
                            .members
                            .iter()
                            .any(|&i| batch[i].req.allow_solo_hook_fallback);
                        if allow_bisect
                            && attempt.members.len() > 1
                            && any_verify
                            && self.can_parallel_bisect(&repo)
                        {
                            finalize_prefix_and_queue_dependents(
                                &sub,
                                &attempt.members,
                                &attempt.steps,
                                &finalized_set,
                                &batch,
                                &tip,
                                quarantine_runs,
                                cas_attempts,
                                batch_size,
                                speculative_hits,
                                train_invalidations,
                                &lane_plan_meta,
                                bisection_steps,
                                tree_verify_cache_hits,
                                &mut final_outcomes,
                                &mut pending,
                            );
                            self.parallel_bisect_halves(
                                &repo,
                                key,
                                conflict_cache,
                                &scoped_cache,
                                &failed_trees,
                                &batch,
                                &attempt.members,
                                sub.bisection_depth,
                                true,
                                batch_size,
                                speculative_hits,
                                train_invalidations,
                                &lane_plan_meta,
                                &mut quarantine_runs,
                                &mut cas_attempts,
                                &mut bisection_steps,
                                &mut tree_verify_cache_hits,
                                &mut auto_resolved_attempted,
                                &mut pending,
                                &mut final_outcomes,
                            );
                        } else {
                            bisect_or_fail_sub_batch(
                                &sub,
                                &attempt.members,
                                &attempt.steps,
                                &finalized_set,
                                &batch,
                                &tip,
                                LandError::Rejected { message: reason },
                                quarantine_runs,
                                cas_attempts,
                                batch_size,
                                speculative_hits,
                                train_invalidations,
                                true,
                                allow_bisect,
                                &lane_plan_meta,
                                &mut bisection_steps,
                                tree_verify_cache_hits,
                                &mut final_outcomes,
                                &mut pending,
                            );
                        }
                    }
                    PublishOutcome::Failed(err) => {
                        #[cfg(feature = "research-speculative-train")]
                        pipeline.abort_and_drain(self, lane);
                        bisect_or_fail_sub_batch(
                            &sub,
                            &attempt.members,
                            &attempt.steps,
                            &finalized_set,
                            &batch,
                            &tip,
                            err,
                            quarantine_runs,
                            cas_attempts,
                            batch_size,
                            speculative_hits,
                            train_invalidations,
                            sub.from_hook_rejection,
                            true,
                            &lane_plan_meta,
                            &mut bisection_steps,
                            tree_verify_cache_hits,
                            &mut final_outcomes,
                            &mut pending,
                        );
                    }
                }
            }

            if replan_requested {
                continue;
            }
            remaining_all.retain(|&idx| final_outcomes[idx].is_none());
        }

        deliver_batch_outcomes(
            &repo,
            &key.target_branch,
            conflict_cache,
            &auto_resolved_attempted,
            batch,
            final_outcomes,
            lane_plan_meta,
            #[cfg(test)]
            &self.verdict_cache_hits,
        );

        // Reconcile the bounded speculative train pipeline against the front
        // batch's real outcome.
        #[cfg(feature = "research-speculative-train")]
        let next = {
            let published_tip = if front_succeeded_cleanly {
                front_published_tip.as_deref()
            } else {
                None
            };
            pipeline.promote_head_or_invalidate(reg_ref, lane, &repo, published_tip)
        };
        #[cfg(not(feature = "research-speculative-train"))]
        let next = BatchExecutionNext::None;
        next
    }

    /// Records that a stopped slot's batch goes back to the queue, for the study
    /// and for whoever watches the train.
    #[cfg(feature = "research-speculative-train")]
    fn report_reclaimed_slot(
        &self,
        lane: &Lane,
        repo: &Path,
        slot_index: usize,
        base_tip: &str,
        batch: &[Arc<QueueEntry>],
    ) {
        record_speculative_train_event(repo, lane, batch.len(), SlotUse::Reclaimed);
        self.emit_train_transition(
            &lane.key,
            repo,
            "invalidation",
            true,
            vec![LandQueueTrainSlot {
                slot_index,
                branches: batch.iter().map(|e| e.req.branch.clone()).collect(),
                state: "invalidated".to_string(),
                base_tip: Some(base_tip.to_string()),
                candidate_tip: None,
            }],
            0,
            1,
            0,
            0,
            0,
        );
    }

    #[cfg(all(test, feature = "research-speculative-train"))]
    fn run_speculative_slot(
        &self,
        lane: &Arc<Lane>,
        spec_base_tip: &str,
        slot_index: usize,
        stop_flag: &AtomicBool,
    ) -> Option<SpeculativePrepared> {
        let stop_waiting = AtomicBool::new(false);
        self.run_speculative_slot_in_pipeline(
            None,
            lane,
            spec_base_tip,
            slot_index,
            Vec::new(),
            stop_flag,
            &stop_waiting,
            &AtomicBool::new(false),
        )
    }

    #[cfg(feature = "research-speculative-train")]
    #[allow(clippy::too_many_arguments)]
    fn run_speculative_slot_in_pipeline(
        &self,
        pipeline_ctx: Option<(
            &RegistryRef,
            &Arc<Mutex<SpeculativePipelineShared>>,
            u64,
            &SpeculativeCandidateChain,
        )>,
        lane: &Arc<Lane>,
        spec_base_tip: &str,
        slot_index: usize,
        parent_quarantines: Vec<Arc<ObjectQuarantine>>,
        abort_flag: &AtomicBool,
        stop_waiting: &AtomicBool,
        holds_batch: &AtomicBool,
    ) -> Option<SpeculativePrepared> {
        let batch = self.collect_speculative_batch(lane, abort_flag, stop_waiting)?;
        holds_batch.store(true, Ordering::Release);
        let taken = batch.clone();
        // Joining a panicked slot loses the batch it took off the queue. A fault
        // here is one more reason to land that batch without speculation.
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.prepare_speculative_batch(
                pipeline_ctx,
                lane,
                batch,
                spec_base_tip,
                slot_index,
                parent_quarantines,
                abort_flag,
            )
        }))
        .unwrap_or_else(|payload| {
            log::error!(
                "Speculative landing on `{}` stopped on an internal error, so its {} request(s) land without speculation: {}",
                lane.key.target_branch,
                taken.len(),
                crate::supervisor::payload_text(payload.as_ref())
            );
            Some(SpeculativePrepared {
                batch: taken,
                base_tip: spec_base_tip.to_string(),
                prepared: SpeculativePrepOutcome::NeedsFullExecution("internal_error"),
            })
        })
    }

    /// Builds and checks `batch` on `spec_base_tip` without publishing it.
    #[cfg(feature = "research-speculative-train")]
    #[allow(clippy::too_many_arguments)]
    fn prepare_speculative_batch(
        &self,
        pipeline_ctx: Option<(
            &RegistryRef,
            &Arc<Mutex<SpeculativePipelineShared>>,
            u64,
            &SpeculativeCandidateChain,
        )>,
        lane: &Arc<Lane>,
        mut batch: Vec<Arc<QueueEntry>>,
        spec_base_tip: &str,
        slot_index: usize,
        parent_quarantines: Vec<Arc<ObjectQuarantine>>,
        abort_flag: &AtomicBool,
    ) -> Option<SpeculativePrepared> {
        let aborted_or_canceled = |entries: &[Arc<QueueEntry>]| -> bool {
            abort_flag.load(Ordering::Acquire)
                || self.is_closed()
                || entries.iter().any(|e| e.is_canceled())
        };
        if aborted_or_canceled(&batch) {
            return Some(SpeculativePrepared {
                batch,
                base_tip: spec_base_tip.to_string(),
                prepared: SpeculativePrepOutcome::NeedsFullExecution("canceled"),
            });
        }
        self.order_batch_by_devmap(&lane.key, &mut batch);
        let repo = batch[0].req.repo.clone();
        if batch.iter().any(|e| !e.req.verify_in_scratch)
            && self
                .config
                .protected_branch_reason(&repo, &lane.key.target_branch)
                .is_some()
        {
            return Some(SpeculativePrepared {
                batch,
                base_tip: spec_base_tip.to_string(),
                prepared: SpeculativePrepOutcome::NeedsFullExecution("check_required"),
            });
        }
        if aborted_or_canceled(&batch) {
            return Some(SpeculativePrepared {
                batch,
                base_tip: spec_base_tip.to_string(),
                prepared: SpeculativePrepOutcome::NeedsFullExecution("canceled"),
            });
        }
        let conflict_cache = &lane.conflict_cache;
        let mut indices: Vec<usize> = (0..batch.len()).collect();
        if batch.len() > 1 {
            let plan_tip = read_target_tip(&repo, &lane.key.target_branch)
                .unwrap_or_else(|_| spec_base_tip.to_string());
            let planned = plan_remaining_lanes(
                &repo,
                &plan_tip,
                &batch,
                &indices,
                &[],
                self.config.plan_budget_ms,
            );
            if planned.groups.len() > 1
                || planned
                    .degraded_reason
                    .as_deref()
                    .is_some_and(|r| r.contains("violated dependency order"))
            {
                return Some(SpeculativePrepared {
                    batch,
                    base_tip: spec_base_tip.to_string(),
                    prepared: SpeculativePrepOutcome::NeedsFullExecution("several_batches"),
                });
            }
            if planned.plan_applied {
                if let Some(single_group) = planned.groups.into_iter().next() {
                    indices = single_group;
                }
            }
        }
        if aborted_or_canceled(&batch) {
            return Some(SpeculativePrepared {
                batch,
                base_tip: spec_base_tip.to_string(),
                prepared: SpeculativePrepOutcome::NeedsFullExecution("canceled"),
            });
        }
        let attempt = match self.run_quarantine_attempt_with_parents(
            &repo,
            &lane.key.target_branch,
            spec_base_tip,
            conflict_cache,
            &batch,
            &indices,
            batch.len(),
            1,
            0,
            false,
            parent_quarantines,
            batch_route(&batch),
        ) {
            Ok(a) => a,
            Err(_) => {
                return Some(SpeculativePrepared {
                    batch,
                    base_tip: spec_base_tip.to_string(),
                    prepared: SpeculativePrepOutcome::NeedsFullExecution("candidate_not_built"),
                });
            }
        };

        // Whether a lane is on the target already, and whether a checkout of the
        // target stayed behind, is a question for the target itself. Here it has not
        // got the batches ahead yet, so every checkout of it looks left behind.
        if attempt
            .steps
            .iter()
            .any(|(_, step)| needs_the_landed_target(step))
        {
            return Some(SpeculativePrepared {
                batch,
                base_tip: spec_base_tip.to_string(),
                prepared: SpeculativePrepOutcome::NeedsFullExecution("already_on_target"),
            });
        }

        // Keep `attempt.quarantine` alive through scratch verification and attach
        // it to `PreparedAttempt` so objects are migrated into
        // `<common>/objects/pack/` only upon promotion in
        // `execute_speculative_or_rebuild` after `tip_matches` succeeds.
        let mut attempt = attempt;
        // Defer pack_and_migrate() until the front batch lands and this
        // speculative candidate is promoted for commit. Close the streaming
        // merge-tree child now so no idle git process sits around while the
        // front batch finishes, and verify against the quarantine directory as
        // a temporary alternate ODB.
        attempt.quarantine.close_stream();

        if aborted_or_canceled(&batch) {
            drop(attempt.quarantine);
            return Some(SpeculativePrepared {
                batch,
                base_tip: spec_base_tip.to_string(),
                prepared: SpeculativePrepOutcome::NeedsFullExecution("canceled"),
            });
        }

        // Publish our candidate tip + quarantine chain so a successor slot
        // (effective_speculative_depth >= 3) can chain on top of this candidate
        // while we run scratch verification.
        if !attempt.members.is_empty() && attempt.cur_tip != spec_base_tip {
            if let Some((reg_ref, pipeline, generation, candidate_chain)) = pipeline_ctx {
                let chain = attempt.quarantine.quarantine_chain();
                {
                    let mut slot_tip = candidate_chain
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    *slot_tip = Some((attempt.cur_tip.clone(), chain.clone()));
                }
                SpeculativeTrainPipeline::try_spawn_successor_shared(
                    pipeline,
                    reg_ref,
                    lane,
                    &repo,
                    generation,
                    &attempt.cur_tip,
                    chain,
                );
            }
        }

        let has_auto_resolved = !attempt.auto_resolved_verdicts.is_empty();
        let candidate_tree_oid = attempt
            .cur_tree_oid
            .clone()
            .or_else(|| attempt.quarantine.tree_of(&attempt.cur_tip).ok());
        let mut verified_tip: Option<String> = None;
        let mut verified_tree_oid: Option<String> = None;
        let mut verify_outcome: Option<ScratchVerifyOutcome> = None;
        let mut scratch_note: Option<String> = None;
        let mut active_verify_scope: Option<(ScratchVerificationPolicy, String)> = None;
        let mut tree_verify_cache_hits = 0usize;
        let any_verify = has_auto_resolved
            || attempt
                .members
                .iter()
                .any(|&idx| batch[idx].req.verify_in_scratch);
        if any_verify {
            if aborted_or_canceled(&batch) {
                drop(attempt.quarantine);
                return Some(SpeculativePrepared {
                    batch,
                    base_tip: spec_base_tip.to_string(),
                    prepared: SpeculativePrepOutcome::NeedsFullExecution("canceled"),
                });
            }
            let spec_branches: Vec<String> = attempt
                .members
                .iter()
                .map(|&idx| batch[idx].req.branch.clone())
                .collect();
            self.emit_train_transition(
                &lane.key,
                &repo,
                "pre_verifying",
                true,
                vec![LandQueueTrainSlot {
                    slot_index,
                    branches: spec_branches,
                    state: "pre_verifying".to_string(),
                    base_tip: Some(spec_base_tip.to_string()),
                    candidate_tip: Some(attempt.cur_tip.clone()),
                }],
                0,
                0,
                0,
                tree_verify_cache_hits,
                0,
            );
            let policy = self
                .config
                .resolve_verification_policy(&repo, &lane.key.target_branch);
            let manifest = match policy {
                ScratchVerificationPolicy::RequireFullSuite => {
                    crate::ci_local::PreResolvedTestManifest::full_suite(format!(
                        "branch `{}` policy requires full suite",
                        lane.key.target_branch
                    ))
                }
                ScratchVerificationPolicy::AcceptNarrowed
                | ScratchVerificationPolicy::PromoteToFullSuite => pre_resolve_affected_manifest(
                    &repo,
                    spec_base_tip,
                    &attempt.cur_tip,
                    Some(&attempt.quarantine),
                ),
            };
            let runner_fingerprint =
                crate::ci_local::compute_runner_fingerprint(&repo, Some(&manifest));
            active_verify_scope = Some((policy, runner_fingerprint.clone()));

            let cached_outcome = candidate_tree_oid.as_deref().and_then(|tree_oid| {
                let cache = conflict_cache
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                cache.verified_tree_outcome(tree_oid, policy, &runner_fingerprint)
            });

            if let Some(outcome) = cached_outcome {
                tree_verify_cache_hits += 1;
                verify_outcome = Some(outcome);
                verified_tree_oid = candidate_tree_oid.clone();
                if outcome == ScratchVerifyOutcome::FullSuitePassed {
                    verified_tip = Some(attempt.cur_tip.clone());
                } else {
                    scratch_note = Some(format!(
                        "narrowed verification cache hit (passed-affected); skipped refs/gitpulse/green/{} advancement",
                        lane.key.target_branch
                    ));
                }
            } else {
                if aborted_or_canceled(&batch) {
                    drop(attempt.quarantine);
                    return Some(SpeculativePrepared {
                        batch,
                        base_tip: spec_base_tip.to_string(),
                        prepared: SpeculativePrepOutcome::NeedsFullExecution("canceled"),
                    });
                }
                let alt_env = match attempt.quarantine.alternate_objects_env() {
                    Ok(env) => env,
                    Err(_) => {
                        drop(attempt.quarantine);
                        return Some(SpeculativePrepared {
                            batch,
                            base_tip: spec_base_tip.to_string(),
                            prepared: SpeculativePrepOutcome::NeedsFullExecution(
                                "candidate_not_built",
                            ),
                        });
                    }
                };
                let mut gate =
                    |args: &GateArgv<'_>| self.ask_policy_gate(batch_route(&batch), &repo, args);
                let mut verifier = |scratch: &Path, candidate: &str| {
                    let outcome =
                        self.verify_candidate(scratch, candidate, policy, Some(&manifest))?;
                    verify_outcome = Some(outcome);
                    Ok(())
                };
                match verify_candidate_in_scratch_in_slot_with_alternates(
                    &repo,
                    &attempt.cur_tip,
                    slot_index,
                    Some(alt_env.as_os_str()),
                    &mut verifier,
                    &mut gate,
                ) {
                    Ok(report) => {
                        if aborted_or_canceled(&batch) {
                            drop(attempt.quarantine);
                            return Some(SpeculativePrepared {
                                batch,
                                base_tip: spec_base_tip.to_string(),
                                prepared: SpeculativePrepOutcome::NeedsFullExecution("canceled"),
                            });
                        }
                        if report.verified {
                            if let (Some(ref tree_oid), Some(outcome)) =
                                (&candidate_tree_oid, verify_outcome)
                            {
                                let mut cache = conflict_cache
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                if cache
                                    .mark_verified_tree(
                                        tree_oid,
                                        policy,
                                        &runner_fingerprint,
                                        outcome,
                                    )
                                    .is_ok()
                                {
                                    verified_tree_oid = Some(tree_oid.clone());
                                }
                            }
                        }
                        let (vt, note) = self.evaluate_verified_green_ref(
                            &lane.key.target_branch,
                            &attempt.cur_tip,
                            report,
                            verify_outcome,
                        );
                        verified_tip = vt;
                        scratch_note = note;
                    }
                    Err(err) => {
                        let why = if aborted_or_canceled(&batch) {
                            "canceled"
                        } else {
                            log_failed_speculative_check(
                                &lane.key.target_branch,
                                batch.len(),
                                &map_integrate_failure(err).to_string(),
                            );
                            "check_failed"
                        };
                        return Some(SpeculativePrepared {
                            batch,
                            base_tip: spec_base_tip.to_string(),
                            prepared: SpeculativePrepOutcome::NeedsFullExecution(why),
                        });
                    }
                }
            }
        }

        if aborted_or_canceled(&batch) {
            drop(attempt.quarantine);
            return Some(SpeculativePrepared {
                batch,
                base_tip: spec_base_tip.to_string(),
                prepared: SpeculativePrepOutcome::NeedsFullExecution("canceled"),
            });
        }

        if has_auto_resolved {
            let answer = LandAnswer {
                files: attempt.auto_resolved_verdicts.clone(),
            };
            let candidate_tree_str = candidate_tree_oid.as_deref().unwrap_or("");
            let cached_verified = match (&verified_tree_oid, &active_verify_scope) {
                (Some(oid), Some((policy, fp))) => {
                    let cache = conflict_cache
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if cache.is_tree_verified(oid, *policy, fp) {
                        Some(oid.as_str())
                    } else {
                        None
                    }
                }
                _ => None,
            };
            let decision = decide_land(&LandDecisionInput {
                answer: Some(&answer),
                candidate_tree_oid: candidate_tree_str,
                verified_tree_oid: cached_verified,
                verify_required: true,
            });
            if !decision.allowed {
                return Some(SpeculativePrepared {
                    batch,
                    base_tip: spec_base_tip.to_string(),
                    prepared: SpeculativePrepOutcome::NeedsFullExecution("resolution_not_verified"),
                });
            }
        }

        Some(SpeculativePrepared {
            batch,
            base_tip: spec_base_tip.to_string(),
            prepared: SpeculativePrepOutcome::Ready(Box::new(PreparedAttempt {
                cur_tip: attempt.cur_tip,
                members: attempt.members,
                member_count_before: attempt.member_count_before,
                recorded_identities: attempt.recorded_identities,
                recorded_sessions: attempt.recorded_sessions,
                steps: attempt.steps,
                verified_tip,
                verify_outcome,
                scratch_note,
                tree_verify_cache_hits,
                quarantine: attempt.quarantine,
            })),
        })
    }

    fn evaluate_verified_green_ref(
        &self,
        target_branch: &str,
        candidate_tip: &str,
        report: ScratchReport,
        verify_outcome: Option<ScratchVerifyOutcome>,
    ) -> (Option<String>, Option<String>) {
        let mut verified_tip = None;
        let mut scratch_note = scratch_report_note(report);
        if report.verified {
            match verify_outcome {
                Some(ScratchVerifyOutcome::FullSuitePassed) => {
                    verified_tip = Some(candidate_tip.to_string());
                }
                Some(ScratchVerifyOutcome::NarrowedPassed) => {
                    match self.config.narrowed_green_ref_policy {
                        NarrowedGreenRefPolicy::AdvanceGreenRef => {
                            verified_tip = Some(candidate_tip.to_string());
                            scratch_note = join_notes(
                                scratch_note,
                                Some(format!(
                                    "narrowed verification passed (passed-affected); advancing refs/gitpulse/green/{target_branch} per policy {}",
                                    NarrowedGreenRefPolicy::AdvanceGreenRef.as_str()
                                )),
                            );
                        }
                        NarrowedGreenRefPolicy::AdvanceNarrowedRef => {
                            scratch_note = join_notes(
                                scratch_note,
                                Some(format!(
                                    "narrowed verification passed (passed-affected); advancing refs/gitpulse/green-narrowed/{target_branch} (refs/gitpulse/green/{target_branch} reserved for full suite)"
                                )),
                            );
                        }
                        NarrowedGreenRefPolicy::SkipGreenRef => {
                            scratch_note = join_notes(
                                scratch_note,
                                Some(format!(
                                    "narrowed verification passed (passed-affected); refs/gitpulse/green/{target_branch} not advanced (full suite required for green ref)"
                                )),
                            );
                        }
                    }
                }
                None => {}
            }
        }
        (verified_tip, scratch_note)
    }

    fn apply_post_publish_narrowed_ref(
        &self,
        repo: &Path,
        target_branch: &str,
        candidate_tip: &str,
        verify_outcome: Option<ScratchVerifyOutcome>,
    ) -> Option<String> {
        if matches!(verify_outcome, Some(ScratchVerifyOutcome::NarrowedPassed))
            && self.config.narrowed_green_ref_policy == NarrowedGreenRefPolicy::AdvanceNarrowedRef
        {
            match crate::engine::provenance::advance_narrowed_green_ref(
                repo,
                target_branch,
                candidate_tip,
            ) {
                Ok(_) => None,
                Err(err) => Some(format!(
                    "advisory: refs/gitpulse/green-narrowed/{target_branch} was not updated ({})",
                    err.message()
                )),
            }
        } else {
            None
        }
    }

    /// Checks the two halves of a failed batch at the same time, then settles
    /// them in queue order: the earlier half publishes or splits first, and the
    /// later one publishes only on the base it was checked against, once every
    /// lane of the earlier half has its outcome. Otherwise it is queued behind
    /// the earlier half's remaining work and checked again. Without that order a
    /// later lane could land first and get a valid earlier one rejected.
    ///
    /// Nothing waits while holding a scratch slot or the repository lock: both
    /// checks have ended before the later half is held back.
    #[allow(clippy::too_many_arguments)]
    fn parallel_bisect_halves(
        &self,
        repo: &Path,
        key: &LaneKey,
        conflict_cache: &Mutex<ConflictVerdictCache>,
        scoped_cache: &ScopedTreeVerificationCache,
        failed_trees: &FailedTrees,
        batch: &[Arc<QueueEntry>],
        members: &[usize],
        bisection_depth: usize,
        from_hook_rejection: bool,
        batch_size: usize,
        speculative_hits: usize,
        train_invalidations: usize,
        lane_plan_meta: &[LandPlanMeta],
        quarantine_runs: &mut usize,
        cas_attempts: &mut usize,
        bisection_steps: &mut usize,
        tree_verify_cache_hits: &mut usize,
        auto_resolved_attempted: &mut HashSet<usize>,
        pending: &mut VecDeque<SubBatch>,
        final_outcomes: &mut [Option<Result<LandOutcome, LandError>>],
    ) {
        if members.len() <= 1 {
            return;
        }
        let mid = members.len() / 2;
        let left = members[..mid].to_vec();
        let right = members[mid..].to_vec();
        let next_depth = bisection_depth + 1;
        *bisection_steps += 1;
        #[cfg(test)]
        self.parallel_bisect_runs.fetch_add(1, Ordering::AcqRel);

        let ticket_guard = match acquire_batch_ticket(repo, key, batch, members) {
            Ok(guard) => guard,
            Err(LandError::Canceled) => {
                let mut left_active = Vec::new();
                let mut right_active = Vec::new();
                for &idx in &left {
                    if batch[idx].is_canceled() {
                        final_outcomes[idx] = Some(Err(LandError::Canceled));
                    } else {
                        left_active.push(idx);
                    }
                }
                for &idx in &right {
                    if batch[idx].is_canceled() {
                        final_outcomes[idx] = Some(Err(LandError::Canceled));
                    } else {
                        right_active.push(idx);
                    }
                }
                if !right_active.is_empty() {
                    pending.push_front(SubBatch {
                        indices: right_active,
                        bisection_depth: next_depth,
                        from_hook_rejection,
                        rebuilds: 0,
                        pre_split_parallel: false,
                    });
                }
                if !left_active.is_empty() {
                    pending.push_front(SubBatch {
                        indices: left_active,
                        bisection_depth: next_depth,
                        from_hook_rejection,
                        rebuilds: 0,
                        pre_split_parallel: false,
                    });
                }
                return;
            }
            Err(err) => {
                for &idx in members {
                    if final_outcomes[idx].is_none() {
                        final_outcomes[idx] = Some(Err(err.clone()));
                    }
                }
                return;
            }
        };

        let base_tip = match read_target_tip(repo, &key.target_branch) {
            Ok(tip) => tip,
            Err(err) => {
                drop(ticket_guard);
                for &idx in members {
                    if final_outcomes[idx].is_none() {
                        final_outcomes[idx] = Some(Err(err.clone()));
                    }
                }
                return;
            }
        };

        enum HalfOutcome {
            Empty {
                attempt_steps: Vec<(usize, StepResult)>,
                is_solo: bool,
            },
            QuarantineErr(LandError),
            Verified {
                attempt: AttemptState,
                verify_res: ScratchVerifyResult,
                is_solo_fallback: bool,
            },
            VerifyFailed {
                attempt: AttemptState,
                err: LandError,
            },
        }

        struct HalfProbe {
            indices: Vec<usize>,
            canceled: Vec<usize>,
            outcome: HalfOutcome,
        }

        let probe_half = |half_indices: Vec<usize>| -> HalfProbe {
            let mut active = Vec::with_capacity(half_indices.len());
            let mut canceled = Vec::new();
            for &idx in &half_indices {
                if batch[idx].is_canceled() {
                    canceled.push(idx);
                } else {
                    active.push(idx);
                }
            }
            if active.is_empty() {
                return HalfProbe {
                    indices: active,
                    canceled,
                    outcome: HalfOutcome::Empty {
                        attempt_steps: Vec::new(),
                        is_solo: false,
                    },
                };
            }
            let is_solo = from_hook_rejection && active.len() == 1;
            let mut attempt = match self.run_quarantine_attempt(
                repo,
                &key.target_branch,
                &base_tip,
                conflict_cache,
                batch,
                &active,
                batch_size,
                0,
                0,
                is_solo,
                batch_route(batch),
            ) {
                Ok(a) => a,
                Err(err) => {
                    return HalfProbe {
                        indices: active,
                        canceled,
                        outcome: HalfOutcome::QuarantineErr(err),
                    };
                }
            };
            if attempt.members.is_empty() {
                return HalfProbe {
                    indices: active,
                    canceled,
                    outcome: HalfOutcome::Empty {
                        attempt_steps: attempt.steps,
                        is_solo,
                    },
                };
            }
            if let Err(err) = attempt.quarantine.pack_and_migrate() {
                return HalfProbe {
                    indices: active,
                    canceled,
                    outcome: HalfOutcome::QuarantineErr(err),
                };
            }
            let is_solo_fallback = from_hook_rejection && attempt.members.len() == 1;
            let has_auto_resolved = !attempt.auto_resolved_verdicts.is_empty();
            let candidate_tree_oid = attempt
                .cur_tree_oid
                .clone()
                .or_else(|| read_commit_tree_oid(repo, &attempt.cur_tip).ok());
            let any_verify = has_auto_resolved
                || attempt
                    .members
                    .iter()
                    .any(|&idx| batch[idx].req.verify_in_scratch)
                || known_failure(failed_trees, candidate_tree_oid.as_deref()).is_some();

            let verify_res = if any_verify {
                match self.verify_or_reuse_cached_tree(
                    repo,
                    &key.target_branch,
                    &base_tip,
                    &attempt.cur_tip,
                    candidate_tree_oid.as_deref(),
                    scoped_cache,
                    batch_route(batch),
                    failed_trees,
                ) {
                    Ok(res) => res,
                    Err(err) => {
                        return HalfProbe {
                            indices: active,
                            canceled,
                            outcome: HalfOutcome::VerifyFailed { attempt, err },
                        };
                    }
                }
            } else {
                ScratchVerifyResult {
                    verified_tip: None,
                    verified_tree_oid: None,
                    verify_outcome: None,
                    scratch_note: None,
                    verify_scope: (
                        self.config
                            .resolve_verification_policy(repo, &key.target_branch),
                        String::new(),
                    ),
                    cache_hit: false,
                }
            };

            if has_auto_resolved {
                let answer = LandAnswer {
                    files: attempt.auto_resolved_verdicts.clone(),
                };
                let candidate_tree_str = candidate_tree_oid.as_deref().unwrap_or("");
                let cached_verified = {
                    let cache = conflict_cache
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    verify_res.verified_tree_oid.as_deref().filter(|oid| {
                        cache.is_tree_verified(
                            oid,
                            verify_res.verify_scope.0,
                            &verify_res.verify_scope.1,
                        )
                    })
                };
                let decision = decide_land(&LandDecisionInput {
                    answer: Some(&answer),
                    candidate_tree_oid: candidate_tree_str,
                    verified_tree_oid: cached_verified,
                    verify_required: true,
                });
                if !decision.allowed {
                    let err = LandError::Failed {
                        message: decision.reason_message().unwrap_or_else(|| {
                            "decide_land blocked auto-resolved candidate".to_string()
                        }),
                    };
                    return HalfProbe {
                        indices: active,
                        canceled,
                        outcome: HalfOutcome::VerifyFailed { attempt, err },
                    };
                }
            }

            HalfProbe {
                indices: active,
                canceled,
                outcome: HalfOutcome::Verified {
                    attempt,
                    verify_res,
                    is_solo_fallback,
                },
            }
        };

        let publish_verified = |probe_indices: &[usize],
                                attempt: AttemptState,
                                verify_res: ScratchVerifyResult,
                                is_solo_fallback: bool,
                                quarantine_runs: &mut usize,
                                cas_attempts: &mut usize,
                                bisection_steps: &mut usize,
                                tree_verify_cache_hits: usize,
                                pending: &mut VecDeque<SubBatch>,
                                final_outcomes: &mut [Option<Result<LandOutcome, LandError>>]|
         -> bool {
            let probe_sub = SubBatch {
                indices: probe_indices.to_vec(),
                bisection_depth: next_depth,
                from_hook_rejection,
                rebuilds: 0,
                pre_split_parallel: false,
            };
            let mut finalized_set: HashSet<usize> = HashSet::new();
            for (orig_idx, step_res) in &attempt.steps {
                if can_complete_early(step_res, attempt.members_empty_at_step(*orig_idx)) {
                    let meta = &lane_plan_meta[*orig_idx];
                    let mut out = step_res.to_result(
                        &batch[*orig_idx].req,
                        &base_tip,
                        LandTelemetry {
                            quarantine_runs: *quarantine_runs,
                            cas_attempts: *cas_attempts,
                            batch_size,
                            batch_members: attempt.members.len(),
                            completed_early: true,
                            solo_fallback: is_solo_fallback,
                            bisection_depth: next_depth,
                            bisection_steps: *bisection_steps,
                            tree_verify_cache_hits,
                            speculative_train_hits: speculative_hits,
                            train_invalidations,
                            plan_batch_index: meta.batch_index,
                            plan_degraded_reason: meta.degraded_reason.clone(),
                        },
                    );
                    if let Ok(ref mut ok) = out {
                        ok.telemetry.completed_early = true;
                    }
                    final_outcomes[*orig_idx] = Some(out);
                    finalized_set.insert(*orig_idx);
                }
            }

            *cas_attempts += 1;
            let publish = self.publish_attempt(
                repo,
                &key.target_branch,
                &base_tip,
                &attempt.cur_tip,
                &attempt.recorded_identities,
                &attempt.recorded_sessions,
                attempt.members.len(),
                verify_res.verified_tip.as_deref(),
                is_solo_fallback,
                batch_route(batch),
            );

            match publish {
                PublishOutcome::Applied {
                    checkout_advanced,
                    checkout_note,
                    green_ref_note,
                } => {
                    let narrowed_note = self.apply_post_publish_narrowed_ref(
                        repo,
                        &key.target_branch,
                        &attempt.cur_tip,
                        verify_res.verify_outcome,
                    );
                    let combined_scratch_note = join_notes(verify_res.scratch_note, narrowed_note);
                    for (orig_idx, step_res) in attempt.steps {
                        if finalized_set.contains(&orig_idx) {
                            continue;
                        }
                        let meta = &lane_plan_meta[orig_idx];
                        let mut res = step_res.to_result(
                            &batch[orig_idx].req,
                            &attempt.cur_tip,
                            LandTelemetry {
                                quarantine_runs: *quarantine_runs,
                                cas_attempts: *cas_attempts,
                                batch_size,
                                batch_members: attempt.members.len(),
                                completed_early: false,
                                solo_fallback: is_solo_fallback,
                                bisection_depth: next_depth,
                                bisection_steps: *bisection_steps,
                                tree_verify_cache_hits,
                                speculative_train_hits: speculative_hits,
                                train_invalidations,
                                plan_batch_index: meta.batch_index,
                                plan_degraded_reason: meta.degraded_reason.clone(),
                            },
                        );
                        if let Ok(ref mut ok) = res {
                            ok.checkout_advanced = checkout_advanced;
                            ok.checkout_note = checkout_note.clone();
                            ok.green_ref_note = if batch[orig_idx].req.verify_in_scratch {
                                join_notes(green_ref_note.clone(), combined_scratch_note.clone())
                            } else {
                                green_ref_note.clone()
                            };
                            flag_unverified(
                                repo,
                                ok,
                                verify_res.verified_tip.is_some()
                                    || matches!(
                                        verify_res.verify_outcome,
                                        Some(ScratchVerifyOutcome::NarrowedPassed)
                                    ),
                                attempt.cur_tip != base_tip,
                            );
                        }
                        final_outcomes[orig_idx] = Some(res);
                    }
                    true
                }
                PublishOutcome::LostCas(_) => {
                    let retry: Vec<usize> = probe_indices
                        .iter()
                        .copied()
                        .filter(|idx| !finalized_set.contains(idx))
                        .collect();
                    if !retry.is_empty() {
                        pending.push_front(SubBatch {
                            indices: retry,
                            bisection_depth: next_depth,
                            from_hook_rejection,
                            rebuilds: 0,
                            pre_split_parallel: false,
                        });
                    }
                    true
                }
                PublishOutcome::Rejected(reason) => {
                    let allow_bisect = attempt
                        .members
                        .iter()
                        .any(|&i| batch[i].req.allow_solo_hook_fallback);
                    if allow_bisect && attempt.members.len() > 1 {
                        finalize_prefix_and_queue_dependents(
                            &probe_sub,
                            &attempt.members,
                            &attempt.steps,
                            &finalized_set,
                            batch,
                            &base_tip,
                            *quarantine_runs,
                            *cas_attempts,
                            batch_size,
                            speculative_hits,
                            train_invalidations,
                            lane_plan_meta,
                            *bisection_steps,
                            tree_verify_cache_hits,
                            final_outcomes,
                            pending,
                        );
                        pending.push_front(SubBatch {
                            indices: attempt.members,
                            bisection_depth: next_depth,
                            from_hook_rejection: true,
                            rebuilds: 0,
                            pre_split_parallel: true,
                        });
                    } else {
                        bisect_or_fail_sub_batch(
                            &probe_sub,
                            &attempt.members,
                            &attempt.steps,
                            &finalized_set,
                            batch,
                            &base_tip,
                            LandError::Rejected { message: reason },
                            *quarantine_runs,
                            *cas_attempts,
                            batch_size,
                            speculative_hits,
                            train_invalidations,
                            true,
                            allow_bisect,
                            lane_plan_meta,
                            bisection_steps,
                            tree_verify_cache_hits,
                            final_outcomes,
                            pending,
                        );
                    }
                    false
                }
                PublishOutcome::Failed(err) => {
                    bisect_or_fail_sub_batch(
                        &probe_sub,
                        &attempt.members,
                        &attempt.steps,
                        &finalized_set,
                        batch,
                        &base_tip,
                        err,
                        *quarantine_runs,
                        *cas_attempts,
                        batch_size,
                        speculative_hits,
                        train_invalidations,
                        from_hook_rejection,
                        true,
                        lane_plan_meta,
                        bisection_steps,
                        tree_verify_cache_hits,
                        final_outcomes,
                        pending,
                    );
                    false
                }
            }
        };

        let handle_failed_half =
            |probe_indices: &[usize],
             attempt: AttemptState,
             err: LandError,
             quarantine_runs: usize,
             cas_attempts: usize,
             bisection_steps: &mut usize,
             tree_verify_cache_hits: usize,
             auto_resolved_attempted: &mut HashSet<usize>,
             pending: &mut VecDeque<SubBatch>,
             final_outcomes: &mut [Option<Result<LandOutcome, LandError>>]| {
                let probe_sub = SubBatch {
                    indices: probe_indices.to_vec(),
                    bisection_depth: next_depth,
                    from_hook_rejection,
                    rebuilds: 0,
                    pre_split_parallel: false,
                };
                auto_resolved_attempted.extend(&attempt.auto_resolved_members);
                let mut finalized_set: HashSet<usize> = HashSet::new();
                for (orig_idx, step_res) in &attempt.steps {
                    if can_complete_early(step_res, attempt.members_empty_at_step(*orig_idx)) {
                        let meta = &lane_plan_meta[*orig_idx];
                        let mut out = step_res.to_result(
                            &batch[*orig_idx].req,
                            &base_tip,
                            LandTelemetry {
                                quarantine_runs,
                                cas_attempts,
                                batch_size,
                                batch_members: attempt.members.len(),
                                completed_early: true,
                                solo_fallback: from_hook_rejection && attempt.members.len() == 1,
                                bisection_depth: next_depth,
                                bisection_steps: *bisection_steps,
                                tree_verify_cache_hits,
                                speculative_train_hits: speculative_hits,
                                train_invalidations,
                                plan_batch_index: meta.batch_index,
                                plan_degraded_reason: meta.degraded_reason.clone(),
                            },
                        );
                        if let Ok(ref mut ok) = out {
                            ok.telemetry.completed_early = true;
                        }
                        final_outcomes[*orig_idx] = Some(out);
                        finalized_set.insert(*orig_idx);
                    }
                }
                if attempt.members.len() > 1 {
                    finalize_prefix_and_queue_dependents(
                        &probe_sub,
                        &attempt.members,
                        &attempt.steps,
                        &finalized_set,
                        batch,
                        &base_tip,
                        quarantine_runs,
                        cas_attempts,
                        batch_size,
                        speculative_hits,
                        train_invalidations,
                        lane_plan_meta,
                        *bisection_steps,
                        tree_verify_cache_hits,
                        final_outcomes,
                        pending,
                    );
                    pending.push_front(SubBatch {
                        indices: attempt.members,
                        bisection_depth: next_depth,
                        from_hook_rejection,
                        rebuilds: 0,
                        pre_split_parallel: true,
                    });
                } else {
                    bisect_or_fail_sub_batch(
                        &probe_sub,
                        &attempt.members,
                        &attempt.steps,
                        &finalized_set,
                        batch,
                        &base_tip,
                        err,
                        quarantine_runs,
                        cas_attempts,
                        batch_size,
                        speculative_hits,
                        train_invalidations,
                        from_hook_rejection,
                        false,
                        lane_plan_meta,
                        bisection_steps,
                        tree_verify_cache_hits,
                        final_outcomes,
                        pending,
                    );
                }
            };

        let process_probe =
            |probe: HalfProbe,
             quarantine_runs: &mut usize,
             cas_attempts: &mut usize,
             bisection_steps: &mut usize,
             tree_verify_cache_hits: &mut usize,
             auto_resolved_attempted: &mut HashSet<usize>,
             pending: &mut VecDeque<SubBatch>,
             final_outcomes: &mut [Option<Result<LandOutcome, LandError>>]| {
                for idx in probe.canceled {
                    if final_outcomes[idx].is_none() {
                        final_outcomes[idx] = Some(Err(LandError::Canceled));
                    }
                }
                if probe.indices.is_empty() {
                    return false;
                }
                *quarantine_runs += 1;
                match probe.outcome {
                    HalfOutcome::Empty {
                        attempt_steps,
                        is_solo,
                    } => {
                        for (orig_idx, step_res) in attempt_steps {
                            if final_outcomes[orig_idx].is_none() {
                                let meta = &lane_plan_meta[orig_idx];
                                final_outcomes[orig_idx] = Some(step_res.to_result(
                                    &batch[orig_idx].req,
                                    &base_tip,
                                    LandTelemetry {
                                        quarantine_runs: *quarantine_runs,
                                        cas_attempts: *cas_attempts,
                                        batch_size,
                                        batch_members: 0,
                                        completed_early: false,
                                        solo_fallback: is_solo,
                                        bisection_depth: next_depth,
                                        bisection_steps: *bisection_steps,
                                        tree_verify_cache_hits: *tree_verify_cache_hits,
                                        speculative_train_hits: speculative_hits,
                                        train_invalidations,
                                        plan_batch_index: meta.batch_index,
                                        plan_degraded_reason: meta.degraded_reason.clone(),
                                    },
                                ));
                            }
                        }
                    }
                    HalfOutcome::QuarantineErr(err) => {
                        for &idx in &probe.indices {
                            if final_outcomes[idx].is_none() {
                                final_outcomes[idx] = Some(Err(err.clone()));
                            }
                        }
                    }
                    HalfOutcome::Verified {
                        attempt,
                        verify_res,
                        is_solo_fallback,
                    } => {
                        if verify_res.cache_hit {
                            *tree_verify_cache_hits += 1;
                        }
                        return publish_verified(
                            &probe.indices,
                            attempt,
                            verify_res,
                            is_solo_fallback,
                            quarantine_runs,
                            cas_attempts,
                            bisection_steps,
                            *tree_verify_cache_hits,
                            pending,
                            final_outcomes,
                        );
                    }
                    HalfOutcome::VerifyFailed { attempt, err } => {
                        handle_failed_half(
                            &probe.indices,
                            attempt,
                            err,
                            *quarantine_runs,
                            *cas_attempts,
                            bisection_steps,
                            *tree_verify_cache_hits,
                            auto_resolved_attempted,
                            pending,
                            final_outcomes,
                        );
                    }
                }
                false
            };

        let (left_probe, right_probe) = std::thread::scope(|scope| {
            let probe_ref = &probe_half;
            let left = scope.spawn(move || probe_ref(left));
            let right = scope.spawn(move || probe_ref(right));
            (left.join(), right.join())
        });
        // Not a check that failed (see `verify_candidate`): a fault in this code.
        // `LaneWorkerGuard` answers every lane of the batch.
        let left_probe = left_probe.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        let right_probe = right_probe.unwrap_or_else(|panic| std::panic::resume_unwind(panic));

        // Returns whether the base may have moved.
        let mut settle = |probe: HalfProbe, hold: bool, half: &mut VecDeque<SubBatch>| {
            // A lane canceled during its check is dropped where every sub-batch
            // starts, so the rest of its half goes back there.
            let canceled = probe.indices.iter().any(|&idx| batch[idx].is_canceled());
            if (hold || canceled) && !probe.indices.is_empty() {
                *quarantine_runs += 1;
                for idx in probe.canceled {
                    final_outcomes[idx] = Some(Err(LandError::Canceled));
                }
                half.push_back(SubBatch {
                    // A half that failed is split without checking it whole again.
                    pre_split_parallel: matches!(probe.outcome, HalfOutcome::VerifyFailed { .. }),
                    indices: probe.indices,
                    bisection_depth: next_depth,
                    from_hook_rejection,
                    rebuilds: 0,
                });
                return false;
            }
            process_probe(
                probe,
                quarantine_runs,
                cas_attempts,
                bisection_steps,
                tree_verify_cache_hits,
                auto_resolved_attempted,
                half,
                final_outcomes,
            )
        };
        let (mut left_pending, mut right_pending) = (VecDeque::new(), VecDeque::new());
        let base_moved = settle(left_probe, false, &mut left_pending);
        // Work left over means an earlier lane has no outcome yet.
        let hold = base_moved || !left_pending.is_empty();
        settle(right_probe, hold, &mut right_pending);
        left_pending.append(&mut right_pending);
        left_pending.append(pending);
        *pending = left_pending;

        drop(ticket_guard);
    }

    #[allow(clippy::too_many_arguments)]
    fn run_quarantine_attempt(
        &self,
        repo: &Path,
        target_branch: &str,
        tip: &str,
        conflict_cache: &Mutex<ConflictVerdictCache>,
        batch: &[Arc<QueueEntry>],
        remaining: &[usize],
        batch_size: usize,
        quarantine_runs: usize,
        cas_attempts: usize,
        is_solo: bool,
        route: HostRoute,
    ) -> Result<AttemptState, LandError> {
        self.run_quarantine_attempt_with_parents(
            repo,
            target_branch,
            tip,
            conflict_cache,
            batch,
            remaining,
            batch_size,
            quarantine_runs,
            cas_attempts,
            is_solo,
            Vec::new(),
            route,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn run_quarantine_attempt_with_parents(
        &self,
        repo: &Path,
        target_branch: &str,
        tip: &str,
        conflict_cache: &Mutex<ConflictVerdictCache>,
        batch: &[Arc<QueueEntry>],
        remaining: &[usize],
        _batch_size: usize,
        _quarantine_runs: usize,
        _cas_attempts: usize,
        _is_solo: bool,
        parent_quarantines: Vec<Arc<ObjectQuarantine>>,
        route: HostRoute,
    ) -> Result<AttemptState, LandError> {
        refuse_partial_clone(repo).map_err(|e| LandError::PermissionDenied {
            message: e.into_message(),
        })?;
        let mut quarantine = QuarantineSession::open_with_parent_quarantines(
            repo,
            Instant::now() + DEFAULT_TIMEOUT,
            parent_quarantines,
        )?;
        let mut cur = tip.to_string();
        let mut cur_tree_oid: Option<String> = None;
        let mut identity_checked: Option<Result<(), String>> = None;
        let mut active_hooks_checked: Option<Result<Vec<String>, String>> = None;
        let mut trailers_enabled: Option<bool> = None;
        let mut members: Vec<usize> = Vec::new();
        let mut member_count_before: HashMap<usize, usize> = HashMap::new();
        let mut landed_as: HashMap<String, String> = HashMap::new();
        let mut recorded_identities: Vec<(String, String)> = Vec::new();
        let mut recorded_sessions: Vec<(String, LandingSession)> = Vec::new();
        let mut steps: Vec<(usize, StepResult)> = Vec::with_capacity(remaining.len());
        let mut discovered_conflicts: Vec<devmap_query::ExternalConflictPair> = Vec::new();
        let mut auto_resolved_verdicts: Vec<FileResolutionVerdict> = Vec::new();
        let mut auto_resolved_members: HashSet<usize> = HashSet::new();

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
                if let Some(behind) = left_behind_step(repo, target_branch, tip)? {
                    steps.push((orig_idx, behind));
                    continue;
                }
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
                if let Some(behind) = left_behind_step(repo, target_branch, tip)? {
                    steps.push((orig_idx, behind));
                    continue;
                }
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
            if req
                .only_from
                .as_deref()
                .is_some_and(|from| from != cur.as_str() || req.squash || !fast_forward)
            {
                steps.push((
                    orig_idx,
                    StepResult::Fail {
                        err: LandError::Failed {
                            message: format!(
                                "{target_branch} has moved on or back: it is not where the \
                                 checked range of {} starts, so landing it would bring in or \
                                 make commits that nobody has checked",
                                req.branch
                            ),
                        },
                        tip_independent: false,
                    },
                ));
                continue;
            }
            if req.squash || !fast_forward {
                let id_res = identity_checked.get_or_insert_with(|| {
                    GitWriter::require_commit_identity(repo).map_err(|e| e.into_message())
                });
                if let Err(message) = id_res {
                    steps.push((
                        orig_idx,
                        StepResult::Fail {
                            err: LandError::PermissionDenied {
                                message: message.clone(),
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

            let mut step_auto_verdicts: Vec<FileResolutionVerdict> = Vec::new();
            let merged_tree = match outcome {
                MergeOutcome::Clean { tree } => tree,
                MergeOutcome::Conflicted {
                    tree: _,
                    paths,
                    paths_total,
                } => {
                    match attempt_tiered_conflict_resolution(
                        repo,
                        &quarantine,
                        conflict_cache,
                        &cur,
                        &req.source_oid,
                    ) {
                        Some((resolved_tree, verdicts)) => {
                            step_auto_verdicts = verdicts;
                            resolved_tree
                        }
                        None => {
                            if !members.is_empty() && is_full_oid(&req.source_oid) {
                                if let Ok(MergeOutcome::Clean { .. }) =
                                    quarantine.merge_tree(tip, &req.source_oid)
                                {
                                    let mut matched_any = false;
                                    for &m_idx in &members {
                                        let m_oid = &batch[m_idx].req.source_oid;
                                        if !is_full_oid(m_oid) {
                                            continue;
                                        }
                                        if let Ok(MergeOutcome::Conflicted {
                                            paths: pair_paths,
                                            ..
                                        }) = quarantine.merge_tree(m_oid, &req.source_oid)
                                        {
                                            discovered_conflicts.push(
                                                devmap_query::ExternalConflictPair {
                                                    target_a: m_oid.clone(),
                                                    target_b: req.source_oid.clone(),
                                                    source: "git_merge_tree".to_string(),
                                                    paths: if pair_paths.is_empty() {
                                                        paths.clone()
                                                    } else {
                                                        pair_paths
                                                    },
                                                },
                                            );
                                            matched_any = true;
                                        }
                                    }
                                    if !matched_any {
                                        for &m_idx in &members {
                                            let m_oid = &batch[m_idx].req.source_oid;
                                            if is_full_oid(m_oid) {
                                                discovered_conflicts.push(
                                                    devmap_query::ExternalConflictPair {
                                                        target_a: m_oid.clone(),
                                                        target_b: req.source_oid.clone(),
                                                        source: "git_merge_tree".to_string(),
                                                        paths: paths.clone(),
                                                    },
                                                );
                                            }
                                        }
                                    }
                                }
                            }
                            let message = if paths.is_empty() {
                                format!(
                                    "Merging {} into {target_branch} conflicted, and git names no \
                                     file: as when a folder was split between two new ones and a \
                                     file was added to the old one. Merge them in a checkout to \
                                     see what git says",
                                    req.branch
                                )
                            } else {
                                format!(
                                    "Merging {} into {target_branch} conflicted in {paths_total} file(s): {}",
                                    req.branch,
                                    paths
                                        .iter()
                                        .take(5)
                                        .map(String::as_str)
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                )
                            };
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
                    }
                }
            };

            let effective_session = resolve_request_session_in_quarantine(repo, &quarantine, req);
            let cur_tree = match &cur_tree_oid {
                Some(tree) => tree.clone(),
                None => {
                    let tree = quarantine.tree_of(&cur)?;
                    cur_tree_oid = Some(tree.clone());
                    tree
                }
            };
            let next_cur = if !req.squash && fast_forward && step_auto_verdicts.is_empty() {
                req.source_oid.clone()
            } else if req.squash && merged_tree == cur_tree {
                if let Some(behind) = left_behind_step(repo, target_branch, tip)? {
                    steps.push((orig_idx, behind));
                    continue;
                }
                steps.push((
                    orig_idx,
                    StepResult::AlreadyLanded {
                        landed_oid: cur.clone(),
                        reverted_by: None,
                    },
                ));
                continue;
            } else {
                let hooks_res = active_hooks_checked.get_or_insert_with(|| {
                    let mut gate = |args: &GateArgv<'_>| self.ask_policy_gate(route, repo, args);
                    active_commit_hooks(repo, &mut gate).map_err(|e| e.into_message())
                });
                let hooks = match hooks_res {
                    Ok(hooks) => hooks,
                    Err(message) => {
                        return Err(LandError::Failed {
                            message: message.clone(),
                        });
                    }
                };
                if !hooks.is_empty() {
                    steps.push((
                        orig_idx,
                        StepResult::Fail {
                            err: LandError::CommitHooks {
                                hooks: hooks.clone(),
                            },
                            tip_independent: false,
                        },
                    ));
                    continue;
                }
                let raw_message = match req
                    .commit_message
                    .as_deref()
                    .filter(|m| !m.trim().is_empty())
                {
                    Some(custom) => custom.to_string(),
                    None if req.squash => format!("Merge branch '{}' (squashed)", req.branch),
                    None => format!("Merge branch '{}' into {target_branch}", req.branch),
                };
                let enabled = *trailers_enabled
                    .get_or_insert_with(|| quarantine.provenance_trailers_enabled());
                let message = apply_provenance_trailers_with_enabled(
                    enabled,
                    &raw_message,
                    effective_session.as_ref().map(|session| &session.context),
                );
                let second = if req.squash {
                    None
                } else {
                    Some(req.source_oid.as_str())
                };
                quarantine.commit_tree(&merged_tree, &cur, second, &message)?
            };

            cur = next_cur;
            cur_tree_oid = Some(merged_tree);
            if !step_auto_verdicts.is_empty() {
                auto_resolved_verdicts.extend(step_auto_verdicts);
                auto_resolved_members.insert(orig_idx);
            }
            members.push(orig_idx);
            landed_as.insert(req.source_oid.clone(), cur.clone());
            recorded_identities.push((req.source_oid.clone(), cur.clone()));
            if let Some(session) = effective_session {
                if cur != req.source_oid || req.session.is_some() {
                    recorded_sessions.push((cur.clone(), session));
                }
            }
            steps.push((
                orig_idx,
                StepResult::Merged {
                    landed_oid: cur.clone(),
                },
            ));
        }

        quarantine.close_stream();
        Ok(AttemptState {
            quarantine,
            cur_tip: cur,
            cur_tree_oid,
            members,
            member_count_before,
            recorded_identities,
            recorded_sessions,
            steps,
            discovered_conflicts,
            auto_resolved_verdicts,
            auto_resolved_members,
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
        session_notes: &[(String, LandingSession)],
        member_count: usize,
        verified_tip: Option<&str>,
        is_solo_fallback: bool,
        route: HostRoute,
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

        let mut gate = |args: &GateArgv<'_>| self.ask_policy_gate(route, repo, args);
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
                if !session_notes.is_empty() {
                    let repo_str = repo.to_string_lossy();
                    for (landed_oid, session) in session_notes {
                        if let Some(note) = session.to_note() {
                            if let Err(err) = write_session_note(&repo_str, landed_oid, &note) {
                                log::warn!(
                                    "LandQueue confirmed CAS but failed to write session note for {landed_oid}: {}",
                                    err.message()
                                );
                            }
                        }
                    }
                }
                if let Err(err) = confirm_land_intent(repo, &invocation_id) {
                    log::warn!("LandQueue confirmed CAS but failed to update intent row: {err}");
                }
                PublishOutcome::Applied {
                    checkout_advanced: landed.checkout_advanced,
                    checkout_note: landed.checkout_note,
                    green_ref_note: landed.green_ref_note,
                }
            }
            Err(IntegrateFailure::Refused { message })
                if message
                    .starts_with(&crate::engine::merge_tree::target_changed(target_branch)) =>
            {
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

/// A session a landing carries from its source to the commit it creates.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LandingSession {
    context: CommitSessionContext,
    /// Only a commit trailer names it. Anyone can write one, so the landed
    /// commit's note has to say so too and not call it `recorded`.
    trailer_claim: bool,
}

impl LandingSession {
    /// A session the caller vouches for, if it names one.
    fn from_caller(context: &CommitSessionContext) -> Option<Self> {
        (!context.session_id.trim().is_empty()).then(|| Self {
            context: context.clone(),
            trailer_claim: false,
        })
    }

    /// The session a commit's note or trailer records, if it names one.
    fn from_note(note: SessionEpisodeNote) -> Option<Self> {
        let trailer_claim = note.is_trailer_claim();
        let session_id = note.session_id.trim();
        if session_id.is_empty() {
            return None;
        }
        Some(Self {
            context: CommitSessionContext {
                session_id: session_id.to_string(),
                actor_kind: note.actor_kind,
                transcript_path: note.transcript_path,
                summary: note.summary,
            },
            trailer_claim,
        })
    }

    /// The note the landed commit gets.
    fn to_note(&self) -> Option<SessionEpisodeNote> {
        let mut note = self.context.to_note()?;
        if self.trailer_claim {
            note.attribution = Some(ATTRIBUTION_TRAILER.to_string());
        }
        Some(note)
    }
}

/// [`resolve_request_session`] reading the note through the batch's
/// in-process reader when it can answer, and through git when it cannot.
fn resolve_request_session_in_quarantine(
    repo: &Path,
    quarantine: &QuarantineSession,
    req: &LandRequest,
) -> Option<LandingSession> {
    if let Some(session) = req.session.as_ref().and_then(LandingSession::from_caller) {
        return Some(session);
    }
    match quarantine.read_session_note(&req.source_oid) {
        Some(note) => note
            .or_else(|| read_commit_trailer_session(repo, &req.source_oid))
            .and_then(LandingSession::from_note),
        None => resolve_request_session(repo, req),
    }
}

/// Resolves the effective session provenance for a conflict-resolved proposal
/// landing: prefers explicit `explicit_session`, then a `SessionEpisodeNote` on
/// `source_commit_oid`, then `Waylode-Session` / `Waylode-Actor` commit trailers
/// on `source_commit_oid`, and finally `resolver_session` if no source session
/// exists. Enriches `summary` with dual source-and-resolver lineage while never
/// copying `VerificationNote` (owner decision 10).
fn resolve_proposal_session(
    repo: &Path,
    source_commit_oid: &str,
    explicit_session: Option<&CommitSessionContext>,
    resolver_session: Option<&CommitSessionContext>,
    resolver: &str,
) -> Option<LandingSession> {
    let base = explicit_session
        .and_then(LandingSession::from_caller)
        .or_else(|| {
            let repo_str = repo.to_string_lossy();
            read_session_note(&repo_str, source_commit_oid)
                .ok()
                .flatten()
                .or_else(|| read_commit_trailer_session(repo, source_commit_oid))
                .and_then(LandingSession::from_note)
        })
        .or_else(|| resolver_session.and_then(LandingSession::from_caller))?;

    let mut enriched = base;
    let resolver_name = resolver.trim();
    let lineage = match resolver_session.filter(|ctx| !ctx.session_id.trim().is_empty()) {
        Some(rs) => {
            let rsid = rs.session_id.trim();
            let ractor = rs.actor_kind.trim();
            let ractor = if ractor.is_empty() { "agent" } else { ractor };
            if resolver_name.is_empty() {
                format!("resolved by session {rsid} ({ractor})")
            } else {
                format!("resolved by {resolver_name} (session {rsid}, actor {ractor})")
            }
        }
        None => {
            if resolver_name.is_empty() {
                "resolved conflict proposal".to_string()
            } else {
                format!("resolved by {resolver_name}")
            }
        }
    };
    enriched.context.summary = match enriched
        .context
        .summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(existing) => Some(format!("{existing} | {lineage}")),
        None => Some(lineage),
    };
    Some(enriched)
}

/// Resolves the effective session provenance for a landing request:
/// prefers explicit `req.session` when non-blank, otherwise falls back to a
/// recorded `SessionEpisodeNote` on `req.source_oid` so commits authored via
/// `waylode_worktree_commit` retain deterministic attribution across merge and
/// squash landings (never copying `VerificationNote` per owner decision 10).
fn resolve_request_session(repo: &Path, req: &LandRequest) -> Option<LandingSession> {
    if let Some(session) = req.session.as_ref().and_then(LandingSession::from_caller) {
        return Some(session);
    }
    let repo_str = repo.to_string_lossy();
    read_session_note(&repo_str, &req.source_oid)
        .ok()
        .flatten()
        .or_else(|| read_commit_trailer_session(repo, &req.source_oid))
        .and_then(LandingSession::from_note)
}

struct AttemptState {
    quarantine: QuarantineSession,
    cur_tip: String,
    cur_tree_oid: Option<String>,
    members: Vec<usize>,
    member_count_before: HashMap<usize, usize>,
    recorded_identities: Vec<(String, String)>,
    recorded_sessions: Vec<(String, LandingSession)>,
    steps: Vec<(usize, StepResult)>,
    discovered_conflicts: Vec<devmap_query::ExternalConflictPair>,
    auto_resolved_verdicts: Vec<FileResolutionVerdict>,
    auto_resolved_members: HashSet<usize>,
}

struct PlannedBatches {
    groups: Vec<Vec<usize>>,
    batch_indices: HashMap<usize, usize>,
    plan_applied: bool,
    degraded_reason: Option<String>,
}

fn canonical_conflict_pair(a: &str, b: &str) -> (String, String) {
    if a <= b {
        (a.to_string(), b.to_string())
    } else {
        (b.to_string(), a.to_string())
    }
}

fn fifo_fallback(remaining: &[usize], reason: Option<String>) -> PlannedBatches {
    PlannedBatches {
        groups: vec![remaining.to_vec()],
        batch_indices: HashMap::new(),
        plan_applied: false,
        degraded_reason: reason,
    }
}

/// Plans `remaining` lanes by delegating to the parse-enabled `devmap serve` daemon
/// first, falling back to `devmap merge-queue-plan --json` second.
///
/// Fails closed to strict FIFO ordering when the store is missing, neither
/// parse-enabled backend succeeds, the CSR sidecar is stale, the wall-clock budget
/// expires, or [`validate_dependency_batch_order`] rejects the returned plan.
fn plan_remaining_lanes(
    repo: &Path,
    tip: &str,
    batch: &[Arc<QueueEntry>],
    remaining: &[usize],
    external_conflicts: &[devmap_query::ExternalConflictPair],
    plan_budget_ms: u64,
) -> PlannedBatches {
    if remaining.len() <= 1 {
        return fifo_fallback(remaining, None);
    }

    let mut targets: Vec<String> = Vec::with_capacity(remaining.len());
    let mut oid_to_indices: HashMap<String, Vec<usize>> = HashMap::new();
    let mut hot_files: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for &idx in remaining {
        let req = &batch[idx].req;
        if !is_full_oid(&req.source_oid) {
            continue;
        }
        let entry = oid_to_indices.entry(req.source_oid.clone()).or_default();
        if entry.is_empty() {
            targets.push(req.source_oid.clone());
        }
        entry.push(idx);
        if !req.hot_files.is_empty() {
            hot_files
                .entry(req.source_oid.clone())
                .or_default()
                .extend(req.hot_files.iter().cloned());
        }
    }

    if targets.len() <= 1 {
        return fifo_fallback(remaining, None);
    }

    let report = delegate_merge_queue_plan(
        repo,
        &targets,
        Some(tip.to_string()),
        Some(tip.to_string()),
        external_conflicts.to_vec(),
        hot_files,
        plan_budget_ms,
    );

    plan_batches_from_report(remaining, oid_to_indices, report)
}

/// Lightweight post-plan invariant validator ensuring every unmarked directed dependency
/// edge (`"a_calls_b"` / `"b_calls_a"`) places the callee in a strictly earlier compatible
/// batch than the caller, and every intentionally broken cycle back-edge (`cycle_break_edge`)
/// still keeps callee and caller in distinct batches. Fails closed if an older `devmap-serve`
/// binary or a regressed vendor sync ever returns an inverted unmarked batch order or a
/// same-batch cycle collision.
fn validate_dependency_batch_order(
    report: &devmap_query::MergeQueuePlanReport,
) -> Result<(), String> {
    let mut target_batch: HashMap<&str, usize> = HashMap::new();
    for (pos, cb) in report.compatible_batches.iter().enumerate() {
        for target in &cb.targets {
            target_batch.entry(target.as_str()).or_insert(pos);
        }
    }

    for edge in &report.conflict_matrix {
        let (callee, caller) = match edge.dependency_direction.as_deref() {
            Some("a_calls_b") => (edge.target_b.as_str(), edge.target_a.as_str()),
            Some("b_calls_a") => (edge.target_a.as_str(), edge.target_b.as_str()),
            _ => continue,
        };
        match (target_batch.get(callee), target_batch.get(caller)) {
            (Some(&callee_batch), Some(&caller_batch)) if edge.cycle_break_edge => {
                if callee_batch == caller_batch {
                    return Err(format!(
                        "merge-queue plan violated dependency order: cycle-break edge between callee `{callee}` and caller `{caller}` placed both in batch {callee_batch}; falling back to FIFO order"
                    ));
                }
            }
            (Some(&callee_batch), Some(&caller_batch)) if callee_batch < caller_batch => {}
            (Some(&callee_batch), Some(&caller_batch)) => {
                return Err(format!(
                    "merge-queue plan violated dependency order: callee `{callee}` (batch {callee_batch}) must precede caller `{caller}` (batch {caller_batch}); falling back to FIFO order"
                ));
            }
            (None, Some(&caller_batch)) => {
                return Err(format!(
                    "merge-queue plan violated dependency order: callee `{callee}` missing from compatible_batches while caller `{caller}` is in batch {caller_batch}; falling back to FIFO order"
                ));
            }
            _ => {}
        }
    }

    Ok(())
}

fn plan_batches_from_report(
    remaining: &[usize],
    mut oid_to_indices: HashMap<String, Vec<usize>>,
    report: devmap_query::MergeQueuePlanReport,
) -> PlannedBatches {
    if !report.verified || report.compatible_batches.is_empty() {
        let reason = report.degraded_reason.unwrap_or_else(|| {
            format!(
                "merge-queue plan unverified (status={}); falling back to FIFO order",
                report.status
            )
        });
        return fifo_fallback(remaining, Some(reason));
    }

    if let Err(reason) = validate_dependency_batch_order(&report) {
        return fifo_fallback(remaining, Some(reason));
    }

    let mut groups: Vec<Vec<usize>> = Vec::with_capacity(report.compatible_batches.len());
    let mut batch_indices: HashMap<usize, usize> = HashMap::with_capacity(remaining.len());
    let mut assigned: HashSet<usize> = HashSet::with_capacity(remaining.len());

    for cb in &report.compatible_batches {
        let mut group = Vec::new();
        for target in &cb.targets {
            if let Some(indices) = oid_to_indices.remove(target) {
                for idx in indices {
                    if assigned.insert(idx) {
                        group.push(idx);
                        batch_indices.insert(idx, cb.batch_index);
                    }
                }
            }
        }
        if !group.is_empty() {
            groups.push(group);
        }
    }

    // A plan that names none of these commits ordered nothing: what follows
    // is plain FIFO, and is reported as that.
    if assigned.is_empty() {
        return fifo_fallback(
            remaining,
            Some(
                "merge-queue plan named none of the queued commits; falling back to FIFO order"
                    .to_string(),
            ),
        );
    }

    // Any remaining indices not covered by the plan (e.g., invalid OIDs or targets past max_targets)
    // are appended in original FIFO order so no lane is ever dropped.
    let tail: Vec<usize> = remaining
        .iter()
        .copied()
        .filter(|idx| !assigned.contains(idx))
        .collect();
    if !tail.is_empty() {
        let tail_batch_idx = groups.len();
        for &idx in &tail {
            batch_indices.insert(idx, tail_batch_idx);
        }
        groups.push(tail);
    }

    PlannedBatches {
        groups,
        batch_indices,
        plan_applied: true,
        degraded_reason: None,
    }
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

/// What a lane that is on `target` already gets instead of "landed" while a
/// checkout of `target` is behind it; see [`crate::engine::left_behind`].
fn left_behind_step(repo: &Path, target: &str, tip: &str) -> Result<Option<StepResult>, LandError> {
    let behind =
        crate::engine::left_behind::checkout_left_behind(repo, target, tip).map_err(|e| {
            LandError::Failed {
                message: e.into_message(),
            }
        })?;
    Ok(behind.map(|behind| StepResult::Fail {
        err: LandError::Held {
            reason: HeldReason::CheckoutDirty,
            message: behind.message,
            path: Some(behind.path.display().to_string()),
        },
        tip_independent: true,
    }))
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

/// Whether `step` says something about the target that holds only once the
/// batches ahead of a slot have landed.
#[cfg(feature = "research-speculative-train")]
fn needs_the_landed_target(step: &StepResult) -> bool {
    matches!(
        step,
        StepResult::AlreadyLanded { .. }
            | StepResult::Fail {
                err: LandError::Held {
                    reason: HeldReason::CheckoutDirty,
                    ..
                },
                ..
            }
    )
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

struct ScratchVerifyResult {
    verified_tip: Option<String>,
    verified_tree_oid: Option<String>,
    verify_outcome: Option<ScratchVerifyOutcome>,
    scratch_note: Option<String>,
    verify_scope: (ScratchVerificationPolicy, String),
    cache_hit: bool,
}

/// What became of the work of one speculative slot, for the Study 009b soak
/// ledger. The study is judged by these counts.
#[cfg(feature = "research-speculative-train")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlotUse {
    /// The slot's own result was landed or answered.
    Applied,
    /// The slot's turn came, but its batch was checked again without
    /// speculation, for this reason.
    Rechecked(&'static str),
    /// The slot was stopped before its turn and its batch taken back.
    Reclaimed,
}

/// Records the Study 009b `land_queue.speculative_train` soak event for one
/// joined speculative slot.
#[cfg(feature = "research-speculative-train")]
fn record_speculative_train_event(repo: &Path, lane: &Lane, batch_len: usize, slot: SlotUse) {
    #[cfg(test)]
    recorded_slot_uses()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push((repo.to_path_buf(), slot));
    let mut detail = std::collections::BTreeMap::new();
    detail.insert("batch_len".to_string(), serde_json::json!(batch_len));
    detail.insert(
        "target_branch".to_string(),
        serde_json::json!(lane.key.target_branch),
    );
    let (outcome, fallback_count) = match slot {
        SlotUse::Applied => ("applied", 0),
        SlotUse::Rechecked(reason) => {
            detail.insert("reason".to_string(), serde_json::json!(reason));
            ("rechecked", 1)
        }
        SlotUse::Reclaimed => ("fallback", 1),
    };
    crate::engine::research_runtime::on_land_queue_speculative_event(
        repo,
        "land_queue.speculative_train",
        outcome,
        0,
        fallback_count,
        detail,
    );
}

/// The slot uses recorded in this process. The soak ledger itself is written
/// only with the real environment variable set, which no test with a landing
/// worker can hold.
#[cfg(all(test, feature = "research-speculative-train"))]
fn recorded_slot_uses() -> &'static Mutex<Vec<(PathBuf, SlotUse)>> {
    static USES: Mutex<Vec<(PathBuf, SlotUse)>> = Mutex::new(Vec::new());
    &USES
}

/// One line for a speculative check that failed. Its lanes are checked again
/// without speculation, and that check decides, so nobody else sees this one.
#[cfg(feature = "research-speculative-train")]
fn log_failed_speculative_check(target_branch: &str, requests: usize, error: &str) {
    let error: String = error
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .take(300)
        .collect();
    log::warn!(
        target: "land_queue",
        "A speculative check of {requests} request(s) for `{target_branch}` failed, so they are checked again without speculation: {error}"
    );
}

#[cfg(feature = "research-speculative-train")]
fn register_train_stop(lane: &Lane, stop: &Arc<AtomicBool>) {
    let mut active = lane
        .active_speculation
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    active.train_stops.push(Arc::clone(stop));
}

#[cfg(feature = "research-speculative-train")]
fn unregister_train_stop(lane: &Lane, stop: &Arc<AtomicBool>) {
    let mut active = lane
        .active_speculation
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    active
        .train_stops
        .retain(|existing| !Arc::ptr_eq(existing, stop));
}

#[cfg(feature = "research-speculative-train")]
fn cancel_speculation_if_active(lane: &Lane) {
    let (job, stops) = {
        let active = lane
            .active_speculation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (
            active.lookahead.as_ref().cloned(),
            active.train_stops.clone(),
        )
    };
    if let Some(job) = job {
        job.cancel_discard.store(true, Ordering::Release);
    }
    for stop in stops {
        stop.store(true, Ordering::Release);
    }
}

#[cfg(not(feature = "research-speculative-train"))]
#[inline]
fn cancel_speculation_if_active(_lane: &Lane) {}

#[cfg(feature = "research-speculative-train")]
fn disarm_speculation(lane: &Lane, discard: bool) {
    let (job, stops) = {
        let mut active = lane
            .active_speculation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stops = if discard {
            active.train_stops.clone()
        } else {
            Vec::new()
        };
        (active.lookahead.take(), stops)
    };
    if discard {
        for stop in stops {
            stop.store(true, Ordering::Release);
        }
    }
    if let Some(job) = job {
        if discard {
            job.cancel_discard.store(true, Ordering::Release);
        }
        let handle = {
            let mut slot = job
                .handle
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            slot.take()
        };
        if let Some(handle) = handle {
            let _ = handle.join();
        }
    }
}

#[cfg(not(feature = "research-speculative-train"))]
#[inline]
fn disarm_speculation(_lane: &Lane, _discard: bool) {}

struct SubBatch {
    indices: Vec<usize>,
    bisection_depth: usize,
    from_hook_rejection: bool,
    rebuilds: usize,
    pre_split_parallel: bool,
}

#[allow(clippy::too_many_arguments)]
fn finalize_prefix_and_queue_dependents(
    sub: &SubBatch,
    members: &[usize],
    steps: &[(usize, StepResult)],
    finalized: &HashSet<usize>,
    batch: &[Arc<QueueEntry>],
    tip: &str,
    quarantine_runs: usize,
    cas_attempts: usize,
    batch_size: usize,
    speculative_hits: usize,
    train_invalidations: usize,
    lane_plan_meta: &[LandPlanMeta],
    bisection_steps: usize,
    tree_verify_cache_hits: usize,
    final_outcomes: &mut [Option<Result<LandOutcome, LandError>>],
    pending: &mut VecDeque<SubBatch>,
) {
    let first_member = members[0];
    let m0_pos = sub
        .indices
        .iter()
        .position(|&idx| idx == first_member)
        .unwrap_or(0);
    let member_set: HashSet<usize> = members.iter().copied().collect();
    let mut dependents = Vec::new();
    for (pos, &orig_idx) in sub.indices.iter().enumerate() {
        if finalized.contains(&orig_idx) {
            continue;
        }
        if pos < m0_pos {
            if let Some((_, step_res)) = steps.iter().find(|(id, _)| *id == orig_idx) {
                let meta = &lane_plan_meta[orig_idx];
                final_outcomes[orig_idx] = Some(step_res.to_result(
                    &batch[orig_idx].req,
                    tip,
                    LandTelemetry {
                        quarantine_runs,
                        cas_attempts,
                        batch_size,
                        batch_members: members.len(),
                        completed_early: false,
                        solo_fallback: sub.from_hook_rejection,
                        bisection_depth: sub.bisection_depth,
                        bisection_steps,
                        tree_verify_cache_hits,
                        speculative_train_hits: speculative_hits,
                        train_invalidations,
                        plan_batch_index: meta.batch_index,
                        plan_degraded_reason: meta.degraded_reason.clone(),
                    },
                ));
            }
        } else if !member_set.contains(&orig_idx) {
            dependents.push(orig_idx);
        }
    }

    if !dependents.is_empty() {
        pending.push_front(SubBatch {
            indices: dependents,
            bisection_depth: sub.bisection_depth,
            from_hook_rejection: false,
            rebuilds: 0,
            pre_split_parallel: false,
        });
    }
}

#[cfg(feature = "research-speculative-train")]
struct PreparedAttempt {
    cur_tip: String,
    members: Vec<usize>,
    member_count_before: HashMap<usize, usize>,
    recorded_identities: Vec<(String, String)>,
    recorded_sessions: Vec<(String, LandingSession)>,
    steps: Vec<(usize, StepResult)>,
    verified_tip: Option<String>,
    verify_outcome: Option<ScratchVerifyOutcome>,
    scratch_note: Option<String>,
    tree_verify_cache_hits: usize,
    quarantine: QuarantineSession,
}

#[cfg(feature = "research-speculative-train")]
enum SpeculativePrepOutcome {
    Ready(Box<PreparedAttempt>),
    /// The batch has to be checked and landed without speculation, and why.
    NeedsFullExecution(&'static str),
}

#[cfg(feature = "research-speculative-train")]
struct SpeculativePrepared {
    batch: Vec<Arc<QueueEntry>>,
    base_tip: String,
    prepared: SpeculativePrepOutcome,
}

#[cfg(feature = "research-speculative-train")]
type SpeculativeCandidateChain = Arc<Mutex<Option<(String, Vec<Arc<ObjectQuarantine>>)>>>;

#[cfg(feature = "research-speculative-train")]
struct SpeculativeSlotHandle {
    slot_index: usize,
    base_tip: String,
    /// Repository path the slot speculates in; keys the Study 009b soak event
    /// recorded when the slot is promoted or invalidated.
    repo: PathBuf,
    abort_flag: Arc<AtomicBool>,
    stop_waiting: Arc<AtomicBool>,
    candidate_chain: SpeculativeCandidateChain,
    /// Set once the slot has taken a batch off the queue.
    holds_batch: Arc<AtomicBool>,
    handle: std::thread::JoinHandle<()>,
    /// What the slot prepared; empty when it panicked.
    result: std::sync::mpsc::Receiver<Option<SpeculativePrepared>>,
}

#[cfg(feature = "research-speculative-train")]
struct SpeculativePipelineShared {
    generation: u64,
    slots: VecDeque<SpeculativeSlotHandle>,
}

#[cfg(feature = "research-speculative-train")]
/// Bounded speculative merge-train coordinator owned by a lane worker across
/// `run_lane`, `execute_batch_with_speculation`, and
/// `execute_speculative_or_rebuild`.
///
/// Manages up to `effective_speculative_depth - 1` ordered speculative slot
/// workers chained on top of in-flight candidate tips, unifies cancellation
/// with `lane.active_speculation`, and preserves drained batches in FIFO order
/// whenever slots are invalidated or aborted.
struct SpeculativeTrainPipeline {
    shared: Arc<Mutex<SpeculativePipelineShared>>,
    /// Batches taken back from stopped slots, oldest first. They were submitted
    /// before anything still queued, so no slot starts, and nothing newer is
    /// promoted, until they have been landed or refused.
    reclaimed_batches: VecDeque<(Vec<Arc<QueueEntry>>, usize)>,
}

#[cfg(feature = "research-speculative-train")]
impl SpeculativeTrainPipeline {
    fn new() -> Self {
        Self {
            shared: Arc::new(Mutex::new(SpeculativePipelineShared {
                generation: 0,
                slots: VecDeque::new(),
            })),
            reclaimed_batches: VecDeque::new(),
        }
    }

    fn has_active_slots(&self) -> bool {
        let shared = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        !shared.slots.is_empty()
    }

    /// Whether lanes taken off the queue are still in the train. A slot that only
    /// waits for work holds none.
    fn holds_batches(&self) -> bool {
        let shared = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.has_reclaimed()
            || shared
                .slots
                .iter()
                .any(|slot| slot.holds_batch.load(Ordering::Acquire))
    }

    fn has_reclaimed(&self) -> bool {
        !self.reclaimed_batches.is_empty()
    }

    fn next_reclaimed(&mut self) -> Option<(Vec<Arc<QueueEntry>>, usize)> {
        self.reclaimed_batches.pop_front()
    }

    fn spawn_root_slot(
        &self,
        reg_ref: &RegistryRef,
        lane: &Arc<Lane>,
        repo: &Path,
        base_tip: &str,
    ) {
        let generation = {
            let shared = self
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !shared.slots.is_empty() {
                return;
            }
            shared.generation
        };
        Self::try_spawn_successor_shared(
            &self.shared,
            reg_ref,
            lane,
            repo,
            generation,
            base_tip,
            Vec::new(),
        );
    }

    fn try_spawn_successor_shared(
        shared_arc: &Arc<Mutex<SpeculativePipelineShared>>,
        reg_ref: &RegistryRef,
        lane: &Arc<Lane>,
        repo: &Path,
        expected_generation: u64,
        base_tip: &str,
        parent_quarantines: Vec<Arc<ObjectQuarantine>>,
    ) {
        if reg_ref.is_closed() {
            return;
        }
        let max_slots = reg_ref
            .effective_speculative_depth(repo, &lane.key.target_branch)
            .saturating_sub(1);
        if max_slots == 0 {
            return;
        }
        let mut shared = shared_arc
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if shared.generation != expected_generation || shared.slots.len() >= max_slots {
            return;
        }
        let slot_index = (1..=MAX_SPECULATIVE_TRAIN_DEPTH.saturating_sub(1))
            .find(|&idx| !shared.slots.iter().any(|s| s.slot_index == idx));
        let Some(slot_index) = slot_index else {
            return;
        };

        let abort_flag = Arc::new(AtomicBool::new(false));
        let stop_waiting = Arc::new(AtomicBool::new(false));
        let candidate_chain: SpeculativeCandidateChain = Arc::new(Mutex::new(None));
        register_train_stop(lane, &abort_flag);

        let abort_clone = Arc::clone(&abort_flag);
        let stop_waiting_clone = Arc::clone(&stop_waiting);
        let holds_batch = Arc::new(AtomicBool::new(false));
        let holds_batch_clone = Arc::clone(&holds_batch);
        let chain_clone = Arc::clone(&candidate_chain);
        let shared_clone = Arc::clone(shared_arc);
        let reg_clone = reg_ref.clone();
        let lane_clone = Arc::clone(lane);
        let spec_tip = base_tip.to_string();
        let spec_tip_for_thread = spec_tip.clone();
        let (slot_tx, result) = std::sync::mpsc::sync_channel(1);
        let run_slot = move || {
            let _ = slot_tx.send(reg_clone.run_speculative_slot_in_pipeline(
                Some((&reg_clone, &shared_clone, expected_generation, &chain_clone)),
                &lane_clone,
                &spec_tip_for_thread,
                slot_index,
                parent_quarantines,
                &abort_clone,
                &stop_waiting_clone,
                &holds_batch_clone,
            ));
        };
        // Speculation is optional: without a thread the batch just verifies.
        let Ok(handle) =
            crate::supervisor::spawn_one_of_many("land-train-slot", "land speculation", run_slot)
        else {
            unregister_train_stop(lane, &abort_flag);
            return;
        };
        shared.slots.push_back(SpeculativeSlotHandle {
            slot_index,
            base_tip: spec_tip,
            repo: repo.to_path_buf(),
            abort_flag,
            stop_waiting,
            candidate_chain,
            holds_batch,
            handle,
            result,
        });
    }

    /// Signals every active speculative slot (and any lookahead job on
    /// `lane.active_speculation`), wakes waiting collectors on `lane.cv`, joins
    /// all doomed slot threads in FIFO order, and reclaims any drained batches
    /// into `reclaimed_batches` so no queued requests are lost.
    fn abort_and_drain(&mut self, registry: &LandQueueRegistry, lane: &Arc<Lane>) {
        disarm_speculation(lane, true);
        let doomed: Vec<SpeculativeSlotHandle> = {
            let mut shared = self
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            shared.generation = shared.generation.wrapping_add(1);
            shared.slots.drain(..).collect()
        };
        if doomed.is_empty() {
            return;
        }
        for slot in &doomed {
            slot.abort_flag.store(true, Ordering::Release);
            slot.stop_waiting.store(true, Ordering::Release);
        }
        {
            let _q = lane
                .queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            lane.cv.notify_all();
        }
        for slot in doomed {
            unregister_train_stop(lane, &slot.abort_flag);
            let _ = slot.handle.join();
            if let Ok(Some(spec)) = slot.result.try_recv() {
                drop(spec.prepared);
                if !spec.batch.is_empty() {
                    registry.report_reclaimed_slot(
                        lane,
                        &slot.repo,
                        slot.slot_index,
                        &spec.base_tip,
                        &spec.batch,
                    );
                    self.reclaimed_batches.push_back((spec.batch, 1));
                }
            }
        }
    }

    /// Reconciles the head speculative slot after a front or promoted batch
    /// finishes. On clean publication matching `head.base_tip`, promotes the
    /// head slot as `BatchExecutionNext::PromotedSpeculative` and tops up
    /// successor slots up to `effective_speculative_depth - 1` on top of the
    /// tail candidate tip. On failure or tip mismatch, aborts and drains all
    /// remaining slots in FIFO order.
    fn promote_head_or_invalidate(
        &mut self,
        reg_ref: &RegistryRef,
        lane: &Arc<Lane>,
        repo: &Path,
        published_tip: Option<&str>,
    ) -> BatchExecutionNext {
        let Some(published_tip) = published_tip else {
            self.abort_and_drain(reg_ref, lane);
            return BatchExecutionNext::None;
        };
        let head = {
            let mut shared = self
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            shared.slots.pop_front()
        };
        let Some(head) = head else {
            return BatchExecutionNext::None;
        };

        head.stop_waiting.store(true, Ordering::Release);
        {
            let _q = lane
                .queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            lane.cv.notify_all();
        }
        let _ = head.handle.join();
        let prepared = head.result.try_recv();
        unregister_train_stop(lane, &head.abort_flag);

        match prepared {
            Ok(Some(spec)) => {
                if spec.base_tip == published_tip && head.base_tip == published_tip {
                    self.try_top_up_from_tail(reg_ref, lane, repo, &spec);
                    BatchExecutionNext::PromotedSpeculative(Box::new(spec))
                } else {
                    reg_ref.report_reclaimed_slot(
                        lane,
                        repo,
                        head.slot_index,
                        &spec.base_tip,
                        &spec.batch,
                    );
                    drop(spec.prepared);
                    let mut trailing = VecDeque::new();
                    if !spec.batch.is_empty() {
                        trailing.push_back((spec.batch, 1));
                    }
                    self.abort_and_drain(reg_ref, lane);
                    while let Some(item) = self.reclaimed_batches.pop_front() {
                        trailing.push_back(item);
                    }
                    self.reclaimed_batches = trailing;
                    BatchExecutionNext::None
                }
            }
            _ => {
                self.abort_and_drain(reg_ref, lane);
                BatchExecutionNext::None
            }
        }
    }

    fn try_top_up_from_tail(
        &self,
        reg_ref: &RegistryRef,
        lane: &Arc<Lane>,
        repo: &Path,
        promoted_head: &SpeculativePrepared,
    ) {
        if !self.reclaimed_batches.is_empty() {
            return;
        }
        let max_slots = reg_ref
            .effective_speculative_depth(repo, &lane.key.target_branch)
            .saturating_sub(1);
        if max_slots == 0 {
            return;
        }
        let (generation, slots_len, tail_chain) = {
            let shared = self
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let tail_chain = shared.slots.back().and_then(|tail| {
                tail.candidate_chain
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone()
            });
            (shared.generation, shared.slots.len(), tail_chain)
        };
        if slots_len >= max_slots {
            return;
        }
        if let Some((tail_tip, chain)) = tail_chain {
            Self::try_spawn_successor_shared(
                &self.shared,
                reg_ref,
                lane,
                repo,
                generation,
                &tail_tip,
                chain,
            );
            return;
        }
        // If no successor slot is active yet and the promoted head is already
        // Ready with a new candidate tip while more work is queued, spawn the
        // next slot on top of the promoted head's candidate tip so consecutive
        // clean batches keep chaining continuously.
        if slots_len == 0 {
            if let SpeculativePrepOutcome::Ready(ref ready) = promoted_head.prepared {
                if !ready.members.is_empty() && ready.cur_tip != promoted_head.base_tip {
                    let has_queued = {
                        let q = lane
                            .queue
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        !q.is_empty()
                    };
                    if has_queued {
                        let chain = ready.quarantine.quarantine_chain();
                        Self::try_spawn_successor_shared(
                            &self.shared,
                            reg_ref,
                            lane,
                            repo,
                            generation,
                            &ready.cur_tip,
                            chain,
                        );
                    }
                }
            }
        }
    }
}

/// A worker that unwinds leaves its slots running. This stops them, and the
/// generation change stops them from starting others.
#[cfg(feature = "research-speculative-train")]
impl Drop for SpeculativeTrainPipeline {
    fn drop(&mut self) {
        let mut shared = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        shared.generation = shared.generation.wrapping_add(1);
        for slot in shared.slots.drain(..) {
            slot.abort_flag.store(true, Ordering::Release);
            slot.stop_waiting.store(true, Ordering::Release);
        }
    }
}

enum BatchExecutionNext {
    None,
    #[cfg(feature = "research-speculative-train")]
    PromotedSpeculative(Box<SpeculativePrepared>),
}

#[allow(clippy::too_many_arguments)]
fn deliver_batch_outcomes(
    repo: &Path,
    target_branch: &str,
    conflict_cache: &Mutex<ConflictVerdictCache>,
    auto_resolved_attempted: &HashSet<usize>,
    batch: Vec<Arc<QueueEntry>>,
    final_outcomes: BatchOutcomes,
    mut lane_plan_meta: Vec<LandPlanMeta>,
    #[cfg(test)] verdict_cache_hits: &std::sync::atomic::AtomicUsize,
) {
    for (idx, entry) in batch.into_iter().enumerate() {
        let res = final_outcomes[idx]
            .clone()
            .unwrap_or(Err(LandError::Failed {
                message: "land batch terminated without an outcome".into(),
            }));
        let proposal_ref = match &res {
            Ok(outcome) if outcome.reverted_by.is_none() => {
                drop_proposal_best_effort(repo, target_branch, &entry.req.source_oid);
                None
            }
            Err(LandError::Conflict { .. }) => create_conflict_proposal_best_effort(
                repo,
                target_branch,
                &entry.req.source_oid,
                &entry.req.branch,
                Some(conflict_cache),
                #[cfg(test)]
                verdict_cache_hits,
            ),
            Err(_) if auto_resolved_attempted.contains(&idx) => {
                create_conflict_proposal_best_effort(
                    repo,
                    target_branch,
                    &entry.req.source_oid,
                    &entry.req.branch,
                    Some(conflict_cache),
                    #[cfg(test)]
                    verdict_cache_hits,
                )
            }
            _ => None,
        };
        let mut meta = std::mem::take(&mut lane_plan_meta[idx]);
        meta.proposal_ref = proposal_ref;
        entry.deliver(res, meta);
    }
}

/// Queries DevMap (`crate::codeintel::affected_tests`) for a single branch's
/// change-impact footprint. Returns `None` when DevMap data is unavailable so
/// batch ordering falls back cleanly to FIFO.
fn query_branch_impact_devmap(repo: &Path, tip: &str, source_oid: &str) -> Option<BranchImpact> {
    if !is_full_oid(source_oid) {
        return None;
    }
    let range = format!("{tip}...{source_oid}");
    let diff = git_captured(repo, &["diff", "--name-only", &range])
        .and_then(|out| out.require_complete("git diff"))
        .ok()?;
    if !diff.success {
        return None;
    }
    let seeds: Vec<String> = String::from_utf8_lossy(&diff.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| l.replace('\\', "/"))
        .collect();
    if seeds.is_empty() {
        return None;
    }
    let repo_str = repo.to_string_lossy();
    let affected = crate::codeintel::affected_tests(
        &repo_str,
        &seeds,
        None,
        crate::codeintel::WalkBounds::default(),
    );
    if !affected.available {
        return None;
    }
    let changed_files: HashSet<String> = seeds.into_iter().collect();
    let mut impacted_nodes: HashSet<String> = HashSet::new();
    for layer in &affected.blast_radius.layers.items {
        for node in &layer.nodes {
            impacted_nodes.insert(node.clone());
        }
    }
    let affected_tests: HashSet<String> =
        affected.tests.items.into_iter().map(|t| t.path).collect();
    let blast_size = affected.blast_radius.total_impacted as usize + affected_tests.len();
    Some(BranchImpact {
        changed_files,
        impacted_nodes,
        affected_tests,
        blast_size,
    })
}

/// Deterministic `O(log N)` binary bisection on scratch verification failure,
/// publish failure, or hook rejection:
/// - Finalizes any pre-`members[0]` non-member steps (evaluated against the
///   published tip with `members_empty_at_step == true`).
/// - Preserves trailing non-member dependents (items that conflicted with or
///   depended on `members`) so they retry after clean members land.
/// - If `members.len() > 1` and `allow_bisect` is true, splits `members` in
///   half at `mid = members.len() / 2` and pushes `left`, `right`, and
///   trailing `dependents` onto `pending`.
/// - Otherwise (base case `members.len() == 1` or bisection disabled), fails
///   the isolated member(s) with `err` and re-queues trailing `dependents`.
#[allow(clippy::too_many_arguments)]
fn bisect_or_fail_sub_batch(
    sub: &SubBatch,
    members: &[usize],
    steps: &[(usize, StepResult)],
    finalized: &HashSet<usize>,
    batch: &[Arc<QueueEntry>],
    tip: &str,
    err: LandError,
    quarantine_runs: usize,
    cas_attempts: usize,
    batch_size: usize,
    speculative_hits: usize,
    train_invalidations: usize,
    mark_hook_rejection: bool,
    allow_bisect: bool,
    lane_plan_meta: &[LandPlanMeta],
    bisection_steps: &mut usize,
    tree_verify_cache_hits: usize,
    final_outcomes: &mut [Option<Result<LandOutcome, LandError>>],
    pending: &mut VecDeque<SubBatch>,
) {
    finalize_prefix_and_queue_dependents(
        sub,
        members,
        steps,
        finalized,
        batch,
        tip,
        quarantine_runs,
        cas_attempts,
        batch_size,
        speculative_hits,
        train_invalidations,
        lane_plan_meta,
        *bisection_steps,
        tree_verify_cache_hits,
        final_outcomes,
        pending,
    );

    if allow_bisect && members.len() > 1 {
        *bisection_steps += 1;
        let mid = members.len() / 2;
        let left = members[..mid].to_vec();
        let right = members[mid..].to_vec();
        let next_depth = sub.bisection_depth + 1;
        pending.push_front(SubBatch {
            indices: right,
            bisection_depth: next_depth,
            from_hook_rejection: mark_hook_rejection,
            rebuilds: 0,
            pre_split_parallel: false,
        });
        pending.push_front(SubBatch {
            indices: left,
            bisection_depth: next_depth,
            from_hook_rejection: mark_hook_rejection,
            rebuilds: 0,
            pre_split_parallel: false,
        });
    } else {
        for &orig_idx in members {
            if !finalized.contains(&orig_idx) {
                final_outcomes[orig_idx] = Some(Err(err.clone()));
            }
        }
    }
}

/// Checks the candidate out in a bounded pooled scratch worktree (up to
/// `pool_capacity` concurrent slots gated by `free_space`) and runs `verifier`
/// against it. A failing verifier is an error (nothing lands); the report says
/// whether the verifier ran and passed, and carries any cold fallback.
fn verify_candidate_in_scratch_pooled(
    repo: &Path,
    candidate: &str,
    verifier: &mut CandidateVerifier<'_>,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
    free_space: FreeSpace,
    pool_capacity: usize,
) -> Result<ScratchReport, IntegrateFailure> {
    verify_candidate_in_scratch_pooled_with_alternates(
        repo,
        candidate,
        None,
        verifier,
        gate,
        free_space,
        pool_capacity,
    )
}

fn verify_candidate_in_scratch_pooled_with_alternates(
    repo: &Path,
    candidate: &str,
    alternate_objects: Option<&Path>,
    verifier: &mut CandidateVerifier<'_>,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
    free_space: FreeSpace,
    pool_capacity: usize,
) -> Result<ScratchReport, IntegrateFailure> {
    verify_in_scratch_with_pool_capacity_and_alternates(
        repo,
        candidate,
        Some(verifier),
        gate,
        free_space,
        pool_capacity,
        alternate_objects,
    )
}

/// Checks the candidate out in scratch slot `slot_index` and runs `verifier`
/// against it.
fn verify_candidate_in_scratch_in_slot(
    repo: &Path,
    candidate: &str,
    slot_index: usize,
    verifier: &mut CandidateVerifier<'_>,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> Result<ScratchReport, IntegrateFailure> {
    verify_candidate_in_scratch_in_slot_with_alternates(
        repo, candidate, slot_index, None, verifier, gate,
    )
}

/// Checks the candidate out in scratch slot `slot_index` and runs `verifier`
/// against it, optionally exposing a temporary quarantine object directory (or
/// platform-delimited list of chained quarantine directories) via
/// `GIT_ALTERNATE_OBJECT_DIRECTORIES`.
fn verify_candidate_in_scratch_in_slot_with_alternates(
    repo: &Path,
    candidate: &str,
    slot_index: usize,
    alternate_objects: Option<&std::ffi::OsStr>,
    verifier: &mut CandidateVerifier<'_>,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> Result<ScratchReport, IntegrateFailure> {
    verify_in_scratch_with_free_space_in_slot_and_alternates(
        repo,
        candidate,
        slot_index,
        Some(verifier),
        gate,
        crate::sysload::free_bytes,
        alternate_objects,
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

pub(crate) fn harness_policy_gate(
    route: HostRoute,
    repo: &Path,
    args: &GateArgv<'_>,
) -> Result<(), CommandError> {
    let repo_str = repo
        .to_str()
        .ok_or_else(|| CommandError::plain("repository path is not valid UTF-8"))?;
    route
        .guard(repo_str, args)
        .map(|_| ())
        .map_err(CommandError::plain)
}

fn drop_proposal_best_effort(repo: &Path, target_branch: &str, source_oid: &str) -> bool {
    if !crate::engine::land_proposals::is_full_lowercase_oid(source_oid) {
        return false;
    }
    match crate::engine::land_proposals::drop_proposal(repo, target_branch, source_oid) {
        Ok(dropped) => dropped,
        Err(err) => {
            log::warn!(
                target: "land_queue",
                "failed to drop proposal ref for {target_branch}/{source_oid}: {}",
                err.message()
            );
            false
        }
    }
}

fn read_commit_tree_oid(repo: &Path, commit_oid: &str) -> Result<String, LandError> {
    let spec = format!("{commit_oid}^{{tree}}");
    let run = git_captured(repo, &["rev-parse", "--verify", &spec])
        .map_err(|e| LandError::Failed {
            message: e.into_message(),
        })?
        .require_complete("git rev-parse")
        .map_err(|e| LandError::Failed {
            message: e.into_message(),
        })?;
    if !run.success {
        return Err(LandError::Failed {
            message: format!(
                "could not resolve tree for {commit_oid}: {}",
                String::from_utf8_lossy(&run.stderr).trim()
            ),
        });
    }
    let tree = String::from_utf8_lossy(&run.stdout).trim().to_string();
    if !crate::engine::land_proposals::is_full_lowercase_oid(&tree) {
        return Err(LandError::Failed {
            message: format!("commit {commit_oid} resolved to invalid tree OID {tree:?}"),
        });
    }
    Ok(tree)
}

/// Runs the two-tier deterministic conflict resolver inside the active
/// [`QuarantineSession`], updating the per-lane [`ConflictVerdictCache`] with
/// active conflict keys and reusing cached `FileResolutionVerdict::resolved_by_rule`
/// entries across tip moves.
///
/// Returns `Some((candidate_tree_oid, verdicts))` only when every conflicted
/// file resolves deterministically and the candidate tree materializes cleanly
/// inside `quarantine`. Any unresolved file leaves its resolved siblings cached
/// for marker-free fallback proposal persistence and returns `None`, and so does
/// a conflict that names no file.
fn attempt_tiered_conflict_resolution(
    repo: &Path,
    quarantine: &QuarantineSession,
    conflict_cache: &Mutex<ConflictVerdictCache>,
    ours_commit: &str,
    theirs_commit: &str,
) -> Option<(String, Vec<FileResolutionVerdict>)> {
    let inspection = inspect_merge_conflicts_in_quarantine(
        repo,
        &quarantine.quarantine,
        &quarantine.alternates,
        ours_commit,
        theirs_commit,
    )
    .ok()?;
    if inspection.clean {
        return Some((inspection.merged_tree_oid, Vec::new()));
    }
    // Settling every file would still land what git calls a conflict.
    if inspection.conflict_without_file {
        return None;
    }

    let active_keys: Vec<ConflictFileKey> =
        inspection.conflicts.iter().map(|c| c.key.clone()).collect();
    {
        let mut cache = conflict_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.set_current(&active_keys);
    }

    let mut verdicts: Vec<FileResolutionVerdict> = Vec::with_capacity(inspection.conflicts.len());
    let mut fallback_budget = DevMapFallbackBudget::per_landing();
    let mut resolved_inputs: Vec<ProposedFileInput> =
        Vec::with_capacity(inspection.conflicts.len());
    let mut all_resolved = true;

    for conflict in &inspection.conflicts {
        let cached = {
            let cache = conflict_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cache
                .get_current(&conflict.key)
                .filter(|v| v.is_resolved_by_rule())
                .cloned()
        };

        let verdict = if let Some(hit) = cached {
            hit
        } else {
            let base_bytes = read_blob_from_quarantine(
                repo,
                &quarantine.quarantine,
                &quarantine.alternates,
                &conflict.key.base_oid,
            )
            .ok()
            .flatten();
            let ours_bytes = read_blob_from_quarantine(
                repo,
                &quarantine.quarantine,
                &quarantine.alternates,
                &conflict.key.ours_oid,
            )
            .ok()
            .flatten();
            let theirs_bytes = read_blob_from_quarantine(
                repo,
                &quarantine.quarantine,
                &quarantine.alternates,
                &conflict.key.theirs_oid,
            )
            .ok()
            .flatten();

            let outcome = resolve_conflict_file_within(
                repo,
                &conflict.key,
                base_bytes.as_deref(),
                ours_bytes.as_deref(),
                theirs_bytes.as_deref(),
                &mut fallback_budget,
            );
            if outcome.verdict.is_resolved_by_rule() {
                let mut cache = conflict_cache
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                cache.insert_verdict(outcome.verdict.clone());
            }
            outcome.verdict
        };

        if verdict.is_resolved_by_rule() {
            let mode = verdict
                .resolved_mode
                .clone()
                .filter(|m| matches!(m.as_str(), "100644" | "100755" | "120000"))
                .unwrap_or_else(|| "100644".to_string());
            if let Some(bytes) = verdict.resolved_bytes.clone() {
                resolved_inputs.push(ProposedFileInput {
                    path: conflict.key.path.clone(),
                    mode,
                    bytes,
                });
            } else {
                all_resolved = false;
            }
        } else {
            all_resolved = false;
        }
        verdicts.push(verdict);
    }

    if !all_resolved {
        return None;
    }

    let candidate_tree_oid = materialize_resolved_tree_in_quarantine(
        repo,
        &quarantine.quarantine,
        &quarantine.alternates,
        &inspection.merged_tree_oid,
        &resolved_inputs,
    )
    .ok()?;

    Some((candidate_tree_oid, verdicts))
}

/// Reads a single 3-way stage blob safely from the local Git ODB for proposal
/// parking without triggering lazy fetches or exceeding `MAX_PROPOSAL_FILE_BYTES`.
fn read_stage_blob_for_proposal(repo: &Path, oid: &str) -> Option<Vec<u8>> {
    use crate::engine::land_proposals::{is_full_lowercase_oid, MAX_PROPOSAL_FILE_BYTES};

    if !is_full_lowercase_oid(oid) {
        return None;
    }
    let run = without_lazy_fetch(|| git_captured(repo, &["cat-file", "blob", oid]))
        .ok()?
        .require_complete("git cat-file blob")
        .ok()?;
    if !run.success || run.stdout.len() > MAX_PROPOSAL_FILE_BYTES {
        return None;
    }
    Some(run.stdout)
}

fn create_conflict_proposal_best_effort(
    repo: &Path,
    target_branch: &str,
    source_oid: &str,
    requested_by: &str,
    conflict_cache: Option<&Mutex<ConflictVerdictCache>>,
    #[cfg(test)] verdict_cache_hits: &std::sync::atomic::AtomicUsize,
) -> Option<String> {
    use crate::engine::land_proposals::{
        create_proposal, inspect_merge_conflicts_quarantined, is_full_lowercase_oid,
        validate_resolved_bytes, ConflictFileKey, CreateProposalRequest, FileResolutionVerdict,
        ProposedFileInput, MAX_PROPOSAL_FILES, MAX_PROPOSAL_FILE_BYTES, MECHANICAL_RESOLVER_ID,
    };

    if !is_full_lowercase_oid(source_oid) {
        return None;
    }
    let Ok(tip_oid) = read_target_tip(repo, target_branch) else {
        return None;
    };
    if !is_full_lowercase_oid(&tip_oid) {
        return None;
    }
    let inspection = match inspect_merge_conflicts_quarantined(repo, &tip_oid, source_oid) {
        Ok(inspection) => inspection,
        Err(err) => {
            log::warn!(
                target: "land_queue",
                "failed to inspect conflict proposal for {target_branch}/{source_oid}: {}",
                err.message()
            );
            return None;
        }
    };
    // A proposal holds files. One for a merge that also conflicts without a file
    // would look settled when it is not.
    if inspection.clean || inspection.conflict_without_file {
        return None;
    }

    let conflict_keys: Vec<ConflictFileKey> = inspection
        .conflicts
        .iter()
        .take(MAX_PROPOSAL_FILES)
        .map(|c| c.key.clone())
        .collect();

    // Update active keys and snapshot any reusable cached verdicts without holding
    // the cache mutex across Git subprocess calls.
    let cached_hits: HashMap<ConflictFileKey, (String, Vec<u8>)> =
        if let Some(cache_mutex) = conflict_cache {
            let mut cache = cache_mutex
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cache.set_current(&conflict_keys);
            let mut hits = HashMap::new();
            for key in &conflict_keys {
                if let Some(verdict) = cache.get_current(key).filter(|v| v.is_resolved_by_rule()) {
                    if let (Some(mode), Some(bytes)) = (
                        verdict.resolved_mode.as_ref(),
                        verdict.resolved_bytes.as_ref(),
                    ) {
                        if matches!(mode.as_str(), "100644" | "100755")
                            && bytes.len() <= MAX_PROPOSAL_FILE_BYTES
                        {
                            hits.insert(key.clone(), (mode.clone(), bytes.clone()));
                        }
                    }
                }
            }
            hits
        } else {
            HashMap::new()
        };

    let mut files: Vec<ProposedFileInput> = Vec::with_capacity(conflict_keys.len());
    let mut new_verdicts: Vec<FileResolutionVerdict> = Vec::new();
    let mut any_mechanically_resolved = false;
    let mut fallback_budget = DevMapFallbackBudget::per_landing();

    for conflict in inspection.conflicts.into_iter().take(MAX_PROPOSAL_FILES) {
        if let Some((mode, bytes)) = cached_hits.get(&conflict.key) {
            if validate_resolved_bytes(repo, &conflict.key.path, bytes).is_some() {
                #[cfg(test)]
                verdict_cache_hits.fetch_add(1, Ordering::AcqRel);
                any_mechanically_resolved = true;
                files.push(ProposedFileInput {
                    path: conflict.key.path,
                    mode: mode.clone(),
                    bytes: bytes.clone(),
                });
                continue;
            }
        }

        let base_bytes = read_stage_blob_for_proposal(repo, &conflict.key.base_oid);
        let ours_bytes = read_stage_blob_for_proposal(repo, &conflict.key.ours_oid);
        let theirs_bytes = read_stage_blob_for_proposal(repo, &conflict.key.theirs_oid);
        let outcome = resolve_conflict_file_within(
            repo,
            &conflict.key,
            base_bytes.as_deref(),
            ours_bytes.as_deref(),
            theirs_bytes.as_deref(),
            &mut fallback_budget,
        );
        if outcome.verdict.is_resolved_by_rule() {
            if let (Some(mode), Some(bytes)) = (
                outcome
                    .verdict
                    .resolved_mode
                    .as_ref()
                    .filter(|m| matches!(m.as_str(), "100644" | "100755")),
                outcome.verdict.resolved_bytes.as_ref(),
            ) {
                if bytes.len() <= MAX_PROPOSAL_FILE_BYTES
                    && validate_resolved_bytes(repo, &conflict.key.path, bytes).is_some()
                {
                    log::debug!(
                        target: "land_queue",
                        "pre-resolved {} via tiered resolver {:?}",
                        conflict.key.path,
                        outcome.tier
                    );
                    new_verdicts.push(outcome.verdict.clone());
                    any_mechanically_resolved = true;
                    files.push(ProposedFileInput {
                        path: conflict.key.path,
                        mode: mode.clone(),
                        bytes: bytes.clone(),
                    });
                    continue;
                }
            }
        }

        let Some(bytes) = conflict.conflict_blob_bytes else {
            continue;
        };
        if bytes.len() > MAX_PROPOSAL_FILE_BYTES {
            continue;
        }
        let mode = conflict
            .conflict_blob_mode
            .filter(|m| matches!(m.as_str(), "100644" | "100755" | "120000"))
            .unwrap_or_else(|| "100644".to_string());
        files.push(ProposedFileInput {
            path: conflict.key.path,
            mode,
            bytes,
        });
    }

    if !new_verdicts.is_empty() {
        if let Some(cache_mutex) = conflict_cache {
            let mut cache = cache_mutex
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for verdict in new_verdicts {
                cache.insert_verdict(verdict);
            }
        }
    }

    if files.is_empty() {
        return None;
    }
    let requester = if requested_by.trim().is_empty() {
        "land-queue"
    } else {
        requested_by
    };
    let resolver = if any_mechanically_resolved {
        MECHANICAL_RESOLVER_ID
    } else {
        "land-queue"
    };
    match create_proposal(
        repo,
        &CreateProposalRequest {
            branch: target_branch.to_string(),
            tip_oid,
            source_commit_oid: source_oid.to_string(),
            resolver: resolver.to_string(),
            requested_by: requester.to_string(),
            files,
            expected_old_oid: None,
        },
    ) {
        Ok(summary) => Some(summary.ref_name),
        Err(err) => {
            log::warn!(
                target: "land_queue",
                "failed to persist conflict proposal for {target_branch}/{source_oid}: {}",
                err.message()
            );
            None
        }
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

/// Upper bound on commits traversed during in-process `QuarantineSession::is_ancestor`
/// before falling back to `git merge-base --is-ancestor` (matches `gix_pool`).
const MAX_QUARANTINE_ANCESTOR_WALK: usize = 50_000;

static LOOSE_OBJ_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug)]
struct ResolvedCommitIdent {
    author_name: String,
    author_email: String,
    committer_name: String,
    committer_email: String,
}

/// Quarantine-aware in-process `gix` handle reading both `quarantine.path()`
/// and `<common>/objects`, caching parsed commit headers across the batch, and
/// writing canonical loose commit objects into `quarantine.path()`.
/// The config a git child of this session sees (`git config --list -z` run
/// through the session's own runner, so with the same stripped environment,
/// system, XDG, home, repository, worktree and included files as the
/// `git commit-tree` it would stand in for). What a commit written in process
/// depends on is decided from this, never from gix's reading, which honours
/// overrides (`GIT_CONFIG_GLOBAL`) that git children never see.
struct GitChildConfig {
    /// Last value wins, as for git. `None` is an implicit value (`[commit]
    /// gpgsign` with no `=`). Keys as git prints them: section and name
    /// lower-cased, subsection as written.
    values: HashMap<String, Option<String>>,
}

impl GitChildConfig {
    /// Reads it with one bounded git call; `None` when that call fails, so the
    /// caller leaves the session to git.
    fn read(quarantine: &ObjectQuarantine, repo: &Path, deadline: Instant) -> Option<Self> {
        let run = quarantine
            .run(repo, &["config", "--list", "-z"], deadline)
            .ok()?;
        if !run.success {
            return None;
        }
        Self::parse(&run.stdout)
    }

    fn parse(out: &[u8]) -> Option<Self> {
        let mut values = HashMap::new();
        for entry in out.split(|b| *b == 0).filter(|entry| !entry.is_empty()) {
            let entry = std::str::from_utf8(entry).ok()?;
            match entry.split_once('\n') {
                Some((key, value)) => values.insert(key.to_string(), Some(value.to_string())),
                None => values.insert(entry.to_string(), None),
            };
        }
        Some(Self { values })
    }

    /// `Some(None)` for an implicit value, `None` when unset.
    fn get(&self, key: &str) -> Option<Option<&str>> {
        self.values.get(key).map(Option::as_deref)
    }

    /// A string setting, trimmed; an implicit one reads as empty.
    fn string(&self, key: &str) -> Option<String> {
        self.get(key)
            .map(|value| value.unwrap_or_default().trim().to_string())
    }

    /// Git's boolean reading: `None` when the value is not one git accepts.
    fn boolean(&self, key: &str) -> Option<Option<bool>> {
        self.get(key).map(|value| match value {
            None => Some(true),
            Some(value) => match value.trim().to_ascii_lowercase().as_str() {
                "true" | "yes" | "on" => Some(true),
                "false" | "no" | "off" | "" => Some(false),
                number => number.parse::<i64>().ok().map(|n| n != 0),
            },
        })
    }
}

struct QuarantineGix {
    repo: gix::Repository,
    quarantine_odb: gix::odb::Handle,
    quarantine_dir: PathBuf,
    commits: HashMap<gix::ObjectId, (gix::ObjectId, Vec<gix::ObjectId>)>,
    can_write_commits: bool,
    ident: Option<ResolvedCommitIdent>,
    provenance_trailers: bool,
    session_notes: SessionNotes,
}

/// What the in-process reader knows about the session notes ref: absent (so
/// no commit has a note), its tree, or present but unreadable here, in which
/// case every note read is left to git.
#[derive(Clone, Copy, Debug)]
enum SessionNotes {
    Absent,
    Tree(gix::ObjectId),
    Unreadable,
}

impl QuarantineGix {
    fn try_open(
        repo_path: &Path,
        quarantine_dir: &Path,
        common_dir: &Path,
        child_config: Option<&GitChildConfig>,
    ) -> Result<Option<Self>, LandError> {
        let Some(child_config) = child_config else {
            return Ok(None);
        };
        let Some(repo) =
            crate::engine::gix_pool::open_repo(repo_path, "gix quarantine").map_err(|e| {
                LandError::Failed {
                    message: e.into_message(),
                }
            })?
        else {
            return Ok(None);
        };
        if has_quarantine_gix_blockers(&repo, common_dir) {
            return Ok(None);
        }
        let Ok(quarantine_odb) = gix::odb::at(quarantine_dir, gix::hash::Kind::Sha1) else {
            return Ok(None);
        };

        // Fail closed on any truthy or unparseable `commit.gpgsign` setting so
        // those repositories always fall back to `git commit-tree`. That is where
        // signing would be added: `commit-tree` does not sign on its own.
        let gpgsign_active = child_config
            .boolean("commit.gpgsign")
            .is_some_and(|value| value != Some(false));
        let encoding_ok = match child_config.get("i18n.commitencoding") {
            Some(Some(enc)) => {
                // Git writes a header for every other value, an empty one too.
                enc.eq_ignore_ascii_case("utf-8") || enc.eq_ignore_ascii_case("utf8")
            }
            Some(None) => false,
            None => true,
        };
        // `user.useConfigOnly` makes git refuse an identity it would otherwise
        // take from `EMAIL` or the account; rather than model which, any value
        // but false leaves commits to git.
        let config_only = child_config
            .boolean("user.useconfigonly")
            .is_some_and(|value| value != Some(false));
        let ident = if !gpgsign_active && encoding_ok && !config_only {
            resolve_commit_ident_in_process(child_config)
        } else {
            None
        };
        let can_write_commits = !gpgsign_active && encoding_ok && ident.is_some();
        let provenance_trailers = child_config
            .boolean("waylode.provenancetrailers")
            .is_some_and(|value| value == Some(true));
        let session_notes = match repo.try_find_reference(SESSION_NOTES_REF) {
            Ok(None) => SessionNotes::Absent,
            Ok(Some(mut reference)) => reference
                .peel_to_commit()
                .ok()
                .and_then(|commit| commit.tree_id().ok().map(|id| id.detach()))
                .map_or(SessionNotes::Unreadable, SessionNotes::Tree),
            Err(_) => SessionNotes::Unreadable,
        };

        Ok(Some(Self {
            repo,
            quarantine_odb,
            quarantine_dir: quarantine_dir.to_path_buf(),
            commits: HashMap::new(),
            can_write_commits,
            ident,
            provenance_trailers,
            session_notes,
        }))
    }

    fn load_commit_meta(
        &mut self,
        oid: gix::ObjectId,
    ) -> Option<(gix::ObjectId, Vec<gix::ObjectId>)> {
        if let Some(meta) = self.commits.get(&oid) {
            return Some(meta.clone());
        }
        use gix::objs::Find;
        let mut buf = Vec::new();
        if let Some(data) = self.quarantine_odb.try_find(&oid, &mut buf).ok()? {
            if data.kind == gix::object::Kind::Commit {
                let commit =
                    gix::objs::CommitRef::from_bytes(data.data, gix::hash::Kind::Sha1).ok()?;
                let tree = commit.tree();
                let parents: Vec<gix::ObjectId> = commit.parents().collect();
                let meta = (tree, parents);
                self.commits.insert(oid, meta.clone());
                return Some(meta);
            }
            return None;
        }
        if let Some(obj) = self.repo.try_find_object(oid).ok()? {
            if obj.kind == gix::object::Kind::Commit {
                let commit = obj.try_into_commit().ok()?;
                let tree = commit.tree_id().ok()?.detach();
                let parents: Vec<gix::ObjectId> =
                    commit.parent_ids().map(|id| id.detach()).collect();
                let meta = (tree, parents);
                self.commits.insert(oid, meta.clone());
                return Some(meta);
            }
        }
        None
    }

    fn commit_exists(&mut self, oid_hex: &str) -> Option<bool> {
        #[cfg(test)]
        if crate::engine::process::forced_failure_matches_arg("rev-parse") {
            return None;
        }
        let oid = gix::ObjectId::from_hex(oid_hex.as_bytes()).ok()?;
        if self.commits.contains_key(&oid) {
            return Some(true);
        }
        use gix::objs::Find;
        let mut buf = Vec::new();
        if let Some(data) = self.quarantine_odb.try_find(&oid, &mut buf).ok()? {
            return match data.kind {
                gix::object::Kind::Commit => {
                    if let Ok(commit) =
                        gix::objs::CommitRef::from_bytes(data.data, gix::hash::Kind::Sha1)
                    {
                        let tree = commit.tree();
                        let parents: Vec<gix::ObjectId> = commit.parents().collect();
                        self.commits.insert(oid, (tree, parents));
                    }
                    Some(true)
                }
                gix::object::Kind::Tag => None,
                _ => Some(false),
            };
        }
        match self.repo.try_find_object(oid) {
            Ok(Some(obj)) => match obj.kind {
                gix::object::Kind::Commit => {
                    if let Ok(commit) = obj.try_into_commit() {
                        if let Ok(tree) = commit.tree_id() {
                            let parents: Vec<gix::ObjectId> =
                                commit.parent_ids().map(|id| id.detach()).collect();
                            self.commits.insert(oid, (tree.detach(), parents));
                        }
                    }
                    Some(true)
                }
                gix::object::Kind::Tag => None,
                _ => Some(false),
            },
            // Git may still find it: in a partial clone it fetches the commit.
            Ok(None) | Err(_) => None,
        }
    }

    fn tree_of(&mut self, oid_hex: &str) -> Option<String> {
        #[cfg(test)]
        if crate::engine::process::forced_failure_matches_arg("rev-parse") {
            return None;
        }
        let oid = gix::ObjectId::from_hex(oid_hex.as_bytes()).ok()?;
        let (tree, _) = self.load_commit_meta(oid)?;
        Some(tree.to_hex().to_string())
    }

    fn is_ancestor(&mut self, ancestor_hex: &str, descendant_hex: &str) -> Option<bool> {
        #[cfg(test)]
        if crate::engine::process::forced_failure_matches_arg("merge-base") {
            return None;
        }
        let ancestor = gix::ObjectId::from_hex(ancestor_hex.as_bytes()).ok()?;
        let descendant = gix::ObjectId::from_hex(descendant_hex.as_bytes()).ok()?;
        self.load_commit_meta(ancestor)?;
        self.load_commit_meta(descendant)?;
        if ancestor == descendant {
            return Some(true);
        }
        let mut visited = HashSet::new();
        let mut queue = VecDeque::new();
        visited.insert(descendant);
        queue.push_back(descendant);
        while let Some(current) = queue.pop_front() {
            let (_, parents) = self.load_commit_meta(current)?;
            for parent in parents {
                if parent == ancestor {
                    return Some(true);
                }
                if visited.insert(parent) {
                    if visited.len() > MAX_QUARANTINE_ANCESTOR_WALK {
                        return None;
                    }
                    queue.push_back(parent);
                }
            }
        }
        Some(false)
    }

    fn commit_tree(
        &mut self,
        tree: &str,
        first_parent: &str,
        second_parent: Option<&str>,
        message: &str,
    ) -> Result<Option<String>, LandError> {
        #[cfg(test)]
        if crate::engine::process::forced_failure_matches_arg("commit-tree") {
            return Ok(None);
        }
        if !self.can_write_commits {
            return Ok(None);
        }
        let Some(ident) = self.ident.clone() else {
            return Ok(None);
        };
        let Ok(tree_oid) = gix::ObjectId::from_hex(tree.as_bytes()) else {
            return Ok(None);
        };
        let Ok(p1_oid) = gix::ObjectId::from_hex(first_parent.as_bytes()) else {
            return Ok(None);
        };
        let p2_oid = match second_parent {
            Some(s) => match gix::ObjectId::from_hex(s.as_bytes()) {
                Ok(oid) => Some(oid),
                Err(_) => return Ok(None),
            },
            None => None,
        };
        // `git commit-tree` refuses a NUL in the message, a tree that is not a
        // tree and a parent that is not a commit; leave each of those, and any
        // object this reader cannot find, to git so it answers as it always has.
        if message.contains('\0') || self.object_kind(tree_oid) != Some(gix::object::Kind::Tree) {
            return Ok(None);
        }
        if std::iter::once(p1_oid)
            .chain(p2_oid)
            .any(|parent| self.load_commit_meta(parent).is_none())
        {
            return Ok(None);
        }
        let now = gix::date::Time::now_local_or_utc();
        let Some(author_time) = resolve_env_git_time("GIT_AUTHOR_DATE", now) else {
            return Ok(None);
        };
        let Some(committer_time) = resolve_env_git_time("GIT_COMMITTER_DATE", now) else {
            return Ok(None);
        };

        let mut body = Vec::with_capacity(256 + message.len());
        let _ = writeln!(body, "tree {tree_oid}");
        let _ = writeln!(body, "parent {p1_oid}");
        if let Some(second) = p2_oid {
            let _ = writeln!(body, "parent {second}");
        }
        let _ = writeln!(
            body,
            "author {} <{}> {}",
            ident.author_name,
            ident.author_email,
            format_git_time(author_time)
        );
        let _ = writeln!(
            body,
            "committer {} <{}> {}",
            ident.committer_name,
            ident.committer_email,
            format_git_time(committer_time)
        );
        body.push(b'\n');
        body.extend_from_slice(message.as_bytes());
        if !message.is_empty() && !message.ends_with('\n') {
            body.push(b'\n');
        }

        let header = format!("commit {}\0", body.len());
        let mut hasher = gix::hash::hasher(gix::hash::Kind::Sha1);
        hasher.update(header.as_bytes());
        hasher.update(&body);
        let oid = hasher.try_finalize().map_err(|e| LandError::Failed {
            message: format!("commit SHA-1 hash failed: {e}"),
        })?;
        let oid_hex = oid.to_hex().to_string();

        let mut encoder =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder
            .write_all(header.as_bytes())
            .and_then(|()| encoder.write_all(&body))
            .map_err(|e| LandError::Failed {
                message: format!("commit zlib compression failed: {e}"),
            })?;
        let compressed = encoder.finish().map_err(|e| LandError::Failed {
            message: format!("commit zlib finish failed: {e}"),
        })?;

        write_loose_object_atomic(&self.quarantine_dir, &oid_hex, &compressed)?;

        let mut parents = Vec::with_capacity(if p2_oid.is_some() { 2 } else { 1 });
        parents.push(p1_oid);
        if let Some(p2) = p2_oid {
            parents.push(p2);
        }
        self.commits.insert(oid, (tree_oid, parents));
        Ok(Some(oid_hex))
    }

    /// The kind of `oid` in the quarantine or the repository; `None` when it
    /// is in neither or could not be read.
    fn object_kind(&self, oid: gix::ObjectId) -> Option<gix::object::Kind> {
        use gix::objs::Find;
        let mut buf = Vec::new();
        if let Some(data) = self.quarantine_odb.try_find(&oid, &mut buf).ok()? {
            return Some(data.kind);
        }
        self.repo
            .try_find_object(oid)
            .ok()?
            .map(|object| object.kind)
    }

    fn read_session_note(&self, commit_oid: &str) -> Option<Option<SessionEpisodeNote>> {
        let tree_oid = match self.session_notes {
            SessionNotes::Absent => return Some(None),
            SessionNotes::Unreadable => return None,
            SessionNotes::Tree(tree_oid) => tree_oid,
        };
        if commit_oid.len() != 40 {
            return None;
        }
        let tree = self.repo.find_tree(tree_oid).ok()?;
        let candidates = [
            commit_oid.to_string(),
            format!("{}/{}", &commit_oid[..2], &commit_oid[2..]),
            format!(
                "{}/{}/{}",
                &commit_oid[..2],
                &commit_oid[2..4],
                &commit_oid[4..]
            ),
            format!(
                "{}/{}/{}/{}",
                &commit_oid[..2],
                &commit_oid[2..4],
                &commit_oid[4..6],
                &commit_oid[6..]
            ),
        ];
        for rel in &candidates {
            // A subtree that cannot be read is not "no note": git is asked.
            if let Some(entry) = tree.lookup_entry_by_path(Path::new(rel)).ok()? {
                let obj = entry.object().ok()?;
                let note = serde_json::from_slice::<SessionEpisodeNote>(&obj.data).ok();
                return Some(note);
            }
        }
        Some(None)
    }
}

/// Process environment names that can make the in-process reader see a
/// different repository, config, object set or history than the git children
/// it stands in for: git children have the location, config and shallow names
/// stripped (`engine::process::env`) while this process might honour them, and
/// git honours the replace and graft switches this reader does not model.
/// `GIT_CONFIG_SYSTEM` is judged with `GIT_CONFIG_NOSYSTEM`, in
/// [`process_git_env_diverges_from_git_children`]. `GIT_CONFIG_GLOBAL` is left
/// to the reads: what a commit written here depends on (signing, identity,
/// encoding, trailers) is taken from git's own answer, [`GitChildConfig`].
const GIX_DIVERGENT_GIT_ENV: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
    "GIT_SHALLOW_FILE",
    "GIT_CONFIG",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_PARAMETERS",
    "GIT_REPLACE_REF_BASE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_GRAFT_FILE",
];
const GIX_DIVERGENT_GIT_ENV_PREFIXES: &[&str] = &["GIT_CONFIG_KEY_", "GIT_CONFIG_VALUE_"];

/// Whether this process's environment could make the in-process reader see
/// other config, objects or history than a git child (which runs with the
/// injected names stripped) would. Anything it cannot settle counts.
pub(super) fn process_git_env_diverges_from_git_children() -> bool {
    if std::env::vars_os().any(|(name, _)| {
        let name = name.to_string_lossy().to_ascii_uppercase();
        GIX_DIVERGENT_GIT_ENV.contains(&name.as_str())
            || GIX_DIVERGENT_GIT_ENV_PREFIXES
                .iter()
                .any(|prefix| name.starts_with(prefix))
    }) {
        return true;
    }
    // A git child reads the system config unless `GIT_CONFIG_NOSYSTEM` (which
    // it keeps) says not to, so a system override matters only without it.
    let nosystem = std::env::var("GIT_CONFIG_NOSYSTEM").is_ok_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    });
    std::env::var_os("GIT_CONFIG_SYSTEM").is_some() && !nosystem
}

/// Whether the in-process reader could answer differently from git here, so
/// the whole session goes to git. Anything it cannot read counts as a blocker.
fn has_quarantine_gix_blockers(repo: &gix::Repository, common_dir: &Path) -> bool {
    if repo.object_hash() != gix::hash::Kind::Sha1 {
        return true;
    }
    if process_git_env_diverges_from_git_children() {
        return true;
    }
    let present_or_unreadable = |path: PathBuf| match std::fs::symlink_metadata(path) {
        Ok(_) => true,
        Err(err) => err.kind() != std::io::ErrorKind::NotFound,
    };
    if present_or_unreadable(common_dir.join("shallow"))
        || present_or_unreadable(common_dir.join("info").join("grafts"))
    {
        return true;
    }
    match std::fs::read_dir(common_dir.join("refs").join("replace")) {
        Ok(mut entries) => {
            if entries.next().is_some() {
                return true;
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return true,
    }
    let Ok(refs) = repo.references() else {
        return true;
    };
    let Ok(mut replace_refs) = refs.prefixed("refs/replace/") else {
        return true;
    };
    replace_refs.next().is_some()
}

fn is_clean_git_ident_part(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    if s.bytes()
        .any(|b| matches!(b, b'<' | b'>' | b'\n' | b'\r' | b'\0'))
    {
        return false;
    }
    let is_crud = |b: u8| {
        b <= 0x20
            || matches!(
                b,
                b'.' | b',' | b':' | b';' | b'<' | b'>' | b'"' | b'\\' | b'\''
            )
    };
    let bytes = s.as_bytes();
    !is_crud(bytes[0]) && !is_crud(bytes[bytes.len() - 1])
}

fn resolve_ident_field(
    env_key: &str,
    primary_cfg: &str,
    fallback_cfg: &str,
    email_env_fallback: Option<&str>,
    config: &GitChildConfig,
) -> Option<String> {
    if let Some(val) = std::env::var_os(env_key) {
        // Git writes the variable's bytes; one that is not Unicode is left to it.
        let val = val.into_string().ok()?;
        let trimmed = val.trim();
        return if is_clean_git_ident_part(trimmed) {
            Some(trimmed.to_string())
        } else {
            None
        };
    }
    let cfg_str = |key: &str| config.string(key);
    if let Some(v) = cfg_str(primary_cfg).filter(|v| !v.is_empty()) {
        return is_clean_git_ident_part(&v).then_some(v);
    }
    match cfg_str(fallback_cfg) {
        Some(v) => is_clean_git_ident_part(&v).then_some(v),
        None => email_env_fallback
            .and_then(|k| std::env::var(k).ok())
            .map(|v| v.trim().to_string())
            .filter(|v| is_clean_git_ident_part(v)),
    }
}

fn resolve_commit_ident_in_process(config: &GitChildConfig) -> Option<ResolvedCommitIdent> {
    let author_name =
        resolve_ident_field("GIT_AUTHOR_NAME", "author.name", "user.name", None, config)?;
    let author_email = resolve_ident_field(
        "GIT_AUTHOR_EMAIL",
        "author.email",
        "user.email",
        Some("EMAIL"),
        config,
    )?;
    let committer_name = resolve_ident_field(
        "GIT_COMMITTER_NAME",
        "committer.name",
        "user.name",
        None,
        config,
    )?;
    let committer_email = resolve_ident_field(
        "GIT_COMMITTER_EMAIL",
        "committer.email",
        "user.email",
        Some("EMAIL"),
        config,
    )?;
    Some(ResolvedCommitIdent {
        author_name,
        author_email,
        committer_name,
        committer_email,
    })
}

/// The commit time from `env_key` (`GIT_AUTHOR_DATE`, `GIT_COMMITTER_DATE`),
/// or `default_now` when it is unset. Only git's own raw form, `<seconds>
/// <+|-><hhmm>`, is read here: git reads every other form its own way (a bare
/// number or a date without a zone takes the local zone, approxidate accepts
/// what no other parser does), so `None` leaves the commit to git.
fn resolve_env_git_time(env_key: &str, default_now: gix::date::Time) -> Option<gix::date::Time> {
    match std::env::var(env_key) {
        Ok(raw) => parse_raw_git_time(raw.trim()),
        Err(std::env::VarError::NotPresent) => Some(default_now),
        Err(std::env::VarError::NotUnicode(_)) => None,
    }
}

/// `<seconds> <+|-><hhmm>`, with minutes under 60 and hours under 24 so the
/// zone is written back exactly as given.
fn parse_raw_git_time(raw: &str) -> Option<gix::date::Time> {
    let (seconds, zone) = raw.split_once(' ')?;
    if seconds.is_empty() || !seconds.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let seconds = seconds.parse::<i64>().ok()?;
    // Git refuses shorter numbers and dates it holds to be too far off.
    if !(100_000_000..=4_102_444_799).contains(&seconds) {
        return None;
    }
    let zone = zone.as_bytes();
    if zone.len() != 5 || !zone[1..].iter().all(u8::is_ascii_digit) {
        return None;
    }
    let sign = match zone[0] {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let digit = |i: usize| i32::from(zone[i] - b'0');
    let (hours, minutes) = (digit(1) * 10 + digit(2), digit(3) * 10 + digit(4));
    if hours >= 24 || minutes >= 60 {
        return None;
    }
    Some(gix::date::Time {
        seconds,
        offset: sign * (hours * 60 + minutes) * 60,
    })
}

fn format_git_time(time: gix::date::Time) -> String {
    let sign = if time.offset < 0 { '-' } else { '+' };
    let abs_mins = (time.offset / 60).unsigned_abs();
    let hours = abs_mins / 60;
    let mins = abs_mins % 60;
    format!("{} {sign}{hours:02}{mins:02}", time.seconds)
}

fn write_loose_object_atomic(
    quarantine_dir: &Path,
    oid_hex: &str,
    compressed: &[u8],
) -> Result<(), LandError> {
    let fanout_dir = quarantine_dir.join(&oid_hex[..2]);
    std::fs::create_dir_all(&fanout_dir).map_err(|e| LandError::Failed {
        message: format!("failed creating quarantine fanout dir: {e}"),
    })?;
    let final_path = fanout_dir.join(&oid_hex[2..]);
    if final_path.exists() {
        return Ok(());
    }
    let seq = LOOSE_OBJ_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = fanout_dir.join(format!("tmp_obj_{}_{seq}", std::process::id()));
    {
        let mut file = std::fs::File::create(&tmp_path).map_err(|e| LandError::Failed {
            message: format!("failed creating quarantine loose object temp file: {e}"),
        })?;
        file.write_all(compressed).map_err(|e| LandError::Failed {
            message: format!("failed writing quarantine loose object: {e}"),
        })?;
    }
    match std::fs::rename(&tmp_path, &final_path) {
        Ok(()) => Ok(()),
        Err(err) => {
            let _ = std::fs::remove_file(&tmp_path);
            if final_path.exists() {
                Ok(())
            } else {
                Err(LandError::Failed {
                    message: format!("failed installing quarantine loose object: {err}"),
                })
            }
        }
    }
}

/// Single `ObjectQuarantine` + batch-scoped `git merge-tree --stdin` stream
/// used for one batch rebuild attempt, packing newly written objects once.
struct QuarantineSession {
    repo: PathBuf,
    quarantine: Arc<ObjectQuarantine>,
    /// Holds the speculative parents' quarantines open for as long as this one
    /// names them as alternates. Only the speculative train reads it back; the
    /// default build always passes none.
    #[cfg_attr(not(feature = "research-speculative-train"), allow(dead_code))]
    parent_quarantines: Vec<Arc<ObjectQuarantine>>,
    common_objects: PathBuf,
    alternates: std::ffi::OsString,
    deadline: Instant,
    stream: Option<QuarantinedMergeStream>,
    respawns: usize,
    single_shot: bool,
    gix: Option<QuarantineGix>,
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
        Self::open_with_parent_quarantines(repo, deadline, Vec::new())
    }

    fn open_with_parent_quarantines(
        repo: &Path,
        deadline: Instant,
        parent_quarantines: Vec<Arc<ObjectQuarantine>>,
    ) -> Result<Self, LandError> {
        let common_dir = resolve_git_common_dir(repo).map_err(|e| LandError::Failed {
            message: e.into_message(),
        })?;
        let common_objects = common_dir.join("objects");
        let extra_paths: Vec<&Path> = parent_quarantines.iter().map(|q| q.path()).collect();
        let mut alt_paths: Vec<&Path> = Vec::with_capacity(extra_paths.len() + 1);
        alt_paths.extend(extra_paths.iter().copied());
        alt_paths.push(&common_objects);
        let alternates = std::env::join_paths(&alt_paths).map_err(|e| LandError::Failed {
            message: format!("alternates: {e}"),
        })?;
        let quarantine = Arc::new(
            ObjectQuarantine::new_with_extra_alternates(repo, &extra_paths).map_err(|e| {
                LandError::Failed {
                    message: e.to_string(),
                }
            })?,
        );
        // The in-process reader does not see a parent quarantine. What it does
        // not find goes to git, which reads the parents as alternates.
        let child_config = GitChildConfig::read(&quarantine, repo, deadline);
        let gix =
            QuarantineGix::try_open(repo, quarantine.path(), &common_dir, child_config.as_ref())?;
        Ok(Self {
            repo: repo.to_path_buf(),
            quarantine,
            parent_quarantines,
            common_objects,
            alternates,
            deadline,
            stream: None,
            respawns: 0,
            single_shot: false,
            gix,
        })
    }

    #[cfg(test)]
    fn uses_gix_reads(&self) -> bool {
        self.gix.is_some()
    }

    #[cfg(test)]
    fn uses_gix_commit_write(&self) -> bool {
        self.gix.as_ref().is_some_and(|g| g.can_write_commits)
    }

    fn provenance_trailers_enabled(&self) -> bool {
        match &self.gix {
            Some(gix) => gix.provenance_trailers,
            None => provenance_trailers_enabled(&self.repo),
        }
    }

    fn read_session_note(&self, commit_oid: &str) -> Option<Option<SessionEpisodeNote>> {
        self.gix
            .as_ref()
            .and_then(|gix| gix.read_session_note(commit_oid))
    }

    #[cfg_attr(not(feature = "research-speculative-train"), allow(dead_code))]
    fn path(&self) -> &Path {
        self.quarantine.path()
    }

    #[cfg(feature = "research-speculative-train")]
    fn quarantine_chain(&self) -> Vec<Arc<ObjectQuarantine>> {
        let mut chain = Vec::with_capacity(self.parent_quarantines.len() + 1);
        chain.push(Arc::clone(&self.quarantine));
        chain.extend(self.parent_quarantines.iter().cloned());
        chain
    }

    #[cfg(feature = "research-speculative-train")]
    fn alternate_objects_env(&self) -> Result<std::ffi::OsString, LandError> {
        let mut paths: Vec<&Path> = Vec::with_capacity(self.parent_quarantines.len() + 1);
        paths.push(self.quarantine.path());
        for parent in &self.parent_quarantines {
            paths.push(parent.path());
        }
        std::env::join_paths(&paths).map_err(|e| LandError::Failed {
            message: format!("alternates: {e}"),
        })
    }

    /// Ends the merge stream and gives its process slot back.
    fn close_stream(&mut self) {
        self.stream.take();
    }

    /// Runs one more git command for this session. An open merge stream holds
    /// no process slot between merges (see [`Self::merge_tree_streamed`]).
    fn run_git(&self, args: &[&str]) -> Result<BoundedRun, LandError> {
        self.quarantine
            .run(&self.repo, args, self.deadline)
            .map_err(|e| LandError::Failed {
                message: e.to_string(),
            })
    }

    fn diff_name_only(
        &self,
        base_tip: &str,
        candidate_tip: &str,
    ) -> Result<Vec<String>, LandError> {
        let run = self
            .quarantine
            .run(
                &self.repo,
                &["diff", "--name-only", base_tip, candidate_tip],
                self.deadline,
            )
            .map_err(|e| LandError::Failed {
                message: e.to_string(),
            })?;
        if !run.success {
            return Err(LandError::Failed {
                message: format!(
                    "quarantined diff --name-only failed: {}",
                    String::from_utf8_lossy(&run.stderr).trim()
                ),
            });
        }
        Ok(String::from_utf8_lossy(&run.stdout)
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(|l| l.replace('\\', "/"))
            .collect())
    }

    fn commit_exists(&mut self, oid: &str) -> Result<bool, LandError> {
        if let Some(gix) = self.gix.as_mut() {
            if let Some(exists) = gix.commit_exists(oid) {
                return Ok(exists);
            }
        }
        let spec = format!("{oid}^{{commit}}");
        let run = self.run_git(&["rev-parse", "--verify", "--quiet", &spec])?;
        Ok(run.success)
    }

    fn is_ancestor(&mut self, ancestor: &str, descendant: &str) -> Result<bool, LandError> {
        if ancestor == descendant {
            return Ok(true);
        }
        if let Some(gix) = self.gix.as_mut() {
            if let Some(ans) = gix.is_ancestor(ancestor, descendant) {
                return Ok(ans);
            }
        }
        let run = self.run_git(&["merge-base", "--is-ancestor", ancestor, descendant])?;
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

    fn tree_of(&mut self, oid: &str) -> Result<String, LandError> {
        if let Some(gix) = self.gix.as_mut() {
            if let Some(tree) = gix.tree_of(oid) {
                return Ok(tree);
            }
        }
        let spec = format!("{oid}^{{tree}}");
        let run = self.run_git(&["rev-parse", "--verify", &spec])?;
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
        &mut self,
        tree: &str,
        first_parent: &str,
        second_parent: Option<&str>,
        message: &str,
    ) -> Result<String, LandError> {
        if let Some(gix) = self.gix.as_mut() {
            if let Some(oid) = gix.commit_tree(tree, first_parent, second_parent, message)? {
                return Ok(oid);
            }
        }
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
        let run = self.run_git(&args)?;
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

    /// One `git merge-tree` answers every merge of the session. It holds a
    /// process slot only while it merges: between merges the landing asks git
    /// other things, here and outside the session, and work in the background
    /// has a single slot on a machine with few cores. A landing that waited for
    /// a second slot while holding the first would wait for itself.
    fn merge_tree_streamed(&mut self, ours: &str, theirs: &str) -> Result<MergeOutcome, LandError> {
        if let Some(stream) = self.stream.as_mut() {
            let remaining = self.deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(LandError::Failed {
                    message: "quarantined merge-tree deadline exceeded".into(),
                });
            }
            stream
                .child
                .resume("git merge-tree --stdin", remaining.min(DEFAULT_TIMEOUT))
                .map_err(|e| LandError::Failed {
                    message: e.into_message(),
                })?;
        }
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
            Ok(outcome) => {
                if let Some(stream) = self.stream.as_mut() {
                    stream.child.rest();
                }
                Ok(outcome)
            }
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
        // Gives the slot back before the single merge below asks for one.
        drop(stream);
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

fn submit_inner(registry: RegistryRef, req: LandRequest) -> Result<LandOutcome, LandError> {
    submit_with_plan_inner(registry, req).0
}

fn submit_with_plan_inner(
    registry: RegistryRef,
    req: LandRequest,
) -> (Result<LandOutcome, LandError>, LandPlanMeta) {
    submit_with_plan_inner_with_spawner(registry, req, |name, body| {
        crate::supervisor::spawn_one_of_many(name, "land-queue", body).map(|_| ())
    })
}

#[cfg(test)]
fn submit_inner_with_spawner(
    registry: RegistryRef,
    req: LandRequest,
    spawn_worker_fn: impl FnOnce(String, Box<dyn FnOnce() + Send>) -> std::io::Result<()>,
) -> Result<LandOutcome, LandError> {
    submit_with_plan_inner_with_spawner(registry, req, spawn_worker_fn).0
}

fn submit_with_plan_inner_with_spawner(
    registry: RegistryRef,
    req: LandRequest,
    spawn_worker_fn: impl FnOnce(String, Box<dyn FnOnce() + Send>) -> std::io::Result<()>,
) -> (Result<LandOutcome, LandError>, LandPlanMeta) {
    if registry.is_closed()
        || req
            .cancel
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Acquire))
    {
        return (Err(LandError::Canceled), LandPlanMeta::default());
    }
    let key = lane_key(&req.repo, &req.target_branch);
    let (lane, entry) = {
        let mut inner = registry
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if inner.closed {
            return (Err(LandError::Canceled), LandPlanMeta::default());
        }
        let now = Instant::now();
        let ttl = registry.config.key_state_ttl;
        inner
            .key_states
            .retain(|_, ks| now.saturating_duration_since(ks.idle_since) < ttl);

        let entry_id = inner.next_entry_id;
        inner.next_entry_id += 1;
        let entry = Arc::new(QueueEntry {
            id: entry_id,
            req,
            enqueued: now,
            state: Mutex::new(EntryState::Queued),
            outcome: Mutex::new(None),
            plan_meta: Mutex::new(LandPlanMeta::default()),
            done_cv: Condvar::new(),
        });

        let (lane, prev_key_state, spawn_worker) = if let Some(existing) = inner.lanes.get(&key) {
            (Arc::clone(existing), None, false)
        } else {
            let prev_key_state = inner.key_states.remove(&key);
            let initial_size = prev_key_state
                .as_ref()
                .map(|ks| ks.max_size)
                .unwrap_or(registry.config.initial_max_size)
                .clamp(1, registry.config.hard_cap);
            let initial_cache = prev_key_state
                .as_ref()
                .map(|ks| ks.conflict_cache.clone())
                .unwrap_or_default();
            let created = Arc::new(Lane {
                key: key.clone(),
                queue: Mutex::new(VecDeque::new()),
                cv: Condvar::new(),
                max_size: Mutex::new(initial_size),
                conflict_cache: Mutex::new(initial_cache),
                #[cfg(feature = "research-speculative-train")]
                active_speculation: Mutex::new(ActiveSpeculationState::default()),
            });
            inner.lanes.insert(key.clone(), Arc::clone(&created));
            (created, prev_key_state, true)
        };

        {
            let mut q = lane
                .queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            q.push_back(Arc::clone(&entry));
            lane.cv.notify_all();
        }
        LandQueueRegistry::maybe_spawn_speculative_worker(&registry, &lane);

        if spawn_worker {
            let worker_registry = registry.clone();
            let worker_lane = Arc::clone(&lane);
            #[cfg(test)]
            let held = crate::harness::sidecar::test_serial_held_here();
            if let Err(e) = spawn_worker_fn(
                format!("land-queue-{}", key.target_branch),
                Box::new(move || {
                    #[cfg(test)]
                    let _lent = crate::harness::sidecar::lend_test_serial(held);
                    LandQueueRegistry::run_lane(worker_registry, worker_lane)
                }),
            ) {
                inner.lanes.remove(&key);
                if let Some(ks) = prev_key_state {
                    inner.key_states.insert(key.clone(), ks);
                }
                let mut q = lane
                    .queue
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                q.retain(|item| item.id != entry.id);
                return (
                    Err(LandError::Failed {
                        message: format!("failed to spawn land queue worker: {e}"),
                    }),
                    LandPlanMeta::default(),
                );
            }
        }
        (lane, entry)
    };

    wait_for_entry(lane, entry)
}

fn enqueue_entry(
    registry: RegistryRef,
    req: LandRequest,
) -> Result<(Arc<Lane>, Arc<QueueEntry>), LandError> {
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
    let key = lane_key(&req.repo, &req.target_branch);
    let now = Instant::now();
    let mut inner = registry
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if inner.closed {
        return Err(LandError::Canceled);
    }
    let ttl = registry.config.key_state_ttl;
    inner
        .key_states
        .retain(|_, ks| now.saturating_duration_since(ks.idle_since) <= ttl);

    let entry_id = inner.next_entry_id;
    inner.next_entry_id += 1;
    let entry = Arc::new(QueueEntry {
        id: entry_id,
        req,
        enqueued: now,
        state: Mutex::new(EntryState::Queued),
        outcome: Mutex::new(None),
        plan_meta: Mutex::new(LandPlanMeta::default()),
        done_cv: Condvar::new(),
    });

    let (lane, prev_key_state, spawn_worker) = if let Some(existing) = inner.lanes.get(&key) {
        (Arc::clone(existing), None, false)
    } else {
        let prev_key_state = inner.key_states.remove(&key);
        let initial_size = prev_key_state
            .as_ref()
            .map(|ks| ks.max_size)
            .unwrap_or(registry.config.initial_max_size)
            .clamp(1, registry.config.hard_cap);
        let initial_cache = prev_key_state
            .as_ref()
            .map(|ks| ks.conflict_cache.clone())
            .unwrap_or_default();
        let created = Arc::new(Lane {
            key: key.clone(),
            queue: Mutex::new(VecDeque::new()),
            cv: Condvar::new(),
            max_size: Mutex::new(initial_size),
            conflict_cache: Mutex::new(initial_cache),
            #[cfg(feature = "research-speculative-train")]
            active_speculation: Mutex::new(ActiveSpeculationState::default()),
        });
        inner.lanes.insert(key.clone(), Arc::clone(&created));
        (created, prev_key_state, true)
    };

    {
        let mut q = lane
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        q.push_back(Arc::clone(&entry));
        lane.cv.notify_all();
    }

    if spawn_worker {
        let worker_registry = registry.clone();
        let worker_lane = Arc::clone(&lane);
        // The worker asks the gate for a test that holds the lock and waits.
        #[cfg(test)]
        let held = crate::harness::sidecar::test_serial_held_here();
        if let Err(e) = crate::supervisor::spawn_one_of_many(
            format!("land-queue-{}", key.target_branch),
            "land queue",
            move || {
                #[cfg(test)]
                let _lent = crate::harness::sidecar::lend_test_serial(held);
                LandQueueRegistry::run_lane(worker_registry, worker_lane)
            },
        ) {
            inner.lanes.remove(&key);
            if let Some(ks) = prev_key_state {
                inner.key_states.insert(key.clone(), ks);
            }
            let mut q = lane
                .queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            q.retain(|item| item.id != entry.id);
            return Err(LandError::Failed {
                message: format!("failed to spawn land queue worker: {e}"),
            });
        }
    }
    Ok((lane, entry))
}

fn wait_for_entry(
    lane: Arc<Lane>,
    entry: Arc<QueueEntry>,
) -> (Result<LandOutcome, LandError>, LandPlanMeta) {
    // Wait for delivery or cooperative cancellation.
    // Lock hierarchy: `self.inner` -> `lane.queue` -> `entry.state` -> `entry.outcome`.
    loop {
        if entry.is_canceled() {
            let mut q = lane
                .queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut st = entry
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match *st {
                EntryState::Queued => {
                    q.retain(|item| item.id != entry.id);
                    *st = EntryState::Done;
                    drop(st);
                    drop(q);
                    cancel_speculation_if_active(&lane);
                    return (Err(LandError::Canceled), LandPlanMeta::default());
                }
                EntryState::Executing => {
                    // Batch is already running and may still land.
                    return (Err(LandError::Canceled), LandPlanMeta::default());
                }
                EntryState::Done => {
                    drop(st);
                    drop(q);
                    let res = entry
                        .outcome
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clone()
                        .unwrap_or(Err(LandError::Canceled));
                    let meta = entry
                        .plan_meta
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clone();
                    return (res, meta);
                }
            }
        }

        let out_guard = entry
            .outcome
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(res) = out_guard.as_ref() {
            let meta = entry
                .plan_meta
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            return (res.clone(), meta);
        }
        let wait_slice = if entry.req.cancel.is_some() {
            Duration::from_millis(5)
        } else {
            Duration::from_millis(250)
        };
        let _ = entry.done_cv.wait_timeout(out_guard, wait_slice);
    }
}

fn submit_batch_with_plan_inner(
    registry: RegistryRef,
    mut requests: Vec<LandRequest>,
) -> Vec<(Result<LandOutcome, LandError>, LandPlanMeta)> {
    if requests.is_empty() {
        return Vec::new();
    }
    if requests.len() == 1 {
        let req = requests.pop().expect("single request");
        return vec![submit_with_plan_inner(registry, req)];
    }
    // Enqueue all requests in strict input order first so they coalesce in FIFO
    // order into the same batch window without OS thread scheduling races.
    type Enqueued = Result<(Arc<Lane>, Arc<QueueEntry>), LandError>;
    let enqueued: Vec<Enqueued> = requests
        .into_iter()
        .map(|req| enqueue_entry(registry.clone(), req))
        .collect();
    enqueued
        .into_iter()
        .map(|res| match res {
            Ok((lane, entry)) => wait_for_entry(lane, entry),
            Err(err) => (Err(err), LandPlanMeta::default()),
        })
        .collect()
}

fn submit_batch_inner(
    registry: RegistryRef,
    requests: Vec<LandRequest>,
) -> Vec<Result<LandOutcome, LandError>> {
    submit_batch_with_plan_inner(registry, requests)
        .into_iter()
        .map(|(res, _)| res)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::host_route::app_route_for_tests as app_route;

    /// A landing the person clicked, which is what these tests stand in for.
    fn app_request(
        repo: impl Into<PathBuf>,
        branch: impl Into<String>,
        target_branch: impl Into<String>,
        source_oid: impl Into<String>,
    ) -> LandRequest {
        let mut request = LandRequest::new(repo, branch, target_branch, source_oid);
        request.route = app_route();
        request
    }

    /// A batch is judged on the route its members share. Two that came different
    /// ways share none, so neither is landed on the other's mark.
    #[test]
    fn a_batch_never_borrows_another_requests_mark() {
        use crate::harness::McpTool;
        let entry = |route: HostRoute| {
            let mut req = LandRequest::new("/r", "lane", "main", "0".repeat(40));
            req.route = route;
            Arc::new(QueueEntry {
                id: 0,
                req,
                enqueued: Instant::now(),
                state: Mutex::new(EntryState::Queued),
                outcome: Mutex::new(None),
                plan_meta: Mutex::new(LandPlanMeta::default()),
                done_cv: Condvar::new(),
            })
        };
        let merge = HostRoute::tool(McpTool::WorktreeMerge, false);
        let batch = HostRoute::tool(McpTool::WorktreeMergeBatch, false);
        let forced = HostRoute::tool(McpTool::WorktreeMerge, true);
        assert_eq!(batch_route(&[entry(merge)]), merge);
        assert_eq!(batch_route(&[entry(merge), entry(merge)]), merge);
        for other in [batch, forced, HostRoute::Unmarked] {
            assert_eq!(
                batch_route(&[entry(merge), entry(other)]),
                HostRoute::Unmarked
            );
            assert_eq!(
                batch_route(&[entry(other), entry(merge)]),
                HostRoute::Unmarked
            );
        }
        assert_eq!(batch_route(&[]), HostRoute::Unmarked);
    }
    use crate::engine::git_cli::git_text;
    use std::sync::atomic::AtomicUsize;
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
        let mut req = app_request(repo.to_path_buf(), "lane-v", "main", oid);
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
        let mut req = app_request(repo.to_path_buf(), "lane-w", "main", oid.clone());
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
        let mut req = app_request(repo.to_path_buf(), "lane-w", "main", oid);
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

    /// [`speculation_with_flag`] with `WAYLODE_RESEARCH_SPECULATIVE_TRAIN=1`.
    #[cfg(feature = "research-speculative-train")]
    fn speculation_unthrottled(registry: LandQueueRegistry) -> LandQueueRegistry {
        speculation_with_flag(registry, Some("1"))
    }

    /// Asks the runtime switch under the env guard, with
    /// `WAYLODE_RESEARCH_SPECULATIVE_TRAIN` set to `flag`, and keeps the answer in
    /// this one registry. The guard is released before anything lands: a landing
    /// worker's own policy gate takes the same lock. Pins the host-load and disk
    /// budgets open so a busy test host cannot quietly fall back to depth 1.
    fn speculation_with_flag(registry: LandQueueRegistry, flag: Option<&str>) -> LandQueueRegistry {
        let name = crate::engine::research_runtime::SPECULATIVE_TRAIN_ENV_FLAG;
        let active = {
            let serial = crate::test_support::env::env_serial();
            let env = crate::test_support::env::bind_env(&serial);
            let _bound = match flag {
                Some(value) => env.set(name, value),
                None => env.remove(name),
            };
            crate::engine::research_runtime::is_speculative_train_active()
        };
        registry
            .with_speculative_runtime_override(active)
            .with_shed_override(|| crate::sysload::Shed {
                background: false,
                reactive: false,
                cause: None,
            })
            .with_free_space(|_| crate::sysload::Reading::Value(u64::MAX))
    }

    fn passing_scratch_verifier() -> ScratchVerifier {
        Arc::new(|_, _| Ok(()))
    }

    /// Passes every candidate except one whose `file` contains `needle`, so
    /// clean lanes land while an auto-resolved merge is parked as a proposal.
    fn verifier_failing_on(file: &'static str, needle: &'static str) -> ScratchVerifier {
        Arc::new(move |scratch, _| {
            let text = std::fs::read_to_string(scratch.join(file)).map_err(|e| e.to_string())?;
            if text.contains(needle) {
                Err(format!("{file} contains {needle}"))
            } else {
                Ok(())
            }
        })
    }

    fn commit_minimal_ci_toml(repo: &Path) {
        std::fs::create_dir_all(repo.join(".waylode")).unwrap();
        std::fs::write(
            repo.join(".waylode/ci.toml"),
            "[[step]]\nname = \"ok\"\nprogram = \"cargo\"\nargs = [\"--version\"]\n",
        )
        .unwrap();
        git(repo, &["add", ".waylode/ci.toml"]);
        git(repo, &["commit", "-q", "-m", "add minimal ci.toml"]);
    }

    #[test]
    fn a_landing_that_asked_for_no_verification_would_also_be_refused() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        git(repo, &["branch", "scratch/dev", &base]);
        let oid = make_branch_commit(repo, "lane-n", "n.txt", "n\n", &base);

        let registry = Arc::new(LandQueueRegistry::new(LandQueueConfig::default()));
        let mut req = app_request(repo.to_path_buf(), "lane-n", "scratch/dev", oid);
        req.verify_in_scratch = false;
        let outcome = registry
            .submit(req)
            .expect("explicit opt-out lands on non-protected branch");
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
        git(repo, &["branch", "scratch/noop", &base]);
        git(repo, &["branch", "lane-same", &base]);

        let registry = Arc::new(LandQueueRegistry::new(LandQueueConfig::default()));
        let mut req = app_request(
            repo.to_path_buf(),
            "lane-same",
            "scratch/noop",
            base.clone(),
        );
        req.verify_in_scratch = false;
        let outcome = registry.submit(req).expect("a no-op landing succeeds");
        assert_eq!(
            git(repo, &["rev-parse", "refs/heads/scratch/noop"]),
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

    /// Submits each request from a thread of its own, the next one only once the
    /// queue has taken the one before, so the order of arrival is the order
    /// given however the machine schedules the threads.
    fn submit_in_turn(
        registry: &Arc<LandQueueRegistry>,
        requests: Vec<LandRequest>,
    ) -> Vec<Result<LandOutcome, LandError>> {
        let next_id = || registry.inner.lock().unwrap().next_entry_id;
        let mut waiting = Vec::with_capacity(requests.len());
        for request in requests {
            let branch = request.branch.clone();
            let before = next_id();
            let queue = Arc::clone(registry);
            let landing = std::thread::spawn(move || queue.submit(request));
            let deadline = Instant::now() + Duration::from_secs(60);
            // An id is given and the entry queued under one lock.
            while next_id() == before && !landing.is_finished() {
                assert!(
                    Instant::now() < deadline,
                    "{branch} never reached the queue"
                );
                std::thread::sleep(Duration::from_millis(1));
            }
            waiting.push(landing);
        }
        waiting.into_iter().map(|h| h.join().unwrap()).collect()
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

        // The batch closes when the fifth lane arrives, not after a time.
        let registry = Arc::new(LandQueueRegistry::with_verifier(
            LandQueueConfig {
                window: Duration::from_secs(60),
                initial_max_size: 5,
                ..LandQueueConfig::default()
            },
            passing_scratch_verifier(),
        ));

        let requests = [
            ("lane-1", oid1),
            ("lane-2", oid2),
            ("lane-3", oid3),
            ("lane-4", oid4),
            ("lane-5", oid5),
        ]
        .into_iter()
        .map(|(branch, oid)| {
            let mut req = app_request(repo, branch, "main", oid);
            req.squash = true;
            req
        })
        .collect();
        let results = submit_in_turn(&registry, requests);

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

        let registry = Arc::new(LandQueueRegistry::with_verifier(
            LandQueueConfig::default(),
            passing_scratch_verifier(),
        ));
        let mut req = app_request(repo, "lane-r", "main", &source_oid);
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

    /// A landing cut off after the branch moved leaves the checkout behind. The
    /// retry finds the commit on the target and must not call that landed.
    #[test]
    fn a_retried_land_is_not_done_while_the_checkout_is_behind() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let source_oid = make_branch_commit(repo, "lane-r", "feature.txt", "feature\n", &base);
        let registry = Arc::new(LandQueueRegistry::with_verifier(
            LandQueueConfig::default(),
            passing_scratch_verifier(),
        ));
        let mut req = app_request(repo, "lane-r", "main", &source_oid);
        req.squash = true;
        registry.submit(req.clone()).unwrap();
        git(repo, &["read-tree", &base]);

        let refused = registry.submit(req.clone()).unwrap_err();
        let LandError::Held { message, .. } = &refused else {
            panic!("{refused:?}");
        };
        assert!(message.contains("feature.txt"), "{message}");

        git(repo, &["restore", "--staged", "--worktree", "--", "."]);
        assert!(registry.submit(req).unwrap().already_landed);
    }

    /// The same without a record of the landing: only the squash, which would
    /// change nothing, tells that it is there.
    #[test]
    fn a_squash_the_target_has_already_is_not_done_while_the_checkout_is_behind() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let source_oid = make_branch_commit(repo, "lane-s", "feature.txt", "feature\n", &base);
        std::fs::write(repo.join("feature.txt"), "feature\n").unwrap();
        git(repo, &["add", "feature.txt"]);
        git(
            repo,
            &["commit", "-q", "-m", "landed, and nothing noted it"],
        );
        git(repo, &["read-tree", &base]);
        let registry = Arc::new(LandQueueRegistry::with_verifier(
            LandQueueConfig::default(),
            passing_scratch_verifier(),
        ));
        let mut req = app_request(repo, "lane-s", "main", &source_oid);
        req.squash = true;

        let refused = registry.submit(req.clone()).unwrap_err();
        let LandError::Held { message, .. } = &refused else {
            panic!("{refused:?}");
        };
        assert!(message.contains("feature.txt"), "{message}");

        git(repo, &["read-tree", "HEAD"]);
        assert!(registry.submit(req).unwrap().already_landed);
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

        let registry = Arc::new(LandQueueRegistry::with_batch_gate_and_verifier(
            LandQueueConfig {
                window: Duration::from_millis(120),
                ..LandQueueConfig::default()
            },
            gate,
            passing_scratch_verifier(),
        ));

        let reg1 = Arc::clone(&registry);
        let reg2 = Arc::clone(&registry);
        let r1 = repo.to_path_buf();
        let r2 = repo.to_path_buf();
        let h1 = std::thread::spawn(move || {
            let mut req = app_request(r1, "l1", "main", oid1);
            req.squash = true;
            reg1.submit(req)
        });
        let h2 = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(10));
            let mut req = app_request(r2, "l2", "main", oid2);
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
        let registry = Arc::new(LandQueueRegistry::with_batch_gate_and_verifier(
            LandQueueConfig {
                window: Duration::from_millis(120),
                ..LandQueueConfig::default()
            },
            gate,
            passing_scratch_verifier(),
        ));

        let reg1 = Arc::clone(&registry);
        let reg2 = Arc::clone(&registry);
        let r1 = repo.to_path_buf();
        let r2 = repo.to_path_buf();
        let h1 = std::thread::spawn(move || {
            let req = app_request(r1, "s1", "main", oid1);
            reg1.submit(req)
        });
        let h2 = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(10));
            let req = app_request(r2, "s2", "main", oid2);
            reg2.submit(req)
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

        let registry = Arc::new(LandQueueRegistry::with_batch_gate_and_verifier(
            LandQueueConfig {
                window: Duration::from_millis(120),
                ..LandQueueConfig::default()
            },
            gate,
            passing_scratch_verifier(),
        ));

        let reg1 = Arc::clone(&registry);
        let reg2 = Arc::clone(&registry);
        let r1 = repo.to_path_buf();
        let r2 = repo.to_path_buf();
        let h1 = std::thread::spawn(move || {
            let req = app_request(r1, "d1", "main", oid1);
            reg1.submit(req)
        });
        let h2 = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(10));
            let req = app_request(r2, "d2", "main", oid2);
            reg2.submit(req)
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

        let registry = Arc::new(LandQueueRegistry::with_verifier(
            LandQueueConfig {
                window: Duration::from_millis(80),
                ..LandQueueConfig::default()
            },
            passing_scratch_verifier(),
        ));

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
                let mut req = app_request(repo_p, format!("c-{}", i + 1), "main", oid);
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
            assert!(
                res.is_ok() || matches!(res, Err(LandError::Canceled)),
                "{res:?}"
            );
        }
    }

    #[test]
    fn global_land_queue_and_submit_batch_isolate_failures() {
        let dir = init_repo();
        let repo = dir.path();
        commit_minimal_ci_toml(repo);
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
        let req_a = app_request(repo, "batch-a", "main", oid_a);
        let req_conflict = app_request(repo, "batch-conflict", "main", oid_conflict);
        let req_b = app_request(repo, "batch-b", "main", oid_b);
        let outcomes = registry.submit_batch_static(vec![req_a, req_conflict, req_b]);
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

        let registry = Arc::new(LandQueueRegistry::with_verifier(
            LandQueueConfig::default(),
            passing_scratch_verifier(),
        ));
        let err = submit_inner_with_spawner(
            RegistryRef::Arc(Arc::clone(&registry)),
            app_request(repo, "spawn-fail", "main", &oid),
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
            .submit(app_request(repo, "spawn-fail", "main", oid))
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
        let mut req = app_request(repo, "untrusted-lane", "main", oid);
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

        let registry = Arc::new(LandQueueRegistry::with_verifier(
            LandQueueConfig {
                window: Duration::from_millis(80),
                ..LandQueueConfig::default()
            },
            passing_scratch_verifier(),
        ));

        let cancel_flag = Arc::new(AtomicBool::new(false));
        let mut req_canceled = app_request(repo, "c-hot", "main", oid_canceled);
        req_canceled.hot_files = vec!["hot.txt".into()];
        req_canceled.cancel = Some(Arc::clone(&cancel_flag));

        let req_clean = app_request(repo, "ok-lane", "main", oid_clean);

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

        let registry = Arc::new(LandQueueRegistry::with_verifier(
            LandQueueConfig::default(),
            passing_scratch_verifier(),
        ));
        registry
            .submit(app_request(repo, "ours-lane", "main", oid_ours))
            .expect("first lane lands cleanly");

        let conflict_res = registry
            .submit(app_request(repo, "theirs-lane", "main", &oid_theirs))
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
            .submit(app_request(repo, "theirs-lane", "main", &oid_theirs))
            .expect("clean re-submit lands");
        assert!(!landed.already_landed);

        let after_proposals =
            crate::engine::land_proposals::list_proposals(repo, Some("main")).unwrap();
        assert!(
            after_proposals.is_empty(),
            "landing must drop proposal ref for {oid_theirs}: {after_proposals:?}"
        );
    }

    /// From submission to branch: what the resolver settles lands, and what it
    /// refuses stays a conflict even though verification would have passed.
    /// The request the app's window makes.
    fn asked_in_the_app(repo: &Path, branch: &str, target: &str, oid: &str) -> LandRequest {
        #[cfg(feature = "gui")]
        {
            crate::commands::land_request_from_window(repo, branch, target, oid)
        }
        #[cfg(not(feature = "gui"))]
        {
            LandRequest::new(repo, branch, target, oid)
        }
    }

    #[test]
    fn a_fast_forward_only_request_lands_its_own_commit_or_nothing() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "HEAD"]);
        let first = make_branch_commit(repo, "first", "a.txt", "a\n", &base);
        let second = make_branch_commit(repo, "second", "b.txt", "b\n", &base);
        git(repo, &["checkout", "-q", "main"]);
        // Checked before landing, as a campaign's requests are: `main` refuses
        // an unchecked one for that alone.
        let registry = on_an_idle_host(LandQueueRegistry::with_verifier(
            LandQueueConfig::default(),
            Arc::new(|_, _| Ok(())),
        ));
        let only_from = |from: &str, branch: &str, target: &str, oid: &str, squash: bool| {
            let mut req = asked_in_the_app(repo, branch, target, oid);
            req.verify_in_scratch = true;
            req.only_from = Some(from.to_string());
            req.squash = squash;
            registry.submit(req)
        };
        let only_forward =
            |branch: &str, oid: &str, squash: bool| only_from(&base, branch, "main", oid, squash);

        // A branch behind the checked range would take in what nobody checked.
        let child = make_branch_commit(repo, "child", "c.txt", "c\n", &first);
        git(repo, &["checkout", "-q", "main"]);
        git(repo, &["branch", "older", &base]);
        let behind = only_from(&first, "child", "older", &child, false).expect_err("older");
        assert!(behind.to_string().contains("moved on"), "{behind}");
        assert_eq!(git(repo, &["rev-parse", "older"]), base);

        let squashed = only_forward("first", &first, true).expect_err("a squash makes a commit");
        assert!(squashed.to_string().contains("moved on"), "{squashed}");
        assert_eq!(git(repo, &["rev-parse", "main"]), base);

        let landed = only_forward("first", &first, false).expect("a fast-forward");
        assert_eq!(landed.landed_oid, first);
        assert_eq!(git(repo, &["rev-parse", "main"]), first);

        let refused = only_forward("second", &second, false).expect_err("main has moved");
        assert!(refused.to_string().contains("moved on"), "{refused}");
        assert_eq!(git(repo, &["rev-parse", "main"]), first, "no merge commit");
    }

    #[test]
    fn the_queue_lands_only_the_conflicts_the_resolver_settles() {
        let agg = |add: &str| format!("import matplotlib; matplotlib.use('Agg')\n{add}\nx = 1\n");
        let plain = |add: &str| format!("import json\n{add}\nx = 1\n");
        for (what, text, settled) in [
            ("plain imports", &plain as &dyn Fn(&str) -> String, true),
            ("a line that also runs code", &agg, false),
        ] {
            let dir = init_repo();
            let repo = dir.path();
            std::fs::write(repo.join("plot.py"), text("")).unwrap();
            git(repo, &["add", "plot.py"]);
            git(repo, &["commit", "-q", "-m", "base"]);
            let base = git(repo, &["rev-parse", "refs/heads/main"]);
            let ours = text("import numpy as np\n");
            let ours_oid = make_branch_commit(repo, "ours", "plot.py", &ours, &base);
            let theirs = text("import os\n");
            let theirs_oid = make_branch_commit(repo, "theirs", "plot.py", &theirs, &base);

            let registry = Arc::new(LandQueueRegistry::with_verifier(
                LandQueueConfig::default(),
                Arc::new(|_, _| Ok(())),
            ));
            registry
                .submit(asked_in_the_app(repo, "ours", "main", &ours_oid))
                .expect("ours lands");
            let tip = git(repo, &["rev-parse", "refs/heads/main"]);
            let landed = registry.submit(asked_in_the_app(repo, "theirs", "main", &theirs_oid));
            let after = git(repo, &["rev-parse", "refs/heads/main"]);
            let on_main = git(repo, &["show", "main:plot.py"]);
            if settled {
                assert_eq!(landed.expect(what).landed_oid, after);
                let merged = text("import numpy as np\nimport os\n");
                assert_eq!(on_main, merged.trim_end(), "{what}");
            } else {
                assert!(matches!(landed, Err(LandError::Conflict { .. })), "{what}");
                assert_eq!(after, tip, "{what}: nothing may land");
                assert_eq!(on_main, ours.trim_end(), "{what}");
            }
        }
    }

    #[test]
    fn mechanical_pre_resolver_creates_marker_free_proposal_for_imports_and_package_lock() {
        let dir = init_repo();
        let repo = dir.path();

        let base_ts = "import { baseFn } from './base';\n\nexport const ok = true;\n";
        let base_lock = "{\n  \"name\": \"demo\",\n  \"version\": \"1.0.0\",\n  \"lockfileVersion\": 3,\n  \"requires\": true,\n  \"packages\": {\n    \"\": {\n      \"name\": \"demo\",\n      \"version\": \"1.0.0\",\n      \"dependencies\": {\n        \"base-dep\": \"^1.0.0\"\n      }\n    },\n    \"node_modules/base-dep\": {\n      \"version\": \"1.0.0\"\n    }\n  }\n}\n";
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/index.ts"), base_ts).unwrap();
        std::fs::write(repo.join("package-lock.json"), base_lock).unwrap();
        git(repo, &["add", "src/index.ts", "package-lock.json"]);
        git(repo, &["commit", "-m", "base imports and lockfile"]);
        let base = git(repo, &["rev-parse", "refs/heads/main"]);

        // Ours branch adds ours import + ours package
        git(repo, &["checkout", "-q", "-b", "ours-mech", &base]);
        std::fs::write(
            repo.join("src/index.ts"),
            "import { baseFn } from './base';\nimport { oursFn } from './ours';\n\nexport const ok = true;\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("package-lock.json"),
            "{\n  \"name\": \"demo\",\n  \"version\": \"1.0.0\",\n  \"lockfileVersion\": 3,\n  \"requires\": true,\n  \"packages\": {\n    \"\": {\n      \"name\": \"demo\",\n      \"version\": \"1.0.0\",\n      \"dependencies\": {\n        \"base-dep\": \"^1.0.0\",\n        \"ours-dep\": \"^2.0.0\"\n      }\n    },\n    \"node_modules/base-dep\": {\n      \"version\": \"1.0.0\"\n    },\n    \"node_modules/ours-dep\": {\n      \"version\": \"2.0.0\"\n    }\n  }\n}\n",
        )
        .unwrap();
        git(repo, &["add", "src/index.ts", "package-lock.json"]);
        git(repo, &["commit", "-m", "ours mechanical"]);
        let oid_ours = git(repo, &["rev-parse", "HEAD"]);

        // Theirs branch adds theirs import + theirs package
        git(repo, &["checkout", "-q", "-b", "theirs-mech", &base]);
        std::fs::write(
            repo.join("src/index.ts"),
            "import { baseFn } from './base';\nimport { alphaFn } from './alpha';\n\nexport const ok = true;\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("package-lock.json"),
            "{\n  \"name\": \"demo\",\n  \"version\": \"1.0.0\",\n  \"lockfileVersion\": 3,\n  \"requires\": true,\n  \"packages\": {\n    \"\": {\n      \"name\": \"demo\",\n      \"version\": \"1.0.0\",\n      \"dependencies\": {\n        \"base-dep\": \"^1.0.0\",\n        \"theirs-dep\": \"^3.0.0\"\n      }\n    },\n    \"node_modules/base-dep\": {\n      \"version\": \"1.0.0\"\n    },\n    \"node_modules/theirs-dep\": {\n      \"version\": \"3.0.0\"\n    }\n  }\n}\n",
        )
        .unwrap();
        git(repo, &["add", "src/index.ts", "package-lock.json"]);
        git(repo, &["commit", "-m", "theirs mechanical"]);
        let oid_theirs = git(repo, &["rev-parse", "HEAD"]);
        git(repo, &["checkout", "-q", "main"]);

        let registry = Arc::new(LandQueueRegistry::with_verifier(
            LandQueueConfig::default(),
            verifier_failing_on("src/index.ts", "./alpha"),
        ));
        registry
            .submit(app_request(repo, "ours-mech", "main", &oid_ours))
            .expect("ours lands cleanly");

        // Without a passing scratch verifier, auto-resolved conflicts must not
        // advance main and must park a marker-free proposal instead.
        let err = registry
            .submit(app_request(repo, "theirs-mech", "main", &oid_theirs))
            .expect_err("theirs must park a proposal instead of auto-landing");
        assert!(
            matches!(err, LandError::Conflict { .. } | LandError::Failed { .. }),
            "expected Conflict or Failed (scratch verify gate), got {err:?}"
        );

        let pkg = crate::engine::land_proposals::read_proposal(repo, "main", &oid_theirs)
            .unwrap()
            .expect("proposal persisted");
        assert_eq!(
            pkg.summary.resolver,
            crate::engine::land_proposals::MECHANICAL_RESOLVER_ID
        );
        assert_eq!(pkg.files.len(), 2);

        let ts_file = pkg.files.iter().find(|f| f.path == "src/index.ts").unwrap();
        let ts_text = String::from_utf8(ts_file.bytes.clone()).unwrap();
        assert_eq!(
            ts_text,
            "import { alphaFn } from './alpha';\nimport { baseFn } from './base';\nimport { oursFn } from './ours';\n\nexport const ok = true;\n"
        );

        let lock_file = pkg
            .files
            .iter()
            .find(|f| f.path == "package-lock.json")
            .unwrap();
        let lock_json: serde_json::Value = serde_json::from_slice(&lock_file.bytes).unwrap();
        assert_eq!(
            lock_json["packages"][""]["dependencies"]["ours-dep"],
            "^2.0.0"
        );
        assert_eq!(
            lock_json["packages"][""]["dependencies"]["theirs-dep"],
            "^3.0.0"
        );

        // Verify ConflictEditor's backend session reports both files as marker-free
        // and AcceptProposal builds a valid marker-free Git tree without touching worktree.
        let repo_str = repo.to_str().unwrap();
        let session = crate::diff::conflict_session::load_proposal_for_session(
            repo_str,
            &pkg.summary.ref_name,
        )
        .unwrap();
        assert_eq!(
            session.resolver,
            crate::engine::land_proposals::MECHANICAL_RESOLVER_ID
        );
        assert_eq!(session.files.len(), 2);
        assert!(session.files.iter().all(|f| f.proposed_marker_free));

        let resolutions = session
            .files
            .iter()
            .map(|f| crate::diff::conflict_session::ProposalFileResolution {
                file_path: f.file_path.clone(),
                revision: Some(f.snapshot.revision.clone()),
                choice: crate::diff::conflict_session::ProposalResolutionChoice::AcceptProposal,
            })
            .collect();
        let built = crate::diff::conflict_session::build_resolved_proposal_tree(
            repo_str,
            &crate::diff::conflict_session::BuildProposalTreeRequest {
                proposal_ref: pkg.summary.ref_name.clone(),
                expected_proposal_commit_oid: Some(pkg.summary.proposal_commit_oid.clone()),
                target_tip_oid: None,
                resolutions,
            },
        )
        .unwrap();
        assert!(crate::engine::land_proposals::is_full_lowercase_oid(
            &built.tree_oid
        ));
    }

    #[test]
    fn mechanical_pre_resolver_handles_mixed_proposal_with_fallback_for_logic_conflict() {
        let dir = init_repo();
        let repo = dir.path();

        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(
            repo.join("src/imports.ts"),
            "import { base } from './base';\n\nexport const x = 1;\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("src/logic.ts"),
            "export function compute() {\n  return 0;\n}\n",
        )
        .unwrap();
        git(repo, &["add", "src/imports.ts", "src/logic.ts"]);
        git(repo, &["commit", "-m", "base mixed"]);
        let base = git(repo, &["rev-parse", "refs/heads/main"]);

        git(repo, &["checkout", "-q", "-b", "ours-mixed", &base]);
        std::fs::write(
            repo.join("src/imports.ts"),
            "import { base } from './base';\nimport { ours } from './ours';\n\nexport const x = 1;\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("src/logic.ts"),
            "export function compute() {\n  return 1;\n}\n",
        )
        .unwrap();
        git(repo, &["add", "src/imports.ts", "src/logic.ts"]);
        git(repo, &["commit", "-m", "ours mixed"]);
        let oid_ours = git(repo, &["rev-parse", "HEAD"]);

        git(repo, &["checkout", "-q", "-b", "theirs-mixed", &base]);
        std::fs::write(
            repo.join("src/imports.ts"),
            "import { base } from './base';\nimport { theirs } from './theirs';\n\nexport const x = 1;\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("src/logic.ts"),
            "export function compute() {\n  return 2;\n}\n",
        )
        .unwrap();
        git(repo, &["add", "src/imports.ts", "src/logic.ts"]);
        git(repo, &["commit", "-m", "theirs mixed"]);
        let oid_theirs = git(repo, &["rev-parse", "HEAD"]);
        git(repo, &["checkout", "-q", "main"]);

        let registry = Arc::new(LandQueueRegistry::with_verifier(
            LandQueueConfig::default(),
            verifier_failing_on("src/imports.ts", "./theirs"),
        ));
        registry
            .submit(app_request(repo, "ours-mixed", "main", &oid_ours))
            .expect("ours lands");
        let err = registry
            .submit(app_request(repo, "theirs-mixed", "main", &oid_theirs))
            .expect_err("theirs conflicts");
        assert!(matches!(err, LandError::Conflict { .. }));

        let pkg = crate::engine::land_proposals::read_proposal(repo, "main", &oid_theirs)
            .unwrap()
            .expect("proposal exists");
        assert_eq!(
            pkg.summary.resolver,
            crate::engine::land_proposals::MECHANICAL_RESOLVER_ID
        );

        let session = crate::diff::conflict_session::load_proposal_for_session(
            repo.to_str().unwrap(),
            &pkg.summary.ref_name,
        )
        .unwrap();
        let imports_file = session
            .files
            .iter()
            .find(|f| f.file_path == "src/imports.ts")
            .unwrap();
        let logic_file = session
            .files
            .iter()
            .find(|f| f.file_path == "src/logic.ts")
            .unwrap();
        assert!(
            imports_file.proposed_marker_free,
            "import conflict should be pre-resolved marker-free"
        );
        assert!(
            !logic_file.proposed_marker_free,
            "logic conflict must fall back to raw conflict markers"
        );
    }

    #[test]
    fn mechanical_pre_resolver_reuses_verdict_cache_across_unrelated_tip_moves() {
        let dir = init_repo();
        let repo = dir.path();

        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(
            repo.join("src/index.ts"),
            "import { base } from './base';\n\nexport const n = 1;\n",
        )
        .unwrap();
        git(repo, &["add", "src/index.ts"]);
        git(repo, &["commit", "-m", "base cache test"]);
        let base = git(repo, &["rev-parse", "refs/heads/main"]);

        let oid_ours = make_branch_commit(
            repo,
            "ours-cache",
            "src/index.ts",
            "import { base } from './base';\nimport { ours } from './ours';\n\nexport const n = 1;\n",
            &base,
        );
        let oid_theirs = make_branch_commit(
            repo,
            "theirs-cache",
            "src/index.ts",
            "import { base } from './base';\nimport { theirs } from './theirs';\n\nexport const n = 1;\n",
            &base,
        );

        let registry = Arc::new(LandQueueRegistry::with_verifier(
            LandQueueConfig::default(),
            verifier_failing_on("src/index.ts", "./theirs"),
        ));
        registry
            .submit(app_request(repo, "ours-cache", "main", &oid_ours))
            .expect("ours lands");

        // First conflict populates ConflictVerdictCache with a rule-based verdict.
        let err1 = registry
            .submit(app_request(repo, "theirs-cache", "main", &oid_theirs))
            .expect_err("first conflict");
        assert!(
            matches!(err1, LandError::Conflict { .. } | LandError::Failed { .. }),
            "expected Conflict or Failed, got {err1:?}"
        );
        let hits_after_first = registry.verdict_cache_hits();

        let tip1 = git(repo, &["rev-parse", "refs/heads/main"]);
        let keys1 =
            crate::engine::land_proposals::extract_conflict_keys(repo, &tip1, &oid_theirs).unwrap();
        assert_eq!(keys1.len(), 1);
        let cached = registry
            .cached_verdict_for(repo, "main", &keys1[0])
            .expect("verdict must be cached");
        assert_eq!(
            cached.resolved_bytes.as_deref(),
            Some(
                b"import { base } from './base';\nimport { ours } from './ours';\nimport { theirs } from './theirs';\n\nexport const n = 1;\n"
                    .as_slice()
            )
        );

        // Land an unrelated commit onto main (advancing tip1 -> tip2).
        let oid_unrelated = make_branch_commit(
            repo,
            "unrelated-lane",
            "unrelated.txt",
            "unrelated change\n",
            &tip1,
        );
        registry
            .submit(app_request(repo, "unrelated-lane", "main", &oid_unrelated))
            .expect("unrelated lands cleanly");

        // Re-submitting the conflicted branch against the moved tip must reuse the cached verdict.
        let err2 = registry
            .submit(app_request(repo, "theirs-cache", "main", &oid_theirs))
            .expect_err("second conflict after unrelated tip move");
        assert!(
            matches!(err2, LandError::Conflict { .. } | LandError::Failed { .. }),
            "expected Conflict or Failed, got {err2:?}"
        );
        assert!(
            registry.verdict_cache_hits() > hits_after_first,
            "unchanged ConflictFileKey must reuse cached mechanical verdict across tip move"
        );
        let pkg = crate::engine::land_proposals::read_proposal(repo, "main", &oid_theirs)
            .unwrap()
            .expect("proposal updated for new tip");
        assert_eq!(
            pkg.summary.resolver,
            crate::engine::land_proposals::MECHANICAL_RESOLVER_ID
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

        let mut req = app_request(repo, "fail-verify", "main", &oid);
        req.verify_in_scratch = true;
        let err = registry
            .submit(req)
            .expect_err("failing scratch check must block landing");
        assert!(
            matches!(err, LandError::Failed { .. }),
            "expected LandError::Failed, got {err:?}"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1, "{err:?}");
        assert!(
            format!("{err:?}").contains("unit test check failed on"),
            "the check itself must be what failed: {err:?}"
        );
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

        let mut req = app_request(repo, "pass-verify", "main", &oid);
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

        let mut req1 = app_request(repo, "solo-fail", "main", &oid_fail);
        req1.verify_in_scratch = true;
        let mut req2 = app_request(repo, "solo-pass", "main", &oid_pass);
        req2.verify_in_scratch = true;

        // Enqueue `solo-fail` before `solo-pass` within the 80ms batch window so
        // both coalesce into one batch and, after hook rejection, `solo-fail` is
        // bisected first against `base` (distinct tree OID from the combined
        // batch) rather than rebuilding the already-verified combined tree.
        let r1 = Arc::clone(&registry);
        let t1 = std::thread::spawn(move || r1.submit(req1));
        while registry.inner.lock().unwrap().lanes.is_empty() {
            std::thread::yield_now();
        }
        let r2 = Arc::clone(&registry);
        let t2 = std::thread::spawn(move || r2.submit(req2));
        let outcomes = [t1.join().unwrap(), t2.join().unwrap()];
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
        let mut req = app_request(repo, "no-ci", "main", &oid);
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

    fn make_ci_report(status: &str, narrowed: bool) -> crate::ci_local::CiLocalReport {
        let step = crate::ci_local::CiStepResult {
            name: "Tests".into(),
            command: "cargo test".into(),
            status: status.into(),
            detail: if status == "failed" {
                "assertion failed".into()
            } else {
                String::new()
            },
            duration_ms: 10,
        };
        let test_scope = if narrowed {
            crate::ci_local::CiTestScope {
                mode: "affected".into(),
                reason: "running 1 affected test file".into(),
                seeds: vec!["src/lib.rs".into()],
                test_files: vec!["tests/a.rs".into()],
                fail_closed: false,
            }
        } else {
            crate::ci_local::CiTestScope::default()
        };
        crate::ci_local::CiLocalReport {
            steps: vec![step],
            passed: usize::from(status == "passed"),
            failed: usize::from(status == "failed"),
            skipped: 0,
            total_duration_ms: 10,
            recorded_commit: String::new(),
            not_recorded_reason: String::new(),
            signal_error: String::new(),
            test_scope,
        }
    }

    #[test]
    fn default_config_uses_accept_narrowed_and_evaluate_ci_report_enforces_policy() {
        let cfg = LandQueueConfig::default();
        assert_eq!(
            cfg.scratch_verification_policy,
            ScratchVerificationPolicy::AcceptNarrowed
        );
        assert!(cfg.target_branch_policies.is_empty());

        let full_pass = make_ci_report("passed", false);
        for policy in [
            ScratchVerificationPolicy::AcceptNarrowed,
            ScratchVerificationPolicy::PromoteToFullSuite,
            ScratchVerificationPolicy::RequireFullSuite,
        ] {
            assert_eq!(
                evaluate_ci_report(&full_pass, "abc123", policy),
                Ok(ScratchVerifyOutcome::FullSuitePassed)
            );
        }

        let narrowed_pass = make_ci_report("passed", true);
        assert_eq!(
            evaluate_ci_report(
                &narrowed_pass,
                "abc123",
                ScratchVerificationPolicy::AcceptNarrowed
            ),
            Ok(ScratchVerifyOutcome::NarrowedPassed)
        );
        assert!(evaluate_ci_report(
            &narrowed_pass,
            "abc123",
            ScratchVerificationPolicy::RequireFullSuite
        )
        .is_err());
        assert!(evaluate_ci_report(
            &narrowed_pass,
            "abc123",
            ScratchVerificationPolicy::PromoteToFullSuite
        )
        .is_err());

        let failed = make_ci_report("failed", true);
        assert!(
            evaluate_ci_report(&failed, "abc123", ScratchVerificationPolicy::AcceptNarrowed)
                .is_err()
        );
    }

    #[test]
    fn verify_in_scratch_default_accepts_narrowed_and_applies_green_ref_policy_in_batch() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let oid = make_branch_commit(repo, "narrow-batch", "nb.txt", "narrow\n", &base);

        let observed_policy = Arc::new(Mutex::new(None));
        let observed_policy_ref = Arc::clone(&observed_policy);
        let registry = Arc::new(LandQueueRegistry::with_policy_verifier(
            LandQueueConfig::default(),
            Arc::new(move |_scratch, _candidate, policy, manifest| {
                *observed_policy_ref.lock().unwrap() = Some(policy);
                // Under AcceptNarrowed, pre_resolve_affected_manifest ran with diff seeds.
                let m = manifest.expect("manifest must be provided");
                assert!(
                    m.seeds.iter().any(|s| s == "nb.txt"),
                    "expected nb.txt in seeds, got {:?}",
                    m.seeds
                );
                Ok(ScratchVerifyOutcome::NarrowedPassed)
            }),
        ));

        let req = app_request(repo, "narrow-batch", "main", &oid);
        assert!(
            req.verify_in_scratch,
            "LandRequest::new must default verify_in_scratch to true"
        );
        let outcome = registry
            .submit(req)
            .expect("default AcceptNarrowed policy must land narrowed pass");

        assert_eq!(
            *observed_policy.lock().unwrap(),
            Some(ScratchVerificationPolicy::AcceptNarrowed)
        );
        assert_eq!(
            git(repo, &["rev-parse", "refs/heads/main"]),
            outcome.landed_oid
        );
        assert_eq!(
            git(repo, &["rev-parse", "refs/gitpulse/green/main"]),
            outcome.landed_oid,
            "default NarrowedGreenRefPolicy::AdvanceGreenRef must advance refs/gitpulse/green/main"
        );
        assert!(
            outcome.would_refuse.is_none(),
            "narrowed verified landing must not be flagged as unverified: {:?}",
            outcome.would_refuse
        );

        // Explicitly verify AdvanceNarrowedRef and SkipGreenRef policies as well.
        let dir2 = init_repo();
        let repo2 = dir2.path();
        let base2 = git(repo2, &["rev-parse", "refs/heads/main"]);
        let oid2 = make_branch_commit(repo2, "narrow-ref-only", "nr.txt", "nr\n", &base2);
        let registry_narrowed_ref = Arc::new(LandQueueRegistry::with_policy_verifier(
            LandQueueConfig {
                narrowed_green_ref_policy: NarrowedGreenRefPolicy::AdvanceNarrowedRef,
                ..LandQueueConfig::default()
            },
            Arc::new(|_, _, _, _| Ok(ScratchVerifyOutcome::NarrowedPassed)),
        ));
        let out2 = registry_narrowed_ref
            .submit(app_request(repo2, "narrow-ref-only", "main", &oid2))
            .expect("AdvanceNarrowedRef must land");
        assert_eq!(
            git(repo2, &["rev-parse", "refs/gitpulse/green-narrowed/main"]),
            out2.landed_oid,
            "AdvanceNarrowedRef must advance refs/gitpulse/green-narrowed/main"
        );
        let full_green2 = git_captured(
            repo2,
            &["rev-parse", "--verify", "refs/gitpulse/green/main"],
        )
        .unwrap();
        assert!(
            !full_green2.success,
            "AdvanceNarrowedRef must leave refs/gitpulse/green/main untouched"
        );
        assert!(
            out2.green_ref_note
                .as_deref()
                .is_some_and(|n| n.contains("refs/gitpulse/green-narrowed/main")),
            "unexpected green_ref_note: {:?}",
            out2.green_ref_note
        );

        let dir3 = init_repo();
        let repo3 = dir3.path();
        let base3 = git(repo3, &["rev-parse", "refs/heads/main"]);
        let oid3 = make_branch_commit(repo3, "skip-green", "sg.txt", "sg\n", &base3);
        let registry_skip = Arc::new(LandQueueRegistry::with_policy_verifier(
            LandQueueConfig {
                narrowed_green_ref_policy: NarrowedGreenRefPolicy::SkipGreenRef,
                ..LandQueueConfig::default()
            },
            Arc::new(|_, _, _, _| Ok(ScratchVerifyOutcome::NarrowedPassed)),
        ));
        let out3 = registry_skip
            .submit(app_request(repo3, "skip-green", "main", &oid3))
            .expect("SkipGreenRef must land");
        let full_green3 = git_captured(
            repo3,
            &["rev-parse", "--verify", "refs/gitpulse/green/main"],
        )
        .unwrap();
        assert!(
            !full_green3.success,
            "SkipGreenRef must not advance refs/gitpulse/green/main"
        );
        let note3 = out3
            .green_ref_note
            .as_deref()
            .expect("SkipGreenRef must populate green_ref_note");
        assert!(
            note3.contains("passed-affected") && note3.contains("refs/gitpulse/green/main"),
            "unexpected green_ref_note: {note3}"
        );
    }

    #[test]
    fn verify_in_scratch_default_accepts_narrowed_and_advances_green_ref_in_bisection_fallback() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let oid1 = make_branch_commit(repo, "solo-narrow-1", "sn1.txt", "one\n", &base);
        let oid2 = make_branch_commit(repo, "solo-narrow-2", "sn2.txt", "two\n", &base);

        let gate: BatchUpdateGate = Arc::new(|ctx| {
            if ctx.member_count > 1 {
                BatchUpdateDecision::RejectHook("force bisection fallback".into())
            } else {
                BatchUpdateDecision::Allow
            }
        });
        let verifier: PolicyScratchVerifier =
            Arc::new(|_scratch, _candidate, policy, _manifest| {
                assert_eq!(policy, ScratchVerificationPolicy::AcceptNarrowed);
                Ok(ScratchVerifyOutcome::NarrowedPassed)
            });

        let registry = Arc::new(LandQueueRegistry::with_batch_gate_and_policy_verifier(
            LandQueueConfig {
                window: Duration::from_millis(80),
                ..LandQueueConfig::default()
            },
            gate,
            verifier,
        ));

        let req1 = app_request(repo, "solo-narrow-1", "main", &oid1);
        let req2 = app_request(repo, "solo-narrow-2", "main", &oid2);

        let outcomes = registry.submit_batch(vec![req1, req2]);
        let mut any_cache_hit = false;
        let mut fresh_landed_oid = None;
        let mut landed_oids = Vec::new();
        for res in &outcomes {
            let ok = res
                .as_ref()
                .expect("bisection fallback narrowed pass must land under AcceptNarrowed");
            assert!(ok.telemetry.solo_fallback);
            assert!(ok.telemetry.bisection_depth >= 1);
            if ok.telemetry.tree_verify_cache_hits > 0 {
                any_cache_hit = true;
            } else {
                fresh_landed_oid = Some(ok.landed_oid.clone());
            }
            let note = ok
                .green_ref_note
                .as_deref()
                .expect("solo fallback narrowed pass must populate green_ref_note");
            assert!(
                note.contains("passed-affected") && note.contains("refs/gitpulse/green/main"),
                "unexpected green_ref_note: {note}"
            );
            assert!(ok.would_refuse.is_none());
            landed_oids.push(ok.landed_oid.clone());
        }
        let main_tip = git(repo, &["rev-parse", "refs/heads/main"]);
        assert!(
            landed_oids.contains(&main_tip),
            "main tip {main_tip} must be one of landed_oids {landed_oids:?}"
        );
        assert!(
            any_cache_hit,
            "second bisected solo lane rebuilds the combined tree and must hit the pre-verify cache"
        );
        // The first solo lane ran fresh NarrowedPassed (advancing green ref);
        // the second solo lane hit the cached NarrowedPassed entry from the
        // rejected 2-member batch and must NOT advance refs/gitpulse/green/main.
        assert_eq!(
            git(repo, &["rev-parse", "refs/gitpulse/green/main"]),
            fresh_landed_oid.expect("first solo lane must run fresh verification"),
            "cached NarrowedPassed must not advance refs/gitpulse/green/main past fresh verified tip"
        );
    }

    #[test]
    fn verify_in_scratch_require_full_suite_skips_narrowed_manifest_and_uses_fail_closed_direct() {
        let dir = init_repo();
        let repo = dir.path();
        std::fs::create_dir_all(repo.join(".waylode")).unwrap();
        std::fs::write(
            repo.join(".waylode/ci.toml"),
            r#"
[land_queue]
scratch_verification_policy = "accept_narrowed"

[land_queue.target_branch_policies]
main = "require_full_suite"
"#,
        )
        .unwrap();
        crate::test_support::trust_repo(repo);

        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let oid = make_branch_commit(repo, "strict-main", "sm.txt", "strict\n", &base);

        let registry = Arc::new(LandQueueRegistry::with_policy_verifier(
            LandQueueConfig::default(),
            Arc::new(|_scratch, _candidate, policy, manifest| {
                assert_eq!(policy, ScratchVerificationPolicy::RequireFullSuite);
                let m = manifest.expect("RequireFullSuite must pass fail-closed manifest");
                assert!(
                    m.affected.fail_closed,
                    "RequireFullSuite must pass fail_closed manifest directly"
                );
                assert!(
                    m.seeds.is_empty(),
                    "RequireFullSuite must skip pre_resolve_affected_manifest diff seeding"
                );
                Ok(ScratchVerifyOutcome::FullSuitePassed)
            }),
        ));

        let mut req = app_request(repo, "strict-main", "main", &oid);
        req.verify_in_scratch = true;
        let outcome = registry
            .submit(req)
            .expect("full suite pass under RequireFullSuite must land");
        assert_eq!(
            git(repo, &["rev-parse", "refs/gitpulse/green/main"]),
            outcome.landed_oid,
            "FullSuitePassed must advance refs/gitpulse/green/main"
        );
    }

    #[test]
    fn resolve_verification_policy_honors_precedence_and_fails_closed_when_untrusted() {
        use crate::procguard::LockedSpawn;
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        // Not test_support::git_in: that trusts the repository, and this test
        // needs it untrusted.
        let mut init = std::process::Command::new("git");
        init.args(["init", "-q", "-b", "main"]).current_dir(repo);
        crate::test_support::pin_git(&mut init);
        let init = init.status_locked().expect("git init");
        assert!(init.success());

        let default_cfg = LandQueueConfig::default();
        // Without .waylode/ci.toml, default policy applies.
        assert_eq!(
            default_cfg.resolve_verification_policy(repo, "main"),
            ScratchVerificationPolicy::AcceptNarrowed
        );

        // Add .waylode/ci.toml while repo is NOT trusted: must fail closed to RequireFullSuite
        // so an untrusted repo cannot weaken verification policy.
        std::fs::create_dir_all(repo.join(".waylode")).unwrap();
        std::fs::write(
            repo.join(".waylode/ci.toml"),
            r#"
[land_queue]
scratch_verification_policy = "accept_narrowed"

[land_queue.target_branch_policies]
main = "require_full_suite"
"release/1.0" = "promote_to_full_suite"
"#,
        )
        .unwrap();

        assert_eq!(
            default_cfg.resolve_verification_policy(repo, "feature/x"),
            ScratchVerificationPolicy::RequireFullSuite,
            "untrusted repo with .waylode/ci.toml must fail closed to RequireFullSuite"
        );

        // Trust the repo: .waylode/ci.toml branch overrides and section default now apply.
        crate::test_support::trust_repo(repo);
        assert_eq!(
            default_cfg.resolve_verification_policy(repo, "main"),
            ScratchVerificationPolicy::RequireFullSuite
        );
        assert_eq!(
            default_cfg.resolve_verification_policy(repo, "release/1.0"),
            ScratchVerificationPolicy::PromoteToFullSuite
        );
        assert_eq!(
            default_cfg.resolve_verification_policy(repo, "feature/x"),
            ScratchVerificationPolicy::AcceptNarrowed
        );

        // Explicit LandQueueConfig.target_branch_policies takes precedence over .waylode/ci.toml.
        let mut override_cfg = LandQueueConfig::default();
        override_cfg
            .target_branch_policies
            .insert("main".into(), ScratchVerificationPolicy::PromoteToFullSuite);
        assert_eq!(
            override_cfg.resolve_verification_policy(repo, "main"),
            ScratchVerificationPolicy::PromoteToFullSuite
        );
    }

    fn setup_conflict_proposal_fixture(
        repo: &Path,
    ) -> (
        String,
        String,
        crate::engine::land_proposals::ProposalSummary,
        crate::diff::conflict_session::ResolvedProposalTree,
    ) {
        use crate::diff::conflict_session::{
            build_resolved_proposal_tree, BuildProposalTreeRequest, ProposalFileResolution,
            ProposalResolutionChoice,
        };
        use crate::engine::land_proposals::{
            create_proposal, CreateProposalRequest, ProposedFileInput,
        };

        std::fs::write(repo.join("shared.txt"), "line1\nbase\nline3\n").unwrap();
        git(repo, &["add", "shared.txt"]);
        git(repo, &["commit", "-m", "base shared"]);
        let base_oid = git(repo, &["rev-parse", "refs/heads/main"]);

        let feat_oid = make_branch_commit(
            repo,
            "feat/proposal",
            "shared.txt",
            "line1\ntheirs\nline3\n",
            &base_oid,
        );
        std::fs::write(repo.join("shared.txt"), "line1\nours\nline3\n").unwrap();
        git(repo, &["add", "shared.txt"]);
        git(repo, &["commit", "-m", "main shared"]);
        let main_oid = git(repo, &["rev-parse", "refs/heads/main"]);

        let summary = create_proposal(
            repo,
            &CreateProposalRequest {
                branch: "main".to_string(),
                tip_oid: main_oid.clone(),
                source_commit_oid: feat_oid.clone(),
                resolver: "test-model".to_string(),
                requested_by: "tester".to_string(),
                files: vec![ProposedFileInput {
                    path: "shared.txt".to_string(),
                    mode: "100644".to_string(),
                    bytes: b"line1\nmerged-by-proposal\nline3\n".to_vec(),
                }],
                expected_old_oid: None,
            },
        )
        .expect("create_proposal");

        let built = build_resolved_proposal_tree(
            repo.to_str().unwrap(),
            &BuildProposalTreeRequest {
                proposal_ref: summary.ref_name.clone(),
                expected_proposal_commit_oid: Some(summary.proposal_commit_oid.clone()),
                target_tip_oid: Some(main_oid.clone()),
                resolutions: vec![ProposalFileResolution {
                    file_path: "shared.txt".to_string(),
                    revision: None,
                    choice: ProposalResolutionChoice::AcceptProposal,
                }],
            },
        )
        .expect("build_resolved_proposal_tree");

        (main_oid, feat_oid, summary, built)
    }

    #[test]
    fn resolved_proposal_passes_scratch_and_decide_land_advances_branch_and_green_ref_and_drops_proposal(
    ) {
        use crate::engine::land_proposals::{FileResolutionVerdict, LandAnswer};

        let dir = init_repo();
        let repo = dir.path();
        let (main_oid, feat_oid, summary, built) = setup_conflict_proposal_fixture(repo);

        let registry = LandQueueRegistry::with_verifier(
            LandQueueConfig::default(),
            Arc::new(|scratch, _candidate| {
                let content = std::fs::read_to_string(scratch.join("shared.txt"))
                    .map_err(|e| e.to_string())?;
                assert_eq!(content, "line1\nmerged-by-proposal\nline3\n");
                Ok(())
            }),
        );

        let answer = LandAnswer {
            files: built
                .keys
                .iter()
                .cloned()
                .map(|k| FileResolutionVerdict::proposed_by_model(k, None, None))
                .collect(),
        };

        let outcome = registry
            .land_resolved_proposal(ResolvedProposalLandRequest {
                repo: repo.to_path_buf(),
                proposal_ref: summary.ref_name.clone(),
                target_branch: "main".to_string(),
                expected_proposal_commit_oid: Some(summary.proposal_commit_oid.clone()),
                expected_target_tip_oid: main_oid.clone(),
                tree_oid: built.tree_oid.clone(),
                answer,
                resolver: "test-model".to_string(),
                requested_by: "tester".to_string(),
                commit_message: None,
                session: None,
                resolver_session: None,
                cancel: None,
                route: app_route(),
            })
            .expect("resolved proposal must land");

        assert!(outcome.green_ref_advanced);
        assert!(outcome.proposal_dropped);
        assert!(outcome.proposes);
        assert_eq!(outcome.verified_tree_oid, built.tree_oid);
        assert_eq!(
            git(repo, &["rev-parse", "refs/heads/main"]),
            outcome.landed_oid
        );
        assert_eq!(
            git(repo, &["rev-parse", "refs/gitpulse/green/main"]),
            outcome.landed_oid
        );
        let proposal_check =
            git_captured(repo, &["rev-parse", "--verify", &summary.ref_name]).unwrap();
        assert!(
            !proposal_check.success,
            "proposal ref must be removed after CAS land"
        );
        let parents = git(repo, &["show", "-s", "--format=%P", &outcome.landed_oid]);
        assert_eq!(parents, format!("{main_oid} {feat_oid}"));
        let body = git(repo, &["show", "-s", "--format=%B", &outcome.landed_oid]);
        assert!(body.contains("Resolver: test-model"), "{body}");
        assert!(body.contains("Requested-By: tester"), "{body}");
    }

    /// A resolved proposal is committed without running hooks, so it is refused
    /// where a commit hook is set up, and nothing is written.
    #[cfg(unix)]
    #[test]
    fn a_resolved_proposal_does_not_land_past_a_commit_hook() {
        use crate::engine::land_proposals::{FileResolutionVerdict, LandAnswer};
        use std::os::unix::fs::PermissionsExt;

        let dir = init_repo();
        let repo = dir.path();
        let (main_oid, _feat_oid, summary, built) = setup_conflict_proposal_fixture(repo);
        let hook = repo.join(".git/hooks/commit-msg");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();

        let registry = LandQueueRegistry::with_verifier(
            LandQueueConfig::default(),
            Arc::new(|_scratch, _candidate| Ok(())),
        );
        let refused = registry
            .land_resolved_proposal(ResolvedProposalLandRequest {
                repo: repo.to_path_buf(),
                proposal_ref: summary.ref_name.clone(),
                target_branch: "main".to_string(),
                expected_proposal_commit_oid: Some(summary.proposal_commit_oid.clone()),
                expected_target_tip_oid: main_oid.clone(),
                tree_oid: built.tree_oid.clone(),
                answer: LandAnswer {
                    files: built
                        .keys
                        .iter()
                        .cloned()
                        .map(|k| FileResolutionVerdict::proposed_by_model(k, None, None))
                        .collect(),
                },
                resolver: "test-model".to_string(),
                requested_by: "tester".to_string(),
                commit_message: None,
                session: None,
                resolver_session: None,
                route: app_route(),
                cancel: None,
            })
            .unwrap_err();

        assert!(
            matches!(&refused, LandError::CommitHooks { hooks } if hooks.iter().any(|h| h.contains("commit-msg"))),
            "{refused:?}"
        );
        assert_eq!(git(repo, &["rev-parse", "refs/heads/main"]), main_oid);
        assert_eq!(
            git(repo, &["rev-parse", &summary.ref_name]),
            summary.proposal_commit_oid,
            "the proposal stays"
        );
    }

    #[test]
    fn resolved_proposal_blocks_on_failing_scratch_held_verdict_or_moved_tip() {
        use crate::engine::land_proposals::{FileResolutionVerdict, LandAnswer, ResolutionOrigin};

        let dir = init_repo();
        let repo = dir.path();
        let (main_oid, _feat_oid, summary, built) = setup_conflict_proposal_fixture(repo);

        // 1. Failing scratch check blocks landing and leaves all refs unchanged.
        let failing_registry = LandQueueRegistry::with_verifier(
            LandQueueConfig::default(),
            Arc::new(|_scratch, _candidate| Err("unit test suite failed".to_string())),
        );
        let ok_answer = LandAnswer {
            files: built
                .keys
                .iter()
                .cloned()
                .map(|k| FileResolutionVerdict::proposed_by_model(k, None, None))
                .collect(),
        };
        let fail_err = failing_registry
            .land_resolved_proposal(ResolvedProposalLandRequest {
                repo: repo.to_path_buf(),
                proposal_ref: summary.ref_name.clone(),
                target_branch: "main".to_string(),
                expected_proposal_commit_oid: Some(summary.proposal_commit_oid.clone()),
                expected_target_tip_oid: main_oid.clone(),
                tree_oid: built.tree_oid.clone(),
                answer: ok_answer.clone(),
                resolver: "test-model".to_string(),
                requested_by: "tester".to_string(),
                commit_message: None,
                session: None,
                resolver_session: None,
                cancel: None,
                route: app_route(),
            })
            .expect_err("failing scratch check must block landing");
        assert!(
            fail_err.to_string().contains("unit test suite failed"),
            "{fail_err}"
        );
        assert_eq!(git(repo, &["rev-parse", "refs/heads/main"]), main_oid);
        assert!(
            !git_captured(repo, &["rev-parse", "--verify", "refs/gitpulse/green/main"])
                .unwrap()
                .success
        );
        assert!(
            git_captured(repo, &["rev-parse", "--verify", &summary.ref_name])
                .unwrap()
                .success
        );

        // 2. Held file verdict blocks landing even when scratch verifier passes.
        let passing_registry = LandQueueRegistry::with_verifier(
            LandQueueConfig::default(),
            Arc::new(|_scratch, _candidate| Ok(())),
        );
        let held_answer = LandAnswer {
            files: built
                .keys
                .iter()
                .cloned()
                .map(|k| {
                    FileResolutionVerdict::held(
                        k,
                        ResolutionOrigin::Model,
                        "dual-model disagreement",
                    )
                })
                .collect(),
        };
        let held_err = passing_registry
            .land_resolved_proposal(ResolvedProposalLandRequest {
                repo: repo.to_path_buf(),
                proposal_ref: summary.ref_name.clone(),
                target_branch: "main".to_string(),
                expected_proposal_commit_oid: Some(summary.proposal_commit_oid.clone()),
                expected_target_tip_oid: main_oid.clone(),
                tree_oid: built.tree_oid.clone(),
                answer: held_answer,
                resolver: "test-model".to_string(),
                requested_by: "tester".to_string(),
                commit_message: None,
                session: None,
                resolver_session: None,
                cancel: None,
                route: app_route(),
            })
            .expect_err("held file verdict must block landing");
        assert!(
            held_err.to_string().contains("dual-model disagreement"),
            "{held_err}"
        );
        assert_eq!(git(repo, &["rev-parse", "refs/heads/main"]), main_oid);
        assert!(
            !git_captured(repo, &["rev-parse", "--verify", "refs/gitpulse/green/main"])
                .unwrap()
                .success
        );
        assert!(
            git_captured(repo, &["rev-parse", "--verify", &summary.ref_name])
                .unwrap()
                .success
        );

        // 3. Moved target tip blocks landing with CAS drift and leaves refs unchanged.
        std::fs::write(repo.join("unrelated.txt"), "advanced\n").unwrap();
        git(repo, &["add", "unrelated.txt"]);
        git(repo, &["commit", "-m", "advance main"]);
        let moved_main_oid = git(repo, &["rev-parse", "refs/heads/main"]);
        assert_ne!(moved_main_oid, main_oid);

        let cas_err = passing_registry
            .land_resolved_proposal(ResolvedProposalLandRequest {
                repo: repo.to_path_buf(),
                proposal_ref: summary.ref_name.clone(),
                target_branch: "main".to_string(),
                expected_proposal_commit_oid: Some(summary.proposal_commit_oid.clone()),
                expected_target_tip_oid: main_oid.clone(),
                tree_oid: built.tree_oid.clone(),
                answer: ok_answer,
                resolver: "test-model".to_string(),
                requested_by: "tester".to_string(),
                commit_message: None,
                session: None,
                resolver_session: None,
                cancel: None,
                route: app_route(),
            })
            .expect_err("moved target tip must block landing");
        assert!(cas_err.to_string().contains("moved from"), "{cas_err}");
        assert_eq!(git(repo, &["rev-parse", "refs/heads/main"]), moved_main_oid);
        assert!(
            !git_captured(repo, &["rev-parse", "--verify", "refs/gitpulse/green/main"])
                .unwrap()
                .success
        );
        assert!(
            git_captured(repo, &["rev-parse", "--verify", &summary.ref_name])
                .unwrap()
                .success
        );
    }

    #[test]
    fn resolved_proposal_records_provenance_trailers_and_enriched_session_note() {
        use crate::engine::git_writer::{CommitSessionContext, PROVENANCE_TRAILERS_CONFIG_KEY};
        use crate::engine::land_proposals::{FileResolutionVerdict, LandAnswer};
        use crate::engine::provenance::{
            read_session_note, read_verification_note, write_session_note, write_verification_note,
            SessionEpisodeNote, VerificationNote,
        };

        let dir = init_repo();
        let repo = dir.path();
        let (main_oid, feat_oid, summary, built) = setup_conflict_proposal_fixture(repo);

        // Opt in to plain-Git provenance trailers on this repo.
        git(repo, &["config", PROVENANCE_TRAILERS_CONFIG_KEY, "true"]);

        // Source commit carries both a SessionEpisodeNote and a VerificationNote.
        let repo_str = repo.to_string_lossy().to_string();
        write_session_note(
            &repo_str,
            &feat_oid,
            &SessionEpisodeNote {
                session_id: "source-agent-sess".into(),
                actor_kind: "claude".into(),
                transcript_path: Some("/tmp/source.jsonl".into()),
                created_at: 1_788_000_000,
                summary: Some("implement feature".into()),
                attribution: Some("recorded".into()),
                window_ms: None,
            },
        )
        .expect("write source session note");
        write_verification_note(
            &repo_str,
            &feat_oid,
            &VerificationNote {
                verdict: "passed".into(),
                verified_at: 1_788_000_000,
                checked_by: "ci.local".into(),
                task_id: None,
                details: None,
                tree_oid: None,
            },
        )
        .expect("write source verification note");

        let registry = LandQueueRegistry::with_verifier(
            LandQueueConfig::default(),
            Arc::new(|_scratch, _candidate| Ok(())),
        );
        let answer = LandAnswer {
            files: built
                .keys
                .iter()
                .cloned()
                .map(|k| FileResolutionVerdict::proposed_by_model(k, None, None))
                .collect(),
        };

        let outcome = registry
            .land_resolved_proposal(ResolvedProposalLandRequest {
                repo: repo.to_path_buf(),
                proposal_ref: summary.ref_name.clone(),
                target_branch: "main".to_string(),
                expected_proposal_commit_oid: Some(summary.proposal_commit_oid.clone()),
                expected_target_tip_oid: main_oid,
                tree_oid: built.tree_oid,
                answer,
                resolver: "resolver-bot".to_string(),
                requested_by: "developer".to_string(),
                commit_message: None,
                session: None,
                resolver_session: Some(CommitSessionContext::new("resolver-sess-9", "codex")),
                cancel: None,
                route: app_route(),
            })
            .expect("resolved proposal must land");

        // Opt-in provenance trailers are appended alongside Resolver / Requested-By.
        let body = git(repo, &["show", "-s", "--format=%B", &outcome.landed_oid]);
        assert!(body.contains("Resolver: resolver-bot"), "{body}");
        assert!(body.contains("Requested-By: developer"), "{body}");
        assert!(
            body.contains("Waylode-Session: source-agent-sess"),
            "expected Waylode-Session trailer in landed commit:\n{body}"
        );
        assert!(
            body.contains("Waylode-Actor: claude"),
            "expected Waylode-Actor trailer in landed commit:\n{body}"
        );

        // SessionEpisodeNote is written via publish_attempt with dual source + resolver lineage.
        let landed_note = read_session_note(&repo_str, &outcome.landed_oid)
            .expect("read landed session note")
            .expect("landed commit must carry a SessionEpisodeNote");
        assert_eq!(landed_note.session_id, "source-agent-sess");
        assert_eq!(landed_note.actor_kind, "claude");
        assert_eq!(landed_note.attribution.as_deref(), Some("recorded"));
        let note_summary = landed_note.summary.as_deref().unwrap_or("");
        assert!(
            note_summary.contains("implement feature"),
            "expected source summary preserved: {note_summary}"
        );
        assert!(
            note_summary.contains("resolver-bot") && note_summary.contains("resolver-sess-9"),
            "expected resolver lineage in note summary: {note_summary}"
        );

        // VerificationNote must NEVER be copied across conflict-resolved landings.
        assert!(
            read_verification_note(&repo_str, &outcome.landed_oid)
                .expect("read landed verification note")
                .is_none(),
            "VerificationNote must never be copied across conflict-resolved landings"
        );
    }

    #[test]
    fn land_request_new_defaults_verify_in_scratch_to_true() {
        let req = app_request("/tmp/repo", "feat", "main", "0".repeat(40));
        assert!(req.verify_in_scratch);
    }

    #[test]
    fn unverified_landing_on_protected_branches_is_rejected_without_moving_ref() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let oid = make_branch_commit(repo, "lane-unverified", "u.txt", "u\n", &base);

        let registry = Arc::new(LandQueueRegistry::new(LandQueueConfig::default()));

        // 1. Default protected branch `main` refuses verify_in_scratch = false.
        let mut req = app_request(repo, "lane-unverified", "main", &oid);
        req.verify_in_scratch = false;
        let err = registry
            .submit(req)
            .expect_err("unverified landing on main must be rejected");
        assert!(
            matches!(err, LandError::Rejected { .. }),
            "expected Rejected, got {err:?}"
        );
        assert_eq!(git(repo, &["rev-parse", "refs/heads/main"]), base);
        assert!(would_refuse_events(repo).is_empty());

        // 2. Branch protected by .waylode/ci.toml [land_queue].protected_branches
        //    and [land_queue.branches] refuses verify_in_scratch = false.
        git(repo, &["branch", "release/2.0", &base]);
        git(repo, &["branch", "qa", &base]);
        std::fs::create_dir_all(repo.join(".waylode")).unwrap();
        std::fs::write(
            repo.join(".waylode/ci.toml"),
            r#"
[land_queue]
protected_branches = ["release/*"]

[land_queue.branches]
qa = "require_full_suite"
"#,
        )
        .unwrap();

        let mut req_rel = app_request(repo, "lane-unverified", "release/2.0", &oid);
        req_rel.verify_in_scratch = false;
        assert!(matches!(
            registry.submit(req_rel),
            Err(LandError::Rejected { .. })
        ));
        assert_eq!(git(repo, &["rev-parse", "refs/heads/release/2.0"]), base);

        let mut req_qa = app_request(repo, "lane-unverified", "qa", &oid);
        req_qa.verify_in_scratch = false;
        assert!(matches!(
            registry.submit(req_qa),
            Err(LandError::Rejected { .. })
        ));
        assert_eq!(git(repo, &["rev-parse", "refs/heads/qa"]), base);

        // 3. Invalid .waylode/ci.toml fails closed even for a non-default branch.
        git(repo, &["branch", "scratch/topic", &base]);
        std::fs::write(
            repo.join(".waylode/ci.toml"),
            "[land_queue]\nunknown_key = \"bad\"\n",
        )
        .unwrap();
        let mut req_bad_toml = app_request(repo, "lane-unverified", "scratch/topic", &oid);
        req_bad_toml.verify_in_scratch = false;
        assert!(matches!(
            registry.submit(req_bad_toml),
            Err(LandError::Rejected { .. })
        ));
        assert_eq!(git(repo, &["rev-parse", "refs/heads/scratch/topic"]), base);

        // 4. Untrusted repo with .waylode/ci.toml also fails closed.
        std::fs::write(
            repo.join(".waylode/ci.toml"),
            "[land_queue]\nprotected_branches = [\"release/*\"]\n",
        )
        .unwrap();
        crate::repository_trust::revoke(repo.to_str().unwrap()).expect("revoke trust");
        let mut req_untrusted = app_request(repo, "lane-unverified", "scratch/topic", &oid);
        req_untrusted.verify_in_scratch = false;
        assert!(matches!(
            registry.submit(req_untrusted),
            Err(LandError::Rejected { .. })
        ));
        crate::test_support::trust_repo(repo);
        assert_eq!(git(repo, &["rev-parse", "refs/heads/scratch/topic"]), base);
    }

    #[test]
    fn bisect_eight_lane_batch_isolates_single_failing_lane_in_fifo_order() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);

        let mut requests = Vec::new();
        for i in 0..8usize {
            let branch = format!("lane-{i}");
            let file = if i == 5 {
                "broken.txt".to_string()
            } else {
                format!("clean-{i}.txt")
            };
            let oid = make_branch_commit(repo, &branch, &file, &format!("v{i}\n"), &base);
            let mut req = app_request(repo, branch, "main", oid);
            req.squash = true;
            requests.push(req);
        }

        let verify_calls = Arc::new(AtomicU64::new(0));
        let calls_clone = Arc::clone(&verify_calls);
        let verifier: ScratchVerifier = Arc::new(move |scratch, _| {
            calls_clone.fetch_add(1, Ordering::SeqCst);
            if scratch.join("broken.txt").exists() {
                Err("broken.txt failed test suite".into())
            } else {
                Ok(())
            }
        });

        let registry = Arc::new(LandQueueRegistry::with_verifier(
            LandQueueConfig::default(),
            verifier,
        ));
        let outcomes = registry.submit_batch(requests);
        assert_eq!(outcomes.len(), 8);

        for (i, res) in outcomes.iter().enumerate() {
            if i == 5 {
                match res {
                    Err(LandError::Failed { message }) => {
                        assert!(
                            message.contains("broken.txt failed test suite"),
                            "{message}"
                        );
                    }
                    other => panic!("expected lane 5 verification failure, got {other:?}"),
                }
            } else {
                assert!(res.is_ok(), "clean lane {i} must land, got {res:?}");
            }
        }

        let total_calls = verify_calls.load(Ordering::SeqCst);
        assert!(
            total_calls < 8,
            "expected fewer than 8 verifier calls for 8-lane bisection, got {total_calls}"
        );

        // Verify strict FIFO commit order on main for the 7 clean lanes.
        let log_subjects = git(
            repo,
            &["log", "--reverse", "--format=%s", &format!("{base}..main")],
        );
        let expected: Vec<String> = [0, 1, 2, 3, 4, 6, 7]
            .iter()
            .map(|i| format!("Merge branch 'lane-{i}' (squashed)"))
            .collect();
        let actual: Vec<String> = log_subjects.lines().map(|s| s.to_string()).collect();
        assert_eq!(
            actual, expected,
            "clean lanes must land in strict FIFO order"
        );

        // Green ref advanced to final main tip.
        assert_eq!(
            git(repo, &["rev-parse", "refs/gitpulse/green/main"]),
            git(repo, &["rev-parse", "refs/heads/main"])
        );
    }

    #[test]
    fn bisect_four_lane_batch_uses_fewer_than_n_verifier_calls() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);

        let mut requests = Vec::new();
        for i in 0..4usize {
            let branch = format!("b4-{i}");
            let file = if i == 3 {
                "bad4.txt".to_string()
            } else {
                format!("ok4-{i}.txt")
            };
            let oid = make_branch_commit(repo, &branch, &file, &format!("v{i}\n"), &base);
            let mut req = app_request(repo, branch, "main", oid);
            req.squash = true;
            requests.push(req);
        }

        let verify_calls = Arc::new(AtomicU64::new(0));
        let calls_clone = Arc::clone(&verify_calls);
        let verifier: ScratchVerifier = Arc::new(move |scratch, _| {
            calls_clone.fetch_add(1, Ordering::SeqCst);
            if scratch.join("bad4.txt").exists() {
                Err("bad4 failed".into())
            } else {
                Ok(())
            }
        });

        let registry = Arc::new(LandQueueRegistry::with_verifier(
            LandQueueConfig {
                // One scratch slot, so bisection is sequential: the second half
                // is checked on top of the first and reuses the failed tree.
                // The parallel cost has its own bound in
                // `four_branch_batch_bisection_isolates_single_verify_failure_and_lands_three_clean`.
                scratch_pool_capacity: 1,
                ..LandQueueConfig::default()
            },
            verifier,
        ));
        let outcomes = registry.submit_batch(requests);
        assert!(outcomes[0].is_ok(), "{:?}", outcomes[0]);
        assert!(outcomes[1].is_ok(), "{:?}", outcomes[1]);
        assert!(outcomes[2].is_ok(), "{:?}", outcomes[2]);
        assert!(matches!(outcomes[3], Err(LandError::Failed { .. })));
        let total_calls = verify_calls.load(Ordering::SeqCst);
        assert!(
            total_calls < 4,
            "expected fewer than 4 verifier calls for 4-lane bisection, got {total_calls}"
        );
    }

    #[test]
    fn bisect_pairwise_interaction_failure_lands_earlier_lane_and_fails_later_after_rebase() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);

        // Four lanes: A and C each pass alone, but fail when both a.txt and c.txt
        // are present together. B and D are clean.
        let oid_a = make_branch_commit(repo, "pair-a", "a.txt", "a\n", &base);
        let oid_b = make_branch_commit(repo, "pair-b", "b.txt", "b\n", &base);
        let oid_c = make_branch_commit(repo, "pair-c", "c.txt", "c\n", &base);
        let oid_d = make_branch_commit(repo, "pair-d", "d.txt", "d\n", &base);

        let verifier: ScratchVerifier = Arc::new(|scratch, _| {
            if scratch.join("a.txt").exists() && scratch.join("c.txt").exists() {
                Err("pairwise incompatibility between a.txt and c.txt".into())
            } else {
                Ok(())
            }
        });

        let registry = Arc::new(LandQueueRegistry::with_verifier(
            LandQueueConfig::default(),
            verifier,
        ));

        let mut reqs = vec![
            app_request(repo, "pair-a", "main", oid_a),
            app_request(repo, "pair-b", "main", oid_b),
            app_request(repo, "pair-c", "main", oid_c),
            app_request(repo, "pair-d", "main", oid_d),
        ];
        for r in &mut reqs {
            r.squash = true;
        }

        let outcomes = registry.submit_batch(reqs);
        assert!(outcomes[0].is_ok(), "pair-a must land: {:?}", outcomes[0]);
        assert!(outcomes[1].is_ok(), "pair-b must land: {:?}", outcomes[1]);
        match &outcomes[2] {
            Err(LandError::Failed { message }) => {
                assert!(message.contains("pairwise incompatibility"), "{message}");
            }
            other => panic!("pair-c must fail after rebasing on pair-a, got {other:?}"),
        }
        assert!(outcomes[3].is_ok(), "pair-d must land: {:?}", outcomes[3]);

        let tree_files = git(repo, &["ls-tree", "-r", "--name-only", "refs/heads/main"]);
        assert!(tree_files.contains("a.txt"));
        assert!(tree_files.contains("b.txt"));
        assert!(!tree_files.contains("c.txt"));
        assert!(tree_files.contains("d.txt"));
    }

    /// The earlier lane wins even when its half has to split first: pair-a sits
    /// in the failing left half and is incompatible with pair-c in the passing
    /// right half, which must not publish before pair-a is settled.
    #[test]
    fn bisect_failing_left_half_keeps_priority_over_conflicting_right_half() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let reqs = [
            ("pair-a", "a.txt"),
            ("culprit", "bad.txt"),
            ("pair-c", "c.txt"),
            ("clean-d", "d.txt"),
        ]
        .map(|(branch, file)| {
            let oid = make_branch_commit(repo, branch, file, "x\n", &base);
            app_request(repo, branch, "main", oid)
        })
        .to_vec();

        let verifier: ScratchVerifier = Arc::new(|scratch, _| {
            let has = |file: &str| scratch.join(file).exists();
            if has("bad.txt") {
                Err("bad.txt failed".into())
            } else if has("a.txt") && has("c.txt") {
                Err("a.txt and c.txt are incompatible".into())
            } else {
                Ok(())
            }
        });
        let registry = on_an_idle_host(LandQueueRegistry::with_verifier(
            LandQueueConfig::default(),
            verifier,
        ));

        let outcomes = registry.submit_batch(reqs);
        assert!(
            registry.parallel_bisect_runs() >= 1,
            "the halves must be checked in parallel: {outcomes:?}"
        );
        assert!(outcomes[0].is_ok(), "pair-a must land: {:?}", outcomes[0]);
        assert!(
            matches!(&outcomes[1], Err(LandError::Failed { message }) if message.contains("bad.txt failed")),
            "{:?}",
            outcomes[1]
        );
        assert!(
            matches!(&outcomes[2], Err(LandError::Failed { message }) if message.contains("incompatible")),
            "pair-c was submitted after pair-a and must lose: {:?}",
            outcomes[2]
        );
        assert!(outcomes[3].is_ok(), "clean-d must land: {:?}", outcomes[3]);
    }

    /// Longest any lane may take to get an outcome in the tests below. Spent only
    /// when a lane is stuck, so a stuck lane fails its test, not the suite.
    const SETTLE_LIMIT: Duration = Duration::from_secs(60);

    /// Runs `body` on its own thread and fails if it takes over [`SETTLE_LIMIT`].
    fn within_limit<T: Send + 'static>(what: &str, body: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(body());
        });
        rx.recv_timeout(SETTLE_LIMIT)
            .unwrap_or_else(|err| panic!("{what} got no answer within {SETTLE_LIMIT:?}: {err}"))
    }

    /// Reports an idle host with free disk, so whether halves are checked in
    /// parallel does not depend on the machine running the test.
    fn on_an_idle_host(registry: LandQueueRegistry) -> Arc<LandQueueRegistry> {
        let idle = || crate::sysload::Shed {
            background: false,
            reactive: false,
            cause: None,
        };
        Arc::new(
            registry
                .with_shed_override(idle)
                .with_free_space(|_| crate::sysload::Reading::Value(u64::MAX)),
        )
    }

    fn submit_batch_within_limit(
        registry: &Arc<LandQueueRegistry>,
        reqs: Vec<LandRequest>,
    ) -> Vec<Result<LandOutcome, LandError>> {
        let registry = Arc::clone(registry);
        within_limit("the batch", move || registry.submit_batch(reqs))
    }

    /// `n` lanes, each adding `lane-<i>.txt`, that can be landed on any number of
    /// target branches made with [`LaneSet::land`].
    struct LaneSet {
        dir: tempfile::TempDir,
        base: String,
        oids: Vec<String>,
    }

    impl LaneSet {
        fn new(n: usize) -> Self {
            let dir = init_repo();
            let base = git(dir.path(), &["rev-parse", "refs/heads/main"]);
            let oids = (0..n)
                .map(|i| {
                    let (branch, file) = (format!("lane-{i}"), format!("lane-{i}.txt"));
                    make_branch_commit(dir.path(), &branch, &file, "x\n", &base)
                })
                .collect();
            Self { dir, base, oids }
        }

        /// Creates `target` at the base and one request per lane for it.
        fn requests(&self, target: &str) -> Vec<LandRequest> {
            git(self.dir.path(), &["branch", target, &self.base]);
            let request = |(i, oid): (usize, &String)| {
                app_request(self.dir.path(), format!("lane-{i}"), target, oid)
            };
            self.oids.iter().enumerate().map(request).collect()
        }

        /// Lanes on `target`, in the order they landed.
        fn landed(&self, target: &str) -> Vec<usize> {
            let range = format!("{}..{target}", self.base);
            let log = git(
                self.dir.path(),
                &[
                    "log",
                    "--reverse",
                    "--first-parent",
                    "-m",
                    "--name-only",
                    "--format=",
                    &range,
                ],
            );
            log.lines()
                .filter_map(|line| {
                    line.strip_prefix("lane-")?
                        .strip_suffix(".txt")?
                        .parse()
                        .ok()
                })
                .collect()
        }

        /// Lands every lane as one batch where the lanes in `bad` always fail.
        /// Returns how many checks that took.
        fn land(&self, target: &str, bad: &[usize]) -> u64 {
            let reqs = self.requests(target);
            let checks = Arc::new(AtomicU64::new(0));
            let (checks_ref, bad_files) = (Arc::clone(&checks), bad.to_vec());
            let registry = on_an_idle_host(LandQueueRegistry::with_verifier(
                one_batch_of(reqs.len()),
                Arc::new(move |scratch, _| {
                    checks_ref.fetch_add(1, Ordering::SeqCst);
                    match bad_files
                        .iter()
                        .find(|i| scratch.join(format!("lane-{i}.txt")).exists())
                    {
                        Some(i) => Err(format!("lane-{i} is bad")),
                        None => Ok(()),
                    }
                }),
            ));
            let outcomes = submit_batch_within_limit(&registry, reqs);
            for (i, outcome) in outcomes.iter().enumerate() {
                assert_eq!(
                    outcome.is_ok(),
                    !bad.contains(&i),
                    "bad {bad:?}, lane {i}: {outcome:?}"
                );
            }
            let good: Vec<usize> = (0..self.oids.len()).filter(|i| !bad.contains(i)).collect();
            assert_eq!(self.landed(target), good, "bad {bad:?}: submission order");
            checks.load(Ordering::SeqCst)
        }
    }

    /// Collects exactly `n` lanes into one batch, however slowly they arrive.
    fn one_batch_of(n: usize) -> LandQueueConfig {
        LandQueueConfig {
            window: SETTLE_LIMIT,
            initial_max_size: n,
            hard_cap: n,
            ..LandQueueConfig::default()
        }
    }

    /// Lands one batch per bad-lane position and asserts how many checks each
    /// took. Each split costs two checks, and a third when the bad lane is in the
    /// earlier half: the later half passed on a base the earlier one then moved. A
    /// failed pair is checked in order, which costs one or two. So
    /// 3 * log2(n), less one for each level the bad lane is in the later half.
    fn assert_cost_and_order(n: usize, bad_positions: impl IntoIterator<Item = usize>) {
        let lanes = LaneSet::new(n);
        for bad in bad_positions {
            assert_eq!(
                lanes.land(&format!("t{bad}"), &[bad]),
                u64::from(3 * n.ilog2() - bad.count_ones()),
                "checks for {n} lanes with lane {bad} bad"
            );
        }
    }

    /// Every position for 4 and 8 lanes. For 16: the first, which is the worst
    /// case, the last, and 11, which
    /// `bisection_isolates_single_failing_branch_in_log_n_runs` bounds.
    #[test]
    fn bisection_cost_and_order_for_every_position_of_one_bad_lane() {
        std::thread::scope(|scope| {
            scope.spawn(|| assert_cost_and_order(4, 0..4));
            scope.spawn(|| assert_cost_and_order(8, 0..8));
            scope.spawn(|| assert_cost_and_order(16, [0, 11, 15]));
        });
    }

    /// Measured on 2026-12-21, positions 0 to 15:
    /// 12 11 11 10 11 10 10 9 11 10 10 9 10 9 9 8.
    #[test]
    #[ignore = "full 16-lane sweep: minutes of git work; run it when bisection changes"]
    fn bisection_cost_and_order_for_all_sixteen_positions() {
        assert_cost_and_order(16, 0..16);
    }

    /// Two bad lanes: every good lane still lands, in submission order.
    #[test]
    fn bisection_keeps_order_and_lands_every_good_lane_with_two_bad_lanes() {
        // Every pair of four lanes. Of eight, one pair for each way two bad lanes
        // can meet the splits: the same final pair, first and last (0-1, 6-7); the
        // same half but different pairs (0-3, 4-6); different halves, at the same
        // place (0-4), at the boundary (3-4) and apart (2-7).
        let every_pair_of_four = [(0, 1), (0, 2), (0, 3), (1, 2), (1, 3), (2, 3)];
        let some_pairs_of_eight = [(0, 1), (0, 3), (0, 4), (3, 4), (2, 7), (4, 6), (6, 7)];
        for (n, pairs) in [(4, &every_pair_of_four[..]), (8, &some_pairs_of_eight[..])] {
            let lanes = LaneSet::new(n);
            for &(a, b) in pairs {
                lanes.land(&format!("t{a}-{b}"), &[a, b]);
            }
        }
    }

    /// A later lane is failed without a check only for a tree that was itself
    /// checked. Lane 3 needs lane 1, so the later half fails on the first base;
    /// once lane 1 is on the branch the same lane is a different tree and lands.
    #[test]
    fn a_failed_later_half_is_checked_again_when_the_base_moved() {
        let lanes = LaneSet::new(4);
        let registry = on_an_idle_host(LandQueueRegistry::with_verifier(
            one_batch_of(4),
            Arc::new(|scratch, _| {
                let has = |i: usize| scratch.join(format!("lane-{i}.txt")).exists();
                if has(0) {
                    Err("lane-0 is bad".into())
                } else if has(3) && !has(1) {
                    Err("lane-3 needs lane-1".into())
                } else {
                    Ok(())
                }
            }),
        ));
        let outcomes = submit_batch_within_limit(&registry, lanes.requests("train"));
        assert!(outcomes[0].is_err(), "{:?}", outcomes[0]);
        assert_eq!(lanes.landed("train"), [1, 2, 3], "{outcomes:?}");
    }

    /// Within a batch a tree that failed stays failed, whatever tests, policy or
    /// runner a later check of it would use. A check that could not run is not a
    /// failed check.
    #[test]
    fn a_failed_tree_stays_failed_under_any_policy_and_a_check_that_never_ran_does_not_count() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let tip = make_branch_commit(repo, "lane", "lane.txt", "x\n", &base);
        let tree = git(repo, &["rev-parse", &format!("{tip}^{{tree}}")]);
        let checks = Arc::new(AtomicU64::new(0));
        let checks_ref = Arc::clone(&checks);
        let registry = LandQueueRegistry::with_verifier(
            LandQueueConfig::default(),
            Arc::new(move |_, _| {
                checks_ref.fetch_add(1, Ordering::SeqCst);
                Err("bad".into())
            }),
        );
        let (passed, failed) = (ScopedTreeVerificationCache::new(), FailedTrees::default());
        let expect = |expected: u64, why: &str| {
            let err = registry
                .verify_or_reuse_cached_tree(
                    repo,
                    "main",
                    &base,
                    &tip,
                    Some(&tree),
                    &passed,
                    crate::harness::host_route::app_route_for_tests(),
                    &failed,
                )
                .map(|_| ())
                .expect_err("the check must not pass");
            assert_eq!(checks.load(Ordering::SeqCst), expected, "{why}: {err:?}");
        };

        crate::repository_trust::revoke(repo.to_str().unwrap()).expect("revoke trust");
        expect(0, "the gate refuses the checkout: no check ran");
        crate::test_support::trust_repo(repo);
        expect(1, "a check that never ran is not remembered");
        expect(1, "same tree");

        std::fs::create_dir_all(repo.join(".waylode")).unwrap();
        let config = |text: &str| std::fs::write(repo.join(".waylode/ci.toml"), text).unwrap();
        config("[[step]]\nname = \"T\"\nprogram = \"true\"\nargs = []\n");
        expect(1, "same tree, another runner configuration");
        config("[land_queue]\nscratch_verification_policy = \"require_full_suite\"\n");
        expect(1, "same tree, another policy");
    }

    /// Lanes 0 and 1 break a test together, and only lane 0's files select that
    /// test. Once lane 0 has landed, lane 1 gives the very tree that failed, but
    /// a selection from lane 1's files alone would not run the test again.
    #[test]
    fn a_tree_that_failed_does_not_land_because_fewer_tests_are_selected_later() {
        let lanes = LaneSet::new(2);
        let verifier: PolicyScratchVerifier = Arc::new(|scratch, _, _, manifest| {
            let selected = &manifest.expect("a manifest").affected.tests.items;
            let has = |i: usize| scratch.join(format!("lane-{i}.txt")).exists();
            if has(0) && has(1) && selected.iter().any(|t| t.path == "tests/lane-0.txt") {
                return Err("tests/lane-0.txt failed".into());
            }
            Ok(ScratchVerifyOutcome::NarrowedPassed)
        });
        let registry = on_an_idle_host(
            LandQueueRegistry::with_policy_verifier(one_batch_of(2), verifier)
                .with_test_selector(|seeds| seeds.iter().map(|s| format!("tests/{s}")).collect()),
        );
        let outcomes = submit_batch_within_limit(&registry, lanes.requests("train"));
        assert_eq!(lanes.landed("train"), [0], "{outcomes:?}");
        assert!(
            matches!(&outcomes[1], Err(LandError::Failed { message }) if message.contains("tests/lane-0.txt failed")),
            "{:?}",
            outcomes[1]
        );
        let landed = &outcomes[0].as_ref().expect("lane 0 lands").landed_oid;
        let green = git_captured(
            lanes.dir.path(),
            &["rev-parse", "--verify", "refs/gitpulse/green/train"],
        )
        .unwrap();
        assert!(
            !green.success || String::from_utf8_lossy(&green.stdout).trim() == landed,
            "the green ref must not name the failed tree"
        );
    }

    /// How the earlier half ends while the later half, already passed, is held.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum EarlierHalf {
        Fails,
        TimesOut,
        Panics,
        IsCanceled,
        QueueCloses,
        TargetMoves,
        LaterLaneCanceled,
    }

    /// Whatever ends the earlier half, the later one is never stuck behind it:
    /// each lane gets its own answer in bounded time, the later half publishes
    /// nothing until then, and holding it keeps no scratch slot and no repository
    /// lock. Lanes 0 and 3 are incompatible, so 3 may land only if 0 does not.
    #[test]
    fn the_later_half_settles_however_the_earlier_half_ends() {
        use EarlierHalf::*;
        const LANDS: &str = "lands";
        const FAILS: &str = "fails";
        const CANCELED: &str = "canceled";
        for (end, expected) in [
            (Fails, [LANDS, FAILS, LANDS, FAILS]),
            (TimesOut, [LANDS, FAILS, LANDS, FAILS]),
            (Panics, [LANDS, FAILS, LANDS, FAILS]),
            (IsCanceled, [CANCELED, CANCELED, LANDS, LANDS]),
            (QueueCloses, [LANDS, LANDS, LANDS, FAILS]),
            (TargetMoves, [LANDS, LANDS, LANDS, FAILS]),
            (LaterLaneCanceled, [LANDS, LANDS, CANCELED, FAILS]),
        ] {
            let lanes = LaneSet::new(4);
            let repo = lanes.dir.path();
            let mut reqs = lanes.requests("train");
            let cancels: Vec<_> = (0..4).map(|_| Arc::new(AtomicBool::new(false))).collect();
            for (req, cancel) in reqs.iter_mut().zip(&cancels) {
                req.cancel = Some(Arc::clone(cancel));
            }

            // The first check of {0, 1} stops until {2, 3} has passed and the
            // test has acted, then ends as `end` says.
            let (held_tx, held_rx) = std::sync::mpsc::channel::<bool>();
            let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
            let release_rx = Mutex::new(Some(release_rx));
            let later_done = Arc::new((Mutex::new(false), Condvar::new()));
            let verifier: ScratchVerifier = Arc::new(move |scratch, _| {
                let has = |i: usize| scratch.join(format!("lane-{i}.txt")).exists();
                let (done, changed) = &*later_done;
                if has(0) && has(3) {
                    return Err("lane-0 and lane-3 are incompatible".into());
                }
                if has(2) && has(3) && !has(1) {
                    *done.lock().unwrap() = true;
                    changed.notify_all();
                }
                if has(0) && has(1) && !has(2) {
                    let Some(release) = release_rx.lock().unwrap().take() else {
                        return Ok(());
                    };
                    let guard = done.lock().unwrap();
                    let (later_passed, _) = changed
                        .wait_timeout_while(guard, SETTLE_LIMIT, |done| !*done)
                        .unwrap();
                    held_tx.send(*later_passed).unwrap();
                    drop(later_passed);
                    release.recv_timeout(SETTLE_LIMIT).unwrap();
                    match end {
                        Fails => return Err("the tests failed".into()),
                        TimesOut => return Err("a step timed out".into()),
                        Panics => panic!("the verifier broke"),
                        _ => {}
                    }
                }
                Ok(())
            });
            let registry =
                on_an_idle_host(LandQueueRegistry::with_verifier(one_batch_of(4), verifier));

            // One waiter per lane, as with separate submitters, so an answer that
            // arrives early is seen early.
            let (tx, rx) = std::sync::mpsc::channel();
            for (i, req) in reqs.into_iter().enumerate() {
                let (lane, entry) = enqueue_entry(RegistryRef::Arc(Arc::clone(&registry)), req)
                    .unwrap_or_else(|err| panic!("{end:?}: lane {i}: {err:?}"));
                let tx = tx.clone();
                std::thread::spawn(move || {
                    let _ = tx.send((i, wait_for_entry(lane, entry).0));
                });
            }
            let answer = || {
                rx.recv_timeout(SETTLE_LIMIT)
                    .unwrap_or_else(|err| panic!("{end:?}: a lane got no answer: {err}"))
            };
            let later_passed = held_rx.recv_timeout(SETTLE_LIMIT).unwrap_or_else(|err| {
                let early: Vec<_> = rx.try_iter().collect();
                panic!("{end:?}: the halves never ran together: {err}; answers so far: {early:?}")
            });

            // The later half has passed and the earlier one is still running.
            assert!(
                later_passed,
                "{end:?}: the halves were not checked together"
            );
            let common = resolve_git_common_dir(repo).unwrap();
            // The earlier half holds one of the two slots, so one must be free. A
            // slot that was never needed has no lock file yet.
            let slot_is_free = || {
                ["pool.lock", "pool-1.lock"].iter().any(|name| {
                    let path = common.join("gitpulse/verify-scratch").join(name);
                    match std::fs::File::open(path) {
                        Ok(file) => file.try_lock().is_ok(),
                        Err(err) => err.kind() == std::io::ErrorKind::NotFound,
                    }
                })
            };
            let deadline = Instant::now() + SETTLE_LIMIT;
            while !slot_is_free() {
                assert!(
                    Instant::now() < deadline,
                    "{end:?}: the later half kept its scratch slot"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            let locked_repo = repo.to_path_buf();
            within_limit("the repository lock", move || {
                drop(crate::engine::git_writer::repo_mutation_lock(&locked_repo).lock());
            });
            assert_eq!(
                lanes.landed("train"),
                [0usize; 0],
                "{end:?}: nothing lands yet"
            );

            let mut answers: Vec<Option<Result<LandOutcome, LandError>>> = vec![None; 4];
            match end {
                IsCanceled => {
                    cancels[0].store(true, Ordering::SeqCst);
                    cancels[1].store(true, Ordering::SeqCst);
                }
                QueueCloses => registry.close(),
                TargetMoves => {
                    let tree = git(repo, &["rev-parse", "train^{tree}"]);
                    let outside = git(
                        repo,
                        &["commit-tree", &tree, "-p", "train", "-m", "outside"],
                    );
                    git(repo, &["update-ref", "refs/heads/train", &outside]);
                }
                LaterLaneCanceled => {
                    cancels[2].store(true, Ordering::SeqCst);
                    // Answered while the earlier half is still being checked.
                    let (i, outcome) = answer();
                    assert_eq!(i, 2, "{outcome:?}");
                    answers[i] = Some(outcome);
                }
                Fails | TimesOut | Panics => {}
            }
            release_tx.send(()).unwrap();
            while answers.iter().any(Option::is_none) {
                let (i, outcome) = answer();
                answers[i] = Some(outcome);
            }

            let answers: Vec<_> = answers.into_iter().flatten().collect();
            let kinds: Vec<&str> = answers
                .iter()
                .map(|answer| match answer {
                    Ok(_) => LANDS,
                    Err(LandError::Canceled) => CANCELED,
                    Err(_) => FAILS,
                })
                .collect();
            assert_eq!(kinds, expected, "{end:?}: {answers:?}");
            let landed: Vec<usize> = (0..4).filter(|&i| expected[i] == LANDS).collect();
            assert_eq!(lanes.landed("train"), landed, "{end:?}: {answers:?}");
            if end == Panics {
                let text = format!("{:?}", answers[1]);
                assert!(
                    text.contains("the check panicked: the verifier broke"),
                    "{text}"
                );
            }
            if end == TargetMoves {
                let log = git(repo, &["log", "--format=%s", "train"]);
                assert!(
                    log.contains("outside"),
                    "the outside commit must survive: {log}"
                );
            }
        }
    }

    /// Neither half's check can start: the gate refuses the scratch checkout.
    /// Every lane is told so, in bounded time, and nothing lands.
    #[test]
    fn halves_whose_checks_cannot_start_end_with_a_clear_error() {
        let lanes = LaneSet::new(4);
        let repo = lanes.dir.path().to_path_buf();
        let revoke = repo.clone();
        let registry = on_an_idle_host(LandQueueRegistry::with_verifier(
            one_batch_of(4),
            Arc::new(move |_, _| {
                crate::repository_trust::revoke(revoke.to_str().unwrap()).expect("revoke trust");
                Err("the whole batch failed".into())
            }),
        ));
        let outcomes = submit_batch_within_limit(&registry, lanes.requests("train"));
        crate::test_support::trust_repo(&repo);
        for outcome in &outcomes {
            let Err(LandError::Failed { message }) = outcome else {
                panic!("a lane whose check could not start must fail: {outcomes:?}");
            };
            assert!(message.contains("trust"), "{message}");
        }
        assert_eq!(lanes.landed("train"), [0usize; 0]);
    }

    fn assert_internal_error(outcome: &Result<LandOutcome, LandError>) {
        let Err(LandError::Failed { message }) = outcome else {
            panic!("a lane of a panicked batch must fail: {outcome:?}");
        };
        assert!(message.contains("internal error"), "{message}");
    }

    /// The branch still works: a new worker, with every lock and slot free.
    fn assert_accepts_landings(registry: &Arc<LandQueueRegistry>, next: LandRequest) {
        let registry = Arc::clone(registry);
        let landed = within_limit("the next submission", move || registry.submit(next))
            .expect("the branch must still accept landings");
        // A leaked slot would show as a cold-checkout note.
        assert_eq!(landed.green_ref_note, None);
    }

    /// A panic outside the verifier ends the worker thread. Each lane of the batch
    /// still gets an error, and the branch stays usable.
    #[test]
    fn a_worker_panic_answers_every_lane_and_leaves_the_branch_usable() {
        let lanes = LaneSet::new(3);
        let mut reqs = lanes.requests("train");
        let next = reqs.pop().unwrap();
        let panicked = AtomicBool::new(false);
        let registry = on_an_idle_host(LandQueueRegistry::with_batch_gate_and_verifier(
            LandQueueConfig {
                window: Duration::from_millis(500),
                scratch_pool_capacity: 1,
                ..one_batch_of(2)
            },
            Arc::new(move |_| {
                if !panicked.swap(true, Ordering::SeqCst) {
                    panic!("a fault in the landing code");
                }
                BatchUpdateDecision::Allow
            }),
            passing_scratch_verifier(),
        ));
        let outcomes = submit_batch_within_limit(&registry, reqs);
        outcomes.iter().for_each(assert_internal_error);
        assert_accepts_landings(&registry, next);
        assert_eq!(lanes.landed("train"), [2]);
    }

    /// The same for a panic while a collected batch is being ordered, when its
    /// lanes have left the queue but nothing has started.
    #[test]
    fn a_panic_while_ordering_a_batch_answers_every_lane() {
        let lanes = LaneSet::new(3);
        let mut reqs = lanes.requests("train");
        let next = reqs.pop().unwrap();
        let registry = on_an_idle_host(
            LandQueueRegistry::with_verifier(
                LandQueueConfig {
                    window: Duration::from_millis(500),
                    ..one_batch_of(2)
                },
                passing_scratch_verifier(),
            )
            .with_devmap_scorer(Arc::new(|_, _, _| panic!("a fault in the ordering code"))),
        );
        let outcomes = submit_batch_within_limit(&registry, reqs);
        outcomes.iter().for_each(assert_internal_error);
        // One lane is not ordered, so this does not reach the fault again.
        assert_accepts_landings(&registry, next);
        assert_eq!(lanes.landed("train"), [2]);
    }

    /// Lanes that had landed before the panic are reported as landed.
    #[test]
    fn a_worker_panic_keeps_the_results_already_known() {
        let lanes = LaneSet::new(4);
        let updates = AtomicU64::new(0);
        // Lane 3 fails, so {0, 1} lands first and lane 2 is the second update.
        let registry = on_an_idle_host(LandQueueRegistry::with_batch_gate_and_verifier(
            one_batch_of(4),
            Arc::new(move |_| {
                if updates.fetch_add(1, Ordering::SeqCst) == 1 {
                    panic!("a fault in the landing code");
                }
                BatchUpdateDecision::Allow
            }),
            Arc::new(|scratch, _| match scratch.join("lane-3.txt").exists() {
                true => Err("lane-3 is bad".into()),
                false => Ok(()),
            }),
        ));
        let outcomes = submit_batch_within_limit(&registry, lanes.requests("train"));
        assert_eq!(lanes.landed("train"), [0, 1], "{outcomes:?}");
        assert!(outcomes[0].is_ok() && outcomes[1].is_ok(), "{outcomes:?}");
        outcomes[2..].iter().for_each(assert_internal_error);
    }

    #[test]
    fn bisection_isolates_single_failing_branch_in_log_n_runs() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);

        let total = 16usize;
        let bad_idx = 11usize;
        let mut reqs = Vec::with_capacity(total);
        for i in 0..total {
            let file = if i == bad_idx {
                "poison_branch.txt".to_string()
            } else {
                format!("clean_{i:02}.txt")
            };
            let oid = make_branch_commit(repo, &format!("b-{i:02}"), &file, "ok\n", &base);
            reqs.push(app_request(repo, format!("b-{i:02}"), "main", oid));
        }

        let verifier_runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let runs_ref = Arc::clone(&verifier_runs);
        let verifier: ScratchVerifier = Arc::new(move |scratch, candidate| {
            runs_ref.fetch_add(1, Ordering::SeqCst);
            if scratch.join("poison_branch.txt").exists() {
                Err(format!("poison branch failed verification at {candidate}"))
            } else {
                Ok(())
            }
        });

        let registry = Arc::new(LandQueueRegistry::with_verifier(
            LandQueueConfig {
                window: Duration::from_millis(120),
                initial_max_size: 32,
                hard_cap: 32,
                ..LandQueueConfig::default()
            },
            verifier,
        ));

        let outcomes = registry.submit_batch(reqs);
        assert_eq!(outcomes.len(), total);

        let mut max_bisection_depth = 0usize;
        for (i, res) in outcomes.iter().enumerate() {
            if i == bad_idx {
                assert!(
                    matches!(res, Err(LandError::Failed { message }) if message.contains("poison branch")),
                    "bad branch {i} must fail with verifier error, got {res:?}"
                );
            } else {
                let ok = res
                    .as_ref()
                    .unwrap_or_else(|e| panic!("clean branch {i} must land, got {e:?}"));
                max_bisection_depth = max_bisection_depth.max(ok.telemetry.bisection_depth);
            }
        }

        let runs = verifier_runs.load(Ordering::SeqCst);
        // Binary bisection of 16 items with 1 bad item takes at most 2 * log2(16) + 1 = 9 runs
        // (far fewer than linear O(N) = 16 solo runs + 1 batch run = 17).
        assert!(
            runs <= 9,
            "expected O(log N) <= 9 verifier runs for N=16 with 1 bad branch, got {runs}"
        );
        assert!(
            max_bisection_depth >= 1,
            "expected bisection_depth >= 1 in telemetry, got {max_bisection_depth}"
        );
        assert!(!repo.join("poison_branch.txt").exists());
        for i in 0..total {
            if i != bad_idx {
                assert!(
                    git(repo, &["ls-tree", "-r", "--name-only", "refs/heads/main"])
                        .contains(&format!("clean_{i:02}.txt")),
                    "clean_{i:02}.txt must be landed on main"
                );
            }
        }
    }

    #[test]
    fn hook_rejection_uses_binary_bisection_instead_of_linear_solo_fallback() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);

        let total = 16usize;
        let bad_idx = 5usize;
        let mut reqs = Vec::with_capacity(total);
        for i in 0..total {
            let file = if i == bad_idx {
                "hook_forbidden.txt".to_string()
            } else {
                format!("hook_ok_{i:02}.txt")
            };
            let oid = make_branch_commit(repo, &format!("h-{i:02}"), &file, "v\n", &base);
            reqs.push(app_request(repo, format!("h-{i:02}"), "main", oid));
        }

        let gate_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let gate_calls_ref = Arc::clone(&gate_calls);
        let gate: BatchUpdateGate = Arc::new(move |ctx| {
            gate_calls_ref.fetch_add(1, Ordering::SeqCst);
            let files = git_text(ctx.repo, &["ls-tree", "-r", "--name-only", ctx.new_tip])
                .unwrap_or_default();
            if files.lines().any(|l| l == "hook_forbidden.txt") {
                BatchUpdateDecision::RejectHook("forbidden file rejected by pre-receive".into())
            } else {
                BatchUpdateDecision::Allow
            }
        });

        let registry = Arc::new(LandQueueRegistry::with_batch_gate_and_verifier(
            LandQueueConfig {
                window: Duration::from_millis(120),
                initial_max_size: 32,
                hard_cap: 32,
                ..LandQueueConfig::default()
            },
            gate,
            passing_scratch_verifier(),
        ));

        let outcomes = registry.submit_batch(reqs);
        assert_eq!(outcomes.len(), total);

        let mut max_bisection_depth = 0usize;
        for (i, res) in outcomes.iter().enumerate() {
            if i == bad_idx {
                assert!(
                    matches!(res, Err(LandError::Rejected { message }) if message.contains("forbidden file")),
                    "bad branch must be rejected by hook, got {res:?}"
                );
            } else {
                let ok = res
                    .as_ref()
                    .unwrap_or_else(|e| panic!("clean branch {i} must land, got {e:?}"));
                max_bisection_depth = max_bisection_depth.max(ok.telemetry.bisection_depth);
            }
        }

        let calls = gate_calls.load(Ordering::SeqCst);
        // Binary bisection of 16 items with 1 bad item takes <= 2 * log2(16) + 1 = 9 gate calls
        // vs linear solo fallback which would take 17 calls.
        assert!(
            calls <= 9,
            "expected O(log N) <= 9 hook/publish attempts for N=16, got {calls}"
        );
        assert!(
            max_bisection_depth >= 1,
            "expected bisection_depth >= 1 in telemetry, got {max_bisection_depth}"
        );
    }

    #[test]
    fn land_request_new_defaults_verify_in_scratch_true_and_honors_false_opt_out() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let oid = make_branch_commit(repo, "default-verify", "dv.txt", "hi\n", &base);

        let default_req = app_request(repo, "default-verify", "main", &oid);
        assert!(
            default_req.verify_in_scratch,
            "LandRequest::new must default verify_in_scratch to true"
        );

        let registry = Arc::new(LandQueueRegistry::new(LandQueueConfig::default()));
        // Repo has no CI manifests: default verify_in_scratch=true must fail closed.
        let err = registry
            .submit(default_req)
            .expect_err("default verify_in_scratch=true must fail closed without CI manifests");
        assert!(matches!(err, LandError::Failed { .. }), "{err:?}");
        assert_eq!(git(repo, &["rev-parse", "refs/heads/main"]), base);

        // Explicit opt-out verify_in_scratch=false on protected `main` is refused.
        let mut opt_out_main = app_request(repo, "default-verify", "main", &oid);
        opt_out_main.verify_in_scratch = false;
        let refused = registry
            .submit(opt_out_main)
            .expect_err("explicit verify_in_scratch=false must be refused on protected main");
        assert!(matches!(refused, LandError::Rejected { .. }), "{refused:?}");
        assert_eq!(git(repo, &["rev-parse", "refs/heads/main"]), base);

        // Explicit opt-out verify_in_scratch=false on a non-protected branch still lands.
        git(repo, &["branch", "scratch/opt-out", &base]);
        let mut opt_out = app_request(repo, "default-verify", "scratch/opt-out", &oid);
        opt_out.verify_in_scratch = false;
        let landed = registry
            .submit(opt_out)
            .expect("explicit verify_in_scratch=false opt-out must land on non-protected branch");
        assert_eq!(
            git(repo, &["rev-parse", "refs/heads/scratch/opt-out"]),
            landed.landed_oid
        );
    }

    #[test]
    fn accept_narrowed_advances_green_ref_with_documented_note() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let oid = make_branch_commit(repo, "narrow-green", "ng.txt", "narrow\n", &base);

        let registry = Arc::new(LandQueueRegistry::with_policy_verifier(
            LandQueueConfig::default(),
            Arc::new(|_scratch, _candidate, policy, _manifest| {
                assert_eq!(policy, ScratchVerificationPolicy::AcceptNarrowed);
                Ok(ScratchVerifyOutcome::NarrowedPassed)
            }),
        ));

        // Uses default verify_in_scratch = true!
        let outcome = registry
            .submit(app_request(repo, "narrow-green", "main", &oid))
            .expect("AcceptNarrowed must land verified narrowed pass");

        assert_eq!(
            git(repo, &["rev-parse", "refs/gitpulse/green/main"]),
            outcome.landed_oid,
            "AcceptNarrowed must advance refs/gitpulse/green/main on NarrowedPassed"
        );
        let note = outcome
            .green_ref_note
            .as_deref()
            .expect("green_ref_note must document narrowed green ref advancement");
        assert!(
            note.contains("passed-affected")
                && note.contains("refs/gitpulse/green/main")
                && note.contains(NarrowedGreenRefPolicy::AdvanceGreenRef.as_str()),
            "unexpected green_ref_note: {note}"
        );
        assert!(outcome.would_refuse.is_none());
    }

    fn seed_indexed_repo_with_caller_callee_csr() -> tempfile::TempDir {
        seed_indexed_repo(
            &[
                (
                    "src/caller.rs",
                    "probe_caller",
                    "pub fn probe_caller() -> i32 { crate::callee::probe_callee() }\n",
                ),
                (
                    "src/callee.rs",
                    "probe_callee",
                    "pub fn probe_callee() -> i32 { 1 }\n",
                ),
                (
                    "src/clean.rs",
                    "probe_clean",
                    "pub fn probe_clean() -> i32 { 2 }\n",
                ),
            ],
            &[(0, 1)],
        )
    }

    /// A repository whose code map holds one function per `(path, name, source)`
    /// and a call for each `(caller, callee)` pair of positions in `files`.
    fn seed_indexed_repo(
        files: &[(&str, &str, &str)],
        calls: &[(usize, usize)],
    ) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        crate::test_support::git_in(repo, &["init", "-q", "-b", "main", "."]);
        git(repo, &["config", "user.email", "test@gitpulse.local"]);
        git(repo, &["config", "user.name", "GitPulse Tester"]);

        for (path, _, source) in files {
            let path = repo.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, source).unwrap();
        }
        std::fs::write(repo.join("notes.txt"), "base line\n").unwrap();
        git(repo, &["add", "."]);
        git(repo, &["commit", "-q", "-m", "initial"]);
        crate::test_support::trust_repo(repo);

        let canon = repo.canonicalize().unwrap();
        let head_sha = git(&canon, &["rev-parse", "HEAD"]);
        let scanned = devmap_extract::scan_tree(&canon).unwrap();
        let hashes: BTreeMap<String, u64> = scanned
            .file_hashes()
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        let (grammar_ver, analyzer_ver) = devmap_extract::cache::current_payload_identity("rust");
        let engine_json = serde_json::to_string(&devmap_extract::ExtractionEngine::TreeSitter {
            grammar: "rust".to_string(),
            grammar_version: grammar_ver.parse::<u32>().unwrap_or(1),
        })
        .unwrap();

        let db = crate::codeintel::devmap_db_path(&canon.to_string_lossy());
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let store = devmap_store::Store::open(&db).unwrap();
        store.bind_repo_root(&canon).unwrap();
        drop(store);

        let root_str = canon.to_string_lossy().into_owned();
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute(
            "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
             VALUES (1, 0.0, ?1, ?2, ?3)",
            (
                &head_sha,
                r#"{"total_files":3,"total_symbols":3,"total_edges":1,"dead_symbols":[],"communities":[],"status":"Ok","unresolved_calls":0}"#,
                &root_str,
            ),
        )
        .unwrap();
        crate::test_support::stamp_current_resolver_epoch(&conn);

        for (idx, (path, sym, source)) in files.iter().enumerate() {
            let span_end = source.len() as i64;
            let id = (idx + 1) as i64;
            let raw_hash = *hashes.get(*path).expect("scanned hash");
            conn.execute("INSERT INTO paths (id, path) VALUES (?1, ?2)", (id, *path))
                .unwrap();
            let extraction_json = serde_json::json!({
                "file_path": *path,
                "language": "rust",
                "content_hash": raw_hash,
                "parse_outcome": "Clean",
                "symbols": [{
                    "name": *sym,
                    "qualified_name": format!("{path}::{sym}"),
                    "kind": "Function",
                    "span": { "start_byte": 0, "end_byte": source.len() },
                    "is_exported": true
                }],
                "imports": [],
                "calls": []
            })
            .to_string();
            conn.execute(
                "INSERT INTO file_payloads
                   (payload_id, file_id, content_hash, language,
                    parse_outcome_json, engine_json, extraction_json,
                    entry_wiring_json, grammar_version, analyzer_version)
                 VALUES (?1, ?1, ?2, 'rust', '\"Clean\"', ?3, ?4, '[]', ?5, ?6)",
                (
                    id,
                    raw_hash as i64,
                    &engine_json,
                    &extraction_json,
                    &grammar_ver,
                    &analyzer_ver,
                ),
            )
            .unwrap();
            conn.execute(
                "INSERT INTO file_rows (file_id, payload_id, valid_from, valid_to)
                 VALUES (?1, ?1, 1, NULL)",
                [id],
            )
            .unwrap();
            let qname = format!("{path}::{sym}");
            conn.execute(
                "INSERT INTO payload_nodes
                   (payload_id, ord_in_file, name, qualified_name, kind,
                    span_start, span_end, is_exported)
                 VALUES (?1, 0, ?2, ?3, 'Function', 0, ?4, 1)",
                (id, *sym, &qname, span_end),
            )
            .unwrap();
            conn.execute(
                "INSERT INTO nodes_fts (rowid, name, qualified_name, path)
                 VALUES (?1, ?2, ?3, ?4)",
                (id << 24, *sym, &qname, *path),
            )
            .unwrap();
        }
        for (idx, (caller, callee)) in calls.iter().enumerate() {
            conn.execute(
                "INSERT INTO edge_rows
                   (edge_id, source_file_id, target_file_id,
                    source_symbol, target_symbol, edge_kind, confidence,
                    valid_from, valid_to)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'Calls', 0.95, 1, NULL)",
                (
                    idx as i64,
                    (caller + 1) as i64,
                    (callee + 1) as i64,
                    files[*caller].1,
                    files[*callee].1,
                ),
            )
            .unwrap();
        }
        drop(conn);

        let store = devmap_store::Store::open(&db).unwrap();
        let (_, edge_index) = store.generation_edges_with_id().unwrap().unwrap();
        let csr_path = devmap_store::Store::csr_sidecar_path(&db);
        edge_index.to_csr_writer().write_to_file(&csr_path).unwrap();
        drop(store);
        dir
    }

    /// Main changed a caller and the branch changes the function it calls. Git
    /// merges that without a conflict, so the tests of the caller have to run.
    #[test]
    fn a_merge_that_changes_a_function_selects_the_tests_of_callers_changed_on_main() {
        let test_src = "#[test]\nfn probe_test() { assert!(probe_caller() > 0) }\n";
        let dir = seed_indexed_repo(
            &[
                (
                    "src/caller.rs",
                    "probe_caller",
                    "pub fn probe_caller() -> i32 { crate::callee::probe_callee() + 10 }\n",
                ),
                (
                    "src/callee.rs",
                    "probe_callee",
                    "pub fn probe_callee() -> i32 { 1 }\n",
                ),
                ("tests/caller_test.rs", "probe_test", test_src),
                (
                    "src/other.rs",
                    "probe_other",
                    "pub fn probe_other() -> i32 { 3 }\n",
                ),
            ],
            &[(0, 1), (2, 0)],
        );
        let repo = dir.path();
        // Give the indexed content a history: `ours` changed the caller after
        // the branch left `base`.
        let indexed = git(repo, &["rev-parse", "HEAD"]);
        let before = "pub fn probe_caller() -> i32 { crate::callee::probe_callee() }\n";
        let base = commit_on(repo, &indexed, "src/caller.rs", before);
        let tree = format!("{indexed}^{{tree}}");
        let ours = git(
            repo,
            &["commit-tree", &tree, "-p", &base, "-m", "change the caller"],
        );
        git(repo, &["reset", "-q", "--soft", &ours]);
        let theirs = commit_on(repo, &base, "src/callee.rs", CALLEE_CHANGED);
        let merged = merge_of(repo, &ours, &theirs);

        let manifest = pre_resolve_affected_manifest(repo, &ours, &merged, None);
        assert_eq!(manifest.seeds, ["src/callee.rs"]);
        assert_eq!(
            picked(repo, &ours, &merged).as_deref(),
            Ok(&["tests/caller_test.rs".to_string()][..])
        );

        // A map that has not seen the changed caller selects nothing.
        let later = "pub fn probe_caller() -> i32 { crate::callee::probe_callee() + 20 }\n";
        let moved = commit_on(repo, &ours, "src/caller.rs", later);
        let reason = picked(repo, &moved, &merge_of(repo, &moved, &theirs))
            .expect_err("every test has to run");
        assert!(reason.contains("src/caller.rs"), "{reason}");
    }

    /// Two functions, a test of each, and `probe_caller` not calling
    /// `probe_callee` yet. The map describes `main`, which is checked out.
    fn seed_indexed_repo_with_two_tests() -> tempfile::TempDir {
        seed_indexed_repo(
            &[
                (
                    "src/callee.rs",
                    "probe_callee",
                    "pub fn probe_callee() -> i32 { 1 }\n",
                ),
                (
                    "src/caller.rs",
                    "probe_caller",
                    "pub fn probe_caller() -> i32 { 5 }\n",
                ),
                (
                    "tests/caller_test.rs",
                    "caller_works",
                    "#[test]\nfn caller_works() { assert!(probe_caller() > 0) }\n",
                ),
                (
                    "tests/callee_test.rs",
                    "callee_works",
                    "#[test]\nfn callee_works() { assert!(probe_callee() > 0) }\n",
                ),
            ],
            &[(2, 1), (3, 0)],
        )
    }

    /// The commit on `parent` that writes `contents` to `path`, made in a
    /// throwaway worktree so the checkout the map describes is not touched.
    fn commit_on(repo: &Path, parent: &str, path: &str, contents: &str) -> String {
        let scratch = tempfile::tempdir().unwrap();
        let work = scratch.path().join("work");
        let work_arg = work.to_str().unwrap();
        git(
            repo,
            &["worktree", "add", "-q", "--detach", work_arg, parent],
        );
        std::fs::write(work.join(path), contents).unwrap();
        git(&work, &["add", path]);
        git(&work, &["commit", "-q", "-m", "change"]);
        let oid = git(&work, &["rev-parse", "HEAD"]);
        git(repo, &["worktree", "remove", "--force", work_arg]);
        oid
    }

    fn merge_of(repo: &Path, ours: &str, theirs: &str) -> String {
        let tree = git(repo, &["merge-tree", "--write-tree", ours, theirs]);
        git(
            repo,
            &[
                "commit-tree",
                &tree,
                "-p",
                ours,
                "-p",
                theirs,
                "-m",
                "merge",
            ],
        )
    }

    /// The tests picked for landing `candidate` on `base`, or why all of them run.
    fn picked(repo: &Path, base: &str, candidate: &str) -> Result<Vec<String>, String> {
        let affected = pre_resolve_affected_manifest(repo, base, candidate, None).affected;
        if affected.fail_closed {
            return Err(affected.fail_closed_reason.expect("a reason"));
        }
        Ok(affected.tests.items.into_iter().map(|t| t.path).collect())
    }

    const CALLEE_CHANGED: &str = "pub fn probe_callee() -> i32 { 42 }\n";

    /// The target gained a call the map has never seen, and the lane changes the
    /// function it calls. The tests of that caller would be left out in silence.
    #[test]
    fn a_caller_added_on_the_target_is_not_missed() {
        let dir = seed_indexed_repo_with_two_tests();
        let repo = dir.path();
        let indexed = git(repo, &["rev-parse", "HEAD"]);
        let theirs = commit_on(repo, &indexed, "src/callee.rs", CALLEE_CHANGED);
        assert_eq!(
            picked(repo, &indexed, &theirs).as_deref(),
            Ok(&["tests/callee_test.rs".to_string()][..]),
            "the map describes this base, so its answer is used"
        );

        let ours = commit_on(
            repo,
            &indexed,
            "src/caller.rs",
            "pub fn probe_caller() -> i32 { crate::callee::probe_callee() }\n",
        );
        let reason = picked(repo, &ours, &merge_of(repo, &ours, &theirs))
            .expect_err("tests/caller_test.rs must not be left out");
        assert!(
            reason.contains("src/caller.rs") && reason.contains(&ours[..10]),
            "{reason}"
        );
        let manifest = pre_resolve_affected_manifest(repo, &ours, &theirs, None);
        let plan = crate::ci_local::plan_ci_from_affected(
            repo,
            &manifest.seeds,
            &manifest.affected,
            false,
        );
        assert_eq!(plan.test_scope.mode, "full_suite");
        assert!(plan.test_scope.reason.contains("src/caller.rs"));
    }

    /// Each way the map can fail to describe the base while nothing else is
    /// wrong with it, and what must not count as a difference.
    #[test]
    fn a_map_that_does_not_describe_the_base_selects_nothing() {
        type Arrange = fn(&Path, &str) -> String;
        fn db(repo: &Path) -> PathBuf {
            crate::codeintel::devmap_db_path(&repo.canonicalize().unwrap().to_string_lossy())
        }
        // Moves the checked-out branch without touching a file, and stamps the
        // map with the new commit, as a build of edited files would.
        fn move_head_and_stamp(repo: &Path, commit: &str) {
            git(repo, &["reset", "-q", "--soft", commit]);
            devmap_store::Store::open(db(repo))
                .unwrap()
                .restamp_latest_head(commit)
                .unwrap();
        }
        let refused: [(&str, &str, Arrange); 7] = [
            ("built from edited files", "src/caller.rs", |repo, base| {
                let edited = commit_on(repo, base, "src/caller.rs", "pub fn probe_caller() {}\n");
                move_head_and_stamp(repo, &edited);
                edited
            }),
            (
                "holds a file the base lacks",
                "src/caller.rs",
                |repo, base| {
                    git(repo, &["rm", "-q", "--cached", "src/caller.rs"]);
                    git(
                        repo,
                        &["commit", "-q", "-m", "caller leaves the repository"],
                    );
                    assert_ne!(git(repo, &["rev-parse", "HEAD"]), base);
                    git(repo, &["rev-parse", "HEAD"])
                },
            ),
            (
                "git does not compare a file",
                "src/caller.rs",
                |repo, base| {
                    git(
                        repo,
                        &["update-index", "--assume-unchanged", "src/caller.rs"],
                    );
                    base.to_string()
                },
            ),
            ("sparse checkout", "src/caller.rs", |repo, base| {
                git(repo, &["update-index", "--skip-worktree", "src/caller.rs"]);
                base.to_string()
            }),
            ("changes wait to be indexed", "pending", |repo, base| {
                devmap_store::Store::open(db(repo))
                    .unwrap()
                    .enqueue_pending_paths(&["src/caller.rs".to_string()])
                    .unwrap();
                base.to_string()
            }),
            ("the map is unreadable", "", |repo, base| {
                std::fs::write(db(repo), b"not a database").unwrap();
                base.to_string()
            }),
            ("there is no map", "", |repo, base| {
                std::fs::remove_file(db(repo)).unwrap();
                base.to_string()
            }),
        ];
        let mut trusted = Vec::new();
        for (what, reason_has, arrange) in refused {
            let dir = seed_indexed_repo_with_two_tests();
            let repo = dir.path();
            let base = arrange(repo, &git(repo, &["rev-parse", "HEAD"]));
            let candidate = commit_on(repo, &base, "src/callee.rs", CALLEE_CHANGED);
            match picked(repo, &base, &candidate) {
                Ok(_) => trusted.push(what),
                Err(reason) => assert!(reason.contains(reason_has), "{what}: {reason}"),
            }
        }
        assert_eq!(trusted, [""; 0], "the map was used all the same");

        let used: [(&str, Arrange); 2] = [
            ("an untracked file the map does not hold", |repo, base| {
                std::fs::write(repo.join("scratch.txt"), "notes\n").unwrap();
                base.to_string()
            }),
            ("a later commit with the same content", |repo, _| {
                git(repo, &["commit", "-q", "--allow-empty", "-m", "empty"]);
                git(repo, &["rev-parse", "HEAD"])
            }),
        ];
        for (what, arrange) in used {
            let dir = seed_indexed_repo_with_two_tests();
            let repo = dir.path();
            let base = arrange(repo, &git(repo, &["rev-parse", "HEAD"]));
            let candidate = commit_on(repo, &base, "src/callee.rs", CALLEE_CHANGED);
            assert_eq!(
                picked(repo, &base, &candidate).as_deref(),
                Ok(&["tests/callee_test.rs".to_string()][..]),
                "{what}"
            );
        }
    }

    /// Keeps the `devmap` stand-ins that other tests bind for a landing worker
    /// away until the guards are dropped. A batch of two or more lanes is planned
    /// by whatever `devmap` is bound in the process, and a stand-in answers for
    /// its own test's repository or writes its own map into this one.
    #[cfg(unix)]
    fn no_worker_stand_ins() -> (
        std::sync::MutexGuard<'static, ()>,
        std::sync::MutexGuard<'static, ()>,
    ) {
        let endpoint = crate::devmap::serve::hold_worker_endpoint();
        let binary = crate::devmap::cli::hold_worker_binary();
        (endpoint, binary)
    }

    /// Lands `n` lanes on `target` with the real selection, `per_batch` at a time,
    /// and returns for each check, in order, whether it ran a selection. Every lane
    /// but `bad` must land: one refused before its check leaves no check to see.
    fn narrowed_checks(target: &str, n: usize, per_batch: usize, bad: Option<usize>) -> Vec<bool> {
        let files: Vec<(String, String, String)> = (0..n)
            .map(|i| {
                let source = format!("pub fn unit_{i}() -> i32 {{ 1 }}\n");
                (format!("src/unit_{i}.rs"), format!("unit_{i}"), source)
            })
            .chain((0..n).map(|i| {
                let source = format!("#[test]\nfn unit_{i}_works() {{ unit_{i}(); }}\n");
                (
                    format!("tests/unit_{i}_test.rs"),
                    format!("unit_{i}_works"),
                    source,
                )
            }))
            .collect();
        let files: Vec<(&str, &str, &str)> = files
            .iter()
            .map(|(path, name, source)| (path.as_str(), name.as_str(), source.as_str()))
            .collect();
        let calls: Vec<(usize, usize)> = (0..n).map(|i| (n + i, i)).collect();
        let dir = seed_indexed_repo(&files, &calls);
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "HEAD"]);
        if target != "main" {
            git(repo, &["branch", target, &base]);
        }
        let reqs: Vec<LandRequest> = (0..n)
            .map(|i| {
                let branch = format!("lane-{i}");
                let source = format!("pub fn unit_{i}() -> i32 {{ 2 }}\n");
                let path = format!("src/unit_{i}.rs");
                let oid = make_branch_commit(repo, &branch, &path, &source, &base);
                LandRequest {
                    route: app_route(),
                    ..LandRequest::new(repo, branch, target, oid)
                }
            })
            .collect();

        let checks = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&checks);
        let verifier: PolicyScratchVerifier = Arc::new(move |scratch, _, _, manifest| {
            let affected = &manifest.expect("a manifest").affected;
            seen.lock().unwrap().push(!affected.fail_closed);
            let holds = |i: usize| {
                let text = std::fs::read_to_string(scratch.join(format!("src/unit_{i}.rs")));
                text.is_ok_and(|text| text.contains("{ 2 }"))
            };
            match bad {
                Some(i) if holds(i) => Err(format!("unit_{i} is bad")),
                _ if affected.fail_closed => Ok(ScratchVerifyOutcome::FullSuitePassed),
                _ => Ok(ScratchVerifyOutcome::NarrowedPassed),
            }
        });
        let registry = on_an_idle_host(LandQueueRegistry::with_policy_verifier(
            LandQueueConfig {
                scratch_pool_capacity: 1,
                ..one_batch_of(per_batch)
            },
            verifier,
        ));
        #[cfg(unix)]
        let _no_stand_ins = no_worker_stand_ins();
        let outcomes = reqs
            .chunks(per_batch)
            .flat_map(|batch| submit_batch_within_limit(&registry, batch.to_vec()));
        for (i, outcome) in outcomes.enumerate() {
            let as_expected = match &outcome {
                Ok(_) => bad != Some(i),
                Err(error) => {
                    bad == Some(i) && error.to_string().contains(&format!("unit_{i} is bad"))
                }
            };
            assert!(
                as_expected,
                "lane {i} on {target}, bad {bad:?}: {outcome:?}"
            );
        }
        let checks = checks.lock().unwrap().clone();
        eprintln!("{n} lanes on {target}, {per_batch} at a time, bad {bad:?}: {checks:?}");
        checks
    }

    /// The map is compared again for each base. Nothing rebuilds it here, so it
    /// is right for the first base only: a landing moves the target past it.
    #[test]
    fn every_base_is_compared_with_the_map_again() {
        for target in ["main", "train"] {
            assert_eq!(narrowed_checks(target, 1, 1, None), [true], "{target}");
            assert_eq!(narrowed_checks(target, 4, 4, None), [true], "{target}");
            assert_eq!(
                narrowed_checks(target, 8, 1, None),
                [true, false, false, false, false, false, false, false],
                "{target}"
            );
        }
        // Lane 3 is bad: {0..3}, {0, 1}, then on a new base {2, 3}, {2}, {3}.
        let split = narrowed_checks("train", 4, 4, Some(3));
        assert_eq!(split.first(), Some(&true), "{split:?}");
        assert_eq!(split.last(), Some(&false), "{split:?}");
    }

    /// Lane 1 is not to be checked, but with lane 0 it is the very content that
    /// just failed. Once lane 0 has landed, landing lane 1 would publish it.
    #[test]
    fn a_lane_that_skips_checks_cannot_land_a_tree_that_failed() {
        for scratch_pool_capacity in [1, 2] {
            let lanes = LaneSet::new(2);
            let mut reqs = lanes.requests("train");
            reqs[1].verify_in_scratch = false;
            let registry = on_an_idle_host(LandQueueRegistry::with_verifier(
                LandQueueConfig {
                    scratch_pool_capacity,
                    ..one_batch_of(2)
                },
                Arc::new(|scratch, _| {
                    let has = |i: usize| scratch.join(format!("lane-{i}.txt")).exists();
                    if has(0) && has(1) {
                        return Err("the two lanes do not work together".into());
                    }
                    Ok(())
                }),
            ));
            let outcomes = submit_batch_within_limit(&registry, reqs);
            assert_eq!(lanes.landed("train"), [0], "{outcomes:?}");
            assert!(
                matches!(&outcomes[1], Err(LandError::Failed { message })
                    if message.contains("the two lanes do not work together")
                        && message.contains("already failed")),
                "{:?}",
                outcomes[1]
            );
        }
    }

    #[test]
    fn merge_planner_lands_callee_before_caller_when_submitted_in_reverse_order() {
        let dir = seed_indexed_repo_with_caller_callee_csr();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "main"]);

        // Branch 1: edits caller.rs (caller of probe_callee).
        let caller_oid = make_branch_commit(
            repo,
            "feat/caller",
            "src/caller.rs",
            "pub fn probe_caller() -> i32 { crate::callee::probe_callee() + 10 }\n",
            &base,
        );
        // Branch 2: edits callee.rs with a signature change (declaration drift prerequisite of probe_caller).
        let callee_oid = make_branch_commit(
            repo,
            "feat/callee",
            "src/callee.rs",
            "pub fn probe_callee() -> i64 { 42 }\n",
            &base,
        );
        git(repo, &["checkout", "-q", "main"]);

        let reg = Arc::new(LandQueueRegistry::with_verifier(
            LandQueueConfig {
                window: Duration::from_millis(40),
                ..Default::default()
            },
            passing_scratch_verifier(),
        ));

        #[cfg(unix)]
        let (_mock_dir, _ep_guard, _bin_guard) = {
            let report = make_verified_plan_report(
                &base,
                &[&[callee_oid.as_str()], &[caller_oid.as_str()]],
                vec![devmap_query::MergeQueueConflictEdge {
                    target_a: caller_oid.clone(),
                    target_b: callee_oid.clone(),
                    relation: "caller_callee_1hop".to_string(),
                    direct_symbol_overlap: 0,
                    path_add_add_collisions: 0,
                    caller_callee_links: 1,
                    git_merge_tree_conflict: false,
                    direct_symbols: Vec::new(),
                    added_path_collisions: Vec::new(),
                    caller_callee_edges: vec![devmap_query::SemanticSymbolLink {
                        caller_file: "src/caller.rs".to_string(),
                        caller_symbol: "probe_caller".to_string(),
                        callee_file: "src/callee.rs".to_string(),
                        callee_symbol: "probe_callee".to_string(),
                    }],
                    merge_tree_paths: Vec::new(),
                    dependency_direction: Some("a_calls_b".to_string()),
                    cycle_break_edge: false,
                }],
                Vec::new(),
            );
            let d = tempfile::tempdir().unwrap();
            let bin = write_mock_devmap_cli(d.path(), &serde_json::to_string(&report).unwrap(), 1);
            let ep = crate::devmap::serve::bind_test_endpoint_for_worker(
                d.path().join("missing.sock").to_string_lossy().into_owned(),
            );
            let bg =
                crate::devmap::cli::bind_test_binary_for_worker(bin.to_string_lossy().into_owned());
            (d, ep, bg)
        };

        // Submit in REVERSE order: [caller, callee].
        let caller_req = app_request(repo, "feat/caller", "main", &caller_oid);
        let callee_req = app_request(repo, "feat/callee", "main", &callee_oid);
        let results = reg.submit_batch_with_plan(vec![caller_req, callee_req]);
        assert_eq!(results.len(), 2);

        // Caller-input-order alignment: index 0 is feat/caller, index 1 is feat/callee.
        let (caller_res, caller_meta) = &results[0];
        let (callee_res, callee_meta) = &results[1];
        let caller_out = caller_res.as_ref().expect("caller should land");
        let callee_out = callee_res.as_ref().expect("callee should land");

        assert_eq!(caller_out.branch, "feat/caller");
        assert_eq!(callee_out.branch, "feat/callee");
        assert!(callee_meta.plan_applied, "callee should use merge plan");
        assert!(caller_meta.plan_applied, "caller should use merge plan");
        assert_eq!(callee_meta.batch_index, Some(0));
        assert_eq!(caller_meta.batch_index, Some(1));
        assert_eq!(callee_out.telemetry.plan_batch_index, Some(0));
        assert_eq!(caller_out.telemetry.plan_batch_index, Some(1));

        // Verify git history: callee landed strictly BEFORE caller on main.
        let is_anc = git(
            repo,
            &[
                "merge-base",
                "--is-ancestor",
                &callee_out.landed_oid,
                &caller_out.landed_oid,
            ],
        );
        assert!(
            is_anc.is_empty(),
            "callee commit must be ancestor of caller commit"
        );
        assert_ne!(callee_out.landed_oid, caller_out.landed_oid);
    }

    fn seed_indexed_repo_with_shared_callee_and_two_callers_csr() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        crate::test_support::git_in(repo, &["init", "-q", "-b", "main", "."]);
        git(repo, &["config", "user.email", "test@gitpulse.local"]);
        git(repo, &["config", "user.name", "GitPulse Tester"]);

        std::fs::create_dir_all(repo.join("src")).unwrap();
        let caller_1_src = "pub fn probe_caller_1() -> i32 { crate::callee::probe_callee() }\n";
        let caller_2_src = "pub fn probe_caller_2() -> i32 { crate::callee::probe_callee() }\n";
        let callee_src = "pub fn probe_callee() -> i32 { 1 }\n";
        std::fs::write(repo.join("src/caller_1.rs"), caller_1_src).unwrap();
        std::fs::write(repo.join("src/caller_2.rs"), caller_2_src).unwrap();
        std::fs::write(repo.join("src/callee.rs"), callee_src).unwrap();
        git(repo, &["add", "."]);
        git(repo, &["commit", "-q", "-m", "initial"]);
        crate::test_support::trust_repo(repo);

        let canon = repo.canonicalize().unwrap();
        let head_sha = git(&canon, &["rev-parse", "HEAD"]);
        let scanned = devmap_extract::scan_tree(&canon).unwrap();
        let hashes: BTreeMap<String, u64> = scanned
            .file_hashes()
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        let (grammar_ver, analyzer_ver) = devmap_extract::cache::current_payload_identity("rust");
        let engine_json = serde_json::to_string(&devmap_extract::ExtractionEngine::TreeSitter {
            grammar: "rust".to_string(),
            grammar_version: grammar_ver.parse::<u32>().unwrap_or(1),
        })
        .unwrap();

        let db = crate::codeintel::devmap_db_path(&canon.to_string_lossy());
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let store = devmap_store::Store::open(&db).unwrap();
        store.bind_repo_root(&canon).unwrap();
        drop(store);

        let root_str = canon.to_string_lossy().into_owned();
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute(
            "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
             VALUES (1, 0.0, ?1, ?2, ?3)",
            (
                &head_sha,
                r#"{"total_files":3,"total_symbols":3,"total_edges":2,"dead_symbols":[],"communities":[],"status":"Ok","unresolved_calls":0}"#,
                &root_str,
            ),
        )
        .unwrap();
        crate::test_support::stamp_current_resolver_epoch(&conn);

        let entries = [
            (
                "src/caller_1.rs",
                "probe_caller_1",
                caller_1_src.len() as i64,
            ),
            (
                "src/caller_2.rs",
                "probe_caller_2",
                caller_2_src.len() as i64,
            ),
            ("src/callee.rs", "probe_callee", callee_src.len() as i64),
        ];
        for (idx, (path, sym, span_end)) in entries.iter().enumerate() {
            let id = (idx + 1) as i64;
            let raw_hash = *hashes.get(*path).expect("scanned hash");
            conn.execute("INSERT INTO paths (id, path) VALUES (?1, ?2)", (id, *path))
                .unwrap();
            let extraction_json = serde_json::json!({
                "file_path": *path,
                "language": "rust",
                "content_hash": raw_hash,
                "parse_outcome": "Clean",
                "symbols": [{
                    "name": *sym,
                    "qualified_name": format!("{path}::{sym}"),
                    "kind": "Function",
                    "span": { "start_byte": 0, "end_byte": *span_end as usize },
                    "is_exported": true
                }],
                "imports": [],
                "calls": []
            })
            .to_string();
            conn.execute(
                "INSERT INTO file_payloads
                   (payload_id, file_id, content_hash, language,
                    parse_outcome_json, engine_json, extraction_json,
                    entry_wiring_json, grammar_version, analyzer_version)
                 VALUES (?1, ?1, ?2, 'rust', '\"Clean\"', ?3, ?4, '[]', ?5, ?6)",
                (
                    id,
                    raw_hash as i64,
                    &engine_json,
                    &extraction_json,
                    &grammar_ver,
                    &analyzer_ver,
                ),
            )
            .unwrap();
            conn.execute(
                "INSERT INTO file_rows (file_id, payload_id, valid_from, valid_to)
                 VALUES (?1, ?1, 1, NULL)",
                [id],
            )
            .unwrap();
            let qname = format!("{path}::{sym}");
            conn.execute(
                "INSERT INTO payload_nodes
                   (payload_id, ord_in_file, name, qualified_name, kind,
                    span_start, span_end, is_exported)
                 VALUES (?1, 0, ?2, ?3, 'Function', 0, ?4, 1)",
                (id, *sym, &qname, *span_end),
            )
            .unwrap();
            conn.execute(
                "INSERT INTO nodes_fts (rowid, name, qualified_name, path)
                 VALUES (?1, ?2, ?3, ?4)",
                (id << 24, *sym, &qname, *path),
            )
            .unwrap();
        }
        // Two leaf callers both call the shared callee (file 3).
        conn.execute(
            "INSERT INTO edge_rows
               (edge_id, source_file_id, target_file_id,
                source_symbol, target_symbol, edge_kind, confidence,
                valid_from, valid_to)
             VALUES
               (0, 1, 3, 'probe_caller_1', 'probe_callee', 'Calls', 0.95, 1, NULL),
               (1, 2, 3, 'probe_caller_2', 'probe_callee', 'Calls', 0.95, 1, NULL)",
            [],
        )
        .unwrap();
        drop(conn);

        let store = devmap_store::Store::open(&db).unwrap();
        let (_, edge_index) = store.generation_edges_with_id().unwrap().unwrap();
        let csr_path = devmap_store::Store::csr_sidecar_path(&db);
        edge_index.to_csr_writer().write_to_file(&csr_path).unwrap();
        drop(store);
        dir
    }

    #[test]
    fn merge_planner_lands_higher_risk_shared_callee_in_batch_zero_ahead_of_two_leaf_callers() {
        let dir = seed_indexed_repo_with_shared_callee_and_two_callers_csr();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "main"]);

        let caller_1_oid = make_branch_commit(
            repo,
            "feat/caller-1",
            "src/caller_1.rs",
            "pub fn probe_caller_1() -> i32 { crate::callee::probe_callee() + 10 }\n",
            &base,
        );
        let caller_2_oid = make_branch_commit(
            repo,
            "feat/caller-2",
            "src/caller_2.rs",
            "pub fn probe_caller_2() -> i32 { crate::callee::probe_callee() + 20 }\n",
            &base,
        );
        let callee_oid = make_branch_commit(
            repo,
            "feat/callee",
            "src/callee.rs",
            "pub fn probe_callee() -> i64 { 42 }\n",
            &base,
        );
        git(repo, &["checkout", "-q", "main"]);

        // Sanity check the raw planner report: shared callee has strictly higher risk_score
        // than both leaf callers yet still lands in batch 0 ahead of both callers in batch 1.
        let db_path = crate::codeintel::devmap_db_path(&repo.to_string_lossy());
        let store = devmap_store::Store::open_read_only(&db_path).unwrap();
        let targets = [
            caller_1_oid.clone(),
            caller_2_oid.clone(),
            callee_oid.clone(),
        ];
        let report = devmap_query::plan_merge_queue(
            repo,
            &store,
            &targets,
            &devmap_query::MergeQueuePlanOptions {
                base_ref: Some(base.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        drop(store);
        assert!(
            report.verified,
            "expected verified planner report, got status={} degraded_reason={:?}",
            report.status, report.degraded_reason
        );
        // The planner itself, before any landing, must keep the declaration-drifted
        // callee in an earlier batch than both callers: a signature change on the
        // callee keeps its 1-hop links as hard conflicts, never `advisory_links`
        // merged into one batch.
        assert!(
            report.advisory_links.is_empty(),
            "declaration-drifted callee must not soften 1-hop links into advisories: {:?}",
            report.advisory_links
        );
        let batch_of = |oid: &str| {
            report
                .compatible_batches
                .iter()
                .position(|b| b.targets.iter().any(|t| t == oid))
                .unwrap_or_else(|| panic!("{oid} missing from compatible_batches"))
        };
        assert!(
            batch_of(&callee_oid) < batch_of(&caller_1_oid)
                && batch_of(&callee_oid) < batch_of(&caller_2_oid),
            "callee must be planned ahead of both callers: {:?}",
            report.compatible_batches
        );
        let callee_risk = report
            .targets
            .iter()
            .find(|t| t.target == callee_oid)
            .unwrap();
        let caller_1_risk = report
            .targets
            .iter()
            .find(|t| t.target == caller_1_oid)
            .unwrap();
        let caller_2_risk = report
            .targets
            .iter()
            .find(|t| t.target == caller_2_oid)
            .unwrap();
        assert!(
            callee_risk.risk_score > caller_1_risk.risk_score
                && callee_risk.risk_score > caller_2_risk.risk_score,
            "shared callee must have strictly higher risk_score ({}) than leaf callers ({}, {})",
            callee_risk.risk_score,
            caller_1_risk.risk_score,
            caller_2_risk.risk_score
        );

        let reg = Arc::new(LandQueueRegistry::with_verifier(
            LandQueueConfig {
                window: Duration::from_millis(40),
                ..Default::default()
            },
            passing_scratch_verifier(),
        ));

        #[cfg(unix)]
        let (_mock_dir, _ep_guard, _bin_guard) = {
            let d = tempfile::tempdir().unwrap();
            let bin = write_mock_devmap_cli(d.path(), &serde_json::to_string(&report).unwrap(), 1);
            let ep = crate::devmap::serve::bind_test_endpoint_for_worker(
                d.path().join("missing.sock").to_string_lossy().into_owned(),
            );
            let bg =
                crate::devmap::cli::bind_test_binary_for_worker(bin.to_string_lossy().into_owned());
            (d, ep, bg)
        };

        // Submit in reverse order: [caller_1, caller_2, callee].
        let results = reg.submit_batch_with_plan(vec![
            app_request(repo, "feat/caller-1", "main", &caller_1_oid),
            app_request(repo, "feat/caller-2", "main", &caller_2_oid),
            app_request(repo, "feat/callee", "main", &callee_oid),
        ]);
        assert_eq!(results.len(), 3);

        let (c1_res, c1_meta) = &results[0];
        let (c2_res, c2_meta) = &results[1];
        let (callee_res, callee_meta) = &results[2];
        let c1_out = c1_res.as_ref().expect("caller-1 should land");
        let c2_out = c2_res.as_ref().expect("caller-2 should land");
        let callee_out = callee_res.as_ref().expect("callee should land");

        assert!(callee_meta.plan_applied);
        assert!(c1_meta.plan_applied);
        assert!(c2_meta.plan_applied);
        assert_eq!(callee_meta.batch_index, Some(0));
        assert_eq!(c1_meta.batch_index, Some(1));
        assert_eq!(c2_meta.batch_index, Some(1));

        // Callee commit must be an ancestor of both caller commits on main.
        assert!(git(
            repo,
            &[
                "merge-base",
                "--is-ancestor",
                &callee_out.landed_oid,
                &c1_out.landed_oid
            ],
        )
        .is_empty());
        assert!(git(
            repo,
            &[
                "merge-base",
                "--is-ancestor",
                &callee_out.landed_oid,
                &c2_out.landed_oid
            ],
        )
        .is_empty());
    }

    #[test]
    fn plan_batches_from_report_fails_closed_to_fifo_on_inverted_dependency_edge() {
        let caller_oid = "1111111111111111111111111111111111111111".to_string();
        let callee_oid = "2222222222222222222222222222222222222222".to_string();

        for (direction, target_a, target_b) in [
            ("a_calls_b", caller_oid.clone(), callee_oid.clone()),
            ("b_calls_a", callee_oid.clone(), caller_oid.clone()),
        ] {
            let report = devmap_query::MergeQueuePlanReport {
                index_state: devmap_query::IndexState::Ready,
                recovery_action: None,
                source_freshness: devmap_query::SourceFreshness::default(),
                status: "conflicts".to_string(),
                verified: true,
                csr_graph_available: true,
                csr_generation: Some(1),
                base_head_sha: None,
                degraded_reason: None,
                diagnostic_note: None,
                has_conflicts: Some(true),
                targets_requested: 2,
                targets_analyzed: 2,
                truncated: false,
                targets: vec![],
                recommended_order: vec![caller_oid.clone(), callee_oid.clone()],
                conflict_matrix: vec![devmap_query::MergeQueueConflictEdge {
                    target_a,
                    target_b,
                    relation: "caller_callee_1hop".to_string(),
                    direct_symbol_overlap: 0,
                    path_add_add_collisions: 0,
                    caller_callee_links: 1,
                    git_merge_tree_conflict: false,
                    direct_symbols: vec![],
                    added_path_collisions: vec![],
                    caller_callee_edges: vec![],
                    merge_tree_paths: vec![],
                    dependency_direction: Some(direction.to_string()),
                    cycle_break_edge: false,
                }],
                advisory_links: vec![],
                compatible_batches: vec![
                    devmap_query::CompatibleBatch {
                        batch_index: 0,
                        targets: vec![caller_oid.clone()],
                        max_risk_score: 28,
                        total_risk_score: 28,
                    },
                    devmap_query::CompatibleBatch {
                        batch_index: 1,
                        targets: vec![callee_oid.clone()],
                        max_risk_score: 73,
                        total_risk_score: 73,
                    },
                ],
            };

            let mut oid_to_indices = HashMap::new();
            oid_to_indices.insert(caller_oid.clone(), vec![0]);
            oid_to_indices.insert(callee_oid.clone(), vec![1]);

            let planned = plan_batches_from_report(&[0, 1], oid_to_indices, report);
            assert!(
                !planned.plan_applied,
                "inverted {direction} edge must fail closed to FIFO"
            );
            assert_eq!(planned.groups, vec![vec![0, 1]]);
            assert!(
                planned
                    .degraded_reason
                    .as_deref()
                    .is_some_and(|r| r.contains("violated dependency order")),
                "expected diagnostic degraded_reason for {direction}, got: {:?}",
                planned.degraded_reason
            );
        }
    }

    #[cfg(feature = "research-speculative-train")]
    #[test]
    fn plan_batches_from_report_accepts_marked_cycle_break_edge_and_preserves_parallel_lanes() {
        let cyc_a = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string();
        let cyc_c = "cccccccccccccccccccccccccccccccccccccccc".to_string();
        let cyc_b = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string();
        let ind_1 = "1111111111111111111111111111111111111111".to_string();
        let ind_2 = "2222222222222222222222222222222222222222".to_string();

        let make_edge =
            |target_a: &str, target_b: &str, direction: &str, cycle_break_edge: bool| {
                devmap_query::MergeQueueConflictEdge {
                    target_a: target_a.to_string(),
                    target_b: target_b.to_string(),
                    relation: "caller_callee_1hop".to_string(),
                    direct_symbol_overlap: 0,
                    path_add_add_collisions: 0,
                    caller_callee_links: 1,
                    git_merge_tree_conflict: false,
                    direct_symbols: vec![],
                    added_path_collisions: vec![],
                    caller_callee_edges: vec![],
                    merge_tree_paths: vec![],
                    dependency_direction: Some(direction.to_string()),
                    cycle_break_edge,
                }
            };

        // 3-node cycle: cyc_c calls cyc_a (unmarked, batch 0 < batch 1),
        //               cyc_b calls cyc_c (unmarked, batch 1 < batch 2),
        //               cyc_a calls cyc_b (marked cycle_break_edge, batch 2 != batch 0).
        // Plus two unrelated lanes (ind_1, ind_2) that batch in parallel in batch 0.
        let report = devmap_query::MergeQueuePlanReport {
            index_state: devmap_query::IndexState::Ready,
            recovery_action: None,
            source_freshness: devmap_query::SourceFreshness::default(),
            status: "conflicts".to_string(),
            verified: true,
            csr_graph_available: true,
            csr_generation: Some(1),
            base_head_sha: None,
            degraded_reason: None,
            diagnostic_note: None,
            has_conflicts: Some(true),
            targets_requested: 5,
            targets_analyzed: 5,
            truncated: false,
            targets: vec![],
            recommended_order: vec![
                ind_1.clone(),
                ind_2.clone(),
                cyc_a.clone(),
                cyc_c.clone(),
                cyc_b.clone(),
            ],
            conflict_matrix: vec![
                make_edge(&cyc_c, &cyc_a, "a_calls_b", false),
                make_edge(&cyc_b, &cyc_c, "a_calls_b", false),
                make_edge(&cyc_a, &cyc_b, "a_calls_b", true),
            ],
            advisory_links: vec![],
            compatible_batches: vec![
                devmap_query::CompatibleBatch {
                    batch_index: 0,
                    targets: vec![ind_1.clone(), ind_2.clone(), cyc_a.clone()],
                    max_risk_score: 50,
                    total_risk_score: 60,
                },
                devmap_query::CompatibleBatch {
                    batch_index: 1,
                    targets: vec![cyc_c.clone()],
                    max_risk_score: 40,
                    total_risk_score: 40,
                },
                devmap_query::CompatibleBatch {
                    batch_index: 2,
                    targets: vec![cyc_b.clone()],
                    max_risk_score: 40,
                    total_risk_score: 40,
                },
            ],
        };

        let mut oid_to_indices = HashMap::new();
        oid_to_indices.insert(ind_1, vec![0]);
        oid_to_indices.insert(ind_2, vec![1]);
        oid_to_indices.insert(cyc_a, vec![2]);
        oid_to_indices.insert(cyc_c, vec![3]);
        oid_to_indices.insert(cyc_b, vec![4]);

        let planned = plan_batches_from_report(&[0, 1, 2, 3, 4], oid_to_indices, report);
        assert!(
            planned.plan_applied,
            "verified 3-node cycle with marked cycle_break_edge must be accepted, got degraded_reason: {:?}",
            planned.degraded_reason
        );
        assert!(planned.degraded_reason.is_none());
        assert_eq!(planned.groups, vec![vec![0, 1, 2], vec![3], vec![4]]);
    }

    #[test]
    fn plan_batches_from_report_rejects_same_batch_cycle_break_edge() {
        let caller_oid = "1111111111111111111111111111111111111111".to_string();
        let callee_oid = "2222222222222222222222222222222222222222".to_string();

        let report = devmap_query::MergeQueuePlanReport {
            index_state: devmap_query::IndexState::Ready,
            recovery_action: None,
            source_freshness: devmap_query::SourceFreshness::default(),
            status: "conflicts".to_string(),
            verified: true,
            csr_graph_available: true,
            csr_generation: Some(1),
            base_head_sha: None,
            degraded_reason: None,
            diagnostic_note: None,
            has_conflicts: Some(true),
            targets_requested: 2,
            targets_analyzed: 2,
            truncated: false,
            targets: vec![],
            recommended_order: vec![caller_oid.clone(), callee_oid.clone()],
            conflict_matrix: vec![devmap_query::MergeQueueConflictEdge {
                target_a: caller_oid.clone(),
                target_b: callee_oid.clone(),
                relation: "caller_callee_1hop".to_string(),
                direct_symbol_overlap: 0,
                path_add_add_collisions: 0,
                caller_callee_links: 1,
                git_merge_tree_conflict: false,
                direct_symbols: vec![],
                added_path_collisions: vec![],
                caller_callee_edges: vec![],
                merge_tree_paths: vec![],
                dependency_direction: Some("a_calls_b".to_string()),
                cycle_break_edge: true,
            }],
            advisory_links: vec![],
            compatible_batches: vec![devmap_query::CompatibleBatch {
                batch_index: 0,
                targets: vec![caller_oid.clone(), callee_oid.clone()],
                max_risk_score: 50,
                total_risk_score: 100,
            }],
        };

        let mut oid_to_indices = HashMap::new();
        oid_to_indices.insert(caller_oid, vec![0]);
        oid_to_indices.insert(callee_oid, vec![1]);

        let planned = plan_batches_from_report(&[0, 1], oid_to_indices, report);
        assert!(
            !planned.plan_applied,
            "same-batch cycle-break edge must fail closed to FIFO"
        );
        assert_eq!(planned.groups, vec![vec![0, 1]]);
        assert!(
            planned
                .degraded_reason
                .as_deref()
                .is_some_and(|r| r.contains("cycle-break edge") && r.contains("batch 0")),
            "expected same-batch cycle-break diagnostic, got: {:?}",
            planned.degraded_reason
        );
    }

    #[test]
    fn plan_batches_from_report_rejects_missing_callee_on_marked_cycle_break_edge() {
        let caller_oid = "1111111111111111111111111111111111111111".to_string();
        let callee_oid = "2222222222222222222222222222222222222222".to_string();

        let report = devmap_query::MergeQueuePlanReport {
            index_state: devmap_query::IndexState::Ready,
            recovery_action: None,
            source_freshness: devmap_query::SourceFreshness::default(),
            status: "conflicts".to_string(),
            verified: true,
            csr_graph_available: true,
            csr_generation: Some(1),
            base_head_sha: None,
            degraded_reason: None,
            diagnostic_note: None,
            has_conflicts: Some(true),
            targets_requested: 2,
            targets_analyzed: 2,
            truncated: false,
            targets: vec![],
            recommended_order: vec![caller_oid.clone()],
            conflict_matrix: vec![devmap_query::MergeQueueConflictEdge {
                target_a: caller_oid.clone(),
                target_b: callee_oid.clone(),
                relation: "caller_callee_1hop".to_string(),
                direct_symbol_overlap: 0,
                path_add_add_collisions: 0,
                caller_callee_links: 1,
                git_merge_tree_conflict: false,
                direct_symbols: vec![],
                added_path_collisions: vec![],
                caller_callee_edges: vec![],
                merge_tree_paths: vec![],
                dependency_direction: Some("a_calls_b".to_string()),
                cycle_break_edge: true,
            }],
            advisory_links: vec![],
            compatible_batches: vec![devmap_query::CompatibleBatch {
                batch_index: 0,
                targets: vec![caller_oid.clone()],
                max_risk_score: 50,
                total_risk_score: 50,
            }],
        };

        let mut oid_to_indices = HashMap::new();
        oid_to_indices.insert(caller_oid, vec![0]);
        oid_to_indices.insert(callee_oid, vec![1]);

        let planned = plan_batches_from_report(&[0, 1], oid_to_indices, report);
        assert!(
            !planned.plan_applied,
            "missing callee on marked cycle-break edge must fail closed to FIFO"
        );
        assert!(
            planned
                .degraded_reason
                .as_deref()
                .is_some_and(|r| r.contains("missing from compatible_batches")),
            "expected missing-callee diagnostic, got: {:?}",
            planned.degraded_reason
        );
    }

    #[test]
    fn plan_batches_from_report_says_fifo_when_the_plan_names_none_of_the_lanes() {
        let first_oid = "1111111111111111111111111111111111111111".to_string();
        let second_oid = "2222222222222222222222222222222222222222".to_string();

        let report = devmap_query::MergeQueuePlanReport {
            index_state: devmap_query::IndexState::Ready,
            recovery_action: None,
            source_freshness: devmap_query::SourceFreshness::default(),
            status: "clean".to_string(),
            verified: true,
            csr_graph_available: true,
            csr_generation: Some(1),
            base_head_sha: None,
            degraded_reason: None,
            diagnostic_note: None,
            has_conflicts: Some(false),
            targets_requested: 2,
            targets_analyzed: 2,
            truncated: false,
            targets: vec![],
            recommended_order: vec!["3".repeat(40)],
            conflict_matrix: vec![],
            advisory_links: vec![],
            compatible_batches: vec![devmap_query::CompatibleBatch {
                batch_index: 0,
                targets: vec!["3".repeat(40)],
                max_risk_score: 50,
                total_risk_score: 50,
            }],
        };

        let mut oid_to_indices = HashMap::new();
        oid_to_indices.insert(first_oid, vec![0]);
        oid_to_indices.insert(second_oid, vec![1]);

        let planned = plan_batches_from_report(&[0, 1], oid_to_indices, report);
        assert!(
            !planned.plan_applied,
            "a plan for other commits ordered nothing"
        );
        assert_eq!(planned.groups, vec![vec![0, 1]]);
        assert!(planned.batch_indices.is_empty());
        assert!(
            planned
                .degraded_reason
                .as_deref()
                .is_some_and(|r| r.contains("named none of the queued commits")),
            "the reason is reported, got: {:?}",
            planned.degraded_reason
        );
    }

    #[test]
    fn plan_batches_from_report_legacy_json_without_cycle_break_edge_defaults_false_and_fails_closed(
    ) {
        let caller_oid = "1111111111111111111111111111111111111111".to_string();
        let callee_oid = "2222222222222222222222222222222222222222".to_string();

        let report = devmap_query::MergeQueuePlanReport {
            index_state: devmap_query::IndexState::Ready,
            recovery_action: None,
            source_freshness: devmap_query::SourceFreshness::default(),
            status: "conflicts".to_string(),
            verified: true,
            csr_graph_available: true,
            csr_generation: Some(1),
            base_head_sha: None,
            degraded_reason: None,
            diagnostic_note: None,
            has_conflicts: Some(true),
            targets_requested: 2,
            targets_analyzed: 2,
            truncated: false,
            targets: vec![],
            recommended_order: vec![caller_oid.clone(), callee_oid.clone()],
            conflict_matrix: vec![devmap_query::MergeQueueConflictEdge {
                target_a: caller_oid.clone(),
                target_b: callee_oid.clone(),
                relation: "caller_callee_1hop".to_string(),
                direct_symbol_overlap: 0,
                path_add_add_collisions: 0,
                caller_callee_links: 1,
                git_merge_tree_conflict: false,
                direct_symbols: vec![],
                added_path_collisions: vec![],
                caller_callee_edges: vec![],
                merge_tree_paths: vec![],
                dependency_direction: Some("a_calls_b".to_string()),
                cycle_break_edge: false,
            }],
            advisory_links: vec![],
            compatible_batches: vec![
                devmap_query::CompatibleBatch {
                    batch_index: 0,
                    targets: vec![caller_oid.clone()],
                    max_risk_score: 28,
                    total_risk_score: 28,
                },
                devmap_query::CompatibleBatch {
                    batch_index: 1,
                    targets: vec![callee_oid.clone()],
                    max_risk_score: 73,
                    total_risk_score: 73,
                },
            ],
        };

        let mut value = serde_json::to_value(&report).expect("serialize report");
        value["conflict_matrix"][0]
            .as_object_mut()
            .expect("edge object")
            .remove("cycle_break_edge");
        let decoded: devmap_query::MergeQueuePlanReport = serde_json::from_value(value)
            .expect("deserialize legacy report without cycle_break_edge");
        assert!(!decoded.conflict_matrix[0].cycle_break_edge);

        let mut oid_to_indices = HashMap::new();
        oid_to_indices.insert(caller_oid, vec![0]);
        oid_to_indices.insert(callee_oid, vec![1]);

        let planned = plan_batches_from_report(&[0, 1], oid_to_indices, decoded);
        assert!(
            !planned.plan_applied,
            "legacy report without cycle_break_edge must still fail closed on inverted edge"
        );
        assert_eq!(planned.groups, vec![vec![0, 1]]);
    }

    #[cfg(feature = "research-speculative-train")]
    #[test]
    fn run_speculative_slot_defers_multi_batch_caller_callee_stack_to_needs_full_execution() {
        let dir = seed_indexed_repo_with_shared_callee_and_two_callers_csr();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "main"]);

        let caller_1_oid = make_branch_commit(
            repo,
            "feat/caller-1",
            "src/caller_1.rs",
            "pub fn probe_caller_1() -> i32 { crate::callee::probe_callee() + 10 }\n",
            &base,
        );
        let caller_2_oid = make_branch_commit(
            repo,
            "feat/caller-2",
            "src/caller_2.rs",
            "pub fn probe_caller_2() -> i32 { crate::callee::probe_callee() + 20 }\n",
            &base,
        );
        let callee_oid = make_branch_commit(
            repo,
            "feat/callee",
            "src/callee.rs",
            "pub fn probe_callee() -> i64 { 42 }\n",
            &base,
        );
        git(repo, &["checkout", "-q", "main"]);

        let verify_calls = Arc::new(AtomicUsize::new(0));
        let verify_calls_clone = Arc::clone(&verify_calls);
        let reg = LandQueueRegistry::with_verifier(
            LandQueueConfig {
                window: Duration::from_millis(1),
                speculative_train_enabled: true,
                ..Default::default()
            },
            Arc::new(move |_repo: &Path, _candidate: &str| {
                verify_calls_clone.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }),
        );

        let lane = Arc::new(Lane {
            key: LaneKey {
                repo_common_dir: repo.join(".git"),
                target_branch: "main".to_string(),
            },
            queue: Mutex::new(VecDeque::new()),
            cv: Condvar::new(),
            max_size: Mutex::new(8),
            conflict_cache: Mutex::new(ConflictVerdictCache::new()),
            active_speculation: Mutex::new(ActiveSpeculationState::default()),
        });

        {
            let mut q = lane.queue.lock().unwrap();
            let past = Instant::now() - Duration::from_secs(1);
            for (id, (branch, oid)) in [
                ("feat/caller-1", &caller_1_oid),
                ("feat/caller-2", &caller_2_oid),
                ("feat/callee", &callee_oid),
            ]
            .into_iter()
            .enumerate()
            {
                let mut req = app_request(repo, branch, "main", oid);
                req.verify_in_scratch = true;
                q.push_back(Arc::new(QueueEntry {
                    id: (id + 1) as u64,
                    req,
                    enqueued: past,
                    state: Mutex::new(EntryState::Queued),
                    outcome: Mutex::new(None),
                    plan_meta: Mutex::new(LandPlanMeta::default()),
                    done_cv: Condvar::new(),
                }));
            }
        }

        let stop_flag = AtomicBool::new(false);
        #[cfg(unix)]
        let (_mock_dir, _ep_guard, _bin_guard) = {
            let report = make_verified_plan_report(
                &base,
                &[
                    &[callee_oid.as_str()],
                    &[caller_1_oid.as_str(), caller_2_oid.as_str()],
                ],
                vec![
                    devmap_query::MergeQueueConflictEdge {
                        target_a: caller_1_oid.clone(),
                        target_b: callee_oid.clone(),
                        relation: "caller_callee_1hop".to_string(),
                        direct_symbol_overlap: 0,
                        path_add_add_collisions: 0,
                        caller_callee_links: 1,
                        git_merge_tree_conflict: false,
                        direct_symbols: Vec::new(),
                        added_path_collisions: Vec::new(),
                        caller_callee_edges: vec![devmap_query::SemanticSymbolLink {
                            caller_file: "src/caller_1.rs".to_string(),
                            caller_symbol: "probe_caller_1".to_string(),
                            callee_file: "src/callee.rs".to_string(),
                            callee_symbol: "probe_callee".to_string(),
                        }],
                        merge_tree_paths: Vec::new(),
                        dependency_direction: Some("a_calls_b".to_string()),
                        cycle_break_edge: false,
                    },
                    devmap_query::MergeQueueConflictEdge {
                        target_a: caller_2_oid.clone(),
                        target_b: callee_oid.clone(),
                        relation: "caller_callee_1hop".to_string(),
                        direct_symbol_overlap: 0,
                        path_add_add_collisions: 0,
                        caller_callee_links: 1,
                        git_merge_tree_conflict: false,
                        direct_symbols: Vec::new(),
                        added_path_collisions: Vec::new(),
                        caller_callee_edges: vec![devmap_query::SemanticSymbolLink {
                            caller_file: "src/caller_2.rs".to_string(),
                            caller_symbol: "probe_caller_2".to_string(),
                            callee_file: "src/callee.rs".to_string(),
                            callee_symbol: "probe_callee".to_string(),
                        }],
                        merge_tree_paths: Vec::new(),
                        dependency_direction: Some("a_calls_b".to_string()),
                        cycle_break_edge: false,
                    },
                ],
                Vec::new(),
            );
            let d = tempfile::tempdir().unwrap();
            let bin = write_mock_devmap_cli(d.path(), &serde_json::to_string(&report).unwrap(), 1);
            let ep = crate::devmap::serve::bind_test_endpoint_for_worker(
                d.path().join("missing.sock").to_string_lossy().into_owned(),
            );
            let bg =
                crate::devmap::cli::bind_test_binary_for_worker(bin.to_string_lossy().into_owned());
            (d, ep, bg)
        };
        let prepared = reg
            .run_speculative_slot(&lane, &base, 1, &stop_flag)
            .expect("speculative slot should return a SpeculativePrepared outcome");
        assert!(
            matches!(
                prepared.prepared,
                SpeculativePrepOutcome::NeedsFullExecution("several_batches")
            ),
            "multi-batch caller-callee stack must defer to NeedsFullExecution"
        );
        assert_eq!(
            verify_calls.load(Ordering::SeqCst),
            0,
            "speculative slot must not verify a caller ahead of its unlanded callee"
        );
    }

    #[test]
    fn merge_planner_batches_body_only_callee_and_caller_edits_in_parallel() {
        let dir = seed_indexed_repo_with_shared_callee_and_two_callers_csr();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "main"]);

        // Caller edits its own body; callee makes a body-only edit (signature unchanged).
        let caller_oid = make_branch_commit(
            repo,
            "feat/caller-body",
            "src/caller_1.rs",
            "pub fn probe_caller_1() -> i32 { crate::callee::probe_callee() + 10 }\n",
            &base,
        );
        let callee_oid = make_branch_commit(
            repo,
            "feat/callee-body",
            "src/callee.rs",
            "pub fn probe_callee() -> i32 { 42 }\n",
            &base,
        );
        git(repo, &["checkout", "-q", "main"]);

        let report = plan_merge_queue_report(
            &repo.to_string_lossy(),
            Some(&base),
            &[caller_oid.clone(), callee_oid.clone()],
            Vec::new(),
            Some(5_000),
        )
        .expect("plan_merge_queue_report should succeed");
        assert!(
            report.verified,
            "expected verified AST-backed plan, got status={} degraded_reason={:?}",
            report.status, report.degraded_reason
        );
        assert_eq!(report.status, "clean");
        assert!(report.degraded_reason.is_none());
        assert!(
            report.conflict_matrix.is_empty(),
            "body-only callee edit must not create a hard 1-hop conflict: {:?}",
            report.conflict_matrix
        );
        assert!(
            !report.advisory_links.is_empty(),
            "body-only 1-hop pair should be recorded as a soft advisory link"
        );
        assert_eq!(
            report.compatible_batches.len(),
            1,
            "body-only caller/callee edits must land in one compatible batch: {:?}",
            report.compatible_batches
        );

        let reg = Arc::new(LandQueueRegistry::with_verifier(
            LandQueueConfig {
                window: Duration::from_millis(40),
                ..Default::default()
            },
            passing_scratch_verifier(),
        ));
        #[cfg(unix)]
        let _no_stand_ins = no_worker_stand_ins();
        let results = reg.submit_batch_with_plan(vec![
            app_request(repo, "feat/caller-body", "main", &caller_oid),
            app_request(repo, "feat/callee-body", "main", &callee_oid),
        ]);
        assert_eq!(results.len(), 2);
        let (caller_res, caller_meta) = &results[0];
        let (callee_res, callee_meta) = &results[1];
        caller_res.as_ref().expect("caller should land");
        callee_res.as_ref().expect("callee should land");
        assert!(caller_meta.plan_applied);
        assert!(callee_meta.plan_applied);
        assert_eq!(caller_meta.batch_index, Some(0));
        assert_eq!(callee_meta.batch_index, Some(0));
    }

    #[test]
    fn merge_planner_batches_comment_only_callee_edit_in_parallel_without_conflicts() {
        let dir = seed_indexed_repo_with_caller_callee_csr();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "main"]);

        let caller_oid = make_branch_commit(
            repo,
            "feat/caller-edit",
            "src/caller.rs",
            "pub fn probe_caller() -> i32 { crate::callee::probe_callee() + 5 }\n",
            &base,
        );
        let callee_comment_oid = make_branch_commit(
            repo,
            "feat/callee-comment",
            "src/callee.rs",
            "// Clarifying comment only\npub fn probe_callee() -> i32 { 1 }\n",
            &base,
        );
        git(repo, &["checkout", "-q", "main"]);

        let report = plan_merge_queue_report(
            &repo.to_string_lossy(),
            Some(&base),
            &[caller_oid.clone(), callee_comment_oid.clone()],
            Vec::new(),
            Some(5_000),
        )
        .expect("plan_merge_queue_report should succeed");
        assert!(
            report.verified,
            "expected verified AST-backed plan, got status={} degraded_reason={:?}",
            report.status, report.degraded_reason
        );
        assert_eq!(report.status, "clean");
        assert!(report.degraded_reason.is_none());
        assert!(
            report.conflict_matrix.is_empty(),
            "comment-only callee edit must not produce hard conflicts: {:?}",
            report.conflict_matrix
        );
        assert_eq!(
            report.compatible_batches.len(),
            1,
            "comment-only callee edit must batch in parallel with caller: {:?}",
            report.compatible_batches
        );

        let reg = Arc::new(LandQueueRegistry::with_verifier(
            LandQueueConfig {
                window: Duration::from_millis(40),
                ..Default::default()
            },
            passing_scratch_verifier(),
        ));
        #[cfg(unix)]
        let _no_stand_ins = no_worker_stand_ins();
        let results = reg.submit_batch_with_plan(vec![
            app_request(repo, "feat/caller-edit", "main", &caller_oid),
            app_request(repo, "feat/callee-comment", "main", &callee_comment_oid),
        ]);
        assert_eq!(results.len(), 2);
        let (caller_res, caller_meta) = &results[0];
        let (callee_res, callee_meta) = &results[1];
        caller_res.as_ref().expect("caller should land");
        callee_res.as_ref().expect("callee should land");
        assert!(caller_meta.plan_applied);
        assert!(callee_meta.plan_applied);
        assert_eq!(caller_meta.batch_index, Some(0));
        assert_eq!(callee_meta.batch_index, Some(0));
    }

    #[test]
    fn merge_planner_extracts_ast_deltas_for_newly_added_files_and_surfaces_symbol_conflicts() {
        let dir = seed_indexed_repo_with_caller_callee_csr();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "main"]);

        // Branch 1 adds a brand-new file (absent from the base DevMap index) calling `probe_callee`.
        let new_caller_oid = make_branch_commit(
            repo,
            "feat/new-caller",
            "src/new_consumer.rs",
            "pub fn consume_callee() -> i32 { crate::callee::probe_callee() + 1 }\n",
            &base,
        );
        // Branch 2 changes `probe_callee`'s signature (declaration drift).
        let callee_sig_oid = make_branch_commit(
            repo,
            "feat/callee-sig",
            "src/callee.rs",
            "pub fn probe_callee() -> i64 { 42 }\n",
            &base,
        );
        git(repo, &["checkout", "-q", "main"]);

        let report = plan_merge_queue_report(
            &repo.to_string_lossy(),
            Some(&base),
            &[new_caller_oid.clone(), callee_sig_oid.clone()],
            Vec::new(),
            Some(5_000),
        )
        .expect("plan_merge_queue_report should succeed");
        assert!(
            report.verified,
            "expected verified AST-backed plan, got status={} degraded_reason={:?}",
            report.status, report.degraded_reason
        );
        assert_eq!(report.status, "conflicts");
        assert_eq!(report.has_conflicts, Some(true));
        assert!(
            report.conflict_matrix.iter().any(|edge| {
                edge.relation == "caller_callee_1hop"
                    && edge.caller_callee_edges.iter().any(|link| {
                        link.caller_file == "src/new_consumer.rs"
                            && link.callee_file == "src/callee.rs"
                    })
            }),
            "newly added file must populate AST delta call edges and surface 1-hop conflict: {:?}",
            report.conflict_matrix
        );
        assert_eq!(
            report.compatible_batches.len(),
            2,
            "declaration-drifted callee must split ahead of newly added caller: {:?}",
            report.compatible_batches
        );
        assert_eq!(report.compatible_batches[0].targets, vec![callee_sig_oid]);
        assert_eq!(report.compatible_batches[1].targets, vec![new_caller_oid]);
    }

    #[cfg(feature = "research-speculative-train")]
    #[test]
    fn run_speculative_slot_stays_ready_for_body_only_and_comment_only_caller_callee_edits() {
        let dir = seed_indexed_repo_with_shared_callee_and_two_callers_csr();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "main"]);

        let caller_oid = make_branch_commit(
            repo,
            "feat/caller-1",
            "src/caller_1.rs",
            "pub fn probe_caller_1() -> i32 { crate::callee::probe_callee() + 10 }\n",
            &base,
        );
        let callee_oid = make_branch_commit(
            repo,
            "feat/callee-body",
            "src/callee.rs",
            "// body-only edit\npub fn probe_callee() -> i32 { 42 }\n",
            &base,
        );
        git(repo, &["checkout", "-q", "main"]);

        let verify_calls = Arc::new(AtomicUsize::new(0));
        let verify_calls_clone = Arc::clone(&verify_calls);
        let reg = LandQueueRegistry::with_verifier(
            LandQueueConfig {
                window: Duration::from_millis(1),
                speculative_train_enabled: true,
                ..Default::default()
            },
            Arc::new(move |_repo: &Path, _candidate: &str| {
                verify_calls_clone.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }),
        );

        let lane = Arc::new(Lane {
            key: LaneKey {
                repo_common_dir: repo.join(".git"),
                target_branch: "main".to_string(),
            },
            queue: Mutex::new(VecDeque::new()),
            cv: Condvar::new(),
            max_size: Mutex::new(8),
            conflict_cache: Mutex::new(ConflictVerdictCache::new()),
            active_speculation: Mutex::new(ActiveSpeculationState::default()),
        });

        {
            let mut q = lane.queue.lock().unwrap();
            let past = Instant::now() - Duration::from_secs(1);
            for (id, (branch, oid)) in [
                ("feat/caller-1", &caller_oid),
                ("feat/callee-body", &callee_oid),
            ]
            .into_iter()
            .enumerate()
            {
                let mut req = app_request(repo, branch, "main", oid);
                req.verify_in_scratch = true;
                q.push_back(Arc::new(QueueEntry {
                    id: (id + 1) as u64,
                    req,
                    enqueued: past,
                    state: Mutex::new(EntryState::Queued),
                    outcome: Mutex::new(None),
                    plan_meta: Mutex::new(LandPlanMeta::default()),
                    done_cv: Condvar::new(),
                }));
            }
        }

        let stop_flag = AtomicBool::new(false);
        let prepared = reg
            .run_speculative_slot(&lane, &base, 1, &stop_flag)
            .expect("speculative slot should return a SpeculativePrepared outcome");
        assert!(
            matches!(prepared.prepared, SpeculativePrepOutcome::Ready(_)),
            "parallel-safe body/comment-only caller-callee edits must keep speculative merge train active"
        );
        assert_eq!(
            verify_calls.load(Ordering::SeqCst),
            1,
            "speculative slot should verify the single compatible batch"
        );
    }

    #[test]
    fn quarantined_merge_tree_conflict_feeds_back_as_external_conflict_pair_so_unaffected_lanes_land(
    ) {
        let dir = seed_indexed_repo_with_caller_callee_csr();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "main"]);

        // Two branches that conflict ONLY on non-code `notes.txt` (CSR does not flag them)
        // plus one completely unaffected branch editing `src/clean.rs`.
        let conflict_a_oid = make_branch_commit(
            repo,
            "feat/conflict-a",
            "notes.txt",
            "conflict from lane A\n",
            &base,
        );
        let conflict_b_oid = make_branch_commit(
            repo,
            "feat/conflict-b",
            "notes.txt",
            "conflict from lane B\n",
            &base,
        );
        let clean_oid = make_branch_commit(
            repo,
            "feat/clean",
            "src/clean.rs",
            "pub fn probe_clean() -> i32 { 99 }\n",
            &base,
        );
        git(repo, &["checkout", "-q", "main"]);

        let reg = Arc::new(LandQueueRegistry::with_verifier(
            LandQueueConfig {
                window: Duration::from_millis(40),
                ..Default::default()
            },
            passing_scratch_verifier(),
        ));

        #[cfg(unix)]
        let (_mock_dir, _ep_guard, _bin_guard) = {
            use std::os::unix::fs::PermissionsExt;
            let initial_report = make_verified_plan_report(
                &base,
                &[&[
                    conflict_a_oid.as_str(),
                    conflict_b_oid.as_str(),
                    clean_oid.as_str(),
                ]],
                Vec::new(),
                Vec::new(),
            );
            let replanned_report = make_verified_plan_report(
                &base,
                &[
                    &[clean_oid.as_str(), conflict_a_oid.as_str()],
                    &[conflict_b_oid.as_str()],
                ],
                vec![devmap_query::MergeQueueConflictEdge {
                    target_a: conflict_a_oid.clone(),
                    target_b: conflict_b_oid.clone(),
                    relation: "git_merge_tree".to_string(),
                    direct_symbol_overlap: 0,
                    path_add_add_collisions: 0,
                    caller_callee_links: 0,
                    git_merge_tree_conflict: true,
                    direct_symbols: Vec::new(),
                    added_path_collisions: Vec::new(),
                    caller_callee_edges: Vec::new(),
                    merge_tree_paths: vec!["notes.txt".to_string()],
                    dependency_direction: None,
                    cycle_break_edge: false,
                }],
                Vec::new(),
            );
            let d = tempfile::tempdir().unwrap();
            let bin = d.path().join("mock-devmap-ext");
            std::fs::write(
                &bin,
                format!(
                    r#"#!/bin/sh
if [ "$1" = "serve" ] && [ "$2" = "--print-socket-path" ]; then
  printf '%s\n' "{nonexistent}"
  exit 0
fi
if [ "$1" = "merge-queue-plan" ] && [ "$2" = "--help" ]; then
  printf 'Usage: devmap merge-queue-plan [OPTIONS] <TARGETS>...\n'
  exit 0
fi
for arg in "$@"; do
  if [ "$arg" = "--external-conflicts-file" ]; then
    printf '%s\n' '{replanned}'
    exit 1
  fi
done
printf '%s\n' '{initial}'
exit 0
"#,
                    nonexistent = d.path().join("no-daemon.sock").display(),
                    initial = serde_json::to_string(&initial_report).unwrap(),
                    replanned = serde_json::to_string(&replanned_report).unwrap(),
                ),
            )
            .unwrap();
            let mut perms = std::fs::metadata(&bin).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&bin, perms).unwrap();
            let ep = crate::devmap::serve::bind_test_endpoint_for_worker(
                d.path().join("missing.sock").to_string_lossy().into_owned(),
            );
            let bg =
                crate::devmap::cli::bind_test_binary_for_worker(bin.to_string_lossy().into_owned());
            (d, ep, bg)
        };

        let req_a = app_request(repo, "feat/conflict-a", "main", &conflict_a_oid);
        let req_b = app_request(repo, "feat/conflict-b", "main", &conflict_b_oid);
        let req_clean = app_request(repo, "feat/clean", "main", &clean_oid);
        let results = reg.submit_batch_with_plan(vec![req_a, req_b, req_clean]);
        assert_eq!(results.len(), 3);

        // Unaffected clean lane MUST land cleanly in batch 0.
        let (clean_res, clean_meta) = &results[2];
        let clean_out = clean_res.as_ref().expect("clean lane must land");
        assert_eq!(clean_out.branch, "feat/clean");
        assert!(clean_meta.plan_applied);
        assert_eq!(clean_meta.batch_index, Some(0));

        // Exactly one of the two conflicting lanes lands in batch 0, and the other is isolated
        // into batch 1 via ExternalConflictPair feedback and reports LandError::Conflict.
        let a_ok = results[0].0.is_ok();
        let b_ok = results[1].0.is_ok();
        assert!(
            a_ok ^ b_ok,
            "exactly one conflicting lane should land while the other conflicts: a={:?}, b={:?}",
            results[0],
            results[1]
        );
        let (loser_res, loser_meta) = if a_ok { &results[1] } else { &results[0] };
        assert!(
            matches!(loser_res, Err(LandError::Conflict { paths, .. }) if paths.iter().any(|p| p == "notes.txt")),
            "isolated conflicting lane should fail with Conflict on notes.txt: {loser_res:?}"
        );
        assert_eq!(
            loser_meta.batch_index,
            Some(1),
            "ExternalConflictPair replanning must partition conflicting lane into batch 1: {loser_meta:?}"
        );
    }

    #[test]
    fn missing_or_stale_csr_sidecar_degrades_safely_to_fifo_without_errors() {
        // 1. Missing DevMap store -> degrades to FIFO cleanly with zero errors.
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "main"]);
        let a_oid = make_branch_commit(repo, "feat/a", "a.txt", "a\n", &base);
        let b_oid = make_branch_commit(repo, "feat/b", "b.txt", "b\n", &base);
        git(repo, &["checkout", "-q", "main"]);

        let reg = Arc::new(LandQueueRegistry::with_verifier(
            LandQueueConfig {
                window: Duration::from_millis(40),
                ..Default::default()
            },
            passing_scratch_verifier(),
        ));
        let req_a = app_request(repo, "feat/a", "main", &a_oid);
        let req_b = app_request(repo, "feat/b", "main", &b_oid);
        let results = reg.submit_batch_with_plan(vec![req_a, req_b]);
        assert_eq!(results.len(), 2);
        for (res, meta) in &results {
            let out = res.as_ref().expect("FIFO fallback must land cleanly");
            assert!(!meta.plan_applied);
            assert!(meta.degraded_reason.is_some());
            assert!(out.telemetry.plan_degraded_reason.is_some());
            assert_eq!(out.telemetry.plan_batch_index, None);
        }

        // 2. Stale CSR sidecar (main advances past indexed HEAD) -> degrades to FIFO cleanly.
        let stale_dir = seed_indexed_repo_with_caller_callee_csr();
        let stale_repo = stale_dir.path();
        std::fs::write(stale_repo.join("drift.txt"), "drift\n").unwrap();
        git(stale_repo, &["add", "drift.txt"]);
        git(stale_repo, &["commit", "-q", "-m", "advance main past csr"]);
        let new_base = git(stale_repo, &["rev-parse", "main"]);
        let c_oid = make_branch_commit(stale_repo, "feat/c", "c.txt", "c\n", &new_base);
        let d_oid = make_branch_commit(stale_repo, "feat/d", "d.txt", "d\n", &new_base);
        git(stale_repo, &["checkout", "-q", "main"]);

        let req_c = app_request(stale_repo, "feat/c", "main", &c_oid);
        let req_d = app_request(stale_repo, "feat/d", "main", &d_oid);
        #[cfg(unix)]
        let _no_stand_ins = no_worker_stand_ins();
        let stale_results = reg.submit_batch_with_plan(vec![req_c, req_d]);
        assert_eq!(stale_results.len(), 2);
        for (res, meta) in &stale_results {
            let out = res.as_ref().expect("stale CSR fallback must land cleanly");
            assert!(!meta.plan_applied);
            assert!(meta.degraded_reason.is_some());
            assert!(out.telemetry.plan_degraded_reason.is_some());
        }
    }
    fn seed_devmap_file_symbols(
        repo: &Path,
        head_sha: &str,
        rel_path: &str,
        source: &str,
        symbols: &[(&str, usize, usize)],
    ) {
        let canon = repo.canonicalize().unwrap();
        let db_path = devmap_extract::paths::store_path(&canon);
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let store = devmap_store::Store::open(&db_path).unwrap();
        store.bind_repo_root(&canon).unwrap();
        drop(store);

        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute("INSERT INTO paths (id, path) VALUES (1, ?1)", [rel_path])
            .unwrap();
        let analysis = format!(
            r#"{{"total_files":1,"total_symbols":{},"total_edges":0,"dead_symbols":[],"communities":[],"status":"Ok","unresolved_calls":0}}"#,
            symbols.len()
        );
        conn.execute(
            "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
             VALUES (1, 0.0, ?1, ?2, ?3)",
            (head_sha, &analysis, canon.to_string_lossy().as_ref()),
        )
        .unwrap();
        let (grammar_ver, analyzer_ver) = devmap_extract::cache::current_payload_identity("rust");
        crate::test_support::stamp_current_resolver_epoch(&conn);
        let content_hash = devmap_extract::source_identity(source) as i64;
        let engine_json = serde_json::to_string(&devmap_extract::ExtractionEngine::TreeSitter {
            grammar: "rust".to_string(),
            grammar_version: grammar_ver.parse::<u32>().unwrap_or(1),
        })
        .unwrap();
        let sym_json: Vec<serde_json::Value> = symbols
            .iter()
            .map(|(name, start, end)| {
                serde_json::json!({
                    "name": name,
                    "qualified_name": format!("{rel_path}::{name}"),
                    "kind": "Function",
                    "span": { "start_byte": start, "end_byte": end },
                    "is_exported": true
                })
            })
            .collect();
        let extraction_json = serde_json::json!({
            "file_path": rel_path,
            "language": "rust",
            "content_hash": content_hash as u64,
            "parse_outcome": "Clean",
            "symbols": sym_json,
            "imports": [],
            "calls": []
        })
        .to_string();
        conn.execute(
            "INSERT INTO file_payloads
               (payload_id, file_id, content_hash, language,
                parse_outcome_json, engine_json, extraction_json,
                entry_wiring_json, grammar_version, analyzer_version)
             VALUES (1, 1, ?1, 'rust', '\"Clean\"', ?2, ?3, '[]', ?4, ?5)",
            (
                content_hash,
                &engine_json,
                &extraction_json,
                &grammar_ver,
                &analyzer_ver,
            ),
        )
        .unwrap();
        conn.execute(
            "INSERT INTO file_rows (file_id, payload_id, valid_from, valid_to)
             VALUES (1, 1, 1, NULL)",
            [],
        )
        .unwrap();
        for (ord, (name, start, end)) in symbols.iter().enumerate() {
            let qname = format!("{rel_path}::{name}");
            conn.execute(
                "INSERT INTO payload_nodes
                   (payload_id, ord_in_file, name, qualified_name, kind,
                    span_start, span_end, is_exported)
                 VALUES (1, ?1, ?2, ?3, 'Function', ?4, ?5, 1)",
                (ord as i64, *name, &qname, *start as i64, *end as i64),
            )
            .unwrap();
        }
    }

    #[test]
    fn tiered_resolver_auto_lands_imports_manifest_and_lockfile_with_mandatory_verify() {
        let dir = init_repo();
        let repo = dir.path();

        // Commit base files on main and create a non-protected integration target
        // so explicit verify_in_scratch = false is permitted for clean merges while
        // still proving auto-resolved conflicts always run mandatory scratch verify.
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(
            repo.join("src/main.rs"),
            "use std::collections::HashMap;\n\nfn main() {}\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("package.json"),
            "{\n  \"name\": \"demo\",\n  \"dependencies\": {\n    \"a\": \"1.0.0\"\n  }\n}\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("Cargo.lock"),
            "version = 4\n\n[[package]]\nname = \"alpha\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        git(repo, &["add", "."]);
        git(repo, &["commit", "-m", "base files"]);
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        git(repo, &["branch", "integration", &base]);

        // Branch 1 (ours) lands first.
        git(repo, &["checkout", "-b", "agent-a", &base]);
        std::fs::write(
            repo.join("src/main.rs"),
            "use std::collections::HashMap;\nuse std::fs;\n\nfn main() {}\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("package.json"),
            "{\n  \"name\": \"demo\",\n  \"dependencies\": {\n    \"a\": \"1.0.0\",\n    \"b\": \"2.0.0\"\n  }\n}\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("Cargo.lock"),
            "version = 4\n\n[[package]]\nname = \"alpha\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"beta\"\nversion = \"0.2.0\"\n",
        )
        .unwrap();
        git(repo, &["add", "."]);
        git(repo, &["commit", "-m", "agent a"]);
        let oid_a = git(repo, &["rev-parse", "HEAD"]);

        // Branch 2 (theirs) conflicts on all three files.
        git(repo, &["checkout", "-b", "agent-b", &base]);
        std::fs::write(
            repo.join("src/main.rs"),
            "use std::collections::HashMap;\nuse std::io;\n\nfn main() {}\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("package.json"),
            "{\n  \"name\": \"demo\",\n  \"dependencies\": {\n    \"a\": \"1.0.0\",\n    \"c\": \"3.0.0\"\n  }\n}\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("Cargo.lock"),
            "version = 4\n\n[[package]]\nname = \"alpha\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"gamma\"\nversion = \"0.3.0\"\n",
        )
        .unwrap();
        git(repo, &["add", "."]);
        git(repo, &["commit", "-m", "agent b"]);
        let oid_b = git(repo, &["rev-parse", "HEAD"]);
        git(repo, &["checkout", "main"]);

        let verify_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let verify_calls_ref = Arc::clone(&verify_calls);
        let registry = Arc::new(LandQueueRegistry::with_verifier(
            LandQueueConfig::default(),
            Arc::new(move |scratch, _candidate| {
                verify_calls_ref.fetch_add(1, Ordering::SeqCst);
                let rs = std::fs::read_to_string(scratch.join("src/main.rs")).unwrap();
                assert!(rs.contains("use std::fs;") && rs.contains("use std::io;"));
                assert!(!rs.contains("<<<<<<<"));
                Ok(())
            }),
        ));

        let mut req_a = app_request(repo, "agent-a", "integration", &oid_a);
        req_a.verify_in_scratch = false;
        registry
            .submit(req_a)
            .expect("agent-a lands cleanly without verification on non-protected branch");
        // Explicitly set verify_in_scratch = false on agent-b to verify
        // mandatory scratch verification for auto-resolved conflicts.
        let mut req_b = app_request(repo, "agent-b", "integration", &oid_b);
        req_b.verify_in_scratch = false;
        let outcome = registry
            .submit(req_b)
            .expect("agent-b must auto-resolve and land cleanly");
        assert_eq!(
            verify_calls.load(Ordering::SeqCst),
            1,
            "auto-resolved merge must always run verify_in_scratch"
        );
        assert_eq!(
            git(repo, &["rev-parse", "refs/heads/integration"]),
            outcome.landed_oid
        );

        let merged_rs = git(repo, &["show", "refs/heads/integration:src/main.rs"]);
        assert!(merged_rs.contains("use std::fs;"));
        assert!(merged_rs.contains("use std::io;"));
        let merged_pkg: serde_json::Value =
            serde_json::from_str(&git(repo, &["show", "refs/heads/integration:package.json"]))
                .unwrap();
        assert_eq!(merged_pkg["dependencies"]["b"], "2.0.0");
        assert_eq!(merged_pkg["dependencies"]["c"], "3.0.0");
        let merged_lock = git(repo, &["show", "refs/heads/integration:Cargo.lock"]);
        assert!(merged_lock.contains("name = \"beta\""));
        assert!(merged_lock.contains("name = \"gamma\""));

        let proposals =
            crate::engine::land_proposals::list_proposals(repo, Some("integration")).unwrap();
        assert!(
            proposals.is_empty(),
            "clean auto-land must not leave any proposal refs"
        );
    }

    #[test]
    fn tiered_resolver_auto_lands_devmap_symbol_disjoint_edits() {
        let dir = init_repo();
        let repo = dir.path();

        let base_src = "use std::collections::HashMap;\n\nfn alpha() -> i32 {\n    1\n}\nfn beta() -> i32 {\n    2\n}\n";
        let alpha_start = base_src.find("fn alpha").unwrap();
        let alpha_end = base_src[alpha_start..].find('}').unwrap() + alpha_start + 1;
        let beta_start = base_src.find("fn beta").unwrap();
        let beta_end = base_src[beta_start..].find('}').unwrap() + beta_start + 1;

        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/lib.rs"), base_src).unwrap();
        git(repo, &["add", "src/lib.rs"]);
        git(repo, &["commit", "-m", "base lib"]);
        let base = git(repo, &["rev-parse", "refs/heads/main"]);

        seed_devmap_file_symbols(
            repo,
            &base,
            "src/lib.rs",
            base_src,
            &[
                ("alpha", alpha_start, alpha_end),
                ("beta", beta_start, beta_end),
            ],
        );

        let ours_src = "use std::collections::HashMap;\nuse std::fs;\n\nfn alpha() -> i32 {\n    10\n}\nfn beta() -> i32 {\n    2\n}\n";
        let theirs_src = "use std::collections::HashMap;\nuse std::io;\n\nfn alpha() -> i32 {\n    1\n}\nfn beta() -> i32 {\n    20\n}\n";
        let oid_a = make_branch_commit(repo, "sym-a", "src/lib.rs", ours_src, &base);
        let oid_b = make_branch_commit(repo, "sym-b", "src/lib.rs", theirs_src, &base);

        let registry = Arc::new(LandQueueRegistry::with_verifier(
            LandQueueConfig::default(),
            Arc::new(|_scratch, _candidate| Ok(())),
        ));

        registry
            .submit(app_request(repo, "sym-a", "main", &oid_a))
            .expect("sym-a lands cleanly");

        // Simulate DevMap re-indexing `main` after `sym-a` landed: latest
        // generation now holds `ours_src`'s content_hash, while generation 1's
        // base payload remains in `file_payloads`.
        let main_after_a = git(repo, &["rev-parse", "refs/heads/main"]);
        let oa_start = ours_src.find("fn alpha").unwrap();
        let oa_end = ours_src[oa_start..].find('}').unwrap() + oa_start + 1;
        let ob_start = ours_src.find("fn beta").unwrap();
        let ob_end = ours_src[ob_start..].find('}').unwrap() + ob_start + 1;
        append_devmap_generation_symbols(
            repo,
            2,
            2,
            &main_after_a,
            "src/lib.rs",
            ours_src,
            &[("alpha", oa_start, oa_end), ("beta", ob_start, ob_end)],
        );

        let landed = registry
            .submit(app_request(repo, "sym-b", "main", &oid_b))
            .expect(
                "disjoint DevMap symbol edits must auto-resolve and land even after HEAD re-index",
            );
        assert_eq!(
            git(repo, &["rev-parse", "refs/heads/main"]),
            landed.landed_oid
        );

        let merged = git(repo, &["show", "refs/heads/main:src/lib.rs"]);
        assert!(merged.contains("use std::fs;"));
        assert!(merged.contains("use std::io;"));
        assert!(merged.contains("10"));
        assert!(merged.contains("20"));
        assert!(!merged.contains("<<<<<<<"));
    }

    fn append_devmap_generation_symbols(
        repo: &Path,
        gen_id: i64,
        payload_id: i64,
        head_sha: &str,
        rel_path: &str,
        source: &str,
        symbols: &[(&str, usize, usize)],
    ) {
        let canon = repo.canonicalize().unwrap();
        let db_path = devmap_extract::paths::store_path(&canon);
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let analysis = format!(
            r#"{{"total_files":1,"total_symbols":{},"total_edges":0,"dead_symbols":[],"communities":[],"status":"Ok","unresolved_calls":0}}"#,
            symbols.len()
        );
        conn.execute(
            "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            (
                gen_id,
                gen_id as f64,
                head_sha,
                &analysis,
                canon.to_string_lossy().as_ref(),
            ),
        )
        .unwrap();
        let (grammar_ver, analyzer_ver) = devmap_extract::cache::current_payload_identity("rust");
        let content_hash = devmap_extract::source_identity(source) as i64;
        let engine_json = serde_json::to_string(&devmap_extract::ExtractionEngine::TreeSitter {
            grammar: "rust".to_string(),
            grammar_version: grammar_ver.parse::<u32>().unwrap_or(1),
        })
        .unwrap();
        let sym_json: Vec<serde_json::Value> = symbols
            .iter()
            .map(|(name, start, end)| {
                serde_json::json!({
                    "name": name,
                    "qualified_name": format!("{rel_path}::{name}"),
                    "kind": "Function",
                    "span": { "start_byte": start, "end_byte": end },
                    "is_exported": true
                })
            })
            .collect();
        let extraction_json = serde_json::json!({
            "file_path": rel_path,
            "language": "rust",
            "content_hash": content_hash as u64,
            "parse_outcome": "Clean",
            "symbols": sym_json,
            "imports": [],
            "calls": []
        })
        .to_string();
        conn.execute(
            "INSERT INTO file_payloads
               (payload_id, file_id, content_hash, language,
                parse_outcome_json, engine_json, extraction_json,
                entry_wiring_json, grammar_version, analyzer_version)
             VALUES (?1, 1, ?2, 'rust', '\"Clean\"', ?3, ?4, '[]', ?5, ?6)",
            (
                payload_id,
                content_hash,
                &engine_json,
                &extraction_json,
                &grammar_ver,
                &analyzer_ver,
            ),
        )
        .unwrap();
        conn.execute(
            "UPDATE file_rows SET valid_to = ?1 WHERE file_id = 1 AND valid_to IS NULL",
            [gen_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO file_rows (file_id, payload_id, valid_from, valid_to)
             VALUES (1, ?1, ?2, NULL)",
            (payload_id, gen_id),
        )
        .unwrap();
        for (ord, (name, start, end)) in symbols.iter().enumerate() {
            let qname = format!("{rel_path}::{name}");
            conn.execute(
                "INSERT INTO payload_nodes
                   (payload_id, ord_in_file, name, qualified_name, kind,
                    span_start, span_end, is_exported)
                 VALUES (?1, ?2, ?3, ?4, 'Function', ?5, ?6, 1)",
                (
                    payload_id,
                    ord as i64,
                    *name,
                    &qname,
                    *start as i64,
                    *end as i64,
                ),
            )
            .unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn tiered_resolver_pruned_generation_falls_back_to_bound_devmap_cli() {
        use std::os::unix::fs::PermissionsExt;

        let dir = init_repo();
        let repo = dir.path();

        let base_src = "use std::collections::HashMap;\n\nfn alpha() -> i32 {\n    1\n}\nfn beta() -> i32 {\n    2\n}\n";
        let alpha_start = base_src.find("fn alpha").unwrap();
        let alpha_end = base_src[alpha_start..].find('}').unwrap() + alpha_start + 1;
        let beta_start = base_src.find("fn beta").unwrap();
        let beta_end = base_src[beta_start..].find('}').unwrap() + beta_start + 1;

        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/lib.rs"), base_src).unwrap();
        git(repo, &["add", "src/lib.rs"]);
        git(repo, &["commit", "-m", "base lib"]);
        let base = git(repo, &["rev-parse", "refs/heads/main"]);

        // Build a separate fixture DevMap store representing what the local
        // `devmap` CLI extracts on-demand from `base_src`.
        let cli_fixture_dir = tempfile::tempdir().unwrap();
        seed_devmap_file_symbols(
            cli_fixture_dir.path(),
            &base,
            "src/lib.rs",
            base_src,
            &[
                ("alpha", alpha_start, alpha_end),
                ("beta", beta_start, beta_end),
            ],
        );
        let cli_fixture_db =
            devmap_extract::paths::store_path(cli_fixture_dir.path().canonicalize().unwrap());

        let rel_store = devmap_extract::paths::store_path(Path::new("."));
        let rel_store_parent = rel_store.parent().unwrap();
        let stub_script = cli_fixture_dir.path().join("devmap-stub.sh");
        std::fs::write(
            &stub_script,
            format!(
                "#!/bin/sh\nmkdir -p '{}'\ncp '{}' '{}'\nprintf '{{\"ok\":true}}\\n'\n",
                rel_store_parent.display(),
                cli_fixture_db.display(),
                rel_store.display(),
            ),
        )
        .unwrap();
        let mut perms = std::fs::metadata(&stub_script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&stub_script, perms).unwrap();

        // Seed repo store at base, land sym-a, re-index HEAD, and prune generation 1.
        seed_devmap_file_symbols(
            repo,
            &base,
            "src/lib.rs",
            base_src,
            &[
                ("alpha", alpha_start, alpha_end),
                ("beta", beta_start, beta_end),
            ],
        );

        let ours_src = "use std::collections::HashMap;\nuse std::fs;\n\nfn alpha() -> i32 {\n    10\n}\nfn beta() -> i32 {\n    2\n}\n";
        let theirs_src = "use std::collections::HashMap;\nuse std::io;\n\nfn alpha() -> i32 {\n    1\n}\nfn beta() -> i32 {\n    20\n}\n";
        let oid_a = make_branch_commit(repo, "sym-a", "src/lib.rs", ours_src, &base);
        let oid_b = make_branch_commit(repo, "sym-b", "src/lib.rs", theirs_src, &base);

        let registry = Arc::new(LandQueueRegistry::with_verifier(
            LandQueueConfig::default(),
            Arc::new(|_scratch, _candidate| Ok(())),
        ));

        registry
            .submit(app_request(repo, "sym-a", "main", &oid_a))
            .expect("sym-a lands cleanly");

        let main_after_a = git(repo, &["rev-parse", "refs/heads/main"]);
        let oa_start = ours_src.find("fn alpha").unwrap();
        let oa_end = ours_src[oa_start..].find('}').unwrap() + oa_start + 1;
        let ob_start = ours_src.find("fn beta").unwrap();
        let ob_end = ours_src[ob_start..].find('}').unwrap() + ob_start + 1;
        append_devmap_generation_symbols(
            repo,
            2,
            2,
            &main_after_a,
            "src/lib.rs",
            ours_src,
            &[("alpha", oa_start, oa_end), ("beta", ob_start, ob_end)],
        );

        // Prune generation 1 completely (no active pins because queue is idle).
        let pruned = registry
            .prune_devmap_generations_for_repo(repo, 1)
            .expect("prune generations");
        assert_eq!(pruned, 1, "generation 1 must be pruned");

        // Bind the devmap CLI stub (without holding env_serial across the
        // Land Queue worker thread) and verify sym-b still resolves via fallback.
        let _binding =
            crate::devmap::cli::bind_test_binary_for_worker(stub_script.to_string_lossy());
        let landed = registry
            .submit(app_request(repo, "sym-b", "main", &oid_b))
            .expect("pruned generation must resolve via bound devmap CLI fallback");
        assert_eq!(
            git(repo, &["rev-parse", "refs/heads/main"]),
            landed.landed_oid
        );
        let merged = git(repo, &["show", "refs/heads/main:src/lib.rs"]);
        assert!(merged.contains("10"));
        assert!(merged.contains("20"));
        assert!(!merged.contains("<<<<<<<"));
    }

    #[test]
    fn tiered_resolver_overlapping_symbol_parks_proposal_with_marker_free_sibling() {
        let dir = init_repo();
        let repo = dir.path();

        let base_lib = "fn shared() -> i32 {\n    1\n}\n";
        let shared_end = base_lib.find('}').unwrap() + 1;
        let base_imports = "use std::collections::HashMap;\n\nfn helper() {}\n";

        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/lib.rs"), base_lib).unwrap();
        std::fs::write(repo.join("src/imports.rs"), base_imports).unwrap();
        git(repo, &["add", "."]);
        git(repo, &["commit", "-m", "base"]);
        let base = git(repo, &["rev-parse", "refs/heads/main"]);

        seed_devmap_file_symbols(
            repo,
            &base,
            "src/lib.rs",
            base_lib,
            &[("shared", 0, shared_end)],
        );

        // Branch A edits both files.
        git(repo, &["checkout", "-b", "overlap-a", &base]);
        std::fs::write(
            repo.join("src/lib.rs"),
            "fn shared() -> i32 {\n    100\n}\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("src/imports.rs"),
            "use std::collections::HashMap;\nuse std::fs;\n\nfn helper() {}\n",
        )
        .unwrap();
        git(repo, &["add", "."]);
        git(repo, &["commit", "-m", "overlap a"]);
        let oid_a = git(repo, &["rev-parse", "HEAD"]);

        // Branch B edits the SAME function `shared` AND adds a disjoint import in sibling file.
        git(repo, &["checkout", "-b", "overlap-b", &base]);
        std::fs::write(
            repo.join("src/lib.rs"),
            "fn shared() -> i32 {\n    200\n}\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("src/imports.rs"),
            "use std::collections::HashMap;\nuse std::io;\n\nfn helper() {}\n",
        )
        .unwrap();
        git(repo, &["add", "."]);
        git(repo, &["commit", "-m", "overlap b"]);
        let oid_b = git(repo, &["rev-parse", "HEAD"]);
        git(repo, &["checkout", "main"]);

        let registry = Arc::new(LandQueueRegistry::with_verifier(
            LandQueueConfig::default(),
            Arc::new(|_scratch, _candidate| Ok(())),
        ));
        let landed_a = registry
            .submit(app_request(repo, "overlap-a", "main", &oid_a))
            .expect("overlap-a lands");
        let err = registry
            .submit(app_request(repo, "overlap-b", "main", &oid_b))
            .expect_err("overlapping symbol edit must fail closed");
        assert!(matches!(err, LandError::Conflict { .. }));
        assert_eq!(
            git(repo, &["rev-parse", "refs/heads/main"]),
            landed_a.landed_oid,
            "target branch must not advance on overlapping symbol conflict"
        );

        let pkg = crate::engine::land_proposals::read_proposal(repo, "main", &oid_b)
            .unwrap()
            .expect("proposal ref must be parked");
        let imports_file = pkg
            .files
            .iter()
            .find(|f| f.path == "src/imports.rs")
            .expect("sibling imports file in proposal");
        let imports_text = String::from_utf8(imports_file.bytes.clone()).unwrap();
        assert!(
            imports_text.contains("use std::fs;") && imports_text.contains("use std::io;"),
            "resolved sibling must contain merged imports: {imports_text}"
        );
        assert!(
            !imports_text.contains("<<<<<<<"),
            "resolved sibling must be marker-free"
        );

        let lib_file = pkg
            .files
            .iter()
            .find(|f| f.path == "src/lib.rs")
            .expect("unresolved lib file in proposal");
        let lib_text = String::from_utf8(lib_file.bytes.clone()).unwrap();
        assert!(
            lib_text.contains("<<<<<<<"),
            "unresolved symbol file must preserve raw conflict markers"
        );
    }

    /// One lane splits a folder between two new ones, the other adds a file to
    /// the old one. The lanes share no path, git calls it a conflict all the same
    /// (`directory rename split`), and it leaves no file unmerged. With nothing to
    /// settle, or with only `package.json`, the lane must not land as resolved.
    #[test]
    fn a_conflict_that_names_no_file_is_not_landed_as_resolved() {
        let manifest = |added: &str| {
            format!("{{\n  \"name\": \"demo\",\n  \"dependencies\": {{\n    \"a\": \"1.0.0\"{added}\n  }}\n}}\n")
        };
        for with_manifest in [false, true] {
            let dir = init_repo();
            let repo = dir.path();
            for folder in ["old", "left", "right"] {
                std::fs::create_dir_all(repo.join(folder)).unwrap();
            }
            for name in ["one", "two"] {
                let text = format!("{name} first\n{name} second\n{name} third\n");
                std::fs::write(repo.join("old").join(name), text).unwrap();
            }
            std::fs::write(repo.join("package.json"), manifest("")).unwrap();
            git(repo, &["add", "."]);
            git(repo, &["commit", "-q", "-m", "a folder of two files"]);
            let base = git(repo, &["rev-parse", "refs/heads/main"]);

            git(repo, &["checkout", "-q", "-b", "splits", &base]);
            git(repo, &["mv", "old/one", "left/one"]);
            git(repo, &["mv", "old/two", "right/two"]);
            if with_manifest {
                let text = manifest(",\n    \"b\": \"2.0.0\"");
                std::fs::write(repo.join("package.json"), text).unwrap();
            }
            git(repo, &["commit", "-q", "-am", "split the folder"]);
            let splits = git(repo, &["rev-parse", "HEAD"]);

            git(repo, &["checkout", "-q", "-b", "adds", &base]);
            std::fs::write(repo.join("old/new"), "new\n").unwrap();
            if with_manifest {
                let text = manifest(",\n    \"c\": \"3.0.0\"");
                std::fs::write(repo.join("package.json"), text).unwrap();
            }
            git(repo, &["add", "."]);
            git(repo, &["commit", "-q", "-m", "add to the folder"]);
            let adds = git(repo, &["rev-parse", "HEAD"]);
            git(repo, &["checkout", "-q", "main"]);

            let registry = Arc::new(LandQueueRegistry::with_verifier(
                LandQueueConfig::default(),
                Arc::new(|_scratch, _candidate| Ok(())),
            ));
            let landed = registry
                .submit(app_request(repo, "splits", "main", &splits))
                .expect("the split lands on its own");
            let err = registry
                .submit(app_request(repo, "adds", "main", &adds))
                .expect_err("git calls this merge a conflict");
            assert!(matches!(err, LandError::Conflict { .. }), "{err:?}");
            assert_eq!(
                git(repo, &["rev-parse", "refs/heads/main"]),
                landed.landed_oid,
                "with_manifest={with_manifest}"
            );
            let parked = crate::engine::land_proposals::read_proposal(repo, "main", &adds).unwrap();
            assert!(parked.is_none(), "{parked:?}");
        }
    }

    #[test]
    fn tiered_resolver_failing_scratch_verify_blocks_land_and_parks_proposal() {
        let dir = init_repo();
        let repo = dir.path();

        std::fs::write(
            repo.join("package.json"),
            "{\n  \"name\": \"demo\",\n  \"dependencies\": {\n    \"a\": \"1.0.0\"\n  }\n}\n",
        )
        .unwrap();
        git(repo, &["add", "package.json"]);
        git(repo, &["commit", "-m", "base pkg"]);
        let base = git(repo, &["rev-parse", "refs/heads/main"]);

        let oid_a = make_branch_commit(
            repo,
            "pkg-a",
            "package.json",
            "{\n  \"name\": \"demo\",\n  \"dependencies\": {\n    \"a\": \"1.0.0\",\n    \"b\": \"2.0.0\"\n  }\n}\n",
            &base,
        );
        let oid_b = make_branch_commit(
            repo,
            "pkg-b",
            "package.json",
            "{\n  \"name\": \"demo\",\n  \"dependencies\": {\n    \"a\": \"1.0.0\",\n    \"c\": \"3.0.0\"\n  }\n}\n",
            &base,
        );

        let fail_verify = Arc::new(AtomicBool::new(false));
        let fail_verify_ref = Arc::clone(&fail_verify);
        let registry = Arc::new(LandQueueRegistry::with_verifier(
            LandQueueConfig::default(),
            Arc::new(move |_scratch, _candidate| {
                if fail_verify_ref.load(Ordering::SeqCst) {
                    Err("scratch tests failed".into())
                } else {
                    Ok(())
                }
            }),
        ));
        let landed_a = registry
            .submit(app_request(repo, "pkg-a", "main", &oid_a))
            .expect("pkg-a lands without conflict");
        fail_verify.store(true, Ordering::SeqCst);
        let err = registry
            .submit(app_request(repo, "pkg-b", "main", &oid_b))
            .expect_err("failing scratch test must block auto-resolved land");
        assert!(matches!(err, LandError::Failed { .. }));
        assert_eq!(
            git(repo, &["rev-parse", "refs/heads/main"]),
            landed_a.landed_oid,
            "main must not advance when scratch verify fails"
        );

        let proposals = crate::engine::land_proposals::list_proposals(repo, Some("main")).unwrap();
        assert_eq!(
            proposals.len(),
            1,
            "failed scratch verify on auto-resolved candidate must park a proposal ref"
        );
        assert_eq!(proposals[0].source_commit_oid, oid_b);
    }

    #[test]
    fn tiered_resolver_reuses_verdict_cache_across_unrelated_tip_move() {
        let dir = init_repo();
        let repo = dir.path();

        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(
            repo.join("src/main.rs"),
            "use std::collections::HashMap;\n\nfn main() {}\n",
        )
        .unwrap();
        git(repo, &["add", "src/main.rs"]);
        git(repo, &["commit", "-m", "base"]);
        let base = git(repo, &["rev-parse", "refs/heads/main"]);

        let oid_a = make_branch_commit(
            repo,
            "cache-a",
            "src/main.rs",
            "use std::collections::HashMap;\nuse std::fs;\n\nfn main() {}\n",
            &base,
        );
        let oid_b = make_branch_commit(
            repo,
            "cache-b",
            "src/main.rs",
            "use std::collections::HashMap;\nuse std::io;\n\nfn main() {}\n",
            &base,
        );

        // Simulate a CAS race on the first attempt for cache-b where an unrelated
        // commit lands on main, forcing a rebuild against the new tip.
        let gate_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let gate_calls_ref = Arc::clone(&gate_calls);
        let gate: BatchUpdateGate = Arc::new(move |ctx| {
            let n = gate_calls_ref.fetch_add(1, Ordering::SeqCst);
            if n == 1 {
                // Advance main with an unrelated file before returning LostCas.
                let unrelated = make_branch_commit(
                    ctx.repo,
                    "unrelated-race",
                    "unrelated.txt",
                    "concurrent\n",
                    ctx.old_tip,
                );
                git(ctx.repo, &["update-ref", "refs/heads/main", &unrelated]);
                BatchUpdateDecision::LostCas("simulated concurrent tip move".into())
            } else {
                BatchUpdateDecision::Allow
            }
        });

        let verify_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let verify_calls_ref = Arc::clone(&verify_calls);
        let registry = Arc::new(LandQueueRegistry::with_batch_gate_and_verifier(
            LandQueueConfig::default(),
            gate,
            Arc::new(move |_scratch, _candidate| {
                verify_calls_ref.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }),
        ));

        registry
            .submit(app_request(repo, "cache-a", "main", &oid_a))
            .expect("cache-a lands");
        verify_calls.store(0, Ordering::SeqCst);
        let outcome = registry
            .submit(app_request(repo, "cache-b", "main", &oid_b))
            .expect("cache-b must retry with cached verdicts and land");
        assert!(
            outcome.telemetry.quarantine_runs >= 2,
            "expected retry after LostCas"
        );
        assert_eq!(
            verify_calls.load(Ordering::SeqCst),
            2,
            "new candidate tree after tip move must be re-verified in scratch"
        );
        let merged = git(repo, &["show", "refs/heads/main:src/main.rs"]);
        assert!(merged.contains("use std::fs;"));
        assert!(merged.contains("use std::io;"));
        let unrelated = git(repo, &["show", "refs/heads/main:unrelated.txt"]);
        assert_eq!(unrelated.trim(), "concurrent");
    }

    #[test]
    fn parallel_bisection_verifies_halves_concurrently_and_lands_clean_branches() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);

        let mut reqs = Vec::new();
        for i in 0..4 {
            let file = if i == 3 {
                "bad_parallel.txt".to_string()
            } else {
                format!("good_parallel_{i}.txt")
            };
            let oid = make_branch_commit(repo, &format!("pbi-{i}"), &file, "ok\n", &base);
            reqs.push(app_request(repo, format!("pbi-{i}"), "main", oid));
        }

        // The first two halves meet inside the verifier: each waits there until
        // the other has arrived, so the proof is the meeting and not two sleeps
        // that happen to overlap. The timeout is only ever spent on failure.
        let halves_inside = Arc::new((Mutex::new(0usize), Condvar::new()));
        let met = Arc::new(AtomicBool::new(false));
        let halves_inside_ref = Arc::clone(&halves_inside);
        let met_ref = Arc::clone(&met);

        let verifier: ScratchVerifier = Arc::new(move |scratch, candidate| {
            let is_bad = scratch.join("bad_parallel.txt").exists();
            let has_first = scratch.join("good_parallel_0.txt").exists();
            let whole_batch = is_bad && has_first;
            if !whole_batch && !met_ref.load(Ordering::SeqCst) {
                let (inside, arrived) = &*halves_inside_ref;
                let mut inside = inside.lock().unwrap();
                *inside += 1;
                arrived.notify_all();
                let (mut inside, _) = arrived
                    .wait_timeout_while(inside, Duration::from_secs(30), |n| {
                        *n < 2 && !met_ref.load(Ordering::SeqCst)
                    })
                    .unwrap();
                if *inside >= 2 {
                    met_ref.store(true, Ordering::SeqCst);
                }
                *inside -= 1;
            }
            if is_bad {
                Err(format!("bad_parallel failed for {candidate}"))
            } else {
                Ok(())
            }
        });

        let registry = on_an_idle_host(LandQueueRegistry::with_verifier(
            LandQueueConfig {
                window: Duration::from_millis(60),
                scratch_pool_capacity: 2,
                speculative_lookahead: false,
                ..LandQueueConfig::default()
            },
            verifier,
        ));

        let outcomes = registry.submit_batch(reqs);
        assert_eq!(outcomes.len(), 4);
        for (i, res) in outcomes.iter().enumerate() {
            if i == 3 {
                assert!(matches!(res, Err(LandError::Failed { .. })), "{res:?}");
            } else {
                assert!(res.is_ok(), "branch {i} must land: {res:?}");
            }
        }
        assert!(
            registry.parallel_bisect_runs() >= 1,
            "expected at least 1 parallel bisection run"
        );
        assert!(
            met.load(Ordering::SeqCst),
            "both halves must be inside the verifier at the same time"
        );
        let main_tip = git(repo, &["rev-parse", "refs/heads/main"]);
        assert_eq!(
            git(repo, &["rev-parse", "refs/gitpulse/green/main"]),
            main_tip
        );
    }

    #[test]
    fn parallel_bisection_degrades_to_sequential_when_disk_headroom_is_low() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);

        let mut reqs = Vec::new();
        for i in 0..4 {
            let file = if i == 2 {
                "bad_lowdisk.txt".to_string()
            } else {
                format!("good_lowdisk_{i}.txt")
            };
            let oid = make_branch_commit(repo, &format!("ld-{i}"), &file, "ok\n", &base);
            reqs.push(app_request(repo, format!("ld-{i}"), "main", oid));
        }

        let in_flight = Arc::new(AtomicUsize::new(0));
        let max_in_flight = Arc::new(AtomicUsize::new(0));
        let in_flight_ref = Arc::clone(&in_flight);
        let max_in_flight_ref = Arc::clone(&max_in_flight);

        let verifier: ScratchVerifier = Arc::new(move |scratch, candidate| {
            let cur = in_flight_ref.fetch_add(1, Ordering::SeqCst) + 1;
            max_in_flight_ref.fetch_max(cur, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(25));
            in_flight_ref.fetch_sub(1, Ordering::SeqCst);
            if scratch.join("bad_lowdisk.txt").exists() {
                Err(format!("bad_lowdisk failed for {candidate}"))
            } else {
                Ok(())
            }
        });

        let registry = Arc::new(
            LandQueueRegistry::with_verifier(
                LandQueueConfig {
                    window: Duration::from_millis(60),
                    scratch_pool_capacity: 2,
                    speculative_lookahead: false,
                    ..LandQueueConfig::default()
                },
                verifier,
            )
            .with_free_space(|_| crate::sysload::Reading::Value(0)),
        );

        let outcomes = registry.submit_batch(reqs);
        for (i, res) in outcomes.iter().enumerate() {
            if i == 2 {
                assert!(matches!(res, Err(LandError::Failed { .. })), "{res:?}");
            } else {
                assert!(res.is_ok(), "branch {i} must land sequentially: {res:?}");
            }
        }
        assert_eq!(
            registry.parallel_bisect_runs(),
            0,
            "low disk headroom must degrade to sequential bisection"
        );
        assert_eq!(
            max_in_flight.load(Ordering::SeqCst),
            1,
            "sequential fallback must not run concurrent verifiers"
        );
    }

    #[test]
    fn pre_verify_scoped_tree_cache_reuses_verdict_for_identical_tree() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let oid = make_branch_commit(repo, "cache-hit-lane", "hit.txt", "cached\n", &base);

        let gate_calls = Arc::new(AtomicUsize::new(0));
        let gate_calls_ref = Arc::clone(&gate_calls);
        let gate: BatchUpdateGate = Arc::new(move |_ctx| {
            // Return LostCas on the first publish without moving main so the
            // retry constructs the exact same candidate tree OID.
            if gate_calls_ref.fetch_add(1, Ordering::SeqCst) == 0 {
                BatchUpdateDecision::LostCas("transient cas retry".into())
            } else {
                BatchUpdateDecision::Allow
            }
        });

        let verify_calls = Arc::new(AtomicUsize::new(0));
        let verify_calls_ref = Arc::clone(&verify_calls);
        let registry = Arc::new(LandQueueRegistry::with_batch_gate_and_verifier(
            LandQueueConfig {
                speculative_lookahead: false,
                ..LandQueueConfig::default()
            },
            gate,
            Arc::new(move |_scratch, _candidate| {
                verify_calls_ref.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }),
        ));

        let req = app_request(repo, "cache-hit-lane", "main", oid);
        let outcome = registry.submit(req).expect("retry must land");
        assert!(outcome.telemetry.cas_attempts >= 2);
        assert_eq!(
            verify_calls.load(Ordering::SeqCst),
            1,
            "identical candidate tree on retry must reuse cached verdict without re-running verifier"
        );
        assert!(
            registry.tree_cache_hits() >= 1,
            "expected at least 1 scoped tree cache hit"
        );
    }

    #[cfg(feature = "research-speculative-train")]
    #[test]
    fn speculative_lookahead_pre_verifies_queued_batch_and_hits_cache_on_land() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let oid_a = make_branch_commit(repo, "spec-a", "spec_a.txt", "a\n", &base);
        let oid_b = make_branch_commit(repo, "spec-b", "spec_b.txt", "b\n", &base);

        let (batch1_entered_tx, batch1_entered_rx) = std::sync::mpsc::channel();
        let (release_batch1_tx, release_batch1_rx) = std::sync::mpsc::channel();
        let release_batch1_rx = Arc::new(Mutex::new(release_batch1_rx));
        let (spec_done_tx, spec_done_rx) = std::sync::mpsc::channel();

        let batch1_verify_calls = Arc::new(AtomicUsize::new(0));
        let batch2_verify_calls = Arc::new(AtomicUsize::new(0));
        let b1_ref = Arc::clone(&batch1_verify_calls);
        let b2_ref = Arc::clone(&batch2_verify_calls);

        let verifier: ScratchVerifier = Arc::new(move |scratch, _candidate| {
            let has_a = scratch.join("spec_a.txt").exists();
            let has_b = scratch.join("spec_b.txt").exists();
            if has_a && !has_b {
                b1_ref.fetch_add(1, Ordering::SeqCst);
                let _ = batch1_entered_tx.send(());
                let _ = release_batch1_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(10));
            } else if has_a && has_b {
                b2_ref.fetch_add(1, Ordering::SeqCst);
                let _ = spec_done_tx.send(());
            }
            Ok(())
        });

        let registry = Arc::new(speculation_unthrottled(LandQueueRegistry::with_verifier(
            LandQueueConfig {
                window: Duration::from_millis(15),
                scratch_pool_capacity: 2,
                speculative_lookahead: true,
                ..LandQueueConfig::default()
            },
            verifier,
        )));

        let reg_a = Arc::clone(&registry);
        let repo_a = repo.to_path_buf();
        let handle_a =
            std::thread::spawn(move || reg_a.submit(app_request(repo_a, "spec-a", "main", oid_a)));

        // Wait until batch 1 is actively verifying in scratch, then enqueue batch 2.
        batch1_entered_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("batch 1 must enter verifier");

        let reg_b = Arc::clone(&registry);
        let repo_b = repo.to_path_buf();
        let handle_b =
            std::thread::spawn(move || reg_b.submit(app_request(repo_b, "spec-b", "main", oid_b)));

        // Wait for speculative lookahead to verify batch 2 on top of batch 1's candidate.
        spec_done_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("speculative lookahead must pre-verify batch 2");

        // Give speculative worker a brief moment to record the verified tree in cache,
        // then release batch 1.
        std::thread::sleep(Duration::from_millis(50));
        let _ = release_batch1_tx.send(());

        let out_a = handle_a.join().unwrap().expect("spec-a must land");
        let out_b = handle_b.join().unwrap().expect("spec-b must land");
        assert_ne!(out_a.landed_oid, out_b.landed_oid);
        assert_eq!(batch1_verify_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            batch2_verify_calls.load(Ordering::SeqCst),
            1,
            "batch 2 must only be verified once (by speculative lookahead) and hit cache on land"
        );
        assert!(registry.speculative_lookahead_runs() >= 1);
        assert!(registry.tree_cache_hits() >= 1);
    }

    /// The merge ahead of the queue is guesswork nobody asked for: the landing
    /// that waits here is a click, and still nothing the guess asks is marked.
    /// Run on this thread, which holds the lock a sidecar request needs.
    #[cfg(all(unix, feature = "research-speculative-train"))]
    #[test]
    fn a_merge_ahead_of_the_queue_borrows_no_mark_from_what_is_queued() {
        use crate::harness::host_route::tests::sent::{recorder, requests, HOST_ACTION};
        let serial = crate::harness::sidecar::test_serial();
        let harness = tempfile::tempdir().unwrap();
        let _binary = crate::harness::sidecar::bind_test_binary(
            &serial,
            recorder(harness.path(), HOST_ACTION),
        );
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let oid = make_branch_commit(repo, "waiting", "waiting.txt", "w\n", &base);
        // Not a fast-forward: the guess makes a commit, so it asks for the hooks.
        std::fs::write(repo.join("since.txt"), "s\n").unwrap();
        git(repo, &["add", "since.txt"]);
        git(repo, &["commit", "-q", "-m", "since"]);
        let tip = git(repo, &["rev-parse", "refs/heads/main"]);
        let checked = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&checked);
        let registry = LandQueueRegistry::with_verifier(
            LandQueueConfig {
                speculative_lookahead: true,
                ..LandQueueConfig::default()
            },
            Arc::new(move |_scratch: &Path, _candidate: &str| {
                count.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }),
        );
        let lane = Arc::new(Lane {
            key: LaneKey {
                repo_common_dir: repo.join(".git"),
                target_branch: "main".to_string(),
            },
            queue: Mutex::new(VecDeque::new()),
            cv: Condvar::new(),
            max_size: Mutex::new(8),
            conflict_cache: Mutex::new(ConflictVerdictCache::new()),
            active_speculation: Mutex::new(ActiveSpeculationState::default()),
        });
        let job = Arc::new(SpeculativeJob {
            repo: repo.to_path_buf(),
            base_tip: tip.clone(),
            expected_next_tip: tip,
            cancel_discard: Arc::new(AtomicBool::new(false)),
            in_flight: Arc::new(AtomicBool::new(true)),
            handle: Mutex::new(None),
        });
        let mut req = app_request(repo, "waiting", "main", oid);
        req.verify_in_scratch = true;
        let waiting = Arc::new(QueueEntry {
            id: 1,
            req,
            enqueued: Instant::now(),
            state: Mutex::new(EntryState::Queued),
            outcome: Mutex::new(None),
            plan_meta: Mutex::new(LandPlanMeta::default()),
            done_cv: Condvar::new(),
        });

        registry.run_speculative_prefix(&lane, &job, vec![waiting]);

        assert_eq!(checked.load(Ordering::SeqCst), 1, "the guess was checked");
        let asked = requests(harness.path());
        let asked_for = |start: &str| {
            asked
                .iter()
                .any(|r| r["command"].as_str().is_some_and(|c| c.starts_with(start)))
        };
        assert!(asked_for("git worktree add"), "{asked:?}");
        // Below 2.54 git has no such list, and nobody is asked for it.
        let listed = crate::engine::git_cli::git_supports(crate::engine::git_cli::HOOK_LIST);
        assert_eq!(asked_for("git hook list"), listed, "{asked:?}");
        assert!(
            asked.iter().all(|r| r.get("host_argv").is_none()),
            "{asked:?}"
        );
    }

    #[cfg(feature = "research-speculative-train")]
    #[test]
    fn speculative_lookahead_discards_on_unexpected_tip_move_and_re_verifies() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let oid_a = make_branch_commit(repo, "spec-fail-a", "bad_spec_a.txt", "a\n", &base);
        let oid_b = make_branch_commit(repo, "spec-ok-b", "good_spec_b.txt", "b\n", &base);

        let (batch1_entered_tx, batch1_entered_rx) = std::sync::mpsc::channel();
        let (release_batch1_tx, release_batch1_rx) = std::sync::mpsc::channel();
        let release_batch1_rx = Arc::new(Mutex::new(release_batch1_rx));
        let (spec_done_tx, spec_done_rx) = std::sync::mpsc::channel();
        let verified_b_without_a = Arc::new(AtomicUsize::new(0));
        let vb_ref = Arc::clone(&verified_b_without_a);

        let verifier: ScratchVerifier = Arc::new(move |scratch, _candidate| {
            let has_a = scratch.join("bad_spec_a.txt").exists();
            let has_b = scratch.join("good_spec_b.txt").exists();
            if has_a && !has_b {
                let _ = batch1_entered_tx.send(());
                let _ = release_batch1_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(10));
                return Err("batch 1 intentionally fails verification".into());
            }
            if has_a && has_b {
                let _ = spec_done_tx.send(());
                return Ok(());
            }
            if !has_a && has_b {
                vb_ref.fetch_add(1, Ordering::SeqCst);
                return Ok(());
            }
            Ok(())
        });

        let registry = Arc::new(speculation_unthrottled(LandQueueRegistry::with_verifier(
            LandQueueConfig {
                window: Duration::from_millis(15),
                scratch_pool_capacity: 2,
                speculative_lookahead: true,
                ..LandQueueConfig::default()
            },
            verifier,
        )));

        let reg_a = Arc::clone(&registry);
        let repo_a = repo.to_path_buf();
        let handle_a = std::thread::spawn(move || {
            reg_a.submit(app_request(repo_a, "spec-fail-a", "main", oid_a))
        });

        batch1_entered_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("batch 1 must enter verifier");

        let reg_b = Arc::clone(&registry);
        let repo_b = repo.to_path_buf();
        let handle_b = std::thread::spawn(move || {
            reg_b.submit(app_request(repo_b, "spec-ok-b", "main", oid_b))
        });

        let _ = spec_done_rx.recv_timeout(Duration::from_secs(5));
        let _ = release_batch1_tx.send(());

        assert!(handle_a.join().unwrap().is_err());
        let out_b = handle_b.join().unwrap().expect("spec-ok-b must land");
        assert_eq!(
            verified_b_without_a.load(Ordering::SeqCst),
            1,
            "when batch 1 fails, batch 2 must be verified against the real tip and never reuse stale speculative verdict"
        );
        assert_eq!(
            git(repo, &["rev-parse", "refs/heads/main"]),
            out_b.landed_oid
        );
    }

    #[cfg(feature = "research-speculative-train")]
    #[test]
    fn canceling_queued_request_aborts_speculative_work_cleanly() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let oid_a = make_branch_commit(repo, "cancel-a", "cancel_a.txt", "a\n", &base);
        let oid_b = make_branch_commit(repo, "cancel-b", "cancel_b.txt", "b\n", &base);

        let (batch1_entered_tx, batch1_entered_rx) = std::sync::mpsc::channel();
        let (release_batch1_tx, release_batch1_rx) = std::sync::mpsc::channel();
        let release_batch1_rx = Arc::new(Mutex::new(release_batch1_rx));

        let verifier: ScratchVerifier = Arc::new(move |scratch, _candidate| {
            if scratch.join("cancel_a.txt").exists() && !scratch.join("cancel_b.txt").exists() {
                let _ = batch1_entered_tx.send(());
                let _ = release_batch1_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(10));
            }
            Ok(())
        });

        let registry = Arc::new(speculation_unthrottled(LandQueueRegistry::with_verifier(
            LandQueueConfig {
                window: Duration::from_millis(15),
                scratch_pool_capacity: 2,
                speculative_lookahead: true,
                ..LandQueueConfig::default()
            },
            verifier,
        )));

        let reg_a = Arc::clone(&registry);
        let repo_a = repo.to_path_buf();
        let handle_a = std::thread::spawn(move || {
            reg_a.submit(app_request(repo_a, "cancel-a", "main", oid_a))
        });

        batch1_entered_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("batch 1 must enter verifier");

        let cancel_b = Arc::new(AtomicBool::new(false));
        let cancel_b_flag = Arc::clone(&cancel_b);
        let reg_b = Arc::clone(&registry);
        let repo_b = repo.to_path_buf();
        let handle_b = std::thread::spawn(move || {
            let mut req = app_request(repo_b, "cancel-b", "main", oid_b);
            req.cancel = Some(cancel_b_flag);
            reg_b.submit(req)
        });

        std::thread::sleep(Duration::from_millis(50));
        cancel_b.store(true, Ordering::SeqCst);
        let _ = release_batch1_tx.send(());

        assert!(handle_a.join().unwrap().is_ok());
        assert!(matches!(handle_b.join().unwrap(), Err(LandError::Canceled)));
        let tree_files = git(repo, &["ls-tree", "-r", "--name-only", "refs/heads/main"]);
        assert!(tree_files.contains("cancel_a.txt"));
        assert!(!tree_files.contains("cancel_b.txt"));
    }

    #[test]
    fn hook_rejection_uses_half_batch_split_with_serial_cas_and_cache_reuse() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);

        let mut reqs = Vec::new();
        for i in 0..4 {
            let file = if i == 2 {
                "hook_reject_file.txt".to_string()
            } else {
                format!("hook_clean_{i}.txt")
            };
            let oid = make_branch_commit(repo, &format!("hr-{i}"), &file, "ok\n", &base);
            let mut req = app_request(repo, format!("hr-{i}"), "main", oid);
            req.verify_in_scratch = true;
            req.allow_solo_hook_fallback = true;
            reqs.push(req);
        }

        let cas_in_flight = Arc::new(AtomicUsize::new(0));
        let max_cas_in_flight = Arc::new(AtomicUsize::new(0));
        let cas_in_ref = Arc::clone(&cas_in_flight);
        let max_cas_ref = Arc::clone(&max_cas_in_flight);

        let gate: BatchUpdateGate = Arc::new(move |ctx| {
            let cur = cas_in_ref.fetch_add(1, Ordering::SeqCst) + 1;
            max_cas_ref.fetch_max(cur, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(20));
            cas_in_ref.fetch_sub(1, Ordering::SeqCst);
            let files = git(ctx.repo, &["ls-tree", "-r", "--name-only", ctx.new_tip]);
            if files.contains("hook_reject_file.txt") {
                BatchUpdateDecision::RejectHook("hook rejected hook_reject_file.txt".into())
            } else {
                BatchUpdateDecision::Allow
            }
        });

        let registry = Arc::new(LandQueueRegistry::with_batch_gate_and_verifier(
            LandQueueConfig {
                window: Duration::from_millis(60),
                scratch_pool_capacity: 2,
                speculative_lookahead: false,
                ..LandQueueConfig::default()
            },
            gate,
            Arc::new(|_scratch, _candidate| Ok(())),
        ));

        let outcomes = registry.submit_batch(reqs);
        assert_eq!(outcomes.len(), 4);
        for (i, res) in outcomes.iter().enumerate() {
            if i == 2 {
                assert!(matches!(res, Err(LandError::Rejected { .. })), "{res:?}");
            } else {
                assert!(res.is_ok(), "clean branch {i} must land: {res:?}");
            }
        }
        assert_eq!(
            max_cas_in_flight.load(Ordering::SeqCst),
            1,
            "CAS publish attempts must remain strictly serialized"
        );
        assert!(
            registry.parallel_bisect_runs() >= 1,
            "hook rejection must route through half-batch parallel split"
        );
    }

    #[test]
    fn four_branch_batch_bisection_isolates_single_verify_failure_and_lands_three_clean() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);

        let mut reqs = Vec::new();
        for i in 0..4 {
            let file = if i == 2 {
                "broken_verify.txt".to_string()
            } else {
                format!("good_{i}.txt")
            };
            let oid = make_branch_commit(repo, &format!("four-v-{i}"), &file, "ok\n", &base);
            reqs.push(app_request(repo, format!("four-v-{i}"), "main", oid));
        }

        let verify_calls = Arc::new(AtomicU64::new(0));
        let verify_calls_ref = Arc::clone(&verify_calls);
        let verifier: ScratchVerifier = Arc::new(move |scratch, _candidate| {
            verify_calls_ref.fetch_add(1, Ordering::SeqCst);
            if scratch.join("broken_verify.txt").exists() {
                Err("unit test failed on broken_verify.txt".into())
            } else {
                Ok(())
            }
        });

        let registry = Arc::new(LandQueueRegistry::with_verifier(
            LandQueueConfig {
                window: Duration::from_millis(80),
                ..LandQueueConfig::default()
            },
            verifier,
        ));

        let outcomes = registry.submit_batch(reqs);
        assert_eq!(outcomes.len(), 4);
        assert!(outcomes[0].is_ok(), "{:?}", outcomes[0]);
        assert!(outcomes[1].is_ok(), "{:?}", outcomes[1]);
        match &outcomes[2] {
            Err(LandError::Failed { message }) => {
                assert!(message.contains("broken_verify.txt"), "{message}");
            }
            other => panic!("expected branch 2 to fail verification, got {other:?}"),
        }
        assert!(outcomes[3].is_ok(), "{:?}", outcomes[3]);

        // N=4 with 1 culprit: at most 2*log2(4)+1 = 5 verify calls.
        let calls = verify_calls.load(Ordering::SeqCst);
        assert!(
            calls <= 5,
            "expected O(log 4) <= 5 verify calls, got {calls}"
        );
        let tree_files = git(repo, &["ls-tree", "-r", "--name-only", "refs/heads/main"]);
        assert!(tree_files.contains("good_0.txt"));
        assert!(tree_files.contains("good_1.txt"));
        assert!(tree_files.contains("good_3.txt"));
        assert!(!tree_files.contains("broken_verify.txt"));
    }

    #[test]
    fn four_branch_batch_hook_rejection_bisects_in_fewer_than_four_solo_attempts() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);

        let mut reqs = Vec::new();
        for i in 0..4 {
            let file = if i == 2 {
                "hook_culprit.txt".to_string()
            } else {
                format!("hook_clean_{i}.txt")
            };
            let oid = make_branch_commit(repo, &format!("four-h-{i}"), &file, "ok\n", &base);
            let mut req = app_request(repo, format!("four-h-{i}"), "main", oid);
            req.verify_in_scratch = true;
            req.allow_solo_hook_fallback = true;
            reqs.push(req);
        }

        let solo_attempts = Arc::new(AtomicU64::new(0));
        let solo_attempts_ref = Arc::clone(&solo_attempts);
        let gate: BatchUpdateGate = Arc::new(move |ctx| {
            if ctx.member_count == 1 {
                solo_attempts_ref.fetch_add(1, Ordering::SeqCst);
            }
            let files = git(ctx.repo, &["ls-tree", "-r", "--name-only", ctx.new_tip]);
            if files.contains("hook_culprit.txt") {
                BatchUpdateDecision::RejectHook("policy rejected hook_culprit.txt".into())
            } else {
                BatchUpdateDecision::Allow
            }
        });

        let registry = Arc::new(LandQueueRegistry::with_batch_gate_and_verifier(
            LandQueueConfig {
                window: Duration::from_millis(80),
                ..LandQueueConfig::default()
            },
            gate,
            passing_scratch_verifier(),
        ));

        let outcomes = registry.submit_batch(reqs);
        assert_eq!(outcomes.len(), 4);
        assert!(outcomes[0].is_ok(), "{:?}", outcomes[0]);
        assert!(outcomes[1].is_ok(), "{:?}", outcomes[1]);
        match &outcomes[2] {
            Err(LandError::Rejected { message }) => {
                assert!(message.contains("hook_culprit.txt"), "{message}");
            }
            other => panic!("expected branch 2 Rejected, got {other:?}"),
        }
        assert!(outcomes[3].is_ok(), "{:?}", outcomes[3]);

        let solo_count = solo_attempts.load(Ordering::SeqCst);
        assert!(
            solo_count < 4,
            "expected fewer than 4 solo attempts via bisection, got {solo_count}"
        );
    }

    #[test]
    fn multi_culprit_batch_bisection_isolates_both_failing_branches_and_lands_clean_ones() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);

        let mut reqs = Vec::new();
        for i in 0..4 {
            let file = match i {
                0 => "bad_left.txt".to_string(),
                3 => "bad_right.txt".to_string(),
                _ => format!("clean_mid_{i}.txt"),
            };
            let oid = make_branch_commit(repo, &format!("multi-{i}"), &file, "ok\n", &base);
            reqs.push(app_request(repo, format!("multi-{i}"), "main", oid));
        }

        let verifier: ScratchVerifier = Arc::new(|scratch, _candidate| {
            if scratch.join("bad_left.txt").exists() {
                Err("failed bad_left".into())
            } else if scratch.join("bad_right.txt").exists() {
                Err("failed bad_right".into())
            } else {
                Ok(())
            }
        });

        let registry = Arc::new(LandQueueRegistry::with_verifier(
            LandQueueConfig {
                window: Duration::from_millis(80),
                ..LandQueueConfig::default()
            },
            verifier,
        ));

        let outcomes = registry.submit_batch(reqs);
        assert!(matches!(outcomes[0], Err(LandError::Failed { .. })));
        assert!(outcomes[1].is_ok(), "{:?}", outcomes[1]);
        assert!(outcomes[2].is_ok(), "{:?}", outcomes[2]);
        assert!(matches!(outcomes[3], Err(LandError::Failed { .. })));

        let tree_files = git(repo, &["ls-tree", "-r", "--name-only", "refs/heads/main"]);
        assert!(tree_files.contains("clean_mid_1.txt"));
        assert!(tree_files.contains("clean_mid_2.txt"));
        assert!(!tree_files.contains("bad_left.txt"));
        assert!(!tree_files.contains("bad_right.txt"));
    }

    #[test]
    fn pre_verify_tree_cache_skips_scratch_verify_on_identical_tree_cas_retry_and_increments_telemetry(
    ) {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let oid = make_branch_commit(repo, "cache-retry", "cached.txt", "same tree\n", &base);

        // First publish returns LostCas without changing the target tip, so the
        // rebuild produces the exact same candidate_tree_oid under the same
        // (policy, runner_fingerprint) and must hit the pre-verify cache.
        let gate_calls = Arc::new(AtomicU64::new(0));
        let gate_calls_ref = Arc::clone(&gate_calls);
        let gate: BatchUpdateGate = Arc::new(move |_ctx| {
            if gate_calls_ref.fetch_add(1, Ordering::SeqCst) == 0 {
                BatchUpdateDecision::LostCas("transient cas race".into())
            } else {
                BatchUpdateDecision::Allow
            }
        });

        let verify_calls = Arc::new(AtomicU64::new(0));
        let verify_calls_ref = Arc::clone(&verify_calls);
        let verifier: PolicyScratchVerifier =
            Arc::new(move |_scratch, _candidate, _policy, _manifest| {
                verify_calls_ref.fetch_add(1, Ordering::SeqCst);
                Ok(ScratchVerifyOutcome::FullSuitePassed)
            });

        let registry = Arc::new(LandQueueRegistry::with_batch_gate_and_policy_verifier(
            LandQueueConfig::default(),
            gate,
            verifier,
        ));

        let mut req = app_request(repo, "cache-retry", "main", &oid);
        req.verify_in_scratch = true;
        let outcome = registry
            .submit(req)
            .expect("retry with cached tree must land");

        assert_eq!(
            verify_calls.load(Ordering::SeqCst),
            1,
            "identical candidate_tree_oid on CAS rebuild must skip second scratch verify"
        );
        assert_eq!(
            outcome.telemetry.tree_verify_cache_hits, 1,
            "telemetry must record the pre-verify tree cache hit"
        );
        assert_eq!(
            git(repo, &["rev-parse", "refs/gitpulse/green/main"]),
            outcome.landed_oid,
            "cached FullSuitePassed must still advance refs/gitpulse/green/main"
        );
    }

    #[test]
    fn cached_narrowed_passed_does_not_satisfy_require_full_suite_and_does_not_advance_green_ref() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let oid = make_branch_commit(repo, "narrow-cache", "nc.txt", "narrow\n", &base);

        // First attempt returns NarrowedPassed under AcceptNarrowed and hits LostCas
        // (without moving refs/heads/main) so the retry hits the cached NarrowedPassed.
        // Because the second attempt is a cached NarrowedPassed, it must skip scratch
        // verification, increment tree_verify_cache_hits, and NOT advance green ref.
        let gate_calls = Arc::new(AtomicU64::new(0));
        let gate_calls_ref = Arc::clone(&gate_calls);
        let gate: BatchUpdateGate = Arc::new(move |_ctx| {
            if gate_calls_ref.fetch_add(1, Ordering::SeqCst) == 0 {
                BatchUpdateDecision::LostCas("trigger cached narrowed retry".into())
            } else {
                BatchUpdateDecision::Allow
            }
        });

        let verify_calls = Arc::new(AtomicU64::new(0));
        let verify_calls_ref = Arc::clone(&verify_calls);
        let verifier: PolicyScratchVerifier =
            Arc::new(move |_scratch, _candidate, policy, _manifest| {
                verify_calls_ref.fetch_add(1, Ordering::SeqCst);
                match policy {
                    ScratchVerificationPolicy::AcceptNarrowed => {
                        Ok(ScratchVerifyOutcome::NarrowedPassed)
                    }
                    ScratchVerificationPolicy::RequireFullSuite
                    | ScratchVerificationPolicy::PromoteToFullSuite => {
                        Ok(ScratchVerifyOutcome::FullSuitePassed)
                    }
                }
            });

        let registry = Arc::new(LandQueueRegistry::with_batch_gate_and_policy_verifier(
            LandQueueConfig {
                scratch_verification_policy: ScratchVerificationPolicy::AcceptNarrowed,
                ..LandQueueConfig::default()
            },
            gate,
            verifier,
        ));

        let mut req = app_request(repo, "narrow-cache", "main", &oid);
        req.verify_in_scratch = true;
        let outcome = registry
            .submit(req)
            .expect("cached NarrowedPassed must land under AcceptNarrowed");
        assert_eq!(
            verify_calls.load(Ordering::SeqCst),
            1,
            "second attempt must hit NarrowedPassed cache"
        );
        assert_eq!(outcome.telemetry.tree_verify_cache_hits, 1);
        assert!(
            git_captured(repo, &["rev-parse", "--verify", "refs/gitpulse/green/main"])
                .map(|o| !o.success)
                .unwrap_or(true),
            "cached NarrowedPassed must NOT advance refs/gitpulse/green/main"
        );

        // Now reset main (and working tree) back to base and switch branch policy to
        // RequireFullSuite via trusted .waylode/ci.toml: the cached NarrowedPassed
        // entry must NOT satisfy RequireFullSuite, so scratch verification MUST run again.
        git(repo, &["reset", "--hard", &base]);
        std::fs::create_dir_all(repo.join(".waylode")).unwrap();
        std::fs::write(
            repo.join(".waylode/ci.toml"),
            "[land_queue.target_branch_policies]\nmain = \"require_full_suite\"\n",
        )
        .unwrap();
        crate::test_support::trust_repo(repo);

        let mut strict_req = app_request(repo, "narrow-cache", "main", &oid);
        strict_req.verify_in_scratch = true;
        let strict_outcome = registry
            .submit(strict_req)
            .expect("RequireFullSuite must re-verify and land");
        assert_eq!(
            verify_calls.load(Ordering::SeqCst),
            2,
            "cached NarrowedPassed must miss under RequireFullSuite and invoke scratch verifier"
        );
        assert_eq!(
            strict_outcome.telemetry.tree_verify_cache_hits, 0,
            "policy mismatch must not count as a cache hit"
        );
        assert_eq!(
            git(repo, &["rev-parse", "refs/gitpulse/green/main"]),
            strict_outcome.landed_oid,
            "FullSuitePassed under RequireFullSuite must advance refs/gitpulse/green/main"
        );
    }

    /// Holds batch 1's scratch check open, submits batch 2 behind it with every
    /// speculative knob on, and reports whether batch 2
    /// was verified stacked on batch 1's unlanded candidate while batch 1 was
    /// still held. Both batches are then released and must land. Every check
    /// also asks git, as a CI step would (no alternates), for the checkout's
    /// `HEAD^{tree}`; the candidates whose tree it could not read come back.
    fn front_held_second_batch_stacks(
        flag: Option<&str>,
    ) -> (bool, LandOutcome, LandOutcome, usize, Vec<String>) {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let oid1 = make_branch_commit(repo, "ns-b1", "ns_1.txt", "one\n", &base);
        let oid2 = make_branch_commit(repo, "ns-b2", "ns_2.txt", "two\n", &base);

        let front_entered = Arc::new(AtomicBool::new(false));
        let release_front = Arc::new(AtomicBool::new(false));
        let stacked_while_front_held = Arc::new(AtomicBool::new(false));

        let front_entered_v = Arc::clone(&front_entered);
        let release_front_v = Arc::clone(&release_front);
        let stacked_v = Arc::clone(&stacked_while_front_held);
        let unreadable_heads: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let unreadable_v = Arc::clone(&unreadable_heads);
        let verifier: ScratchVerifier = Arc::new(move |scratch, candidate| {
            let head_tree =
                crate::engine::git_cli::git_captured(scratch, &["rev-parse", "HEAD^{tree}"]);
            if !head_tree.as_ref().is_ok_and(|run| run.success) {
                unreadable_v.lock().unwrap().push(candidate.to_string());
            }
            let has_1 = scratch.join("ns_1.txt").exists();
            let has_2 = scratch.join("ns_2.txt").exists();
            if has_1 && !has_2 {
                front_entered_v.store(true, Ordering::SeqCst);
                crate::test_support::wait_until(Duration::from_secs(10), || {
                    release_front_v.load(Ordering::SeqCst)
                });
            } else if has_1 && has_2 && !release_front_v.load(Ordering::SeqCst) {
                // Batch 2 verified on top of batch 1's unlanded candidate.
                stacked_v.store(true, Ordering::SeqCst);
            }
            Ok(())
        });

        let registry = Arc::new(speculation_with_flag(
            LandQueueRegistry::with_verifier(
                LandQueueConfig {
                    window: Duration::from_millis(15),
                    initial_max_size: 1,
                    hard_cap: 1,
                    speculative_train_enabled: true,
                    speculative_train_depth: MAX_SPECULATIVE_TRAIN_DEPTH,
                    speculative_lookahead: true,
                    ..LandQueueConfig::default()
                },
                verifier,
            ),
            flag,
        ));

        let reg1 = Arc::clone(&registry);
        let r1 = repo.to_path_buf();
        let h1 = std::thread::spawn(move || reg1.submit(app_request(r1, "ns-b1", "main", oid1)));
        crate::test_support::wait_until(Duration::from_secs(10), || {
            front_entered.load(Ordering::SeqCst)
        });
        assert!(front_entered.load(Ordering::SeqCst));

        let reg2 = Arc::clone(&registry);
        let r2 = repo.to_path_buf();
        let h2 = std::thread::spawn(move || reg2.submit(app_request(r2, "ns-b2", "main", oid2)));
        // Give a speculative slot ample time to pick batch 2 up and verify it,
        // and stop early once it has.
        crate::test_support::wait_until(Duration::from_secs(3), || {
            stacked_while_front_held.load(Ordering::SeqCst)
        });
        let stacked = stacked_while_front_held.load(Ordering::SeqCst);
        release_front.store(true, Ordering::SeqCst);

        let out1 = h1.join().unwrap().expect("batch 1 must land");
        let out2 = h2.join().unwrap().expect("batch 2 must land");
        assert_eq!(git(repo, &["show", "main:ns_1.txt"]), "one");
        assert_eq!(git(repo, &["show", "main:ns_2.txt"]), "two");
        let depth = registry.effective_speculative_depth(repo, "main");
        let unreadable = unreadable_heads.lock().unwrap().clone();
        (stacked, out1, out2, depth, unreadable)
    }

    /// Default build (no `research-speculative-train`): with every speculative
    /// knob on and the test override that stands in for the runtime switch set
    /// (inert without the feature, as the switch is), a second batch must never be
    /// verified on top of an in-flight front candidate, and no outcome may
    /// record a speculative hit or train invalidation.
    #[cfg(not(feature = "research-speculative-train"))]
    #[test]
    fn default_build_never_takes_the_speculative_path() {
        let (stacked, out1, out2, depth, unreadable) = front_held_second_batch_stacks(Some("1"));
        assert!(
            unreadable.is_empty(),
            "a CI step must be able to read every checked candidate's HEAD tree: {unreadable:?}"
        );
        assert!(
            !stacked,
            "default build verified batch 2 speculatively on top of the in-flight front batch"
        );
        for out in [&out1, &out2] {
            assert_eq!(
                out.telemetry.speculative_train_hits, 0,
                "{:?}",
                out.telemetry
            );
            assert_eq!(out.telemetry.train_invalidations, 0, "{:?}", out.telemetry);
        }
        assert_eq!(depth, 1);
    }

    /// With the feature compiled in, `WAYLODE_RESEARCH_SPECULATIVE_TRAIN=1` in
    /// the process environment is what switches speculation on: the same
    /// registry and config resolve to disabled without it. No Land Queue
    /// worker runs, so holding the env serial here cannot stall one.
    #[cfg(feature = "research-speculative-train")]
    #[test]
    fn speculative_runtime_env_flag_is_what_turns_speculation_on() {
        let dir = init_repo();
        let repo = dir.path();
        let registry = LandQueueRegistry::new(LandQueueConfig {
            speculative_train_enabled: true,
            speculative_train_depth: 3,
            speculative_lookahead: true,
            ..LandQueueConfig::default()
        });
        let serial = crate::test_support::env::env_serial();
        {
            let _off = crate::test_support::env::bind_env(&serial)
                .remove(crate::engine::research_runtime::SPECULATIVE_TRAIN_ENV_FLAG);
            assert!(!crate::engine::research_runtime::is_speculative_train_active());
            let off = registry.resolve_speculative_settings(repo, "main");
            assert!(!off.speculative_train_enabled, "{off:?}");
            assert_eq!(off.speculative_train_depth, 1, "{off:?}");
            assert!(!off.speculative_lookahead, "{off:?}");
        }
        {
            let _on = crate::test_support::env::bind_env(&serial).set(
                crate::engine::research_runtime::SPECULATIVE_TRAIN_ENV_FLAG,
                "1",
            );
            assert!(crate::engine::research_runtime::is_speculative_train_active());
            let on = registry.resolve_speculative_settings(repo, "main");
            assert!(on.speculative_train_enabled, "{on:?}");
            assert_eq!(on.speculative_train_depth, 3, "{on:?}");
            assert!(on.speculative_lookahead, "{on:?}");
        }
    }

    /// The same scenario with the feature compiled in does stack batch 2 on the
    /// held front batch, so the default-build test above can tell the two
    /// apart.
    #[cfg(feature = "research-speculative-train")]
    #[test]
    fn feature_build_takes_the_speculative_path_in_the_same_scenario() {
        let (stacked, _out1, _out2, depth, unreadable) = front_held_second_batch_stacks(Some("1"));
        // Speculative checks run against quarantined objects; report what a CI
        // step could not read rather than assert it (see the feature's note).
        eprintln!("candidates whose HEAD tree a CI step could not read: {unreadable:?}");
        assert!(
            stacked,
            "with the feature and its runtime flag, batch 2 must be verified speculatively on the held front batch"
        );
        assert!(depth > 1, "effective depth {depth}");
    }

    #[cfg(feature = "research-speculative-train")]
    #[test]
    fn speculative_train_commits_directly_on_front_hit_and_rebuilds_on_front_failure() {
        // Part A: Front batch succeeds -> speculative slot commits directly with speculative_train_hits >= 1.
        {
            let dir = init_repo();
            let repo = dir.path();
            let base = git(repo, &["rev-parse", "refs/heads/main"]);
            let oid1 = make_branch_commit(repo, "train-1", "t1.txt", "one\n", &base);
            let oid2 = make_branch_commit(repo, "train-2", "t2.txt", "two\n", &base);

            let front_entered = Arc::new(AtomicBool::new(false));
            let release_front = Arc::new(AtomicBool::new(false));
            let front_entered_v = Arc::clone(&front_entered);
            let release_front_v = Arc::clone(&release_front);

            let verifier: ScratchVerifier = Arc::new(move |scratch, _candidate| {
                // Only stall the front batch (which has t1.txt and not t2.txt).
                if scratch.join("t1.txt").exists() && !scratch.join("t2.txt").exists() {
                    front_entered_v.store(true, Ordering::SeqCst);
                    let deadline = Instant::now() + Duration::from_secs(3);
                    while !release_front_v.load(Ordering::SeqCst) && Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
                Ok(())
            });

            let registry = Arc::new(speculation_unthrottled(LandQueueRegistry::with_verifier(
                LandQueueConfig {
                    window: Duration::from_millis(20),
                    initial_max_size: 1,
                    hard_cap: 1,
                    speculative_train_enabled: true,
                    speculative_train_depth: 2,
                    ..LandQueueConfig::default()
                },
                verifier,
            )));

            let reg1 = Arc::clone(&registry);
            let r1 = repo.to_path_buf();
            let h1 =
                std::thread::spawn(move || reg1.submit(app_request(r1, "train-1", "main", oid1)));

            // Wait until batch 1 is inside scratch verification so batch 2 is queued and
            // picked up speculatively on top of batch 1's candidate tip.
            let deadline = Instant::now() + Duration::from_secs(3);
            while !front_entered.load(Ordering::SeqCst) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(
                front_entered.load(Ordering::SeqCst),
                "front batch must enter verifier"
            );

            let reg2 = Arc::clone(&registry);
            let r2 = repo.to_path_buf();
            let h2 =
                std::thread::spawn(move || reg2.submit(app_request(r2, "train-2", "main", oid2)));

            // Give the speculative slot time to build and verify on top of batch 1's candidate tip.
            std::thread::sleep(Duration::from_millis(120));
            release_front.store(true, Ordering::SeqCst);

            let out1 = h1.join().unwrap().expect("front batch must land");
            let out2 = h2.join().unwrap().expect("speculative batch 2 must land");
            assert_eq!(
                out2.telemetry.speculative_train_hits, 1,
                "expected batch 2 to commit directly from speculative slot: {:?}",
                out2.telemetry
            );
            assert_eq!(out2.telemetry.train_invalidations, 0);
            assert_eq!(git(repo, &["show", "main:t1.txt"]), "one");
            assert_eq!(git(repo, &["show", "main:t2.txt"]), "two");
            assert_eq!(
                git(repo, &["rev-parse", "refs/gitpulse/green/main"]),
                out2.landed_oid
            );
            assert_ne!(out1.landed_oid, out2.landed_oid);
        }

        // Part B: Front batch fails verification -> speculative slot is invalidated and rebuilt cleanly.
        {
            let dir = init_repo();
            let repo = dir.path();
            let base = git(repo, &["rev-parse", "refs/heads/main"]);
            let oid1 = make_branch_commit(repo, "bad-front", "bad_front.txt", "bad\n", &base);
            let oid2 = make_branch_commit(repo, "good-back", "good_back.txt", "good\n", &base);

            let front_entered = Arc::new(AtomicBool::new(false));
            let release_front = Arc::new(AtomicBool::new(false));
            let front_entered_v = Arc::clone(&front_entered);
            let release_front_v = Arc::clone(&release_front);

            let verifier: ScratchVerifier = Arc::new(move |scratch, candidate| {
                if scratch.join("bad_front.txt").exists() && !scratch.join("good_back.txt").exists()
                {
                    front_entered_v.store(true, Ordering::SeqCst);
                    let deadline = Instant::now() + Duration::from_secs(3);
                    while !release_front_v.load(Ordering::SeqCst) && Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    return Err(format!("front batch failed at {candidate}"));
                }
                if scratch.join("bad_front.txt").exists() {
                    return Err(format!("contaminated speculative tip at {candidate}"));
                }
                Ok(())
            });

            let registry = Arc::new(speculation_unthrottled(LandQueueRegistry::with_verifier(
                LandQueueConfig {
                    window: Duration::from_millis(20),
                    initial_max_size: 1,
                    hard_cap: 1,
                    speculative_train_enabled: true,
                    speculative_train_depth: 2,
                    ..LandQueueConfig::default()
                },
                verifier,
            )));

            let reg1 = Arc::clone(&registry);
            let r1 = repo.to_path_buf();
            let h1 =
                std::thread::spawn(move || reg1.submit(app_request(r1, "bad-front", "main", oid1)));

            let deadline = Instant::now() + Duration::from_secs(3);
            while !front_entered.load(Ordering::SeqCst) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(front_entered.load(Ordering::SeqCst));

            let reg2 = Arc::clone(&registry);
            let r2 = repo.to_path_buf();
            let h2 =
                std::thread::spawn(move || reg2.submit(app_request(r2, "good-back", "main", oid2)));

            std::thread::sleep(Duration::from_millis(120));
            release_front.store(true, Ordering::SeqCst);

            let res1 = h1.join().unwrap();
            assert!(
                matches!(res1, Err(LandError::Failed { .. })),
                "front batch must fail verification, got {res1:?}"
            );
            let out2 = h2
                .join()
                .unwrap()
                .expect("trailing batch must rebuild cleanly after front invalidation");
            assert!(
                out2.telemetry.train_invalidations >= 1,
                "expected train_invalidations >= 1 after front failure: {:?}",
                out2.telemetry
            );
            assert_eq!(out2.telemetry.speculative_train_hits, 0);
            assert_eq!(git(repo, &["show", "main:good_back.txt"]), "good");
            assert!(!repo.join("bad_front.txt").exists());
        }
    }

    #[test]
    fn devmap_ordering_puts_independent_branches_ahead_of_coupled_and_falls_back_to_fifo() {
        // Part A: With DevMap impact scores, independent branch is ordered ahead of coupled branches.
        {
            let dir = init_repo();
            let repo = dir.path();
            let base = git(repo, &["rev-parse", "refs/heads/main"]);
            let oid_coupled_a =
                make_branch_commit(repo, "coupled-a", "ca.txt", "coupled a\n", &base);
            let oid_coupled_b =
                make_branch_commit(repo, "coupled-b", "cb.txt", "coupled b\n", &base);
            let oid_indep = make_branch_commit(repo, "indep", "indep.txt", "independent\n", &base);

            let oid_ca_clone = oid_coupled_a.clone();
            let oid_cb_clone = oid_coupled_b.clone();
            let oid_indep_clone = oid_indep.clone();
            let scorer: DevMapImpactScorer = Arc::new(move |_repo, _base, source_oid| {
                if source_oid == oid_ca_clone {
                    Some(BranchImpact {
                        changed_files: ["ca.txt".to_string()].into_iter().collect(),
                        impacted_nodes: ["core::shared".to_string()].into_iter().collect(),
                        affected_tests: [
                            "tests/shared_core.rs".to_string(),
                            "tests/coupled_a.rs".to_string(),
                        ]
                        .into_iter()
                        .collect(),
                        blast_size: 20,
                    })
                } else if source_oid == oid_cb_clone {
                    Some(BranchImpact {
                        changed_files: ["cb.txt".to_string()].into_iter().collect(),
                        impacted_nodes: ["core::shared".to_string()].into_iter().collect(),
                        affected_tests: ["tests/shared_core.rs".to_string()].into_iter().collect(),
                        blast_size: 15,
                    })
                } else if source_oid == oid_indep_clone {
                    Some(BranchImpact {
                        changed_files: ["indep.txt".to_string()].into_iter().collect(),
                        impacted_nodes: ["leaf::indep".to_string()].into_iter().collect(),
                        affected_tests: ["tests/indep.rs".to_string()].into_iter().collect(),
                        blast_size: 1,
                    })
                } else {
                    None
                }
            });

            let registry = Arc::new(
                LandQueueRegistry::with_verifier(
                    LandQueueConfig {
                        window: Duration::from_millis(120),
                        ..LandQueueConfig::default()
                    },
                    passing_scratch_verifier(),
                )
                .with_devmap_scorer(scorer),
            );

            // Submit coupled branches first and independent branch last in one batch.
            let outcomes = registry.submit_batch(vec![
                app_request(repo, "coupled-a", "main", oid_coupled_a),
                app_request(repo, "coupled-b", "main", oid_coupled_b),
                app_request(repo, "indep", "main", oid_indep),
            ]);
            for res in &outcomes {
                assert!(res.is_ok(), "all branches must land: {res:?}");
            }

            // Oldest first-parent commit after base must be `indep` (independent branch landed first).
            let log = git(
                repo,
                &[
                    "log",
                    "--first-parent",
                    "--reverse",
                    "--format=%s",
                    &format!("{base}..main"),
                ],
            );
            let subjects: Vec<&str> = log.lines().collect();
            assert_eq!(
                subjects.len(),
                3,
                "expected 3 landed commits, got {subjects:?}"
            );
            assert!(
                subjects[0].contains("indep"),
                "independent branch must land ahead of coupled branches, got order {subjects:?}"
            );
        }

        // Part B: Without DevMap index (real temp repo), ordering falls back cleanly to FIFO.
        {
            let dir = init_repo();
            let repo = dir.path();
            let base = git(repo, &["rev-parse", "refs/heads/main"]);
            let oid1 = make_branch_commit(repo, "fifo-1", "f1.txt", "1\n", &base);
            let oid2 = make_branch_commit(repo, "fifo-2", "f2.txt", "2\n", &base);
            let oid3 = make_branch_commit(repo, "fifo-3", "f3.txt", "3\n", &base);

            // One batch of three, closed when the third arrives.
            let registry = Arc::new(LandQueueRegistry::with_verifier(
                LandQueueConfig {
                    window: Duration::from_secs(60),
                    initial_max_size: 3,
                    ..LandQueueConfig::default()
                },
                passing_scratch_verifier(),
            ));
            let requests = [("fifo-1", oid1), ("fifo-2", oid2), ("fifo-3", oid3)]
                .into_iter()
                .map(|(branch, oid)| app_request(repo, branch, "main", oid))
                .collect();
            for res in submit_in_turn(&registry, requests) {
                let landed = res.expect("all FIFO branches must land");
                assert_eq!(landed.telemetry.batch_size, 3, "one batch of three");
            }

            let log = git(
                repo,
                &[
                    "log",
                    "--first-parent",
                    "--reverse",
                    "--format=%s",
                    &format!("{base}..main"),
                ],
            );
            let subjects: Vec<&str> = log.lines().collect();
            assert_eq!(
                subjects.len(),
                3,
                "expected 3 FIFO commits, got {subjects:?}"
            );
            assert!(
                subjects[0].contains("fifo-1")
                    && subjects[1].contains("fifo-2")
                    && subjects[2].contains("fifo-3"),
                "missing DevMap index must preserve exact FIFO order, got {subjects:?}"
            );
        }
    }

    #[cfg(feature = "research-speculative-train")]
    fn list_pack_files(repo: &Path) -> BTreeSet<String> {
        let common = resolve_git_common_dir(repo).expect("resolve git common dir");
        let pack_dir = common.join("objects").join("pack");
        std::fs::read_dir(&pack_dir)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|name| name.ends_with(".pack") || name.ends_with(".idx"))
            .collect()
    }

    #[cfg(feature = "research-speculative-train")]
    #[test]
    fn speculative_prefix_invalidation_leaves_no_orphan_packs() {
        // Lookahead and train slots exist only with the feature compiled in and
        // its runtime switch on; `speculation_unthrottled` turns the switch on.
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let oid_front = make_branch_commit(repo, "pfx-front", "pfx_front.txt", "bad\n", &base);
        let oid_next = make_branch_commit(repo, "pfx-next", "pfx_next.txt", "next\n", &base);

        let front_entered = Arc::new(AtomicBool::new(false));
        let release_front = Arc::new(AtomicBool::new(false));
        let lookahead_verified = Arc::new(AtomicBool::new(false));
        let packs_after_front: Arc<Mutex<Option<BTreeSet<String>>>> = Arc::new(Mutex::new(None));

        let front_entered_v = Arc::clone(&front_entered);
        let release_front_v = Arc::clone(&release_front);
        let lookahead_verified_v = Arc::clone(&lookahead_verified);
        let packs_after_front_v = Arc::clone(&packs_after_front);
        let repo_v = repo.to_path_buf();

        let verifier: ScratchVerifier = Arc::new(move |scratch, candidate| {
            if scratch.join("pfx_front.txt").exists() && !scratch.join("pfx_next.txt").exists() {
                *packs_after_front_v.lock().unwrap() = Some(list_pack_files(&repo_v));
                front_entered_v.store(true, Ordering::SeqCst);
                let deadline = Instant::now() + Duration::from_secs(5);
                while !release_front_v.load(Ordering::SeqCst) && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(5));
                }
                return Err(format!("front batch failed at {candidate}"));
            }
            if scratch.join("pfx_front.txt").exists() && scratch.join("pfx_next.txt").exists() {
                lookahead_verified_v.store(true, Ordering::SeqCst);
                return Ok(());
            }
            Ok(())
        });

        let registry = Arc::new(speculation_unthrottled(LandQueueRegistry::with_verifier(
            LandQueueConfig {
                window: Duration::from_millis(20),
                initial_max_size: 1,
                hard_cap: 1,
                speculative_lookahead: true,
                speculative_train_enabled: false,
                scratch_pool_capacity: 2,
                parallel_bisect_min_free_bytes: 0,
                ..LandQueueConfig::default()
            },
            verifier,
        )));

        let reg1 = Arc::clone(&registry);
        let r1 = repo.to_path_buf();
        let h1 = std::thread::spawn(move || {
            reg1.submit(app_request(r1, "pfx-front", "main", oid_front))
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while !front_entered.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(front_entered.load(Ordering::SeqCst));

        // Enqueue the next branch while front is verifying so `run_speculative_prefix`
        // pre-merges and verifies it in quarantine, then cancel it before it lands.
        let cancel_next = Arc::new(AtomicBool::new(false));
        let reg2 = Arc::clone(&registry);
        let r2 = repo.to_path_buf();
        let cancel_req = Arc::clone(&cancel_next);
        let h2 = std::thread::spawn(move || {
            let mut req = app_request(r2, "pfx-next", "main", oid_next);
            req.cancel = Some(cancel_req);
            reg2.submit(req)
        });

        let lookahead_deadline = Instant::now() + Duration::from_secs(5);
        while !lookahead_verified.load(Ordering::SeqCst) && Instant::now() < lookahead_deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            lookahead_verified.load(Ordering::SeqCst),
            "speculative prefix lookahead must verify quarantined candidate via alternates"
        );

        let baseline_packs = packs_after_front.lock().unwrap().clone().unwrap();
        assert_eq!(
            list_pack_files(repo),
            baseline_packs,
            "run_speculative_prefix must not migrate any .pack/.idx into <common>/objects/pack/"
        );

        cancel_next.store(true, Ordering::SeqCst);
        release_front.store(true, Ordering::SeqCst);

        let res1 = h1.join().unwrap();
        assert!(matches!(res1, Err(LandError::Failed { .. })));
        let _ = h2.join().unwrap();

        assert_eq!(
            list_pack_files(repo),
            baseline_packs,
            "invalidated speculative prefix must leave zero new .pack/.idx files"
        );
    }

    #[cfg(feature = "research-speculative-train")]
    #[test]
    fn speculative_train_slot_defers_migration_until_promotion_and_drops_cleanly_on_invalidation() {
        // Lookahead and train slots exist only with the feature compiled in and
        // its runtime switch on; `speculation_unthrottled` turns the switch on.
        // Part A: Invalidated speculative slot leaves zero new packs.
        {
            let dir = init_repo();
            let repo = dir.path();
            let base = git(repo, &["rev-parse", "refs/heads/main"]);
            let oid1 = make_branch_commit(repo, "inv-front", "inv_front.txt", "bad\n", &base);
            let oid2 = make_branch_commit(repo, "inv-slot2", "inv_slot2.txt", "good\n", &base);

            let front_entered = Arc::new(AtomicBool::new(false));
            let release_front = Arc::new(AtomicBool::new(false));
            let slot2_verified = Arc::new(AtomicBool::new(false));
            let packs_after_front: Arc<Mutex<Option<BTreeSet<String>>>> =
                Arc::new(Mutex::new(None));

            let front_entered_v = Arc::clone(&front_entered);
            let release_front_v = Arc::clone(&release_front);
            let slot2_verified_v = Arc::clone(&slot2_verified);
            let packs_after_front_v = Arc::clone(&packs_after_front);
            let repo_v = repo.to_path_buf();

            let verifier: ScratchVerifier = Arc::new(move |scratch, candidate| {
                if scratch.join("inv_front.txt").exists() && !scratch.join("inv_slot2.txt").exists()
                {
                    *packs_after_front_v.lock().unwrap() = Some(list_pack_files(&repo_v));
                    front_entered_v.store(true, Ordering::SeqCst);
                    let deadline = Instant::now() + Duration::from_secs(5);
                    while !release_front_v.load(Ordering::SeqCst) && Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    return Err(format!("front batch failed at {candidate}"));
                }
                if scratch.join("inv_front.txt").exists() && scratch.join("inv_slot2.txt").exists()
                {
                    slot2_verified_v.store(true, Ordering::SeqCst);
                    return Ok(());
                }
                Ok(())
            });

            let registry = Arc::new(speculation_unthrottled(LandQueueRegistry::with_verifier(
                LandQueueConfig {
                    window: Duration::from_millis(20),
                    initial_max_size: 1,
                    hard_cap: 1,
                    speculative_train_enabled: true,
                    speculative_train_depth: 2,
                    speculative_lookahead: false,
                    ..LandQueueConfig::default()
                },
                verifier,
            )));

            let reg1 = Arc::clone(&registry);
            let r1 = repo.to_path_buf();
            let h1 =
                std::thread::spawn(move || reg1.submit(app_request(r1, "inv-front", "main", oid1)));

            let deadline = Instant::now() + Duration::from_secs(5);
            while !front_entered.load(Ordering::SeqCst) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(front_entered.load(Ordering::SeqCst));

            let cancel_slot2 = Arc::new(AtomicBool::new(false));
            let reg2 = Arc::clone(&registry);
            let r2 = repo.to_path_buf();
            let cancel_req = Arc::clone(&cancel_slot2);
            let h2 = std::thread::spawn(move || {
                let mut req = app_request(r2, "inv-slot2", "main", oid2);
                req.cancel = Some(cancel_req);
                reg2.submit(req)
            });

            let slot2_deadline = Instant::now() + Duration::from_secs(5);
            while !slot2_verified.load(Ordering::SeqCst) && Instant::now() < slot2_deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(
                slot2_verified.load(Ordering::SeqCst),
                "speculative train slot must verify quarantined candidate"
            );

            let baseline_packs = packs_after_front.lock().unwrap().clone().unwrap();
            assert_eq!(
                list_pack_files(repo),
                baseline_packs,
                "run_speculative_slot must not migrate packs before promotion"
            );

            cancel_slot2.store(true, Ordering::SeqCst);
            release_front.store(true, Ordering::SeqCst);

            let res1 = h1.join().unwrap();
            assert!(matches!(res1, Err(LandError::Failed { .. })));
            let _ = h2.join().unwrap();

            assert_eq!(
                list_pack_files(repo),
                baseline_packs,
                "invalidated speculative train slot must leave zero new .pack/.idx files"
            );
        }

        // Part B: Promoted speculative slot stays unmigrated until promotion, then migrates and publishes cleanly.
        {
            let dir = init_repo();
            let repo = dir.path();
            let base = git(repo, &["rev-parse", "refs/heads/main"]);
            let oid1 = make_branch_commit(repo, "promo-1", "promo1.txt", "one\n", &base);
            let oid2 = make_branch_commit(repo, "promo-2", "promo2.txt", "two\n", &base);

            let front_entered = Arc::new(AtomicBool::new(false));
            let release_front = Arc::new(AtomicBool::new(false));
            let slot2_verified = Arc::new(AtomicBool::new(false));
            let packs_after_front: Arc<Mutex<Option<BTreeSet<String>>>> =
                Arc::new(Mutex::new(None));

            let front_entered_v = Arc::clone(&front_entered);
            let release_front_v = Arc::clone(&release_front);
            let slot2_verified_v = Arc::clone(&slot2_verified);
            let packs_after_front_v = Arc::clone(&packs_after_front);
            let repo_v = repo.to_path_buf();

            let verifier: ScratchVerifier = Arc::new(move |scratch, _| {
                if scratch.join("promo1.txt").exists() && !scratch.join("promo2.txt").exists() {
                    *packs_after_front_v.lock().unwrap() = Some(list_pack_files(&repo_v));
                    front_entered_v.store(true, Ordering::SeqCst);
                    let deadline = Instant::now() + Duration::from_secs(5);
                    while !release_front_v.load(Ordering::SeqCst) && Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    return Ok(());
                }
                if scratch.join("promo1.txt").exists() && scratch.join("promo2.txt").exists() {
                    slot2_verified_v.store(true, Ordering::SeqCst);
                }
                Ok(())
            });

            let registry = Arc::new(speculation_unthrottled(LandQueueRegistry::with_verifier(
                LandQueueConfig {
                    window: Duration::from_millis(20),
                    initial_max_size: 1,
                    hard_cap: 1,
                    speculative_train_enabled: true,
                    speculative_train_depth: 2,
                    speculative_lookahead: false,
                    ..LandQueueConfig::default()
                },
                verifier,
            )));

            let reg1 = Arc::clone(&registry);
            let r1 = repo.to_path_buf();
            let h1 =
                std::thread::spawn(move || reg1.submit(app_request(r1, "promo-1", "main", oid1)));

            let deadline = Instant::now() + Duration::from_secs(5);
            while !front_entered.load(Ordering::SeqCst) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(front_entered.load(Ordering::SeqCst));

            let reg2 = Arc::clone(&registry);
            let r2 = repo.to_path_buf();
            let h2 =
                std::thread::spawn(move || reg2.submit(app_request(r2, "promo-2", "main", oid2)));

            let slot2_deadline = Instant::now() + Duration::from_secs(5);
            while !slot2_verified.load(Ordering::SeqCst) && Instant::now() < slot2_deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(slot2_verified.load(Ordering::SeqCst));

            let baseline_packs = packs_after_front.lock().unwrap().clone().unwrap();
            assert_eq!(
                list_pack_files(repo),
                baseline_packs,
                "speculative slot must defer pack_and_migrate until promotion"
            );

            release_front.store(true, Ordering::SeqCst);

            let out1 = h1.join().unwrap().expect("front batch must land");
            let out2 = h2.join().unwrap().expect("promoted slot must land");
            assert_eq!(out2.telemetry.speculative_train_hits, 1);
            assert_eq!(out2.telemetry.train_invalidations, 0);
            assert_ne!(out1.landed_oid, out2.landed_oid);
            assert_eq!(git(repo, &["show", "main:promo1.txt"]), "one");
            assert_eq!(git(repo, &["show", "main:promo2.txt"]), "two");
            assert!(
                list_pack_files(repo).len() > baseline_packs.len(),
                "promoted speculative slot must migrate its quarantine pack before publishing"
            );
        }
    }

    #[test]
    fn can_parallel_bisect_backs_off_under_load_shedding() {
        let dir = init_repo();
        let repo = dir.path();
        let registry = LandQueueRegistry::new(LandQueueConfig {
            scratch_pool_capacity: 2,
            parallel_bisect_min_free_bytes: 0,
            ..LandQueueConfig::default()
        });

        {
            let _normal = crate::sysload::inject_governor(
                crate::sysload::GovernorInput::test_pressure(crate::sysload::Level::Normal),
            );
            let cpus = std::thread::available_parallelism()
                .map(std::num::NonZeroUsize::get)
                .unwrap_or(1);
            assert_eq!(
                registry.can_parallel_bisect(repo),
                cpus >= 2,
                "under normal load, can_parallel_bisect should reflect CPU availability"
            );
        }

        {
            let _critical = crate::sysload::inject_governor(
                crate::sysload::GovernorInput::test_pressure(crate::sysload::Level::Critical),
            );
            let shed = crate::sysload::shed();
            assert!(
                shed.background || shed.reactive,
                "Critical pressure fixture must trigger load shedding"
            );
            assert!(
                !registry.can_parallel_bisect(repo),
                "can_parallel_bisect must return false under load shedding"
            );
        }
    }

    #[test]
    fn effective_speculative_depth_honors_trusted_ci_toml_and_fails_closed_untrusted() {
        use crate::procguard::LockedSpawn;
        let serial = crate::test_support::env::env_serial();
        let _env = crate::test_support::env::bind_env(&serial).set(
            crate::engine::research_runtime::SPECULATIVE_TRAIN_ENV_FLAG,
            "1",
        );
        // The runtime flag alone never turns speculation on: without the
        // feature every depth is 1, whatever `.waylode/ci.toml` asks for.
        let with_feature = |depth: usize| {
            if cfg!(feature = "research-speculative-train") {
                depth
            } else {
                1
            }
        };
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let init = std::process::Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(repo)
            .status_locked()
            .expect("git init");
        assert!(init.success());
        std::fs::create_dir_all(repo.join(".waylode")).unwrap();
        std::fs::write(
            repo.join(".waylode/ci.toml"),
            "[land_queue]\nspeculative_train_enabled = true\nspeculative_train_depth = 3\n",
        )
        .unwrap();

        let mut default_reg = LandQueueRegistry::new(LandQueueConfig::default());
        default_reg.free_space_override = Some(|_| crate::sysload::Reading::Value(u64::MAX));

        let _normal = crate::sysload::inject_governor(
            crate::sysload::GovernorInput::test_pressure(crate::sysload::Level::Normal),
        );

        // Untrusted repository must fail closed to disabled / depth 1.
        assert_eq!(
            LandQueueConfig::default().resolve_speculative_train_config(repo),
            (false, 1)
        );
        assert_eq!(default_reg.effective_speculative_depth(repo, "main"), 1);

        // Once trusted, `.waylode/ci.toml` enables the train at depth 3.
        crate::test_support::trust_repo(repo);
        assert_eq!(
            LandQueueConfig::default().resolve_speculative_train_config(repo),
            (true, 3)
        );
        assert_eq!(
            default_reg.effective_speculative_depth(repo, "main"),
            with_feature(3)
        );

        // Trusted `.waylode/ci.toml` overrides `LandQueueConfig` depth (3),
        // while removing `.waylode/ci.toml` falls back to explicit `LandQueueConfig` (4).
        let mut explicit_reg = LandQueueRegistry::new(LandQueueConfig {
            speculative_train_enabled: true,
            speculative_train_depth: 4,
            ..LandQueueConfig::default()
        });
        explicit_reg.free_space_override = Some(|_| crate::sysload::Reading::Value(u64::MAX));
        assert_eq!(
            explicit_reg.effective_speculative_depth(repo, "main"),
            with_feature(3)
        );
        std::fs::remove_file(repo.join(".waylode/ci.toml")).unwrap();
        assert_eq!(
            explicit_reg.effective_speculative_depth(repo, "main"),
            with_feature(4)
        );

        // Invalid `.waylode/ci.toml` fails closed to depth 1.
        std::fs::write(
            repo.join(".waylode/ci.toml"),
            "[land_queue]\nspeculative_train_enabled = true\nspeculative_train_depth = 0\n",
        )
        .unwrap();
        assert_eq!(
            LandQueueConfig::default().resolve_speculative_train_config(repo),
            (false, 1)
        );
        assert_eq!(default_reg.effective_speculative_depth(repo, "main"), 1);
    }

    #[test]
    #[ignore = "manual interleaved min-of-N benchmark at 10, 50, and 100 concurrent branches"]
    fn bench_land_queue_10_50_100_interleaved_min_of_n() {
        fn run_scenario(
            branch_count: usize,
            speculative: bool,
            verify_delay_ms: u64,
        ) -> (f64, usize) {
            let dir = init_repo();
            let repo = dir.path();
            let base = git(repo, &["rev-parse", "refs/heads/main"]);
            let mut reqs = Vec::with_capacity(branch_count);
            for i in 0..branch_count {
                let oid = make_branch_commit(
                    repo,
                    &format!("bench-{i:03}"),
                    &format!("bench_{i:03}.txt"),
                    &format!("v{i}\n"),
                    &base,
                );
                reqs.push(app_request(repo, format!("bench-{i:03}"), "main", oid));
            }
            let verifier: ScratchVerifier = Arc::new(move |_scratch, _candidate| {
                if verify_delay_ms > 0 {
                    std::thread::sleep(Duration::from_millis(verify_delay_ms));
                }
                Ok(())
            });
            let registry = Arc::new(LandQueueRegistry::with_verifier(
                LandQueueConfig {
                    window: Duration::from_millis(10),
                    initial_max_size: 10,
                    hard_cap: 10,
                    speculative_train_enabled: speculative,
                    speculative_train_depth: 2,
                    ..LandQueueConfig::default()
                },
                verifier,
            ));
            let t0 = Instant::now();
            let outcomes = registry.submit_batch(reqs);
            let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
            let mut hits = 0usize;
            for res in outcomes {
                let ok = res.expect("bench branch must land");
                hits = hits.max(ok.telemetry.speculative_train_hits);
            }
            (elapsed_ms, hits)
        }

        fn run_fault_isolation(branch_count: usize) -> (usize, usize) {
            let dir = init_repo();
            let repo = dir.path();
            let base = git(repo, &["rev-parse", "refs/heads/main"]);
            let bad_idx = branch_count / 2;
            let mut reqs = Vec::with_capacity(branch_count);
            for i in 0..branch_count {
                let file = if i == bad_idx {
                    "fault_poison.txt".to_string()
                } else {
                    format!("fault_ok_{i:03}.txt")
                };
                let oid = make_branch_commit(repo, &format!("f-{i:03}"), &file, "ok\n", &base);
                reqs.push(app_request(repo, format!("f-{i:03}"), "main", oid));
            }
            let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let runs_ref = Arc::clone(&runs);
            let verifier: ScratchVerifier = Arc::new(move |scratch, _| {
                runs_ref.fetch_add(1, Ordering::SeqCst);
                if scratch.join("fault_poison.txt").exists() {
                    Err("poison".into())
                } else {
                    Ok(())
                }
            });
            let registry = Arc::new(LandQueueRegistry::with_verifier(
                LandQueueConfig {
                    window: Duration::from_millis(80),
                    initial_max_size: branch_count,
                    hard_cap: branch_count,
                    ..LandQueueConfig::default()
                },
                verifier,
            ));
            let outcomes = registry.submit_batch(reqs);
            let mut max_depth = 0usize;
            for (i, res) in outcomes.into_iter().enumerate() {
                if i == bad_idx {
                    assert!(res.is_err());
                } else {
                    max_depth = max_depth.max(res.unwrap().telemetry.bisection_depth);
                }
            }
            (runs.load(Ordering::SeqCst), max_depth)
        }

        let iterations = 3usize;
        for &n in &[10usize, 50, 100] {
            let mut base_times = Vec::with_capacity(iterations);
            let mut spec_times = Vec::with_capacity(iterations);
            let mut max_hits = 0usize;
            // Interleaved A/B iterations to cancel drift and establish noise floor.
            for _ in 0..iterations {
                let (b_ms, _) = run_scenario(n, false, 15);
                let (s_ms, hits) = run_scenario(n, true, 15);
                base_times.push(b_ms);
                spec_times.push(s_ms);
                max_hits = max_hits.max(hits);
            }
            let min_base = base_times.iter().copied().fold(f64::INFINITY, f64::min);
            let max_base = base_times.iter().copied().fold(0.0f64, f64::max);
            let noise_floor_pct = if min_base > 0.0 {
                ((max_base - min_base) / min_base) * 100.0
            } else {
                0.0
            };
            let min_spec = spec_times.iter().copied().fold(f64::INFINITY, f64::min);
            let delta_pct = if min_base > 0.0 {
                ((min_spec - min_base) / min_base) * 100.0
            } else {
                0.0
            };
            let (bisect_runs, bisect_depth) = run_fault_isolation(n);
            println!(
                "BENCH n={n:3} | baseline_min={min_base:7.1}ms | spec_min={min_spec:7.1}ms | delta={delta_pct:+6.1}% | noise_floor={noise_floor_pct:5.1}% | spec_hits={max_hits} | fault_isolation_runs={bisect_runs} (linear={linear}) | bisect_depth={bisect_depth}",
                linear = n + 1
            );
        }
    }

    #[cfg(feature = "research-speculative-train")]
    #[test]
    fn global_land_queue_resolves_tool_config_and_ci_toml_and_fails_closed_when_untrusted() {
        let serial = crate::test_support::env::env_serial();
        let cfg_dir = tempfile::TempDir::new().unwrap();
        let cfg_path = cfg_dir.path().join("tools.json");
        let _env = crate::test_support::env::bind_env(&serial)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &cfg_path)
            .set(
                crate::engine::research_runtime::SPECULATIVE_TRAIN_ENV_FLAG,
                "1",
            )
            .invalidating(crate::tool_config::invalidate_cache);

        let dir = init_repo();
        let repo = dir.path();

        // Default posture: speculative train is off, so global_land_queue() reports depth 1.
        assert_eq!(
            global_land_queue().effective_speculative_depth(repo, "main"),
            1
        );

        // Saving land_queue.speculative_train_enabled = true through tool_config::save_confirmed
        // (the same path cmd_tool_config_save uses) updates global_land_queue() without restart.
        let mut cfg = crate::tool_config::ToolConfig::default();
        cfg.land_queue.speculative_train_enabled = true;
        cfg.land_queue.speculative_train_depth = 3;
        crate::tool_config::save_confirmed(&cfg, &|_, _| true).expect("save tool config");
        assert_eq!(
            global_land_queue().effective_speculative_depth(repo, "main"),
            3,
            "global_land_queue() must observe updated tools.json without process restart"
        );

        // Reset host config to default (off); verify trusted .waylode/ci.toml can opt in.
        let def = crate::tool_config::ToolConfig::default();
        crate::tool_config::save_confirmed(&def, &|_, _| true).expect("reset tool config");
        assert_eq!(
            global_land_queue().effective_speculative_depth(repo, "main"),
            1
        );

        std::fs::create_dir_all(repo.join(".waylode")).unwrap();
        std::fs::write(
            repo.join(".waylode/ci.toml"),
            "[land_queue]\nspeculative_train_enabled = true\nspeculative_train_depth = 4\n",
        )
        .unwrap();

        // Untrusted repository with .waylode/ci.toml must fail closed even if host config enabled it.
        crate::repository_trust::revoke(repo.to_str().unwrap()).expect("revoke trust");
        crate::tool_config::save_confirmed(&cfg, &|_, _| true).expect("re-enable host config");
        let untrusted_resolved = global_land_queue().resolve_speculative_settings(repo, "main");
        assert!(
            !untrusted_resolved.speculative_train_enabled,
            "untrusted repo must fail closed to speculative_train_enabled = false"
        );
        assert_eq!(
            global_land_queue().effective_speculative_depth(repo, "main"),
            1,
            "untrusted repo must fail closed to effective_speculative_depth == 1"
        );

        // Once trusted, .waylode/ci.toml applies cleanly.
        crate::test_support::trust_repo(repo);
        crate::tool_config::save_confirmed(&def, &|_, _| true).expect("host default off");
        assert_eq!(
            global_land_queue().effective_speculative_depth(repo, "main"),
            4,
            "trusted .waylode/ci.toml must enable speculative train depth 4"
        );

        // Malformed [land_queue] in .waylode/ci.toml fails closed to speculative_train_enabled = false.
        std::fs::write(
            repo.join(".waylode/ci.toml"),
            "[land_queue]\nspeculative_train_enabled = true\nspeculative_train_depth = 0\n",
        )
        .unwrap();
        crate::tool_config::save_confirmed(&cfg, &|_, _| true).expect("host enabled");
        let malformed_resolved = global_land_queue().resolve_speculative_settings(repo, "main");
        assert!(
            !malformed_resolved.speculative_train_enabled,
            "malformed [land_queue] must fail closed to speculative_train_enabled = false"
        );
        assert_eq!(
            global_land_queue().effective_speculative_depth(repo, "main"),
            1
        );
    }

    #[test]
    fn can_parallel_bisect_gates_on_sysload_shed_and_blocks_concurrent_scratch_workers() {
        use crate::sysload::{inject_governor_with_history, GovernorInput, Level, Shed};

        let dir = init_repo();
        let repo = dir.path();

        // Part A: Direct crate::sysload::shed() check in can_parallel_bisect().
        let direct_reg = LandQueueRegistry::new(LandQueueConfig {
            scratch_pool_capacity: 2,
            speculative_train_enabled: true,
            speculative_train_depth: 2,
            ..LandQueueConfig::default()
        });
        assert!(
            direct_reg.can_parallel_bisect(repo),
            "expected can_parallel_bisect() == true when host is calm"
        );
        {
            let _shed_guard = inject_governor_with_history(std::iter::repeat_n(
                GovernorInput::test_pressure(Level::Critical),
                10,
            ));
            let shed = crate::sysload::shed();
            assert!(
                shed.background || shed.reactive,
                "injected critical pressure must signal shedding"
            );
            assert!(
                !direct_reg.can_parallel_bisect(repo),
                "can_parallel_bisect() must return false when sysload::shed() is active"
            );
            assert_eq!(
                direct_reg.effective_speculative_depth(repo, "main"),
                1,
                "effective_speculative_depth() must degrade to 1 under active shedding"
            );
        }

        // Part B: Verify both background-only and reactive-only shedding return false.
        let bg_reg = LandQueueRegistry::new(LandQueueConfig {
            scratch_pool_capacity: 2,
            ..LandQueueConfig::default()
        })
        .with_shed_override(|| Shed {
            background: true,
            reactive: false,
            cause: None,
        });
        assert!(!bg_reg.can_parallel_bisect(repo));

        let reactive_reg = LandQueueRegistry::new(LandQueueConfig {
            scratch_pool_capacity: 2,
            ..LandQueueConfig::default()
        })
        .with_shed_override(|| Shed {
            background: false,
            reactive: true,
            cause: None,
        });
        assert!(!reactive_reg.can_parallel_bisect(repo));

        // Part C: Under active shedding, parallel_bisect_halves and speculative lookahead
        // must not spawn concurrent scratch worktrees during fault isolation.
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let o1 = make_branch_commit(repo, "shed-ok-1", "s1.txt", "1\n", &base);
        let o2 = make_branch_commit(repo, "shed-bad", "shed_bad.txt", "bad\n", &base);
        let o3 = make_branch_commit(repo, "shed-ok-2", "s3.txt", "3\n", &base);
        let o4 = make_branch_commit(repo, "shed-ok-3", "s4.txt", "4\n", &base);

        let active_verifiers = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let max_concurrent = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let active_v = Arc::clone(&active_verifiers);
        let max_v = Arc::clone(&max_concurrent);

        let verifier: ScratchVerifier = Arc::new(move |scratch, _| {
            let cur = active_v.fetch_add(1, Ordering::SeqCst) + 1;
            max_v.fetch_max(cur, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(25));
            let res = if scratch.join("shed_bad.txt").exists() {
                Err("poison under shed".into())
            } else {
                Ok(())
            };
            active_v.fetch_sub(1, Ordering::SeqCst);
            res
        });

        let registry = Arc::new(
            LandQueueRegistry::with_verifier(
                LandQueueConfig {
                    window: Duration::from_millis(40),
                    initial_max_size: 4,
                    hard_cap: 4,
                    scratch_pool_capacity: 2,
                    speculative_lookahead: true,
                    speculative_train_enabled: true,
                    speculative_train_depth: 2,
                    ..LandQueueConfig::default()
                },
                verifier,
            )
            .with_shed_override(|| Shed {
                background: true,
                reactive: false,
                cause: None,
            }),
        );

        let outcomes = registry.submit_batch(vec![
            app_request(repo, "shed-ok-1", "main", o1),
            app_request(repo, "shed-bad", "main", o2),
            app_request(repo, "shed-ok-2", "main", o3),
            app_request(repo, "shed-ok-3", "main", o4),
        ]);
        assert!(outcomes[0].is_ok(), "{:?}", outcomes[0]);
        assert!(outcomes[1].is_err(), "{:?}", outcomes[1]);
        assert!(outcomes[2].is_ok(), "{:?}", outcomes[2]);
        assert!(outcomes[3].is_ok(), "{:?}", outcomes[3]);
        assert_eq!(
            registry.parallel_bisect_runs(),
            0,
            "parallel_bisect_halves must not run under active sysload::shed()"
        );
        assert_eq!(
            registry.speculative_lookahead_runs(),
            0,
            "speculative lookahead must not spawn under active sysload::shed()"
        );
        assert!(
            max_concurrent.load(Ordering::SeqCst) <= 1,
            "expected zero concurrent scratch verifications under shedding, observed {}",
            max_concurrent.load(Ordering::SeqCst)
        );
    }

    #[cfg(not(feature = "research-speculative-train"))]
    #[test]
    fn default_build_fails_closed_speculative_settings_from_tool_config_and_ci_toml() {
        let serial = crate::test_support::env::env_serial();
        let cfg_dir = tempfile::TempDir::new().unwrap();
        let cfg_path = cfg_dir.path().join("tools.json");
        let _env = crate::test_support::env::bind_env(&serial)
            .set(crate::tool_config::TOOL_CONFIG_ENV, &cfg_path)
            .set(
                crate::engine::research_runtime::SPECULATIVE_TRAIN_ENV_FLAG,
                "1",
            )
            .invalidating(crate::tool_config::invalidate_cache);

        let dir = init_repo();
        let repo = dir.path();

        let mut cfg = crate::tool_config::ToolConfig::default();
        cfg.land_queue.speculative_train_enabled = true;
        cfg.land_queue.speculative_train_depth = 4;
        cfg.land_queue.speculative_lookahead = true;
        crate::tool_config::save_confirmed(&cfg, &|_, _| true).expect("save tool config");

        std::fs::create_dir_all(repo.join(".waylode")).unwrap();
        std::fs::write(
            repo.join(".waylode/ci.toml"),
            "[land_queue]\nspeculative_train_enabled = true\nspeculative_train_depth = 4\nspeculative_lookahead = true\n",
        )
        .unwrap();

        let resolved = global_land_queue().resolve_speculative_settings(repo, "main");
        assert!(!resolved.speculative_train_enabled);
        assert_eq!(resolved.speculative_train_depth, 1);
        assert!(!resolved.speculative_lookahead);
        assert_eq!(
            global_land_queue().effective_speculative_depth(repo, "main"),
            1
        );
    }

    #[cfg(feature = "research-speculative-train")]
    #[test]
    fn discarded_speculative_lookahead_and_train_write_zero_objects_to_main_odb() {
        fn list_pack_files(repo: &Path) -> BTreeSet<String> {
            let common = resolve_git_common_dir(repo).unwrap();
            let pack_dir = common.join("objects").join("pack");
            let Ok(entries) = std::fs::read_dir(&pack_dir) else {
                return BTreeSet::new();
            };
            entries
                .flatten()
                .filter_map(|e| e.file_name().into_string().ok())
                .collect()
        }

        // Part A: Speculative lookahead must never call pack_and_migrate() into `<common>/objects/pack/`.
        {
            let dir = init_repo();
            let repo = dir.path();
            let base = git(repo, &["rev-parse", "refs/heads/main"]);
            let oid1 = make_branch_commit(repo, "la-front", "la_front.txt", "front\n", &base);
            let oid2 = make_branch_commit(repo, "la-next", "la_next.txt", "next\n", &base);

            let front_entered = Arc::new(AtomicBool::new(false));
            let release_front = Arc::new(AtomicBool::new(false));
            let spec_candidate_oid = Arc::new(Mutex::new(None::<String>));
            let packs_during_front = Arc::new(Mutex::new(BTreeSet::<String>::new()));

            let front_entered_v = Arc::clone(&front_entered);
            let release_front_v = Arc::clone(&release_front);
            let spec_oid_v = Arc::clone(&spec_candidate_oid);
            let packs_during_v = Arc::clone(&packs_during_front);
            let repo_for_v = repo.to_path_buf();

            let verifier: ScratchVerifier = Arc::new(move |scratch, candidate| {
                if scratch.join("la_front.txt").exists() && !scratch.join("la_next.txt").exists() {
                    *packs_during_v.lock().unwrap() = list_pack_files(&repo_for_v);
                    front_entered_v.store(true, Ordering::SeqCst);
                    let deadline = Instant::now() + Duration::from_secs(3);
                    while !release_front_v.load(Ordering::SeqCst) && Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    return Err("front failed to invalidate lookahead".into());
                }
                if scratch.join("la_front.txt").exists() && scratch.join("la_next.txt").exists() {
                    *spec_oid_v.lock().unwrap() = Some(candidate.to_string());
                    return Ok(());
                }
                Ok(())
            });

            let registry = Arc::new(speculation_unthrottled(LandQueueRegistry::with_verifier(
                LandQueueConfig {
                    window: Duration::from_millis(20),
                    initial_max_size: 1,
                    hard_cap: 1,
                    scratch_pool_capacity: 2,
                    speculative_lookahead: true,
                    speculative_train_enabled: false,
                    ..LandQueueConfig::default()
                },
                verifier,
            )));

            let reg1 = Arc::clone(&registry);
            let r1 = repo.to_path_buf();
            let h1 =
                std::thread::spawn(move || reg1.submit(app_request(r1, "la-front", "main", oid1)));

            let deadline = Instant::now() + Duration::from_secs(3);
            while !front_entered.load(Ordering::SeqCst) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(front_entered.load(Ordering::SeqCst));

            let reg2 = Arc::clone(&registry);
            let r2 = repo.to_path_buf();
            let h2 =
                std::thread::spawn(move || reg2.submit(app_request(r2, "la-next", "main", oid2)));

            let deadline = Instant::now() + Duration::from_secs(3);
            while spec_candidate_oid.lock().unwrap().is_none() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            let spec_oid = spec_candidate_oid
                .lock()
                .unwrap()
                .clone()
                .expect("speculative lookahead must have verified the next prefix");

            // While front is still in flight and AFTER lookahead verified its
            // candidate, zero new packs must have been migrated into `<common>/objects/pack/`.
            let packs_before_front = packs_during_front.lock().unwrap().clone();
            let packs_after_lookahead = list_pack_files(repo);
            assert_eq!(
                packs_after_lookahead, packs_before_front,
                "speculative lookahead must write zero packs into <common>/objects/pack/"
            );

            release_front.store(true, Ordering::SeqCst);
            assert!(h1.join().unwrap().is_err());
            assert!(h2.join().unwrap().is_ok());

            // The invalidated lookahead commit must never exist in the main ODB.
            let check =
                git_captured(repo, &["cat-file", "-e", &format!("{spec_oid}^{{commit}}")]).unwrap();
            assert!(
                !check.success,
                "discarded speculative lookahead commit {spec_oid} leaked into main ODB"
            );
        }

        // Part B: Invalidated speculative merge-train slot must write zero packs into
        // `<common>/objects/pack/` and drop its quarantine cleanly.
        {
            let dir = init_repo();
            let repo = dir.path();
            let base = git(repo, &["rev-parse", "refs/heads/main"]);
            let oid1 = make_branch_commit(repo, "tr-front", "tr_front.txt", "bad\n", &base);
            let oid2 = make_branch_commit(repo, "tr-back", "tr_back.txt", "good\n", &base);

            let front_entered = Arc::new(AtomicBool::new(false));
            let release_front = Arc::new(AtomicBool::new(false));
            let spec_candidate_oid = Arc::new(Mutex::new(None::<String>));
            let packs_during_front = Arc::new(Mutex::new(BTreeSet::<String>::new()));

            let front_entered_v = Arc::clone(&front_entered);
            let release_front_v = Arc::clone(&release_front);
            let spec_oid_v = Arc::clone(&spec_candidate_oid);
            let packs_during_v = Arc::clone(&packs_during_front);
            let repo_for_v = repo.to_path_buf();

            let verifier: ScratchVerifier = Arc::new(move |scratch, candidate| {
                if scratch.join("tr_front.txt").exists() && !scratch.join("tr_back.txt").exists() {
                    *packs_during_v.lock().unwrap() = list_pack_files(&repo_for_v);
                    front_entered_v.store(true, Ordering::SeqCst);
                    let deadline = Instant::now() + Duration::from_secs(3);
                    while !release_front_v.load(Ordering::SeqCst) && Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    return Err("front failed to invalidate train slot".into());
                }
                if scratch.join("tr_front.txt").exists() && scratch.join("tr_back.txt").exists() {
                    *spec_oid_v.lock().unwrap() = Some(candidate.to_string());
                    return Ok(());
                }
                Ok(())
            });

            let registry = Arc::new(speculation_unthrottled(LandQueueRegistry::with_verifier(
                LandQueueConfig {
                    window: Duration::from_millis(20),
                    initial_max_size: 1,
                    hard_cap: 1,
                    speculative_train_enabled: true,
                    speculative_train_depth: 2,
                    ..LandQueueConfig::default()
                },
                verifier,
            )));

            let reg1 = Arc::clone(&registry);
            let r1 = repo.to_path_buf();
            let h1 =
                std::thread::spawn(move || reg1.submit(app_request(r1, "tr-front", "main", oid1)));

            let deadline = Instant::now() + Duration::from_secs(3);
            while !front_entered.load(Ordering::SeqCst) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(front_entered.load(Ordering::SeqCst));

            let reg2 = Arc::clone(&registry);
            let r2 = repo.to_path_buf();
            let h2 =
                std::thread::spawn(move || reg2.submit(app_request(r2, "tr-back", "main", oid2)));

            let deadline = Instant::now() + Duration::from_secs(3);
            while spec_candidate_oid.lock().unwrap().is_none() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            let spec_oid = spec_candidate_oid.lock().unwrap().clone().expect(
                "speculative train slot must have verified candidate before front finished",
            );

            // While front is still verifying and AFTER slot 1 prepared its
            // candidate, zero new packs must exist in `<common>/objects/pack/`.
            let packs_before_front = packs_during_front.lock().unwrap().clone();
            let packs_after_slot = list_pack_files(repo);
            assert_eq!(
                packs_after_slot, packs_before_front,
                "speculative train slot must not migrate packs before front batch lands"
            );

            release_front.store(true, Ordering::SeqCst);
            assert!(h1.join().unwrap().is_err());
            let out2 = h2
                .join()
                .unwrap()
                .expect("trailing batch must rebuild cleanly after invalidation");
            assert!(out2.telemetry.train_invalidations >= 1);

            // The discarded speculative train commit must never exist in the main ODB.
            let check =
                git_captured(repo, &["cat-file", "-e", &format!("{spec_oid}^{{commit}}")]).unwrap();
            assert!(
                !check.success,
                "discarded speculative train commit {spec_oid} leaked into main ODB"
            );
        }
    }

    #[test]
    fn headless_registry_with_noop_and_recording_event_sinks_emits_transitions_and_snapshots() {
        struct RecordingSink {
            events: Mutex<Vec<LandQueueTrainEvent>>,
        }
        impl TrainEventSink for RecordingSink {
            fn emit(&self, event: LandQueueTrainEvent) {
                self.events.lock().unwrap().push(event);
            }
        }

        let dir = init_repo();
        let repo = dir.path().to_path_buf();
        let oid1 = make_branch_commit(&repo, "sink-b1", "s1.txt", "1\n", "main");
        let oid2 = make_branch_commit(&repo, "sink-b2", "s2.txt", "2\n", "main");

        // 1. Headless NoopTrainEventSink works without any Tauri runtime.
        let noop_reg = Arc::new(
            LandQueueRegistry::with_verifier(
                LandQueueConfig {
                    initial_max_size: 2,
                    window: Duration::from_millis(5),
                    ..LandQueueConfig::default()
                },
                passing_scratch_verifier(),
            )
            .with_event_sink(Arc::new(NoopTrainEventSink)),
        );
        let res1 = noop_reg
            .submit(app_request(repo.clone(), "sink-b1", "main", oid1))
            .expect("noop sink submit succeeds");
        assert_eq!(res1.target_branch, "main");
        assert!(res1.telemetry.cas_attempts >= 1);

        // 2. RecordingSink receives slot_queued + published transitions and populates status_snapshot.
        let recorder = Arc::new(RecordingSink {
            events: Mutex::new(Vec::new()),
        });
        let rec_reg = Arc::new(
            LandQueueRegistry::with_verifier(
                LandQueueConfig {
                    initial_max_size: 2,
                    window: Duration::from_millis(5),
                    ..LandQueueConfig::default()
                },
                passing_scratch_verifier(),
            )
            .with_event_sink(recorder.clone())
            .with_event_throttle(Duration::ZERO),
        );
        let res2 = rec_reg
            .submit(app_request(repo.clone(), "sink-b2", "main", oid2))
            .expect("recording sink submit succeeds");
        assert!(res2.telemetry.cas_attempts >= 1);

        let events = recorder.events.lock().unwrap().clone();
        assert!(
            events.iter().any(|e| e.transition == "slot_queued"),
            "expected slot_queued event, got {:?}",
            events.iter().map(|e| &e.transition).collect::<Vec<_>>()
        );
        assert!(
            events.iter().any(|e| e.transition == "published"),
            "expected published event, got {:?}",
            events.iter().map(|e| &e.transition).collect::<Vec<_>>()
        );

        let snap = rec_reg.status_snapshot(&repo, Some("main"));
        assert_eq!(snap.target_branch, "main");
        assert_eq!(snap.transition, "published");
        assert!(events.iter().all(|e| e.repo_key == snap.repo_key));
        assert_eq!(snap.post_land_restack_mode, "suggest");
        assert!(snap.cas_attempts >= 1);
        assert!(snap.effective_depth >= 1);
    }

    /// A tab on a linked worktree asks with its own path, and the train may have been
    /// started from another one.
    #[test]
    fn every_worktree_of_a_repository_has_the_same_train() {
        let dir = crate::test_support::git_repo();
        crate::test_support::git_in(dir.path(), &["config", "user.name", "T"]);
        crate::test_support::git_in(dir.path(), &["config", "user.email", "t@example.com"]);
        crate::test_support::git_in(
            dir.path(),
            &["commit", "-q", "--allow-empty", "-m", "first"],
        );
        let linked = dir.path().join("linked");
        crate::test_support::git_in(
            dir.path(),
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "lane",
                linked.to_str().unwrap(),
            ],
        );
        let registry = LandQueueRegistry::new(LandQueueConfig::default());
        let key = |repo: &Path| registry.status_snapshot(repo, Some("main")).repo_key;
        assert_eq!(key(dir.path()), key(&linked));
        let other = crate::test_support::git_repo();
        assert_ne!(key(dir.path()), key(other.path()));
    }

    /// Sends every event on, so a test waits for one instead of sleeping.
    struct ChannelSink(Mutex<std::sync::mpsc::Sender<LandQueueTrainEvent>>);

    impl TrainEventSink for ChannelSink {
        fn emit(&self, event: LandQueueTrainEvent) {
            let _ = self.0.lock().unwrap().send(event);
        }
    }

    fn train_registry(
        verifier: ScratchVerifier,
        sink: Arc<dyn TrainEventSink>,
    ) -> Arc<LandQueueRegistry> {
        Arc::new(
            LandQueueRegistry::with_verifier(
                LandQueueConfig {
                    window: Duration::from_millis(5),
                    ..LandQueueConfig::default()
                },
                verifier,
            )
            .with_event_sink(sink)
            .with_event_throttle(Duration::ZERO),
        )
    }

    /// A failed batch publishes nothing. Without a last event the panel would show
    /// it as running until it is opened again.
    #[test]
    fn a_batch_that_fails_ends_with_an_idle_event() {
        let dir = init_repo();
        let repo = dir.path();
        let oid = make_branch_commit(repo, "bad", "bad.txt", "1\n", "main");
        let (sender, events) = std::sync::mpsc::channel();
        let registry = train_registry(
            Arc::new(|_, _| Err("the check failed".to_string())),
            Arc::new(ChannelSink(Mutex::new(sender))),
        );
        registry
            .submit(app_request(repo.to_path_buf(), "bad", "main", oid))
            .expect_err("the check fails");
        let mut seen = Vec::new();
        let last = loop {
            let event = events
                .recv_timeout(Duration::from_secs(30))
                .unwrap_or_else(|_| panic!("no idle event after {seen:?}"));
            if event.transition == "idle" {
                break event;
            }
            assert!(event.active, "{event:?}");
            seen.push(event.transition);
        };
        assert!(!last.active && last.slots.is_empty(), "{last:?}");
        assert_eq!(last.target_branch, "main");
        let snapshot = registry.status_snapshot(repo, Some("main"));
        assert_eq!(snapshot.transition, "idle");
        assert!(!snapshot.active && snapshot.slots.is_empty());
    }

    fn train_event(target: &str, transition: &str, at: u64) -> LandQueueTrainEvent {
        LandQueueTrainEvent {
            repo_path: "/repo".to_string(),
            repo_key: "/repo/.git".to_string(),
            target_branch: target.to_string(),
            transition: transition.to_string(),
            active: transition != "idle",
            effective_depth: 1,
            configured_depth: 1,
            governor_clamp_reason: None,
            speculative_train_hits: 0,
            train_invalidations: 0,
            bisection_steps: 0,
            tree_verify_cache_hits: 0,
            cas_attempts: 0,
            slots: Vec::new(),
            timestamp_ms: at,
        }
    }

    /// The receiver is stuck in its first event until the test lets go. The branch
    /// lands meanwhile, which it could not when the landing thread did the sending.
    #[test]
    fn a_receiver_that_is_stuck_holds_up_no_landing() {
        struct Stuck {
            go_on: Mutex<std::sync::mpsc::Receiver<()>>,
            seen: Mutex<std::sync::mpsc::Sender<LandQueueTrainEvent>>,
        }
        impl TrainEventSink for Stuck {
            fn emit(&self, event: LandQueueTrainEvent) {
                let _ = self.go_on.lock().unwrap().recv();
                let _ = self.seen.lock().unwrap().send(event);
            }
        }
        let dir = init_repo();
        let repo = dir.path();
        let oid = make_branch_commit(repo, "good", "good.txt", "1\n", "main");
        let (release, go_on) = std::sync::mpsc::channel();
        let (seen, events) = std::sync::mpsc::channel();
        let sink = QueuedTrainEventSink::new(Arc::new(Stuck {
            go_on: Mutex::new(go_on),
            seen: Mutex::new(seen),
        }))
        .unwrap();
        let registry = train_registry(passing_scratch_verifier(), Arc::new(sink));
        registry
            .submit(app_request(repo.to_path_buf(), "good", "main", oid))
            .expect("landed while the receiver was stuck");
        assert!(events.try_recv().is_err(), "it was not stuck");
        // Every event still arrives, in order.
        drop(release);
        let mut last = 0;
        loop {
            let event = events
                .recv_timeout(Duration::from_secs(30))
                .expect("the events that were waiting");
            assert!(event.timestamp_ms >= last, "{event:?}");
            last = event.timestamp_ms;
            if event.transition == "published" {
                break;
            }
        }
    }

    #[test]
    fn a_full_event_queue_keeps_the_last_state_of_every_lane() {
        let mut waiting = WaitingTrainEvents::default();
        waiting.push(train_event("quiet", "idle", 0));
        for at in 1..=3 * QUEUED_TRAIN_EVENTS as u64 {
            waiting.push(train_event("busy", "verifying", at));
        }
        assert_eq!(waiting.events.len(), QUEUED_TRAIN_EVENTS);
        let quiet = waiting.events.iter().find(|e| e.target_branch == "quiet");
        assert_eq!(quiet.map(|e| e.transition.as_str()), Some("idle"));
        let busy: Vec<u64> = waiting
            .events
            .iter()
            .filter(|e| e.target_branch == "busy")
            .map(|e| e.timestamp_ms)
            .collect();
        assert_eq!(busy.last(), Some(&(3 * QUEUED_TRAIN_EVENTS as u64)));
        assert!(busy.is_sorted(), "{busy:?}");
    }

    /// The branch has landed by the time "published" is sent. A receiver that
    /// breaks must not turn that into a failure.
    #[test]
    fn a_broken_event_receiver_changes_no_landing() {
        struct Broken;
        impl TrainEventSink for Broken {
            fn emit(&self, event: LandQueueTrainEvent) {
                panic!("cannot show {}", event.transition);
            }
        }
        let dir = init_repo();
        let repo = dir.path();
        let oid = make_branch_commit(repo, "good", "good.txt", "1\n", "main");
        let registry = train_registry(passing_scratch_verifier(), Arc::new(Broken));
        let landed = registry
            .submit(app_request(repo.to_path_buf(), "good", "main", oid))
            .expect("the landing does not depend on the receiver");
        assert_eq!(
            landed.batch_tip,
            git(repo, &["rev-parse", "refs/heads/main"])
        );
    }

    #[test]
    fn a_finished_train_goes_idle_unless_a_new_worker_has_it_and_old_ones_are_forgotten() {
        let dir = init_repo();
        let repo = dir.path();
        let registry = LandQueueRegistry::new(LandQueueConfig::default());
        let key = |n: usize| LaneKey {
            repo_common_dir: repo.to_path_buf(),
            target_branch: format!("target-{n}"),
        };
        let report = |n: usize, transition: &str, active: bool| {
            registry.emit_train_transition(
                &key(n),
                repo,
                transition,
                active,
                Vec::new(),
                0,
                0,
                0,
                0,
                0,
            );
            let mut inner = registry.inner.lock().unwrap();
            let state = inner.train_states.get_mut(&key(n)).unwrap();
            state.last_event.timestamp_ms = n as u64;
        };
        let last = |n: usize| {
            let inner = registry.inner.lock().unwrap();
            let state = inner.train_states.get(&key(n))?;
            Some((state.last_event.transition.clone(), state.last_event.active))
        };

        report(0, "slot_queued", true);
        let lane = Arc::new(Lane {
            key: key(0),
            queue: Mutex::new(VecDeque::new()),
            cv: Condvar::new(),
            max_size: Mutex::new(1),
            conflict_cache: Mutex::new(ConflictVerdictCache::default()),
            #[cfg(feature = "research-speculative-train")]
            active_speculation: Mutex::new(ActiveSpeculationState::default()),
        });
        registry.inner.lock().unwrap().lanes.insert(key(0), lane);
        registry.train_ended(&key(0));
        assert_eq!(last(0), Some(("slot_queued".to_string(), true)));

        let finished = MAX_FINISHED_TRAINS + 6;
        for n in 1..=finished {
            report(n, "published", false);
        }
        registry.train_ended(&key(finished));
        assert_eq!(last(finished), Some(("published".to_string(), false)));
        assert_eq!(last(6), None, "the oldest are forgotten");
        assert!(last(7).is_some());
        assert!(last(0).is_some(), "a train at work is never forgotten");

        registry.inner.lock().unwrap().lanes.remove(&key(0));
        registry.train_ended(&key(0));
        assert_eq!(last(0), Some(("idle".to_string(), false)));
    }

    #[test]
    fn governor_clamp_reason_and_post_land_restack_mode_resolution() {
        let serial = crate::test_support::env::env_serial();
        let _env = crate::test_support::env::bind_env(&serial).set(
            crate::engine::research_runtime::SPECULATIVE_TRAIN_ENV_FLAG,
            "1",
        );
        // Without the cargo feature no train is resolved, so what a caller sees has
        // no reason. The reasons themselves are checked in every build.
        let has_train = cfg!(feature = "research-speculative-train");
        let dir = init_repo();
        let repo = dir.path();

        // Disk low-space floor clamps depth to 1 with explicit reason.
        let reg = LandQueueRegistry::new(LandQueueConfig {
            speculative_train_enabled: true,
            speculative_train_depth: 3,
            ..LandQueueConfig::default()
        })
        .with_free_space(|_| crate::sysload::Reading::Value(0));
        let on_low_disk = reg.clamped_train_depth(repo, 3);
        assert_eq!(on_low_disk.configured_depth, 3);
        assert_eq!(on_low_disk.effective_depth, 1);
        assert_eq!(
            on_low_disk.clamp_reason.as_deref(),
            Some("Free disk below LOW_DISK_FLOOR (clamped to depth 1)")
        );
        let eff = reg.effective_speculative_depth_with_reason(repo, "main");
        assert_eq!(eff.effective_depth, 1);
        assert_eq!(
            eff.clamp_reason,
            on_low_disk.clamp_reason.filter(|_| has_train)
        );

        // Host load governor shedding clamps depth to 1 with explicit reason.
        let shed_reg = LandQueueRegistry::new(LandQueueConfig {
            speculative_train_enabled: true,
            speculative_train_depth: 3,
            ..LandQueueConfig::default()
        })
        .with_shed_override(|| crate::sysload::Shed {
            background: true,
            reactive: false,
            cause: None,
        });
        let under_load = shed_reg.clamped_train_depth(repo, 3);
        assert_eq!(under_load.effective_depth, 1);
        assert_eq!(
            under_load.clamp_reason.as_deref(),
            Some("Host load governor shedding active (clamped to depth 1)")
        );
        let shed_eff = shed_reg.effective_speculative_depth_with_reason(repo, "main");
        assert_eq!(shed_eff.effective_depth, 1);
        assert_eq!(
            shed_eff.clamp_reason,
            under_load.clamp_reason.filter(|_| has_train)
        );

        // Default post_land_restack mode is Suggest.
        assert_eq!(
            reg.resolve_post_land_restack_mode(repo),
            PostLandRestackMode::Suggest
        );
        // Configured Auto / Off mode is respected when no repo override conflicts.
        let auto_reg = LandQueueRegistry::new(LandQueueConfig {
            post_land_restack: PostLandRestackMode::Auto,
            ..LandQueueConfig::default()
        });
        assert_eq!(
            auto_reg.resolve_post_land_restack_mode(repo),
            PostLandRestackMode::Auto
        );
        let off_reg = LandQueueRegistry::new(LandQueueConfig {
            post_land_restack: PostLandRestackMode::Off,
            ..LandQueueConfig::default()
        });
        assert_eq!(
            off_reg.resolve_post_land_restack_mode(repo),
            PostLandRestackMode::Off
        );
    }

    #[test]
    fn proposal_parking_resolves_tier1_manifests_yarn_lock_and_tier2_devmap_on_cold_cache() {
        let dir = init_repo();
        let repo = dir.path();
        let canon = std::fs::canonicalize(repo).unwrap();

        std::fs::create_dir_all(repo.join("src")).unwrap();
        let base_json =
            "{\n  \"name\": \"demo\",\n  \"dependencies\": {\n    \"base\": \"1.0.0\"\n  }\n}\n";
        let base_toml =
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n\n[dependencies]\nbase = \"1.0\"\n";
        let base_yarn = "# yarn lockfile v1\n\nbase@^1.0.0:\n  version \"1.0.0\"\n  resolved \"https://registry.yarnpkg.com/base/-/base-1.0.0.tgz\"\n";
        let base_rs = "pub fn alpha() -> i32 { 1 }\npub fn beta() -> i32 { 2 }\n";
        let base_overlap = "shared = 0\n";

        std::fs::write(repo.join("package.json"), base_json).unwrap();
        std::fs::write(repo.join("Cargo.toml"), base_toml).unwrap();
        std::fs::write(repo.join("yarn.lock"), base_yarn).unwrap();
        std::fs::write(repo.join("src/lib.rs"), base_rs).unwrap();
        std::fs::write(repo.join("src/overlap.txt"), base_overlap).unwrap();
        git(
            repo,
            &[
                "add",
                "package.json",
                "Cargo.toml",
                "yarn.lock",
                "src/lib.rs",
                "src/overlap.txt",
            ],
        );
        git(repo, &["commit", "-m", "base tiered proposal fixture"]);
        let base_oid = git(repo, &["rev-parse", "refs/heads/main"]);

        // Seed DevMap store for base `src/lib.rs` so Tier 2 symbol-disjoint merge is eligible.
        let alpha_start = base_rs.find("pub fn alpha").unwrap();
        let alpha_end = base_rs.find("\npub fn beta").unwrap();
        let beta_start = base_rs.find("pub fn beta").unwrap();
        let beta_end = base_rs.len();
        let db_path = devmap_extract::paths::store_path(&canon);
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        {
            let store = devmap_store::Store::open(&db_path).unwrap();
            store.bind_repo_root(&canon).unwrap();
        }
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute(
                "INSERT OR IGNORE INTO paths (id, path) VALUES (1, 'src/lib.rs')",
                [],
            )
            .unwrap();
            let analysis = r#"{"total_files":1,"total_symbols":2,"total_edges":0,"dead_symbols":[],"communities":[],"status":"Ok","unresolved_calls":0}"#;
            conn.execute(
                "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root) VALUES (1, 1.0, ?1, ?2, ?3)",
                (&base_oid, analysis, canon.to_string_lossy().as_ref()),
            )
            .unwrap();
            let (grammar_ver, analyzer_ver) =
                devmap_extract::cache::current_payload_identity("rust");
            crate::test_support::stamp_current_resolver_epoch(&conn);
            let content_hash = devmap_extract::source_identity(base_rs) as i64;
            let engine_json =
                serde_json::to_string(&devmap_extract::ExtractionEngine::TreeSitter {
                    grammar: "rust".to_string(),
                    grammar_version: grammar_ver.parse::<u32>().unwrap_or(1),
                })
                .unwrap();
            let extraction_json = serde_json::json!({
                "file_path": "src/lib.rs",
                "language": "rust",
                "content_hash": content_hash as u64,
                "parse_outcome": "Clean",
                "symbols": [
                    {
                        "name": "alpha",
                        "qualified_name": "src/lib.rs::alpha",
                        "kind": "Function",
                        "span": { "start_byte": alpha_start, "end_byte": alpha_end },
                        "is_exported": true
                    },
                    {
                        "name": "beta",
                        "qualified_name": "src/lib.rs::beta",
                        "kind": "Function",
                        "span": { "start_byte": beta_start, "end_byte": beta_end },
                        "is_exported": true
                    }
                ],
                "imports": [],
                "calls": []
            })
            .to_string();
            conn.execute(
                "INSERT INTO file_payloads (payload_id, file_id, content_hash, language, parse_outcome_json, engine_json, extraction_json, entry_wiring_json, grammar_version, analyzer_version) VALUES (1, 1, ?1, 'rust', '\"Clean\"', ?2, ?3, '[]', ?4, ?5)",
                (content_hash, &engine_json, &extraction_json, &grammar_ver, &analyzer_ver),
            )
            .unwrap();
            conn.execute(
                "INSERT INTO file_rows (file_id, payload_id, valid_from, valid_to) VALUES (1, 1, 1, NULL)",
                [],
            )
            .unwrap();
            for (ord, (name, start, end)) in [
                ("alpha", alpha_start, alpha_end),
                ("beta", beta_start, beta_end),
            ]
            .iter()
            .enumerate()
            {
                let qname = format!("src/lib.rs::{name}");
                conn.execute(
                    "INSERT INTO payload_nodes (payload_id, ord_in_file, name, qualified_name, kind, span_start, span_end, is_exported) VALUES (1, ?1, ?2, ?3, 'Function', ?4, ?5, 1)",
                    (ord as i64, *name, &qname, *start as i64, *end as i64),
                )
                .unwrap();
            }
        }

        // Advance main (ours) with disjoint additions/edits on adjacent lines so merge-tree conflicts.
        std::fs::write(
            repo.join("package.json"),
            "{\n  \"name\": \"demo\",\n  \"dependencies\": {\n    \"base\": \"1.0.0\",\n    \"ours-pkg\": \"1.1.0\"\n  }\n}\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n\n[dependencies]\nbase = \"1.0\"\nours_dep = \"1.1\"\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("yarn.lock"),
            "# yarn lockfile v1\n\nbase@^1.0.0:\n  version \"1.0.0\"\n  resolved \"https://registry.yarnpkg.com/base/-/base-1.0.0.tgz\"\n\nours-pkg@^1.1.0:\n  version \"1.1.0\"\n  resolved \"https://registry.yarnpkg.com/ours-pkg/-/ours-pkg-1.1.0.tgz\"\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("src/lib.rs"),
            "pub fn alpha() -> i32 { 10 }\npub fn beta() -> i32 { 2 }\n",
        )
        .unwrap();
        std::fs::write(repo.join("src/overlap.txt"), "shared = 1\n").unwrap();
        git(
            repo,
            &[
                "add",
                "package.json",
                "Cargo.toml",
                "yarn.lock",
                "src/lib.rs",
                "src/overlap.txt",
            ],
        );
        git(repo, &["commit", "-m", "ours changes"]);

        // Create theirs branch off base with disjoint manifest/lockfile/symbol edits + overlapping txt.
        git(repo, &["checkout", "-q", "-b", "theirs-tiered", &base_oid]);
        std::fs::write(
            repo.join("package.json"),
            "{\n  \"name\": \"demo\",\n  \"dependencies\": {\n    \"base\": \"1.0.0\",\n    \"theirs-pkg\": \"2.0.0\"\n  }\n}\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n\n[dependencies]\nbase = \"1.0\"\ntheirs_dep = \"2.0\"\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("yarn.lock"),
            "# yarn lockfile v1\n\nbase@^1.0.0:\n  version \"1.0.0\"\n  resolved \"https://registry.yarnpkg.com/base/-/base-1.0.0.tgz\"\n\ntheirs-pkg@^2.0.0:\n  version \"2.0.0\"\n  resolved \"https://registry.yarnpkg.com/theirs-pkg/-/theirs-pkg-2.0.0.tgz\"\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("src/lib.rs"),
            "pub fn alpha() -> i32 { 1 }\npub fn beta() -> i32 { 20 }\n",
        )
        .unwrap();
        std::fs::write(repo.join("src/overlap.txt"), "shared = 2\n").unwrap();
        git(
            repo,
            &[
                "add",
                "package.json",
                "Cargo.toml",
                "yarn.lock",
                "src/lib.rs",
                "src/overlap.txt",
            ],
        );
        git(repo, &["commit", "-m", "theirs changes"]);
        let theirs_oid = git(repo, &["rev-parse", "HEAD"]);
        git(repo, &["checkout", "-q", "main"]);

        // Cold verdict cache: create_conflict_proposal_best_effort must resolve all 4 tiered files.
        let cold_cache = Mutex::new(ConflictVerdictCache::new());
        let cache_hits = std::sync::atomic::AtomicUsize::new(0);
        let proposal_ref = create_conflict_proposal_best_effort(
            repo,
            "main",
            &theirs_oid,
            "tester",
            Some(&cold_cache),
            &cache_hits,
        )
        .expect("proposal must be parked");
        assert_eq!(
            cache_hits.load(Ordering::Acquire),
            0,
            "cold cache has 0 hits"
        );

        let session = crate::diff::conflict_session::load_proposal_for_session(
            repo.to_str().unwrap(),
            &proposal_ref,
        )
        .expect("load proposal session");

        let by_path = |p: &str| {
            session
                .files
                .iter()
                .find(|f| f.file_path == p)
                .unwrap_or_else(|| panic!("missing file {p} in proposal"))
        };

        let json_f = by_path("package.json");
        assert!(
            json_f.proposed_marker_free,
            "package.json must resolve marker-free"
        );
        let json_val: serde_json::Value =
            serde_json::from_str(json_f.proposed_text.as_deref().unwrap()).unwrap();
        assert_eq!(json_val["dependencies"]["ours-pkg"], "1.1.0");
        assert_eq!(json_val["dependencies"]["theirs-pkg"], "2.0.0");

        let toml_f = by_path("Cargo.toml");
        assert!(
            toml_f.proposed_marker_free,
            "Cargo.toml must resolve marker-free"
        );
        let toml_txt = toml_f.proposed_text.as_deref().unwrap();
        assert!(toml_txt.contains("ours_dep"), "{toml_txt}");
        assert!(toml_txt.contains("theirs_dep"), "{toml_txt}");

        let yarn_f = by_path("yarn.lock");
        assert!(
            yarn_f.proposed_marker_free,
            "yarn.lock must resolve marker-free"
        );
        let yarn_txt = yarn_f.proposed_text.as_deref().unwrap();
        assert!(yarn_txt.contains("ours-pkg@^1.1.0:"), "{yarn_txt}");
        assert!(yarn_txt.contains("theirs-pkg@^2.0.0:"), "{yarn_txt}");

        let rs_f = by_path("src/lib.rs");
        assert!(
            rs_f.proposed_marker_free,
            "src/lib.rs must resolve via Tier 2 DevMap"
        );
        let rs_txt = rs_f.proposed_text.as_deref().unwrap();
        assert!(rs_txt.contains("10"), "ours alpha edit missing: {rs_txt}");
        assert!(rs_txt.contains("20"), "theirs beta edit missing: {rs_txt}");

        let overlap_f = by_path("src/overlap.txt");
        assert!(
            !overlap_f.proposed_marker_free,
            "genuinely overlapping file must fail closed with conflict markers"
        );

        // Second call with the now-warmed cache must reuse all 4 cached verdicts.
        let _ = create_conflict_proposal_best_effort(
            repo,
            "main",
            &theirs_oid,
            "tester",
            Some(&cold_cache),
            &cache_hits,
        );
        assert_eq!(
            cache_hits.load(Ordering::Acquire),
            4,
            "warm cache must hit all 4 resolved verdicts"
        );
    }

    #[test]
    fn a_refused_proposal_landing_keeps_the_ref_and_leaves_a_usable_repository() {
        use crate::engine::land_proposals::{FileResolutionVerdict, LandAnswer, ResolutionOrigin};

        fn list_pack_entries(repo: &Path) -> Vec<String> {
            let common = resolve_git_common_dir(repo).unwrap();
            let pack_dir = common.join("objects").join("pack");
            let mut entries: Vec<String> = std::fs::read_dir(pack_dir)
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|e| e.file_name().into_string().ok())
                .filter(|name| name.ends_with(".pack") || name.ends_with(".idx"))
                .collect();
            entries.sort();
            entries
        }

        let dir = init_repo();
        let repo = dir.path();
        let (main_oid, _feat_oid, summary, built) = setup_conflict_proposal_fixture(repo);
        let ok_answer = LandAnswer {
            files: built
                .keys
                .iter()
                .cloned()
                .map(|k| FileResolutionVerdict::proposed_by_model(k, None, None))
                .collect(),
        };

        let baseline_packs = list_pack_entries(repo);

        // A refused landing may leave the candidate it verified as one pack that
        // nothing references, which `git gc` prunes.
        let at_most_one_new_pack = |before: &[String], when: &str| {
            let new = list_pack_entries(repo)
                .into_iter()
                .filter(|name| name.ends_with(".pack") && !before.contains(name))
                .count();
            assert!(new <= 1, "{when} left {new} new packs");
        };
        let main_unmoved = |when: &str| {
            assert_eq!(
                git(repo, &["rev-parse", "refs/heads/main"]),
                main_oid,
                "{when}"
            );
            assert!(
                git_text(repo, &["rev-parse", "--verify", &summary.ref_name]).is_ok(),
                "{when} must keep the proposal"
            );
        };

        // 1. Failing scratch verification. The steps run git themselves, with no
        //    object-directory override, in the checkout they were given.
        let candidate_seen = Arc::new(Mutex::new(None::<String>));
        let candidate_seen_v = Arc::clone(&candidate_seen);
        let failing_registry = LandQueueRegistry::with_verifier(
            LandQueueConfig::default(),
            Arc::new(move |scratch, candidate| {
                let content = std::fs::read_to_string(scratch.join("shared.txt"))
                    .map_err(|e| e.to_string())?;
                assert_eq!(content, "line1\nmerged-by-proposal\nline3\n");
                for args in [
                    ["status", "--porcelain"].as_slice(),
                    &["log", "-1", "--oneline"],
                    &["rev-parse", "HEAD^{tree}"],
                ] {
                    git_text(scratch, args)
                        .map_err(|e| format!("git {args:?} in scratch: {}", e.message()))?;
                }
                *candidate_seen_v.lock().unwrap() = Some(candidate.to_string());
                Err("scratch tests failed".to_string())
            }),
        );

        let err = failing_registry
            .land_resolved_proposal(ResolvedProposalLandRequest {
                route: app_route(),
                repo: repo.to_path_buf(),
                proposal_ref: summary.ref_name.clone(),
                target_branch: "main".to_string(),
                expected_proposal_commit_oid: Some(summary.proposal_commit_oid.clone()),
                expected_target_tip_oid: main_oid.clone(),
                tree_oid: built.tree_oid.clone(),
                answer: ok_answer.clone(),
                resolver: "test-model".to_string(),
                requested_by: "tester".to_string(),
                commit_message: None,
                session: None,
                resolver_session: None,
                cancel: None,
            })
            .expect_err("failing scratch verification must abort landing");
        assert!(err.to_string().contains("scratch tests failed"), "{err}");
        assert!(candidate_seen.lock().unwrap().is_some());
        at_most_one_new_pack(&baseline_packs, "a failed verification");
        main_unmoved("a failed verification");

        // 2. Rejected decide_land (held or unresolved answer): writes nothing.
        let baseline_packs = list_pack_entries(repo);
        let held_answer = LandAnswer {
            files: built
                .keys
                .iter()
                .cloned()
                .map(|k| {
                    FileResolutionVerdict::held(k, ResolutionOrigin::Model, "policy rejection")
                })
                .collect(),
        };
        let passing_registry = LandQueueRegistry::with_verifier(
            LandQueueConfig::default(),
            Arc::new(|_scratch, _candidate| Ok(())),
        );
        let unresolved_answer = LandAnswer {
            files: built
                .keys
                .iter()
                .cloned()
                .map(|k| FileResolutionVerdict::unresolved(k, ResolutionOrigin::Model))
                .collect(),
        };
        passing_registry
            .land_resolved_proposal(ResolvedProposalLandRequest {
                route: app_route(),
                repo: repo.to_path_buf(),
                proposal_ref: summary.ref_name.clone(),
                target_branch: "main".to_string(),
                expected_proposal_commit_oid: Some(summary.proposal_commit_oid.clone()),
                expected_target_tip_oid: main_oid.clone(),
                tree_oid: built.tree_oid.clone(),
                answer: unresolved_answer,
                resolver: "test-model".to_string(),
                requested_by: "tester".to_string(),
                commit_message: None,
                session: None,
                resolver_session: None,
                cancel: None,
            })
            .expect_err("unresolved verdict must be rejected");
        let held_err = passing_registry
            .land_resolved_proposal(ResolvedProposalLandRequest {
                route: app_route(),
                repo: repo.to_path_buf(),
                proposal_ref: summary.ref_name.clone(),
                target_branch: "main".to_string(),
                expected_proposal_commit_oid: Some(summary.proposal_commit_oid.clone()),
                expected_target_tip_oid: main_oid.clone(),
                tree_oid: built.tree_oid.clone(),
                answer: held_answer,
                resolver: "test-model".to_string(),
                requested_by: "tester".to_string(),
                commit_message: None,
                session: None,
                resolver_session: None,
                cancel: None,
            })
            .expect_err("held verdict must be rejected");
        assert!(
            held_err.to_string().contains("policy rejection"),
            "{held_err}"
        );
        assert_eq!(
            list_pack_entries(repo),
            baseline_packs,
            "decide_land rejection must leave zero new .pack/.idx files"
        );
        main_unmoved("a held answer");

        // 3. The process dies during verification, before anything resets the
        //    pooled checkout's HEAD. That leaves on disk what is there while a
        //    check runs, so `git gc` has to work then. A check that panics is
        //    reported as failed, and leaves the repository usable as well.
        for (how, expected) in [("dies", "stopped here"), ("panics", "the check panicked")] {
            let repo_for_gc = repo.to_path_buf();
            let gc_during = Arc::new(Mutex::new(None::<Result<(), String>>));
            let gc_during_v = Arc::clone(&gc_during);
            let interrupted_registry = LandQueueRegistry::with_verifier(
                LandQueueConfig::default(),
                Arc::new(move |scratch, candidate| {
                    assert_eq!(git(scratch, &["rev-parse", "HEAD"]), candidate);
                    let gc = git_captured(&repo_for_gc, &["gc", "--quiet"]).unwrap();
                    *gc_during_v.lock().unwrap() = Some(if gc.success {
                        Ok(())
                    } else {
                        Err(String::from_utf8_lossy(&gc.stderr).into_owned())
                    });
                    assert_eq!(how, "dies", "simulated panic during verification");
                    Err("stopped here".to_string())
                }),
            );
            let err = interrupted_registry
                .land_resolved_proposal(ResolvedProposalLandRequest {
                    route: app_route(),
                    repo: repo.to_path_buf(),
                    proposal_ref: summary.ref_name.clone(),
                    target_branch: "main".to_string(),
                    expected_proposal_commit_oid: Some(summary.proposal_commit_oid.clone()),
                    expected_target_tip_oid: main_oid.clone(),
                    tree_oid: built.tree_oid.clone(),
                    answer: ok_answer.clone(),
                    resolver: "test-model".to_string(),
                    requested_by: "tester".to_string(),
                    commit_message: None,
                    session: None,
                    resolver_session: None,
                    cancel: None,
                })
                .expect_err("an interrupted verification must not land");
            assert!(err.to_string().contains(expected), "{how}: {err}");
            assert_eq!(
                *gc_during.lock().unwrap(),
                Some(Ok(())),
                "{how}: git gc with the candidate checked out"
            );
            let gc = git_captured(repo, &["gc", "--quiet"]).unwrap();
            assert!(
                gc.success,
                "{how}: git gc afterwards: {}",
                String::from_utf8_lossy(&gc.stderr)
            );
            main_unmoved("an interrupted verification");
        }

        // 4. Target branch advances during scratch verification: the landing's
        //    compare-and-swap refuses the moved tip.
        let baseline_packs = list_pack_entries(repo);
        let repo_for_race = repo.to_path_buf();
        let racing_registry = LandQueueRegistry::with_verifier(
            LandQueueConfig::default(),
            Arc::new(move |_scratch, _candidate| {
                std::fs::write(repo_for_race.join("concurrent.txt"), "raced\n").unwrap();
                git(&repo_for_race, &["add", "concurrent.txt"]);
                git(&repo_for_race, &["commit", "-m", "concurrent tip advance"]);
                Ok(())
            }),
        );
        let race_err = racing_registry
            .land_resolved_proposal(ResolvedProposalLandRequest {
                route: app_route(),
                repo: repo.to_path_buf(),
                proposal_ref: summary.ref_name.clone(),
                target_branch: "main".to_string(),
                expected_proposal_commit_oid: Some(summary.proposal_commit_oid.clone()),
                expected_target_tip_oid: main_oid.clone(),
                tree_oid: built.tree_oid.clone(),
                answer: ok_answer,
                resolver: "test-model".to_string(),
                requested_by: "tester".to_string(),
                commit_message: None,
                session: None,
                resolver_session: None,
                cancel: None,
            })
            .expect_err("a target that moved during verification must be refused");
        assert!(race_err.to_string().contains("moved from"), "{race_err}");
        at_most_one_new_pack(&baseline_packs, "a moved target");
        assert_eq!(
            git(repo, &["log", "-1", "--format=%s", "refs/heads/main"]),
            "concurrent tip advance",
            "the concurrent commit must stay main's tip"
        );
        assert_eq!(git(repo, &["rev-parse", "refs/heads/main~1"]), main_oid);
    }

    /// Parking waits for every file, so the time spent extracting spans has to
    /// be bounded for all of them together, not only for each.
    #[cfg(unix)]
    #[test]
    fn parking_many_conflicts_bounds_devmap_extraction_across_all_files() {
        use crate::procguard::LockedSpawn;
        use std::os::unix::fs::PermissionsExt;

        const FILES: usize = 6;
        let dir = init_repo();
        let repo = dir.path();
        let write_all = |body: &str| {
            for n in 0..FILES {
                std::fs::write(
                    repo.join(format!("f{n}.rs")),
                    format!("pub fn value() -> i32 {{\n    {body}\n}}\n"),
                )
                .unwrap();
            }
            git(repo, &["add", "."]);
            git(repo, &["commit", "-q", "-m", body]);
        };
        write_all("0");
        git(repo, &["checkout", "-q", "-b", "theirs"]);
        write_all("2");
        let theirs = git(repo, &["rev-parse", "HEAD"]);
        git(repo, &["checkout", "-q", "main"]);
        write_all("1");

        let tools = tempfile::tempdir().unwrap();
        let log = tools.path().join("calls");
        let slow = tools.path().join("slow-devmap.sh");
        std::fs::write(
            &slow,
            format!(
                "#!/bin/sh\n[ \"$1\" = warm ] && exit 0\necho run >> '{}'\nexec sleep 10\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&slow, std::fs::Permissions::from_mode(0o755)).unwrap();

        // macOS checks a new executable the first time it runs, which on a busy
        // host outlasts the deadline: the script would be killed before it logs.
        assert!(std::process::Command::new(&slow)
            .arg("warm")
            .status_locked()
            .unwrap()
            .success());

        // Both locks, worker first: each kind of binding clears the one shared
        // override when it drops, so with only one held another test could end this one.
        let _worker = crate::devmap::cli::bind_test_binary_for_worker(slow.to_string_lossy());
        let _binding = crate::devmap::cli::bind_test_binary(slow.to_string_lossy());
        crate::engine::conflict_resolver::set_test_fallback_deadline(Some(Duration::from_secs(3)));
        let parked = create_conflict_proposal_best_effort(
            repo,
            "main",
            &theirs,
            "tester",
            None,
            &std::sync::atomic::AtomicUsize::new(0),
        );
        crate::engine::conflict_resolver::set_test_fallback_deadline(None);

        let proposal = parked.expect("the unresolved files are still parked");
        let pkg = crate::engine::land_proposals::read_proposal_by_ref(repo, &proposal)
            .unwrap()
            .unwrap();
        assert_eq!(
            pkg.files.len(),
            FILES,
            "no file may be dropped from the proposal"
        );
        let calls = std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .count();
        assert!(
            (1..=3).contains(&calls),
            "{calls} extractions ran for {FILES} files against a budget of two deadlines"
        );
    }

    #[cfg(feature = "research-speculative-train")]
    #[test]
    fn speculative_slot_cancel_before_promotion_never_lands_and_peers_land() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let oid_front = make_branch_commit(repo, "sc-front", "sc_front.txt", "front\n", &base);
        let oid_peer = make_branch_commit(repo, "sc-peer", "sc_peer.txt", "peer\n", &base);
        let oid_cancel = make_branch_commit(repo, "sc-cancel", "sc_cancel.txt", "cancel\n", &base);

        let front_entered = Arc::new(AtomicBool::new(false));
        let release_front = Arc::new(AtomicBool::new(false));
        let spec_verified = Arc::new(AtomicBool::new(false));

        let front_entered_v = Arc::clone(&front_entered);
        let release_front_v = Arc::clone(&release_front);
        let spec_verified_v = Arc::clone(&spec_verified);

        let verifier: ScratchVerifier = Arc::new(move |scratch, _candidate| {
            if scratch.join("sc_front.txt").exists()
                && !scratch.join("sc_peer.txt").exists()
                && !scratch.join("sc_cancel.txt").exists()
            {
                front_entered_v.store(true, Ordering::SeqCst);
                crate::test_support::wait_until(Duration::from_secs(5), || {
                    release_front_v.load(Ordering::SeqCst)
                });
                return Ok(());
            }
            if scratch.join("sc_front.txt").exists()
                && scratch.join("sc_peer.txt").exists()
                && scratch.join("sc_cancel.txt").exists()
            {
                spec_verified_v.store(true, Ordering::SeqCst);
            }
            Ok(())
        });

        let registry = Arc::new(speculation_unthrottled(LandQueueRegistry::with_verifier(
            LandQueueConfig {
                window: Duration::from_millis(40),
                initial_max_size: 2,
                hard_cap: 2,
                speculative_train_enabled: true,
                speculative_train_depth: 2,
                ..LandQueueConfig::default()
            },
            verifier,
        )));

        let reg1 = Arc::clone(&registry);
        let r1 = repo.to_path_buf();
        let h_front =
            std::thread::spawn(move || reg1.submit(app_request(r1, "sc-front", "main", oid_front)));

        crate::test_support::wait_until(Duration::from_secs(5), || {
            front_entered.load(Ordering::SeqCst)
        });
        assert!(front_entered.load(Ordering::SeqCst));

        let cancel_flag = Arc::new(AtomicBool::new(false));
        let reg2 = Arc::clone(&registry);
        let r2 = repo.to_path_buf();
        let h_peer =
            std::thread::spawn(move || reg2.submit(app_request(r2, "sc-peer", "main", oid_peer)));

        let reg3 = Arc::clone(&registry);
        let r3 = repo.to_path_buf();
        let cancel_req_flag = Arc::clone(&cancel_flag);
        let h_cancel = std::thread::spawn(move || {
            let mut req = app_request(r3, "sc-cancel", "main", oid_cancel);
            req.cancel = Some(cancel_req_flag);
            reg3.submit(req)
        });

        // Wait until the speculative slot has verified the combined (peer + canceled) batch.
        crate::test_support::wait_until(Duration::from_secs(5), || {
            spec_verified.load(Ordering::SeqCst)
        });
        assert!(
            spec_verified.load(Ordering::SeqCst),
            "speculative slot must verify (peer + canceled) before cancellation"
        );

        // Cancel one lane inside the ready speculative slot BEFORE front finishes and promotes it.
        cancel_flag.store(true, Ordering::SeqCst);
        let cancel_res = h_cancel.join().unwrap();
        release_front.store(true, Ordering::SeqCst);

        h_front.join().unwrap().expect("front batch must land");
        assert!(
            matches!(cancel_res, Err(LandError::Canceled)),
            "canceled speculative lane must return LandError::Canceled, got {cancel_res:?}"
        );
        let peer_res = h_peer
            .join()
            .unwrap()
            .expect("non-canceled peer in speculative batch must still land");
        assert!(peer_res.telemetry.train_invalidations >= 1);

        assert_eq!(git(repo, &["show", "main:sc_front.txt"]), "front");
        assert_eq!(git(repo, &["show", "main:sc_peer.txt"]), "peer");
        let canceled_on_main = git_captured(repo, &["cat-file", "-e", "main:sc_cancel.txt"])
            .unwrap()
            .success;
        assert!(
            !canceled_on_main,
            "canceled lane file sc_cancel.txt must never appear on target_branch"
        );
    }

    #[cfg(feature = "research-speculative-train")]
    #[test]
    fn front_batch_failure_aborts_speculative_slot_before_parallel_bisect_without_pool_busy() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let oid_good_a = make_branch_commit(repo, "pb-good-a", "pb_a.txt", "good a\n", &base);
        let oid_bad_b = make_branch_commit(repo, "pb-bad-b", "pb_b.txt", "bad b\n", &base);
        let oid_spec_c = make_branch_commit(repo, "pb-spec-c", "pb_c.txt", "spec c\n", &base);

        let front_entered = Arc::new(AtomicBool::new(false));
        let release_front = Arc::new(AtomicBool::new(false));
        let spec_entered = Arc::new(AtomicBool::new(false));
        let spec_finished = Arc::new(AtomicBool::new(false));
        let bisect_saw_spec_still_running = Arc::new(AtomicBool::new(false));

        let front_entered_v = Arc::clone(&front_entered);
        let release_front_v = Arc::clone(&release_front);
        let spec_entered_v = Arc::clone(&spec_entered);
        let spec_finished_v = Arc::clone(&spec_finished);
        let bisect_saw_running_v = Arc::clone(&bisect_saw_spec_still_running);

        let verifier: ScratchVerifier = Arc::new(move |scratch, candidate| {
            let has_a = scratch.join("pb_a.txt").exists();
            let has_b = scratch.join("pb_b.txt").exists();
            let has_c = scratch.join("pb_c.txt").exists();

            // Front combined batch (a + b, without c): stall until speculative slot enters, then fail.
            if has_a && has_b && !has_c {
                front_entered_v.store(true, Ordering::SeqCst);
                crate::test_support::wait_until(Duration::from_secs(5), || {
                    release_front_v.load(Ordering::SeqCst)
                });
                return Err(format!("front combined batch failed at {candidate}"));
            }

            // Speculative slot 1 (a + b + c): hold scratch briefly and mark finished on exit.
            if has_a && has_b && has_c {
                spec_entered_v.store(true, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(150));
                spec_finished_v.store(true, Ordering::SeqCst);
                return Ok(());
            }

            // Bisection halves: either solo a or solo b (without c).
            if (has_a ^ has_b) && !has_c {
                if !spec_finished_v.load(Ordering::SeqCst) {
                    bisect_saw_running_v.store(true, Ordering::SeqCst);
                }
                if has_b {
                    return Err(format!("pb_b fails solo bisection at {candidate}"));
                }
                return Ok(());
            }

            Ok(())
        });

        let registry = Arc::new(speculation_unthrottled(LandQueueRegistry::with_verifier(
            LandQueueConfig {
                window: Duration::from_millis(40),
                initial_max_size: 2,
                hard_cap: 2,
                scratch_pool_capacity: 2,
                speculative_train_enabled: true,
                speculative_train_depth: 2,
                ..LandQueueConfig::default()
            },
            verifier,
        )));

        let reg_a = Arc::clone(&registry);
        let r_a = repo.to_path_buf();
        let h_a = std::thread::spawn(move || {
            reg_a.submit(app_request(r_a, "pb-good-a", "main", oid_good_a))
        });

        let reg_b = Arc::clone(&registry);
        let r_b = repo.to_path_buf();
        let h_b = std::thread::spawn(move || {
            reg_b.submit(app_request(r_b, "pb-bad-b", "main", oid_bad_b))
        });

        crate::test_support::wait_until(Duration::from_secs(5), || {
            front_entered.load(Ordering::SeqCst)
        });
        assert!(front_entered.load(Ordering::SeqCst));

        let reg_c = Arc::clone(&registry);
        let r_c = repo.to_path_buf();
        let h_c = std::thread::spawn(move || {
            reg_c.submit(app_request(r_c, "pb-spec-c", "main", oid_spec_c))
        });

        crate::test_support::wait_until(Duration::from_secs(5), || {
            spec_entered.load(Ordering::SeqCst)
        });
        assert!(
            spec_entered.load(Ordering::SeqCst),
            "speculative slot must be in flight when front batch fails"
        );

        // Trigger front batch failure -> must abort & join speculative slot before parallel_bisect_halves.
        release_front.store(true, Ordering::SeqCst);

        let out_a = h_a
            .join()
            .unwrap()
            .expect("good front member must land via bisection");
        let res_b = h_b.join().unwrap();
        assert!(
            matches!(res_b, Err(LandError::Failed { .. })),
            "bad front member must fail bisection, got {res_b:?}"
        );
        let out_c = h_c
            .join()
            .unwrap()
            .expect("reclaimed speculative member must land cleanly");

        assert!(
            registry.parallel_bisect_runs.load(Ordering::Acquire) >= 1,
            "front batch failure must execute parallel_bisect_halves"
        );
        assert!(
            !bisect_saw_spec_still_running.load(Ordering::SeqCst),
            "doomed speculative slot must be signaled and joined before parallel_bisect_halves starts"
        );
        let note_a = out_a.green_ref_note.as_deref().unwrap_or("");
        assert!(
            !note_a.to_ascii_lowercase().contains("pool busy"),
            "bisection must not hit ScratchFallback::PoolBusy, got note: {note_a:?}"
        );
        assert!(out_c.telemetry.train_invalidations >= 1);
        assert_eq!(git(repo, &["show", "main:pb_a.txt"]), "good a");
        assert_eq!(git(repo, &["show", "main:pb_c.txt"]), "spec c");
    }

    #[cfg(feature = "research-speculative-train")]
    #[test]
    fn speculative_train_depth_3_chains_consecutive_clean_batches() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let oid1 = make_branch_commit(repo, "d3-b1", "d3_1.txt", "one\n", &base);
        let oid2 = make_branch_commit(repo, "d3-b2", "d3_2.txt", "two\n", &base);
        let oid3 = make_branch_commit(repo, "d3-b3", "d3_3.txt", "three\n", &base);

        let front_entered = Arc::new(AtomicBool::new(false));
        let release_front = Arc::new(AtomicBool::new(false));
        let slot1_entered = Arc::new(AtomicBool::new(false));
        let slot2_entered = Arc::new(AtomicBool::new(false));

        let front_entered_v = Arc::clone(&front_entered);
        let release_front_v = Arc::clone(&release_front);
        let slot1_entered_v = Arc::clone(&slot1_entered);
        let slot2_entered_v = Arc::clone(&slot2_entered);

        let verifier: ScratchVerifier = Arc::new(move |scratch, _candidate| {
            let has_1 = scratch.join("d3_1.txt").exists();
            let has_2 = scratch.join("d3_2.txt").exists();
            let has_3 = scratch.join("d3_3.txt").exists();
            if has_1 && !has_2 && !has_3 {
                front_entered_v.store(true, Ordering::SeqCst);
                crate::test_support::wait_until(Duration::from_secs(5), || {
                    release_front_v.load(Ordering::SeqCst)
                });
            } else if has_1 && has_2 && !has_3 {
                slot1_entered_v.store(true, Ordering::SeqCst);
            } else if has_1 && has_2 && has_3 {
                slot2_entered_v.store(true, Ordering::SeqCst);
            }
            Ok(())
        });

        let registry = Arc::new(speculation_unthrottled(LandQueueRegistry::with_verifier(
            LandQueueConfig {
                window: Duration::from_millis(15),
                initial_max_size: 1,
                hard_cap: 1,
                speculative_train_enabled: true,
                speculative_train_depth: 3,
                ..LandQueueConfig::default()
            },
            verifier,
        )));

        let reg1 = Arc::clone(&registry);
        let r1 = repo.to_path_buf();
        let h1 = std::thread::spawn(move || reg1.submit(app_request(r1, "d3-b1", "main", oid1)));

        crate::test_support::wait_until(Duration::from_secs(5), || {
            front_entered.load(Ordering::SeqCst)
        });
        assert!(front_entered.load(Ordering::SeqCst));

        // Submit batch 2 and wait until slot 1 picks it up, then submit batch 3
        // so slot 2 chains directly on top of slot 1's speculative candidate tip.
        let reg2 = Arc::clone(&registry);
        let r2 = repo.to_path_buf();
        let h2 = std::thread::spawn(move || reg2.submit(app_request(r2, "d3-b2", "main", oid2)));

        crate::test_support::wait_until(Duration::from_secs(5), || {
            slot1_entered.load(Ordering::SeqCst)
        });
        assert!(
            slot1_entered.load(Ordering::SeqCst),
            "slot 1 must verify batch 2 on top of batch 1"
        );

        let reg3 = Arc::clone(&registry);
        let r3 = repo.to_path_buf();
        let h3 = std::thread::spawn(move || reg3.submit(app_request(r3, "d3-b3", "main", oid3)));

        crate::test_support::wait_until(Duration::from_secs(5), || {
            slot2_entered.load(Ordering::SeqCst)
        });
        assert!(
            slot2_entered.load(Ordering::SeqCst),
            "slot 2 must chain on top of slot 1 while front batch is still verifying"
        );

        release_front.store(true, Ordering::SeqCst);

        let out1 = h1.join().unwrap().expect("batch 1 must land");
        let out2 = h2.join().unwrap().expect("batch 2 must land via slot 1");
        let out3 = h3.join().unwrap().expect("batch 3 must land via slot 2");

        assert!(
            out2.telemetry.speculative_train_hits >= 1,
            "batch 2 must record speculative_train_hits > 0: {:?}",
            out2.telemetry
        );
        assert!(
            out3.telemetry.speculative_train_hits >= 1,
            "batch 3 must chain continuously and record speculative_train_hits > 0: {:?}",
            out3.telemetry
        );
        assert_eq!(out2.telemetry.train_invalidations, 0);
        assert_eq!(out3.telemetry.train_invalidations, 0);
        assert_ne!(out1.landed_oid, out2.landed_oid);
        assert_ne!(out2.landed_oid, out3.landed_oid);
        assert_eq!(git(repo, &["show", "main:d3_1.txt"]), "one");
        assert_eq!(git(repo, &["show", "main:d3_2.txt"]), "two");
        assert_eq!(git(repo, &["show", "main:d3_3.txt"]), "three");
    }

    #[cfg(feature = "research-speculative-train")]
    #[test]
    fn speculative_train_slot_1_invalidation_aborts_slot_2_and_delivers_all_outcomes() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let oid1 = make_branch_commit(repo, "inv-b1", "inv_1.txt", "one\n", &base);
        let oid2 = make_branch_commit(repo, "inv-b2", "inv_2.txt", "two\n", &base);
        let oid3 = make_branch_commit(repo, "inv-b3", "inv_3.txt", "three\n", &base);

        let front_entered = Arc::new(AtomicBool::new(false));
        let release_front = Arc::new(AtomicBool::new(false));
        let slot1_entered = Arc::new(AtomicBool::new(false));
        let slot2_entered = Arc::new(AtomicBool::new(false));

        let front_entered_v = Arc::clone(&front_entered);
        let release_front_v = Arc::clone(&release_front);
        let slot1_entered_v = Arc::clone(&slot1_entered);
        let slot2_entered_v = Arc::clone(&slot2_entered);

        let verifier: ScratchVerifier = Arc::new(move |scratch, _candidate| {
            let has_1 = scratch.join("inv_1.txt").exists();
            let has_2 = scratch.join("inv_2.txt").exists();
            let has_3 = scratch.join("inv_3.txt").exists();
            if has_1 && !has_2 && !has_3 {
                front_entered_v.store(true, Ordering::SeqCst);
                crate::test_support::wait_until(Duration::from_secs(5), || {
                    release_front_v.load(Ordering::SeqCst)
                });
            } else if has_1 && has_2 && !has_3 {
                slot1_entered_v.store(true, Ordering::SeqCst);
            } else if has_1 && has_2 && has_3 {
                slot2_entered_v.store(true, Ordering::SeqCst);
            }
            Ok(())
        });

        let registry = Arc::new(speculation_unthrottled(LandQueueRegistry::with_verifier(
            LandQueueConfig {
                window: Duration::from_millis(15),
                initial_max_size: 1,
                hard_cap: 1,
                speculative_train_enabled: true,
                speculative_train_depth: 3,
                ..LandQueueConfig::default()
            },
            verifier,
        )));

        let reg1 = Arc::clone(&registry);
        let r1 = repo.to_path_buf();
        let h1 = std::thread::spawn(move || reg1.submit(app_request(r1, "inv-b1", "main", oid1)));

        crate::test_support::wait_until(Duration::from_secs(5), || {
            front_entered.load(Ordering::SeqCst)
        });
        assert!(front_entered.load(Ordering::SeqCst));

        let cancel_b2 = Arc::new(AtomicBool::new(false));
        let reg2 = Arc::clone(&registry);
        let r2 = repo.to_path_buf();
        let cancel_b2_req = Arc::clone(&cancel_b2);
        let h2 = std::thread::spawn(move || {
            let mut req = app_request(r2, "inv-b2", "main", oid2);
            req.cancel = Some(cancel_b2_req);
            reg2.submit(req)
        });

        crate::test_support::wait_until(Duration::from_secs(5), || {
            slot1_entered.load(Ordering::SeqCst)
        });
        assert!(slot1_entered.load(Ordering::SeqCst));

        let reg3 = Arc::clone(&registry);
        let r3 = repo.to_path_buf();
        let h3 = std::thread::spawn(move || reg3.submit(app_request(r3, "inv-b3", "main", oid3)));

        crate::test_support::wait_until(Duration::from_secs(5), || {
            slot2_entered.load(Ordering::SeqCst)
        });
        assert!(
            slot2_entered.load(Ordering::SeqCst),
            "slot 2 must be active before slot 1 is invalidated"
        );

        // Invalidate slot 1 by canceling its entry while slot 2 is active, then release front.
        cancel_b2.store(true, Ordering::SeqCst);
        let res2 = h2.join().unwrap();
        release_front.store(true, Ordering::SeqCst);

        h1.join().unwrap().expect("batch 1 must land");
        assert!(
            matches!(res2, Err(LandError::Canceled)),
            "invalidated slot 1 entry must receive LandError::Canceled, got {res2:?}"
        );
        let out3 = h3
            .join()
            .unwrap()
            .expect("reclaimed slot 2 entry must rebuild and land cleanly");
        assert!(
            out3.telemetry.train_invalidations >= 1,
            "reclaimed slot 2 entry must record train_invalidations >= 1: {:?}",
            out3.telemetry
        );

        assert_eq!(git(repo, &["show", "main:inv_1.txt"]), "one");
        let b2_on_main = git_captured(repo, &["cat-file", "-e", "main:inv_2.txt"])
            .unwrap()
            .success;
        assert!(!b2_on_main, "canceled slot 1 file must not land on main");
        assert_eq!(git(repo, &["show", "main:inv_3.txt"]), "three");
    }

    /// Which lanes of a [`LaneSet`] each check saw, so a test can wait until a
    /// speculative slot holds the lanes it is about.
    #[cfg(feature = "research-speculative-train")]
    #[derive(Default)]
    struct SeenChecks(Mutex<HashSet<Vec<usize>>>);

    #[cfg(feature = "research-speculative-train")]
    impl SeenChecks {
        fn record(&self, scratch: &Path) -> Vec<usize> {
            let lanes: Vec<usize> = (0..8)
                .filter(|i| scratch.join(format!("lane-{i}.txt")).exists())
                .collect();
            self.0.lock().unwrap().insert(lanes.clone());
            lanes
        }

        fn wait(&self, lanes: &[usize]) {
            assert!(
                crate::test_support::wait_until(SETTLE_LIMIT, || self.saw(lanes)),
                "no check of {lanes:?}"
            );
        }

        fn saw(&self, lanes: &[usize]) -> bool {
            self.0.lock().unwrap().contains(lanes)
        }
    }

    /// Three-deep train of one-lane batches.
    #[cfg(feature = "research-speculative-train")]
    fn deep_train() -> LandQueueConfig {
        LandQueueConfig {
            window: Duration::from_millis(15),
            speculative_train_enabled: true,
            speculative_train_depth: 3,
            initial_max_size: 1,
            hard_cap: 1,
            ..LandQueueConfig::default()
        }
    }

    #[cfg(feature = "research-speculative-train")]
    type Answer = std::sync::mpsc::Receiver<Vec<Result<LandOutcome, LandError>>>;

    #[cfg(feature = "research-speculative-train")]
    fn submit_in_background(registry: &Arc<LandQueueRegistry>, reqs: Vec<LandRequest>) -> Answer {
        let (tx, rx) = std::sync::mpsc::channel();
        let registry = Arc::clone(registry);
        std::thread::spawn(move || {
            let _ = tx.send(registry.submit_batch(reqs));
        });
        rx
    }

    #[cfg(feature = "research-speculative-train")]
    fn answer(what: &str, rx: &Answer) -> Vec<Result<LandOutcome, LandError>> {
        rx.recv_timeout(SETTLE_LIMIT)
            .unwrap_or_else(|err| panic!("{what} got no answer within {SETTLE_LIMIT:?}: {err}"))
    }

    /// The front lane fails while two slots hold lanes 1 and 2. Both go back in
    /// line, and lane 3, submitted while lane 1 is checked again, must not be
    /// built on lane 1 and landed ahead of lane 2.
    #[cfg(feature = "research-speculative-train")]
    #[test]
    fn a_newer_lane_never_lands_ahead_of_batches_taken_back_from_slots() {
        let lanes = LaneSet::new(4);
        let mut reqs = lanes.requests("train").into_iter();
        let mut next = || vec![reqs.next().unwrap()];
        let seen = Arc::new(SeenChecks::default());
        let checks = Arc::clone(&seen);
        let registry = Arc::new(speculation_unthrottled(LandQueueRegistry::with_verifier(
            deep_train(),
            Arc::new(move |scratch, _| {
                match checks.record(scratch).as_slice() {
                    [0] => {
                        checks.wait(&[0, 1, 2]);
                        return Err("lane-0 is bad".into());
                    }
                    // Time for a slot to take lane 3, which none may.
                    [1] => {
                        crate::test_support::wait_until(Duration::from_secs(1), || {
                            checks.saw(&[1, 3])
                        });
                    }
                    _ => {}
                }
                Ok(())
            }),
        )));
        let front = submit_in_background(&registry, next());
        seen.wait(&[0]);
        let first = submit_in_background(&registry, next());
        seen.wait(&[0, 1]);
        let second = submit_in_background(&registry, next());
        seen.wait(&[1]);
        let newer = submit_in_background(&registry, next());

        assert!(answer("lane 0", &front)[0].is_err());
        for (lane, rx) in [(1, first), (2, second), (3, newer)] {
            let outcome = answer("a clean lane", &rx).remove(0);
            assert!(outcome.is_ok(), "lane {lane}: {outcome:?}");
        }
        assert_eq!(lanes.landed("train"), [1, 2, 3], "submission order");
    }

    /// A fault in the code that prepares a slot costs the speculation, not the
    /// landings: the lanes it had taken off the queue still land.
    #[cfg(feature = "research-speculative-train")]
    #[test]
    fn a_panicked_slot_lands_its_lanes_without_speculation() {
        let lanes = LaneSet::new(3);
        let mut reqs = lanes.requests("train");
        let pair = reqs.split_off(1);
        let seen = Arc::new(SeenChecks::default());
        let checks = Arc::clone(&seen);
        let panicked = Arc::new(AtomicBool::new(false));
        let (slot_panicked, slot_panics) = (Arc::clone(&panicked), Arc::clone(&panicked));
        // Only a batch of two is ordered, and only the slot collects one.
        let registry = Arc::new(speculation_unthrottled(
            LandQueueRegistry::with_verifier(
                LandQueueConfig {
                    window: Duration::from_millis(500),
                    initial_max_size: 2,
                    hard_cap: 2,
                    ..deep_train()
                },
                Arc::new(move |scratch, _| {
                    if checks.record(scratch) == [0] {
                        crate::test_support::wait_until(SETTLE_LIMIT, || {
                            slot_panicked.load(Ordering::SeqCst)
                        });
                    }
                    Ok(())
                }),
            )
            .with_devmap_scorer(Arc::new(move |_, _, _| {
                slot_panics.store(true, Ordering::SeqCst);
                panic!("a fault in the ordering code")
            })),
        ));
        let front = submit_in_background(&registry, reqs);
        seen.wait(&[0]);
        let taken = submit_in_background(&registry, pair);

        assert!(answer("the front lane", &front)[0].is_ok());
        for outcome in answer("the slot's lanes", &taken) {
            let landed = outcome.expect("a lane of a panicked slot must still land");
            assert_eq!(landed.telemetry.speculative_train_hits, 0);
        }
        assert!(panicked.load(Ordering::SeqCst), "the slot must have run");
        assert_eq!(lanes.landed("train"), [0, 1, 2]);
    }

    /// A slot counts as applied only when its own result was used. One whose
    /// check failed is checked again, and the study must not see a success.
    #[cfg(feature = "research-speculative-train")]
    #[test]
    fn a_slot_whose_check_failed_is_not_counted_as_applied() {
        for (check_fails, expected) in [
            (false, SlotUse::Applied),
            (true, SlotUse::Rechecked("check_failed")),
        ] {
            let lanes = LaneSet::new(2);
            let mut reqs = lanes.requests("train").into_iter();
            let mut next = || vec![reqs.next().unwrap()];
            let seen = Arc::new(SeenChecks::default());
            let checks = Arc::clone(&seen);
            let registry = Arc::new(speculation_unthrottled(LandQueueRegistry::with_verifier(
                deep_train(),
                Arc::new(move |scratch, _| {
                    let again = checks.saw(&[0, 1]);
                    match checks.record(scratch).as_slice() {
                        [0] => checks.wait(&[0, 1]),
                        [0, 1] if check_fails && !again => {
                            return Err("git could not read HEAD".into());
                        }
                        _ => {}
                    }
                    Ok(())
                }),
            )));
            let front = submit_in_background(&registry, next());
            seen.wait(&[0]);
            let second = submit_in_background(&registry, next());
            assert!(answer("lane 0", &front)[0].is_ok());
            assert!(answer("lane 1", &second)[0].is_ok());
            assert_eq!(lanes.landed("train"), [0, 1]);
            let repo = lanes.dir.path().canonicalize().unwrap();
            let uses: Vec<SlotUse> = recorded_slot_uses()
                .lock()
                .unwrap()
                .iter()
                .filter(|(dir, _)| dir.canonicalize().is_ok_and(|dir| dir == repo))
                .map(|(_, slot)| *slot)
                .collect();
            assert_eq!(uses, [expected], "check fails: {check_fails}");
        }
    }

    /// The same queue, with the feature compiled in and every setting on, but
    /// without the variable: batch 2 waits for batch 1.
    #[cfg(feature = "research-speculative-train")]
    #[test]
    fn a_queue_without_the_runtime_flag_does_not_speculate() {
        let (stacked, out1, out2, depth, _) = front_held_second_batch_stacks(None);
        assert!(!stacked, "batch 2 was checked on the unlanded batch 1");
        for out in [&out1, &out2] {
            assert_eq!(out.telemetry.speculative_train_hits, 0);
            assert_eq!(out.telemetry.train_invalidations, 0);
        }
        assert_eq!(depth, 1);
    }

    /// Three lanes land from one train. It is reported as running until the last
    /// one is in, and then as finished.
    #[cfg(feature = "research-speculative-train")]
    #[test]
    fn a_train_is_reported_as_running_until_its_last_slot_has_landed() {
        let lanes = LaneSet::new(3);
        let mut reqs = lanes.requests("train").into_iter();
        let mut next = || vec![reqs.next().unwrap()];
        let seen = Arc::new(SeenChecks::default());
        let checks = Arc::clone(&seen);
        let (sender, events) = std::sync::mpsc::channel();
        let registry = Arc::new(
            speculation_unthrottled(LandQueueRegistry::with_verifier(
                deep_train(),
                Arc::new(move |scratch, _| {
                    if checks.record(scratch) == [0] {
                        checks.wait(&[0, 1, 2]);
                    }
                    Ok(())
                }),
            ))
            .with_event_sink(Arc::new(ChannelSink(Mutex::new(sender)))),
        );
        let front = submit_in_background(&registry, next());
        seen.wait(&[0]);
        let first = submit_in_background(&registry, next());
        seen.wait(&[0, 1]);
        let second = submit_in_background(&registry, next());
        for rx in [front, first, second] {
            assert!(answer("a lane of the train", &rx)[0].is_ok());
        }
        assert_eq!(lanes.landed("train"), [0, 1, 2]);
        let published: Vec<(Vec<String>, bool)> = events
            .try_iter()
            .filter(|event| event.transition == "published")
            .map(|event| (event.slots[0].branches.clone(), event.active))
            .collect();
        let expected = [("lane-0", true), ("lane-1", true), ("lane-2", false)]
            .map(|(lane, running)| (vec![lane.to_string()], running));
        assert_eq!(published, expected);
    }

    /// The front lane fails while two slots hold a lane each. Whoever watches the
    /// train is told of both slots, in order.
    #[cfg(feature = "research-speculative-train")]
    #[test]
    fn every_slot_that_gives_its_batch_back_is_reported() {
        let lanes = LaneSet::new(3);
        let mut reqs = lanes.requests("train").into_iter();
        let mut next = || vec![reqs.next().unwrap()];
        let seen = Arc::new(SeenChecks::default());
        let checks = Arc::clone(&seen);
        let (sender, events) = std::sync::mpsc::channel();
        let registry = Arc::new(
            speculation_unthrottled(LandQueueRegistry::with_verifier(
                deep_train(),
                Arc::new(move |scratch, _| {
                    if checks.record(scratch) == [0] {
                        checks.wait(&[0, 1, 2]);
                        return Err("lane-0 is bad".into());
                    }
                    Ok(())
                }),
            ))
            .with_event_sink(Arc::new(ChannelSink(Mutex::new(sender)))),
        );
        let front = submit_in_background(&registry, next());
        seen.wait(&[0]);
        let first = submit_in_background(&registry, next());
        seen.wait(&[0, 1]);
        let second = submit_in_background(&registry, next());
        assert!(answer("lane 0", &front)[0].is_err());
        for rx in [first, second] {
            assert!(answer("a clean lane", &rx)[0].is_ok());
        }
        let given_back: Vec<(usize, Vec<String>)> = events
            .try_iter()
            .filter(|event| event.transition == "invalidation")
            .map(|event| (event.slots[0].slot_index, event.slots[0].branches.clone()))
            .collect();
        let expected =
            [(1, "lane-1"), (2, "lane-2")].map(|(slot, lane)| (slot, vec![lane.to_string()]));
        assert_eq!(given_back, expected);
    }

    /// Whatever stops a slot that holds lanes, the train ends as finished: with
    /// its last landing, or with "idle" if the last lane does not land.
    #[cfg(feature = "research-speculative-train")]
    #[test]
    fn a_train_whose_slots_were_stopped_still_ends_as_finished() {
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Fault {
            FrontFails,
            SlotDoesNotLand,
            SlotPanics,
            LastLaneFails,
        }
        let mut ends = Vec::new();
        let expected = [
            (Fault::FrontFails, vec![true, false]),
            (Fault::SlotDoesNotLand, vec![true, true, false]),
            (Fault::SlotPanics, vec![true, false]),
            (Fault::LastLaneFails, vec![true, true]),
        ];
        for &(fault, _) in &expected {
            let lanes = LaneSet::new(3);
            let mut reqs = lanes.requests("train");
            let mut behind = reqs.split_off(1);
            let seen = Arc::new(SeenChecks::default());
            let checks = Arc::clone(&seen);
            let panicked = Arc::new(AtomicBool::new(false));
            let (slot_panicked, slot_panics) = (Arc::clone(&panicked), Arc::clone(&panicked));
            let landings = AtomicU64::new(0);
            let (sender, events) = std::sync::mpsc::channel();
            // Only a batch of two is ordered, which is where the slot panics.
            let config = if fault == Fault::SlotPanics {
                LandQueueConfig {
                    window: Duration::from_millis(500),
                    initial_max_size: 2,
                    hard_cap: 2,
                    ..deep_train()
                }
            } else {
                deep_train()
            };
            let mut registry =
                speculation_unthrottled(LandQueueRegistry::with_batch_gate_and_verifier(
                    config,
                    Arc::new(move |_| {
                        let second = landings.fetch_add(1, Ordering::SeqCst) == 1;
                        if second && fault == Fault::SlotDoesNotLand {
                            return BatchUpdateDecision::LostCas("the branch moved".into());
                        }
                        BatchUpdateDecision::Allow
                    }),
                    Arc::new(move |scratch, _| {
                        let lanes = checks.record(scratch);
                        if lanes == [0] {
                            if fault == Fault::SlotPanics {
                                crate::test_support::wait_until(SETTLE_LIMIT, || {
                                    slot_panicked.load(Ordering::SeqCst)
                                });
                            } else {
                                checks.wait(&[0, 1, 2]);
                            }
                            if fault == Fault::FrontFails {
                                return Err("lane-0 is bad".into());
                            }
                        }
                        if fault == Fault::LastLaneFails && lanes.contains(&2) {
                            return Err("lane-2 is bad".into());
                        }
                        Ok(())
                    }),
                ))
                .with_event_sink(Arc::new(ChannelSink(Mutex::new(sender))));
            if fault == Fault::SlotPanics {
                registry = registry.with_devmap_scorer(Arc::new(move |_, _, _| {
                    slot_panics.store(true, Ordering::SeqCst);
                    panic!("a fault in the ordering code")
                }));
            }
            let registry = Arc::new(registry);
            let mut answers = vec![submit_in_background(&registry, reqs)];
            seen.wait(&[0]);
            if fault == Fault::SlotPanics {
                answers.push(submit_in_background(&registry, behind));
            } else {
                let last = behind.split_off(1);
                answers.push(submit_in_background(&registry, behind));
                seen.wait(&[0, 1]);
                answers.push(submit_in_background(&registry, last));
            }
            for rx in &answers {
                answer("a lane of the train", rx);
            }
            assert_eq!(
                panicked.load(Ordering::SeqCst),
                fault == Fault::SlotPanics,
                "{fault:?}"
            );

            let mut landed = Vec::new();
            loop {
                let event = events
                    .recv_timeout(SETTLE_LIMIT)
                    .unwrap_or_else(|_| panic!("{fault:?}: still running after {landed:?}"));
                if event.transition == "published" {
                    landed.push(event.active);
                }
                if !event.active {
                    break;
                }
            }
            let left = registry.status_snapshot(lanes.dir.path(), Some("train"));
            assert!(!left.active, "{fault:?}: {left:?}");
            ends.push((fault, landed));
        }
        assert_eq!(ends, expected, "running after each landing");
    }

    /// A slot holds a lane that the front batch already contains. The checkout of
    /// `main` is behind that batch only because it has not landed yet, so the lane
    /// must not be refused for it.
    #[cfg(feature = "research-speculative-train")]
    #[test]
    fn a_lane_contained_in_the_front_batch_is_not_refused_for_a_checkout_behind() {
        let lanes = LaneSet::new(2);
        let repo = lanes.dir.path();
        assert_eq!(git(repo, &["symbolic-ref", "--short", "HEAD"]), "main");
        git(repo, &["branch", "same-work", &lanes.oids[0]]);
        let slot_took_two = Arc::new(AtomicBool::new(false));
        let (taken, took) = (Arc::clone(&slot_took_two), Arc::clone(&slot_took_two));
        let seen = Arc::new(SeenChecks::default());
        let checks = Arc::clone(&seen);
        // Only a batch of two is ordered, and only the slot collects one.
        let registry = Arc::new(speculation_unthrottled(
            LandQueueRegistry::with_verifier(
                LandQueueConfig {
                    window: Duration::from_millis(500),
                    initial_max_size: 2,
                    hard_cap: 2,
                    ..deep_train()
                },
                Arc::new(move |scratch, _| {
                    if checks.record(scratch) == [0] {
                        crate::test_support::wait_until(SETTLE_LIMIT, || {
                            taken.load(Ordering::SeqCst)
                        });
                    }
                    Ok(())
                }),
            )
            .with_devmap_scorer(Arc::new(move |_, _, _| {
                took.store(true, Ordering::SeqCst);
                None
            })),
        ));
        let front = app_request(repo, "lane-0", "main", &lanes.oids[0]);
        let front = submit_in_background(&registry, vec![front]);
        seen.wait(&[0]);
        let behind = submit_in_background(
            &registry,
            vec![
                app_request(repo, "same-work", "main", &lanes.oids[0]),
                app_request(repo, "lane-1", "main", &lanes.oids[1]),
            ],
        );
        assert!(answer("the front lane", &front)[0].is_ok());
        for outcome in answer("the slot's lanes", &behind) {
            assert!(outcome.is_ok(), "{outcome:?}");
        }
        assert!(slot_took_two.load(Ordering::SeqCst), "no slot took both");
        assert_eq!(lanes.landed("main"), [0, 1]);
    }

    /// Two slots whose lanes were asked for in different ways, and one slot with
    /// both kinds in one batch. Each asks about hooks, its check and its landing
    /// with its own route, never with the front batch's or another slot's, and the
    /// mixed batch asks unmarked.
    #[cfg(feature = "research-speculative-train")]
    #[test]
    fn a_slot_asks_the_gate_with_the_route_of_its_own_batch() {
        use crate::harness::McpTool;
        let front = HostRoute::tool(McpTool::LandProposals, false);
        let one_lane = HostRoute::tool(McpTool::WorktreeMerge, false);
        let several = HostRoute::tool(McpTool::WorktreeMergeBatch, false);
        for (behind, expected) in [
            (
                vec![vec![one_lane], vec![several]],
                vec![front, one_lane, several],
            ),
            (
                vec![vec![one_lane, several]],
                vec![front, HostRoute::Unmarked],
            ),
        ] {
            let lanes = LaneSet::new(3);
            let asked = Arc::new(Mutex::new(Vec::<(HostRoute, Vec<String>)>::new()));
            let record = Arc::clone(&asked);
            let mut reqs = lanes.requests("train").into_iter();
            let mut with_routes = |routes: &[HostRoute]| -> Vec<LandRequest> {
                routes
                    .iter()
                    .map(|&route| LandRequest {
                        route,
                        ..reqs.next().unwrap()
                    })
                    .collect()
            };
            let seen = Arc::new(SeenChecks::default());
            let checks = Arc::clone(&seen);
            let largest = behind.iter().map(Vec::len).max().unwrap();
            let registry = speculation_unthrottled(LandQueueRegistry::with_verifier(
                LandQueueConfig {
                    window: Duration::from_millis(500),
                    initial_max_size: largest,
                    hard_cap: largest,
                    ..deep_train()
                },
                Arc::new(move |scratch, _| {
                    if checks.record(scratch) == [0] {
                        checks.wait(&[0, 1, 2]);
                    }
                    Ok(())
                }),
            ))
            .with_policy_gate(Arc::new(move |route, args| {
                let argv = args.full().into_iter().map(str::to_string).collect();
                record.lock().unwrap().push((route, argv));
                Ok(())
            }));
            let registry = Arc::new(registry);

            let mut answers = vec![submit_in_background(&registry, with_routes(&[front]))];
            seen.wait(&[0]);
            let mut in_train = 1;
            for routes in &behind {
                answers.push(submit_in_background(&registry, with_routes(routes)));
                in_train += routes.len();
                seen.wait(&(0..in_train).collect::<Vec<_>>());
            }
            for (batch, rx) in answers.iter().enumerate() {
                for outcome in answer("a lane of the train", rx) {
                    let hits = outcome.expect("it lands").telemetry.speculative_train_hits;
                    assert_eq!(hits, usize::from(batch > 0), "batch {batch}");
                }
            }
            assert_eq!(lanes.landed("train"), [0, 1, 2]);

            let asked = asked.lock().unwrap().clone();
            let routes_of = |words: [&str; 2]| -> Vec<HostRoute> {
                let mut routes: Vec<HostRoute> = asked
                    .iter()
                    .filter(|(_, argv)| argv.windows(2).any(|pair| pair == words))
                    .map(|(route, _)| *route)
                    .collect();
                routes.dedup();
                routes
            };
            assert_eq!(routes_of(["worktree", "add"]), expected, "{asked:?}");
            assert_eq!(
                routes_of(["update-ref", "refs/heads/train"]),
                expected,
                "{asked:?}"
            );
            // The front lane is a fast-forward, which makes no commit. Git before
            // 2.54 has no such question.
            let has_hook_list =
                crate::engine::git_cli::git_supports(crate::engine::git_cli::HOOK_LIST);
            let hooks = if has_hook_list { &expected[1..] } else { &[] };
            assert_eq!(routes_of(["hook", "list"]), hooks, "{asked:?}");
        }
    }

    /// Lanes that slots had taken off the queue are answered when the lane worker
    /// panics, like the batch it was working on, and the branch stays usable.
    #[cfg(feature = "research-speculative-train")]
    #[test]
    fn a_worker_panic_answers_the_lanes_held_by_slots() {
        let lanes = LaneSet::new(4);
        let mut reqs = lanes.requests("train").into_iter();
        let mut next = || vec![reqs.next().unwrap()];
        let seen = Arc::new(SeenChecks::default());
        let checks = Arc::clone(&seen);
        let panicked = AtomicBool::new(false);
        let registry = Arc::new(speculation_unthrottled(
            LandQueueRegistry::with_batch_gate_and_verifier(
                deep_train(),
                Arc::new(move |_| {
                    if !panicked.swap(true, Ordering::SeqCst) {
                        panic!("a fault in the landing code");
                    }
                    BatchUpdateDecision::Allow
                }),
                Arc::new(move |scratch, _| {
                    if checks.record(scratch) == [0] {
                        checks.wait(&[0, 1, 2]);
                    }
                    Ok(())
                }),
            ),
        ));
        let front = submit_in_background(&registry, next());
        seen.wait(&[0]);
        let first = submit_in_background(&registry, next());
        seen.wait(&[0, 1]);
        let second = submit_in_background(&registry, next());

        for rx in [front, first, second] {
            assert_internal_error(&answer("a lane of the train", &rx)[0]);
        }
        assert_accepts_landings(&registry, next().remove(0));
        assert_eq!(lanes.landed("train"), [3]);
    }

    /// A session stacked on another quarantine sees the commits that exist only
    /// there, and can build on them.
    #[cfg(feature = "research-speculative-train")]
    #[test]
    fn a_session_stacked_on_a_quarantine_reads_its_commits() {
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let tree = git(repo, &["rev-parse", "refs/heads/main^{tree}"]);
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut parent = QuarantineSession::open(repo, deadline).unwrap();
        let stacked = parent.commit_tree(&tree, &base, None, "parent").unwrap();
        let mut child = QuarantineSession::open_with_parent_quarantines(
            repo,
            deadline,
            parent.quarantine_chain(),
        )
        .unwrap();
        assert!(child.commit_exists(&stacked).unwrap());
        assert_eq!(child.tree_of(&stacked).unwrap(), tree);
        child.commit_tree(&tree, &stacked, None, "child").unwrap();
    }

    #[test]
    fn in_process_commit_tree_matches_git_and_passes_fsck_strict() {
        let serial = crate::test_support::env::env_serial();
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let b1 = make_branch_commit(repo, "feat-a", "a.txt", "alpha\n", &base);
        let b2 = make_branch_commit(repo, "feat-b", "b.txt", "beta\n", &base);
        let merged_tree = git(repo, &["merge-tree", "--write-tree", &b1, &b2]);

        let fixed_ts = "1700000000 +0000";
        let _env = crate::test_support::env::bind_env(&serial)
            .set("GIT_AUTHOR_DATE", fixed_ts)
            .set("GIT_COMMITTER_DATE", fixed_ts)
            .set("GIT_AUTHOR_NAME", "Waylode Tester")
            .set("GIT_AUTHOR_EMAIL", "tester@waylode.dev")
            .set("GIT_COMMITTER_NAME", "Waylode Tester")
            .set("GIT_COMMITTER_EMAIL", "tester@waylode.dev");

        let merge_msg =
            "Merge branch 'feat-b' into main\n\nWaylode-Session: sess-1\nWaylode-Actor: agent";
        let squash_msg = "Merge branch 'feat-a' (squashed)";

        // Reference commits from real `git commit-tree` (in the main ODB, before quarantine).
        let expected_merge_oid = git(
            repo,
            &[
                "commit-tree",
                &merged_tree,
                "-p",
                &b1,
                "-p",
                &b2,
                "-m",
                merge_msg,
            ],
        );
        let expected_merge_raw = git_captured(repo, &["cat-file", "commit", &expected_merge_oid])
            .unwrap()
            .stdout;

        let expected_squash_oid = git(
            repo,
            &["commit-tree", &merged_tree, "-p", &b1, "-m", squash_msg],
        );
        let expected_squash_raw = git_captured(repo, &["cat-file", "commit", &expected_squash_oid])
            .unwrap()
            .stdout;

        // Now write identical commits in-process into a fresh quarantine, migrate via pack_and_migrate,
        // and verify OID parity, raw byte parity, and `git fsck --strict`.
        let mut session =
            QuarantineSession::open(repo, Instant::now() + Duration::from_secs(30)).unwrap();
        assert!(session.uses_gix_reads());
        assert!(session.uses_gix_commit_write());

        let spawns_before = crate::engine::process::spawn_log::spawns_in(repo).len();
        assert!(session.commit_exists(&b1).unwrap());
        assert!(session.commit_exists(&b2).unwrap());
        assert!(session.is_ancestor(&base, &b1).unwrap());
        assert!(!session.is_ancestor(&b1, &b2).unwrap());
        let actual_merge_oid = session
            .commit_tree(&merged_tree, &b1, Some(&b2), merge_msg)
            .unwrap();
        let actual_squash_oid = session
            .commit_tree(&merged_tree, &b1, None, squash_msg)
            .unwrap();
        // Verify ancestry and tree_of work immediately against in-process quarantine commits.
        assert!(session.is_ancestor(&b1, &actual_merge_oid).unwrap());
        assert!(session.is_ancestor(&b2, &actual_merge_oid).unwrap());
        assert_eq!(session.tree_of(&actual_merge_oid).unwrap(), merged_tree);
        let spawns_after = crate::engine::process::spawn_log::spawns_in(repo).len();
        assert_eq!(
            spawns_after, spawns_before,
            "in-process quarantine reads and commit_tree must spawn zero git processes"
        );

        assert_eq!(
            actual_merge_oid, expected_merge_oid,
            "in-process merge commit OID must match git commit-tree"
        );
        assert_eq!(
            actual_squash_oid, expected_squash_oid,
            "in-process squash commit OID must match git commit-tree"
        );

        session.pack_and_migrate().unwrap();
        drop(session);

        let migrated_merge_raw = git_captured(repo, &["cat-file", "commit", &actual_merge_oid])
            .unwrap()
            .stdout;
        assert_eq!(migrated_merge_raw, expected_merge_raw);
        let migrated_squash_raw = git_captured(repo, &["cat-file", "commit", &actual_squash_oid])
            .unwrap()
            .stdout;
        assert_eq!(migrated_squash_raw, expected_squash_raw);

        let fsck = git_captured(repo, &["fsck", "--strict"]).unwrap();
        assert!(
            fsck.success,
            "git fsck --strict failed: {}",
            String::from_utf8_lossy(&fsck.stderr)
        );
    }

    fn common_dir_of(repo: &Path) -> PathBuf {
        PathBuf::from(git(
            repo,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        ))
    }

    /// A ref store that cannot be read may hide replace refs, so the
    /// in-process reader must step aside for git rather than read it as "no
    /// replacements".
    #[test]
    fn quarantine_gix_blockers_fail_closed_when_refs_cannot_be_read() {
        let _serial = crate::test_support::env::env_serial();
        let dir = init_repo();
        let repo = dir.path();
        let common = common_dir_of(repo);
        let gix_repo = gix::open(repo).expect("gix opens the repository");
        assert!(
            !has_quarantine_gix_blockers(&gix_repo, &common),
            "a plain repository must leave the in-process reader on"
        );

        std::fs::create_dir_all(common.join("packed-refs")).unwrap();
        let gix_repo = gix::open(repo).expect("gix opens the repository");
        assert!(
            has_quarantine_gix_blockers(&gix_repo, &common),
            "an unreadable packed-refs must count as a blocker"
        );
        std::fs::remove_dir_all(common.join("packed-refs")).unwrap();

        std::fs::write(common.join("refs").join("replace"), "not a directory\n").unwrap();
        let gix_repo = gix::open(repo).expect("gix opens the repository");
        assert!(
            has_quarantine_gix_blockers(&gix_repo, &common),
            "a refs/replace that cannot be listed must count as a blocker"
        );
    }

    /// A landing reads through git where the in-process reader steps aside,
    /// and it does so between merges. The open merge stream gives its process
    /// slot back in between: while it kept the slot, the read waited for the
    /// session's own stream on a machine that gives this work one slot.
    #[cfg(unix)]
    #[test]
    fn a_session_with_a_single_process_slot_reads_and_commits_between_merges() {
        use crate::engine::process::{leak_gate, with_gate_for_test, SpawnGate};
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let one = make_branch_commit(repo, "slot-one", "one.txt", "one\n", &base);
        let two = make_branch_commit(repo, "slot-two", "two.txt", "two\n", &base);
        let three = make_branch_commit(repo, "slot-three", "three.txt", "three\n", &base);
        with_gate_for_test(leak_gate(SpawnGate::new(1)), || {
            let mut session =
                QuarantineSession::open(repo, Instant::now() + Duration::from_secs(20)).unwrap();
            session.gix = None;
            let merged = session.merge_tree(&one, &two).expect("first merge");
            let process = |session: &QuarantineSession| {
                let stream = session.stream.as_ref().expect("the stream stays open");
                stream.child.id()
            };
            let first = process(&session);
            let MergeOutcome::Clean { tree } = merged else {
                panic!("expected a clean merge, got {merged:?}");
            };
            assert!(session.commit_exists(&three).expect("commit_exists"));
            assert_eq!(
                session.tree_of(&base).expect("tree_of"),
                git(repo, &["rev-parse", &format!("{base}^{{tree}}")])
            );

            session.merge_tree(&one, &three).expect("second merge");
            assert!(session.is_ancestor(&base, &one).expect("is_ancestor"));

            session.merge_tree(&two, &three).expect("third merge");
            let tip = session
                .commit_tree(&tree, &one, Some(&two), "both")
                .expect("commit_tree");
            assert!(
                matches!(
                    session.merge_tree(&tip, &three).expect("last merge"),
                    MergeOutcome::Clean { .. }
                ),
                "the same stream reads the commit just written"
            );
            assert_eq!(process(&session), first, "one process did every merge");
        });
    }

    /// The open merge stream takes a slot again before each merge: with the
    /// only one in use elsewhere it waits, and past the deadline it says so.
    #[cfg(unix)]
    #[test]
    fn a_resting_merge_stream_waits_for_a_slot_before_it_merges_again() {
        use crate::engine::process::{
            is_slot_wait_timeout, leak_gate, with_gate_for_test, SpawnGate,
        };
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let one = make_branch_commit(repo, "rest-one", "one.txt", "one\n", &base);
        let two = make_branch_commit(repo, "rest-two", "two.txt", "two\n", &base);
        with_gate_for_test(leak_gate(SpawnGate::new(1)), || {
            let far = Instant::now() + Duration::from_secs(20);
            let failure = |session: &mut QuarantineSession| match session.merge_tree(&one, &two) {
                Err(LandError::Failed { message }) => message,
                other => panic!("merged without a slot: {other:?}"),
            };
            let mut session = QuarantineSession::open(repo, far).unwrap();
            session.merge_tree(&one, &two).expect("first merge");

            let elsewhere = git_spawn_quarantined_streaming(
                repo,
                &["merge-tree", "--stdin", "--write-tree"],
                session.quarantine.path(),
                &session.alternates,
                Duration::from_secs(20),
            )
            .expect("the resting stream left the only slot free");
            session.deadline = Instant::now() + Duration::from_millis(300);
            let message = failure(&mut session);
            assert!(is_slot_wait_timeout(&message), "{message}");
            session.deadline = Instant::now();
            let message = failure(&mut session);
            assert!(message.contains("deadline exceeded"), "{message}");

            drop(elsewhere);
            session.deadline = far;
            session
                .merge_tree(&one, &two)
                .expect("merges once the slot is free");
        });
    }

    /// The same for a whole batch, whose hook check, conflict reading and
    /// already-landed check all run git outside the session.
    #[cfg(unix)]
    #[test]
    fn a_batch_with_a_single_process_slot_merges_every_branch() {
        use crate::engine::process::{leak_gate, with_gate_for_test, SpawnGate};
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let one = make_branch_commit(repo, "batch-one", "one.txt", "one\n", &base);
        let clash = make_branch_commit(repo, "batch-clash", "one.txt", "other\n", &base);
        let two = make_branch_commit(repo, "batch-two", "two.txt", "two\n", &base);
        let tip = make_branch_commit(repo, "batch-tip", "tip.txt", "tip\n", &base);
        git(repo, &["update-ref", "refs/heads/main", &tip]);
        let batch: Vec<Arc<QueueEntry>> = [
            ("batch-one", &one),
            ("batch-clash", &clash),
            ("batch-two", &two),
        ]
        .into_iter()
        .enumerate()
        .map(|(id, (branch, oid))| {
            Arc::new(QueueEntry {
                id: id as u64,
                req: app_request(repo, branch, "main", oid),
                enqueued: Instant::now(),
                state: Mutex::new(EntryState::Queued),
                outcome: Mutex::new(None),
                plan_meta: Mutex::new(LandPlanMeta::default()),
                done_cv: Condvar::new(),
            })
        })
        .collect();
        let registry = LandQueueRegistry::new(LandQueueConfig::default());
        let attempt = with_gate_for_test(leak_gate(SpawnGate::new(1)), || {
            registry.run_quarantine_attempt(
                repo,
                "main",
                &tip,
                &Mutex::new(ConflictVerdictCache::new()),
                &batch,
                &[0, 1, 2],
                3,
                0,
                0,
                false,
                app_route(),
            )
        })
        .unwrap_or_else(|err| panic!("the batch waited for its own stream: {err:?}"));
        assert_eq!(attempt.members, [0, 2], "all but the conflicting branch");
        assert!(matches!(attempt.steps[1].1, StepResult::Conflict { .. }));
        assert!(attempt.quarantine.stream.is_none());
    }

    /// git honours `GIT_REPLACE_REF_BASE` (it is not stripped from git
    /// children), so replacements under another base change what git reads;
    /// the in-process reader, which only looks under `refs/replace/`, must not
    /// answer for it.
    #[test]
    fn quarantine_gix_steps_aside_for_a_relocated_replace_ref_base() {
        let serial = crate::test_support::env::env_serial();
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let other = make_branch_commit(repo, "rr-other", "rr.txt", "rr\n", &base);
        git(
            repo,
            &["update-ref", &format!("refs/alt-replace/{base}"), &other],
        );
        let plain =
            QuarantineSession::open(repo, Instant::now() + Duration::from_secs(30)).unwrap();
        assert!(
            plain.uses_gix_reads(),
            "without the switch the in-process reader stays on"
        );
        drop(plain);
        let _env = crate::test_support::env::bind_env(&serial)
            .set("GIT_REPLACE_REF_BASE", "refs/alt-replace/");
        let session =
            QuarantineSession::open(repo, Instant::now() + Duration::from_secs(30)).unwrap();
        assert!(
            !session.uses_gix_reads(),
            "replacements under GIT_REPLACE_REF_BASE must send reads to git"
        );
    }

    /// git children never see `GIT_CONFIG_*` (they are stripped), so git signs
    /// here per the repository's `commit.gpgsign`; an override the in-process
    /// reader might honour must not let it write the commit unsigned.
    #[test]
    fn quarantine_gix_leaves_commits_to_git_when_the_process_env_carries_config() {
        let serial = crate::test_support::env::env_serial();
        let dir = init_repo();
        let repo = dir.path();
        git(repo, &["config", "commit.gpgsign", "true"]);
        let plain =
            QuarantineSession::open(repo, Instant::now() + Duration::from_secs(30)).unwrap();
        assert!(
            plain.uses_gix_reads() && !plain.uses_gix_commit_write(),
            "without an override the reader stays on and the signed repository commits through git"
        );
        drop(plain);
        let _env = crate::test_support::env::bind_env(&serial)
            .set("GIT_CONFIG_COUNT", "1")
            .set("GIT_CONFIG_KEY_0", "commit.gpgsign")
            .set("GIT_CONFIG_VALUE_0", "false");
        let session =
            QuarantineSession::open(repo, Instant::now() + Duration::from_secs(30)).unwrap();
        assert!(
            !session.uses_gix_commit_write() && !session.uses_gix_reads(),
            "a process-env config override git never sees must not unlock in-process commit writes"
        );
    }

    /// `git commit-tree` takes its identity from the config git children see
    /// (`$HOME/.gitconfig`, never `GIT_CONFIG_GLOBAL`), so a commit written in
    /// process must carry that identity, not the one gix reads from the
    /// override.
    #[test]
    fn quarantine_commit_identity_is_the_one_git_children_see() {
        let serial = crate::test_support::env::env_serial();
        let dir = init_repo();
        let repo = dir.path();
        git(repo, &["config", "--local", "--unset", "user.name"]);
        git(repo, &["config", "--local", "--unset", "user.email"]);
        let pinned =
            std::fs::read_to_string(crate::test_support::env::hermetic::pinned_git_config())
                .unwrap();
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let xdg = root.path().join("xdg");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&xdg).unwrap();
        std::fs::write(
            home.join(".gitconfig"),
            format!("{pinned}[user]\n\tname = Home Name\n\temail = home@example.test\n"),
        )
        .unwrap();
        let global = root.path().join("global-gitconfig");
        std::fs::write(
            &global,
            format!("{pinned}[user]\n\tname = Global Name\n\temail = global@example.test\n"),
        )
        .unwrap();
        let session = {
            let _env = crate::test_support::env::bind_env(&serial)
                .set("HOME", &home)
                .set("XDG_CONFIG_HOME", &xdg)
                .set("GIT_CONFIG_GLOBAL", &global)
                .remove("GIT_AUTHOR_NAME")
                .remove("GIT_AUTHOR_EMAIL")
                .remove("GIT_COMMITTER_NAME")
                .remove("GIT_COMMITTER_EMAIL")
                .remove("EMAIL");
            QuarantineSession::open(repo, Instant::now() + Duration::from_secs(30)).unwrap()
        };
        let ident = session
            .gix
            .as_ref()
            .and_then(|gix| gix.ident.clone())
            .map(|ident| {
                (
                    ident.author_name,
                    ident.author_email,
                    ident.committer_name,
                    ident.committer_email,
                )
            });
        assert_eq!(
            ident,
            Some((
                "Home Name".to_string(),
                "home@example.test".to_string(),
                "Home Name".to_string(),
                "home@example.test".to_string(),
            ))
        );
    }

    /// Wherever `commit.gpgsign` is on, commits go to `git commit-tree`. Which
    /// settings count is what git children see: the XDG git config and then
    /// `$HOME/.gitconfig`, never the `GIT_CONFIG_GLOBAL` gix honours in their
    /// place. That holds after signing is switched on while the repository is
    /// already open in the pool, too.
    #[test]
    fn quarantine_commits_through_git_wherever_git_children_see_signing() {
        let serial = crate::test_support::env::env_serial();
        let dir = init_repo();
        let repo = dir.path();
        // The fixture pins `commit.gpgsign = false` in the repository, which
        // would decide every case below; signing here is a global setting.
        git(repo, &["config", "--local", "--unset", "commit.gpgsign"]);
        let pinned =
            std::fs::read_to_string(crate::test_support::env::hermetic::pinned_git_config())
                .unwrap();
        let sign = "[commit]\n\tgpgsign = true\n";
        let unrelated = "[color]\n\tui = never\n";
        let open_session = |home: &Path, xdg: &Path, global: Option<&Path>| {
            let env = crate::test_support::env::bind_env(&serial)
                .set("HOME", home)
                .set("XDG_CONFIG_HOME", xdg);
            let _env = match global {
                Some(global) => env.set("GIT_CONFIG_GLOBAL", global),
                None => env.remove("GIT_CONFIG_GLOBAL"),
            };
            QuarantineSession::open(repo, Instant::now() + Duration::from_secs(30)).unwrap()
        };
        // (case, $HOME/.gitconfig adds, GIT_CONFIG_GLOBAL adds (`None`: unset),
        //  XDG config, in-process writes: on exactly where git children see no
        //  signing)
        let cases = [
            (
                "no override, signing in $HOME/.gitconfig",
                sign,
                None,
                "",
                false,
            ),
            (
                "no override, signing in the XDG config",
                "",
                None,
                sign,
                false,
            ),
            ("neither view signs", "", Some(""), "", true),
            (
                "only an unrelated setting differs",
                unrelated,
                Some(""),
                "",
                true,
            ),
            (
                "signing only in $HOME/.gitconfig",
                sign,
                Some(""),
                "",
                false,
            ),
            (
                "signing only in GIT_CONFIG_GLOBAL",
                "",
                Some(sign),
                "",
                true,
            ),
            ("signing in both", sign, Some(sign), "", false),
            ("signing only in the XDG config", "", Some(""), sign, false),
        ];
        let mut wrong = Vec::new();
        for (case, home_adds, global_adds, xdg_config, in_process) in cases {
            let root = tempfile::tempdir().unwrap();
            let home = root.path().join("home");
            let xdg = root.path().join("xdg");
            std::fs::create_dir_all(&home).unwrap();
            std::fs::create_dir_all(xdg.join("git")).unwrap();
            std::fs::write(home.join(".gitconfig"), format!("{pinned}{home_adds}")).unwrap();
            let global = root.path().join("global-gitconfig");
            if let Some(global_adds) = global_adds {
                std::fs::write(&global, format!("{pinned}{global_adds}")).unwrap();
            }
            if !xdg_config.is_empty() {
                std::fs::write(xdg.join("git").join("config"), xdg_config).unwrap();
            }
            let session = open_session(&home, &xdg, global_adds.map(|_| global.as_path()));
            if session.uses_gix_commit_write() != in_process {
                wrong.push(case);
            }
        }

        // Signing switched on after the pool has opened the repository.
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let xdg = root.path().join("xdg");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&xdg).unwrap();
        std::fs::write(home.join(".gitconfig"), &pinned).unwrap();
        if !open_session(&home, &xdg, None).uses_gix_commit_write() {
            wrong.push("before signing is switched on");
        }
        std::fs::write(home.join(".gitconfig"), format!("{pinned}{sign}")).unwrap();
        if open_session(&home, &xdg, None).uses_gix_commit_write() {
            wrong.push("signing switched on while the repository is open");
        }

        assert!(
            wrong.is_empty(),
            "in-process commit writes decided wrongly for: {wrong:?}"
        );
    }

    /// The names this reader treats as divergent because git children never
    /// see them must be names the child environment actually strips, and the
    /// system config override judged with `GIT_CONFIG_NOSYSTEM` must be
    /// stripped too; a name dropped from `engine::process::env` shows here.
    #[test]
    fn gix_divergent_git_env_names_are_the_ones_git_children_lose() {
        for name in GIX_DIVERGENT_GIT_ENV {
            let replace_or_graft = matches!(
                *name,
                "GIT_REPLACE_REF_BASE" | "GIT_NO_REPLACE_OBJECTS" | "GIT_GRAFT_FILE"
            );
            assert_eq!(
                crate::engine::process::is_injected_git_env(name),
                !replace_or_graft,
                "{name}"
            );
        }
        for prefix in GIX_DIVERGENT_GIT_ENV_PREFIXES {
            assert!(
                crate::engine::process::is_injected_git_env(&format!("{prefix}0")),
                "{prefix}"
            );
        }
        assert!(crate::engine::process::is_injected_git_env(
            "GIT_CONFIG_SYSTEM"
        ));
        assert!(!crate::engine::process::is_injected_git_env(
            "GIT_CONFIG_NOSYSTEM"
        ));
    }

    /// What `git commit-tree` refuses (a NUL in the message, a tree that is not
    /// a tree, a parent that is not a commit, a missing object) must not be
    /// written in-process; hex in either case is accepted and written as git
    /// writes it; and the commit stays in the quarantine until migration.
    #[test]
    fn in_process_commit_tree_refuses_what_git_refuses_and_writes_what_git_writes() {
        let serial = crate::test_support::env::env_serial();
        let _env = crate::test_support::env::bind_env(&serial)
            .set("GIT_AUTHOR_DATE", "1700000000 +0000")
            .set("GIT_COMMITTER_DATE", "1700000000 +0000");
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let tree = git(repo, &["rev-parse", "refs/heads/main^{tree}"]);
        let blob = git(repo, &["rev-parse", "refs/heads/main:shared.txt"]);
        let missing = "1".repeat(40);

        let mut session =
            QuarantineSession::open(repo, Instant::now() + Duration::from_secs(30)).unwrap();
        assert!(session.uses_gix_commit_write());

        let nul = session.commit_tree(&tree, &base, None, "line one\0line two");
        assert!(nul.is_err(), "a NUL in the message: {nul:?}");
        let blob_tree = session.commit_tree(&blob, &base, None, "blob as tree");
        assert!(blob_tree.is_err(), "a blob as the tree: {blob_tree:?}");
        let tree_parent = session.commit_tree(&tree, &tree, None, "tree as parent");
        assert!(tree_parent.is_err(), "a tree as a parent: {tree_parent:?}");
        let missing_tree = session.commit_tree(&missing, &base, None, "missing tree");
        assert!(missing_tree.is_err(), "a missing tree: {missing_tree:?}");
        let missing_parent = session.commit_tree(&tree, &base, Some(&missing), "missing parent");
        assert!(
            missing_parent.is_err(),
            "a missing second parent: {missing_parent:?}"
        );

        let expected = git(repo, &["commit-tree", &tree, "-p", &base, "-m", "upper"]);
        let written = session
            .commit_tree(
                &tree.to_ascii_uppercase(),
                &base.to_ascii_uppercase(),
                None,
                "upper",
            )
            .unwrap();
        assert_eq!(written, expected, "uppercase hex must write git's commit");

        let lower = session
            .commit_tree(&tree, &base, None, "quarantined only")
            .unwrap();
        let probe = git_captured(repo, &["cat-file", "-e", &lower]).unwrap();
        assert!(
            !probe.success,
            "a quarantined commit must not reach the repository before migration"
        );
        session.pack_and_migrate().unwrap();
        drop(session);
        let probe = git_captured(repo, &["cat-file", "-e", &lower]).unwrap();
        assert!(probe.success, "migration installs the commit");
        let fsck = git_captured(repo, &["fsck", "--strict"]).unwrap();
        assert!(
            fsck.success,
            "git fsck --strict: {}",
            String::from_utf8_lossy(&fsck.stderr)
        );
    }

    /// A commit written in process is the commit `git commit-tree` writes for
    /// the same input, byte for byte (so the same object id), with git run the
    /// way the session's git children are. Covered: every form of
    /// `GIT_AUTHOR_DATE`/`GIT_COMMITTER_DATE` git accepts (a bare number and a
    /// date without a zone take the local zone); messages with and without a
    /// final newline, trailing blank lines, CRLF, comment lines and none at all;
    /// merge commits with their parents in either order; the `GIT_AUTHOR_*`,
    /// `GIT_COMMITTER_*` and `EMAIL` variables alone and together; a `.mailmap`
    /// (which neither applies). Handed to git, and checked to be: a non-UTF-8
    /// `i18n.commitEncoding`, and `user.useConfigOnly` with no identity
    /// configured, which git refuses and so must the session. (A message that
    /// is not UTF-8 cannot reach `commit_tree`, which takes `&str`.)
    #[test]
    fn in_process_commit_is_the_commit_git_commit_tree_writes() {
        let serial = crate::test_support::env::env_serial();
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let tree = git(repo, &["rev-parse", "refs/heads/main^{tree}"]);
        let other = make_branch_commit(repo, "parity-other", "o.txt", "o\n", &base);
        const IDENT_ENV: [&str; 7] = [
            "GIT_AUTHOR_NAME",
            "GIT_AUTHOR_EMAIL",
            "GIT_AUTHOR_DATE",
            "GIT_COMMITTER_NAME",
            "GIT_COMMITTER_EMAIL",
            "GIT_COMMITTER_DATE",
            "EMAIL",
        ];
        // The environment of one scenario: every identity variable cleared,
        // then `set` applied, with a fixed date for each date it does not set.
        let serial = &serial;
        let scenario_env = move |set: &[(&str, &str)]| {
            let mut env = crate::test_support::env::bind_env(serial);
            for name in IDENT_ENV {
                env = env.remove(name);
            }
            for date in ["GIT_AUTHOR_DATE", "GIT_COMMITTER_DATE"] {
                if !set.iter().any(|(name, _)| *name == date) {
                    env = env.set(date, "1700000000 +0000");
                }
            }
            for (name, value) in set {
                env = env.set(name, value);
            }
            env
        };
        let open =
            || QuarantineSession::open(repo, Instant::now() + Duration::from_secs(30)).unwrap();
        // Writes one commit both ways; `None` when git refuses it.
        let both = |session: &mut QuarantineSession, second: Option<&str>, message: &str| {
            let mut args = vec!["commit-tree", tree.as_str(), "-p", base.as_str()];
            if let Some(second) = second {
                args.extend(["-p", second]);
            }
            args.extend(["-m", message]);
            let expected = git_text(repo, &args).ok().map(|oid| oid.trim().to_string());
            let written = session.commit_tree(&tree, &base, second, message).ok();
            (written, expected)
        };
        let mut differ = Vec::new();

        let dates = [
            "1700000000 +0000",
            "1700000000 +0530",
            "1700000000 -0800",
            "1700000000",
            "@1700000000 +0100",
            "2023-11-14T22:13:20+01:00",
            "Tue, 14 Nov 2023 22:13:20 +0100",
            "2023-11-14 22:13:20",
        ];
        // Git refuses these, and so must the session.
        let refused_dates = ["100 +0000", "99999999 +0000", "99999999999 +0000"];
        let messages = [
            "subject",
            "subject\n\nbody\n",
            "trailing blank lines\n\n\n",
            "crlf\r\nline two\r\n",
            "# a comment line\nsubject\n",
            "",
            "tab\tand unicode \u{e9}",
        ];
        {
            // The session reads its identity when it opens.
            let mut session = {
                let _env = scenario_env(&[]);
                open()
            };
            assert!(session.uses_gix_commit_write());
            for date in dates {
                let _env = scenario_env(&[("GIT_AUTHOR_DATE", date), ("GIT_COMMITTER_DATE", date)]);
                for message in messages {
                    let (written, expected) = both(&mut session, None, message);
                    if expected.is_none() || written != expected {
                        differ.push(format!("date {date:?} / {message:?}"));
                    }
                }
            }
            for date in refused_dates {
                let _env = scenario_env(&[("GIT_AUTHOR_DATE", date), ("GIT_COMMITTER_DATE", date)]);
                let (written, expected) = both(&mut session, None, "refused");
                if expected.is_some() || written.is_some() {
                    differ.push(format!(
                        "date {date:?}: git {expected:?}, session {written:?}"
                    ));
                }
            }
            let _env = scenario_env(&[]);
            for second in [Some(other.as_str()), None] {
                let (written, expected) = both(&mut session, second, "merge");
                if expected.is_none() || written != expected {
                    differ.push(format!("parents {base} {second:?}"));
                }
            }
            // The same two parents the other way round.
            let expected = git(
                repo,
                &["commit-tree", &tree, "-p", &other, "-p", &base, "-m", "m"],
            );
            let written = session
                .commit_tree(&tree, &other, Some(&base), "m")
                .unwrap();
            if written != expected {
                differ.push("parents in reverse order".to_string());
            }
        }

        let idents: [&[(&str, &str)]; 6] = [
            &[("GIT_AUTHOR_NAME", "Env Author")],
            &[("GIT_AUTHOR_EMAIL", "author@env.test")],
            &[("GIT_COMMITTER_NAME", "Env Committer")],
            &[("GIT_COMMITTER_EMAIL", "committer@env.test")],
            &[("GIT_AUTHOR_DATE", "1600000000 +0200")],
            &[
                ("GIT_AUTHOR_NAME", "Env Author"),
                ("GIT_AUTHOR_EMAIL", "author@env.test"),
                ("GIT_AUTHOR_DATE", "1600000000 +0200"),
                ("GIT_COMMITTER_NAME", "Env Committer"),
                ("GIT_COMMITTER_EMAIL", "committer@env.test"),
                ("GIT_COMMITTER_DATE", "1650000000 -0300"),
                ("EMAIL", "ignored@env.test"),
            ],
        ];
        for set in idents {
            let _env = scenario_env(set);
            let mut session = open();
            let (written, expected) = both(&mut session, None, "env identity");
            if expected.is_none() || written != expected {
                differ.push(format!("environment {set:?}"));
            }
        }

        // `EMAIL` stands in for a missing `user.email`, for git and here.
        git(repo, &["config", "--local", "--unset", "user.email"]);
        let root = tempfile::tempdir().unwrap();
        let no_identity = root.path().join("gitconfig");
        std::fs::write(&no_identity, crate::test_support::env::GIT_MAINTENANCE_PIN).unwrap();
        let home = root.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join(".gitconfig"),
            crate::test_support::env::GIT_MAINTENANCE_PIN,
        )
        .unwrap();
        {
            let _env = scenario_env(&[("EMAIL", "fallback@env.test")])
                .set("HOME", &home)
                .set("XDG_CONFIG_HOME", root.path())
                .set("GIT_CONFIG_GLOBAL", &no_identity);
            let mut session = open();
            let (written, expected) = both(&mut session, None, "email from EMAIL");
            if expected.is_none() || written != expected {
                differ.push("EMAIL for a missing user.email".to_string());
            }
        }

        // `user.useConfigOnly` with no email configured: git refuses rather than
        // take `EMAIL`, and the session must not make one up.
        git(repo, &["config", "--local", "user.useConfigOnly", "true"]);
        {
            let _env = scenario_env(&[("EMAIL", "fallback@env.test")])
                .set("HOME", &home)
                .set("XDG_CONFIG_HOME", root.path())
                .set("GIT_CONFIG_GLOBAL", &no_identity);
            let mut session = open();
            if session.uses_gix_commit_write() {
                differ.push("user.useConfigOnly left commits in process".to_string());
            }
            let (written, expected) = both(&mut session, None, "config only");
            if expected.is_some() || written.is_some() {
                differ.push(format!(
                    "user.useConfigOnly without an email: git {expected:?}, session {written:?}"
                ));
            }
        }
        git(
            repo,
            &["config", "--local", "--unset", "user.useConfigOnly"],
        );
        git(
            repo,
            &["config", "--local", "user.email", "test@gitpulse.local"],
        );

        // Git writes an encoding header for anything but UTF-8, an empty value
        // included, so those are handed to it.
        for encoding in ["ISO-8859-1", ""] {
            git(
                repo,
                &["config", "--local", "i18n.commitEncoding", encoding],
            );
            let _env = scenario_env(&[]);
            let mut session = open();
            if session.uses_gix_commit_write() {
                differ.push(format!("encoding {encoding:?} left commits in process"));
            }
            let (written, expected) = both(&mut session, None, "latin");
            if expected.is_none() || written != expected {
                differ.push(format!("i18n.commitEncoding {encoding:?}"));
            }
        }
        git(
            repo,
            &["config", "--local", "--unset", "i18n.commitEncoding"],
        );

        // A mailmap changes how history is shown, never what is written.
        std::fs::write(
            repo.join(".mailmap"),
            "Mapped Name <mapped@mailmap.test> GitPulse Tester <test@gitpulse.local>\n",
        )
        .unwrap();
        {
            let _env = scenario_env(&[]);
            let mut session = open();
            assert!(session.uses_gix_commit_write());
            let (written, expected) = both(&mut session, None, "mailmap");
            if expected.is_none() || written != expected {
                differ.push(".mailmap".to_string());
            }
        }

        assert!(
            differ.is_empty(),
            "differs from git commit-tree: {differ:?}"
        );
    }

    /// In a partial clone git fetches a commit it is missing, so the session must
    /// not call one that is only on the remote nonexistent. Landing refuses a
    /// partial clone before it opens a session, so only a test gets this far.
    #[test]
    fn a_commit_missing_from_a_partial_clone_is_looked_up_by_git() {
        let upstream = init_repo();
        git(
            upstream.path(),
            &["config", "uploadpack.allowFilter", "true"],
        );
        git(
            upstream.path(),
            &["config", "uploadpack.allowAnySHA1InWant", "true"],
        );
        let root = tempfile::tempdir().unwrap();
        let clone = root.path().join("clone");
        let url = format!("file://{}", upstream.path().display());
        crate::test_support::git_in(
            root.path(),
            &["clone", "-q", "--filter=blob:none", &url, "clone"],
        );
        crate::test_support::trust_repo(&clone);
        let base = git(upstream.path(), &["rev-parse", "HEAD"]);
        let later = make_branch_commit(upstream.path(), "later", "later.txt", "x\n", &base);

        let mut session =
            QuarantineSession::open(&clone, Instant::now() + Duration::from_secs(30)).unwrap();
        assert!(session.commit_exists(&later).unwrap());
    }

    /// An identity variable that is not Unicode is still set: git writes its
    /// bytes, so the commit goes to git and does not take the config's name.
    #[cfg(unix)]
    #[test]
    fn an_identity_variable_that_is_not_unicode_is_left_to_git() {
        use std::os::unix::ffi::OsStrExt as _;
        let serial = crate::test_support::env::env_serial();
        let _env = crate::test_support::env::bind_env(&serial)
            .set("GIT_AUTHOR_DATE", "1700000000 +0000")
            .set("GIT_COMMITTER_DATE", "1700000000 +0000")
            .set(
                "GIT_AUTHOR_NAME",
                std::ffi::OsStr::from_bytes(b"Andr\xe9 Test"),
            );
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let tree = git(repo, &["rev-parse", "refs/heads/main^{tree}"]);
        let mut session =
            QuarantineSession::open(repo, Instant::now() + Duration::from_secs(30)).unwrap();
        assert!(!session.uses_gix_commit_write());
        let expected = git(repo, &["commit-tree", &tree, "-p", &base, "-m", "bytes"]);
        assert_eq!(
            session.commit_tree(&tree, &base, None, "bytes").unwrap(),
            expected
        );
    }

    /// With no date in the environment, an in-process commit takes the local
    /// zone, as `git commit-tree` does.
    #[test]
    fn in_process_commit_takes_the_local_zone_git_takes() {
        let serial = crate::test_support::env::env_serial();
        let _env = crate::test_support::env::bind_env(&serial)
            .remove("GIT_AUTHOR_DATE")
            .remove("GIT_COMMITTER_DATE");
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let tree = git(repo, &["rev-parse", "refs/heads/main^{tree}"]);
        let mut session =
            QuarantineSession::open(repo, Instant::now() + Duration::from_secs(30)).unwrap();
        assert!(session.uses_gix_commit_write());
        let unix_now = || {
            i64::try_from(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs(),
            )
            .unwrap()
        };
        let before = unix_now();
        let written = session.commit_tree(&tree, &base, None, "now").unwrap();
        let expected = git(repo, &["commit-tree", &tree, "-p", &base, "-m", "now"]);
        let after = unix_now();
        session.pack_and_migrate().unwrap();
        drop(session);
        let stamp = |oid: &str| {
            let text = git(repo, &["cat-file", "commit", oid]);
            text.lines()
                .filter(|line| line.starts_with("author ") || line.starts_with("committer "))
                .map(|line| {
                    let mut fields = line.rsplitn(3, ' ');
                    let zone = fields.next().unwrap().to_string();
                    let seconds: i64 = fields.next().unwrap().parse().unwrap();
                    (seconds, zone)
                })
                .collect::<Vec<_>>()
        };
        let (ours, gits) = (stamp(&written), stamp(&expected));
        assert_eq!(ours.len(), 2);
        assert_eq!(gits.len(), 2);
        for ((our_seconds, our_zone), (git_seconds, git_zone)) in ours.iter().zip(&gits) {
            assert_eq!(our_zone, git_zone, "zone: {ours:?} vs {gits:?}");
            for seconds in [our_seconds, git_seconds] {
                assert!(
                    (before..=after).contains(seconds),
                    "{seconds} outside {before}..={after}: {ours:?} vs {gits:?}"
                );
            }
        }
    }

    /// A notes ref that is present but cannot be read in-process is not "no
    /// note": the read is left to git.
    #[test]
    fn quarantine_session_note_is_unknown_when_the_notes_ref_is_unreadable() {
        let _serial = crate::test_support::env::env_serial();
        let dir = init_repo();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "refs/heads/main"]);
        let blob = git(repo, &["rev-parse", "refs/heads/main:shared.txt"]);

        let absent =
            QuarantineSession::open(repo, Instant::now() + Duration::from_secs(30)).unwrap();
        assert!(absent.uses_gix_reads());
        assert!(
            matches!(absent.read_session_note(&base), Some(None)),
            "an absent notes ref is a definite 'no note'"
        );
        drop(absent);

        git(repo, &["update-ref", SESSION_NOTES_REF, &blob]);
        let unreadable =
            QuarantineSession::open(repo, Instant::now() + Duration::from_secs(30)).unwrap();
        assert!(unreadable.uses_gix_reads());
        assert!(
            unreadable.read_session_note(&base).is_none(),
            "a notes ref gix cannot peel must be read by git, not taken as 'no note'"
        );
        drop(unreadable);

        // The notes tree is there, but the fan-out directory that would hold
        // this commit's note is not.
        let entry = format!("040000 tree {}\t{}\n", "1".repeat(40), &base[..2]);
        let made = crate::engine::git_cli::git_captured_with_stdin(
            repo,
            &["mktree", "--missing"],
            entry.as_bytes(),
        )
        .unwrap();
        assert!(made.success, "{}", String::from_utf8_lossy(&made.stderr));
        let tree = String::from_utf8_lossy(&made.stdout).trim().to_string();
        let notes = git(repo, &["commit-tree", &tree, "-m", "notes"]);
        git(repo, &["update-ref", SESSION_NOTES_REF, &notes]);
        let session =
            QuarantineSession::open(repo, Instant::now() + Duration::from_secs(30)).unwrap();
        assert!(session.uses_gix_reads());
        assert!(
            session.read_session_note(&base).is_none(),
            "an unreadable part of the notes tree is not 'no note'"
        );
    }

    #[test]
    fn quarantine_gix_falls_back_cleanly_for_shallow_replace_and_gpgsign() {
        // 1. Shallow repository (`.git/shallow` present) falls back to git_cli cleanly.
        {
            let dir = init_repo();
            let repo = dir.path();
            let base = git(repo, &["rev-parse", "refs/heads/main"]);
            git(repo, &["update-ref", "refs/heads/integration", &base]);
            let b1 = make_branch_commit(repo, "sh-1", "s1.txt", "one\n", &base);
            let b2 = make_branch_commit(repo, "sh-2", "s2.txt", "two\n", &base);
            std::fs::write(repo.join(".git/shallow"), format!("{base}\n")).unwrap();

            let session =
                QuarantineSession::open(repo, Instant::now() + Duration::from_secs(30)).unwrap();
            assert!(
                !session.uses_gix_reads(),
                "shallow repository must fall back to git_cli"
            );
            drop(session);

            let registry = Arc::new(LandQueueRegistry::new(LandQueueConfig {
                window: Duration::from_millis(5),
                ..LandQueueConfig::default()
            }));
            let mut r1 = app_request(repo, "sh-1", "integration", &b1);
            r1.verify_in_scratch = false;
            let mut r2 = app_request(repo, "sh-2", "integration", &b2);
            r2.verify_in_scratch = false;
            let outcomes = registry.submit_batch(vec![r1, r2]);
            assert!(outcomes.iter().all(|o| o.is_ok()), "{outcomes:?}");
        }

        // 2. Repository with `refs/replace/` entry falls back to git_cli cleanly.
        {
            let dir = init_repo();
            let repo = dir.path();
            let base = git(repo, &["rev-parse", "refs/heads/main"]);
            git(repo, &["update-ref", "refs/heads/integration", &base]);
            let b1 = make_branch_commit(repo, "rp-1", "r1.txt", "one\n", &base);
            let b2 = make_branch_commit(repo, "rp-2", "r2.txt", "two\n", &base);
            // A replacement for a commit outside the batch: a commit replaced
            // by itself would leave git itself unable to read it ("replace
            // depth too high"), so git would rightly refuse to land it.
            let replaced = make_branch_commit(repo, "rp-x", "rx.txt", "x\n", &base);
            let replacement = make_branch_commit(repo, "rp-y", "ry.txt", "y\n", &base);
            git(repo, &["replace", &replaced, &replacement]);

            let session =
                QuarantineSession::open(repo, Instant::now() + Duration::from_secs(30)).unwrap();
            assert!(
                !session.uses_gix_reads(),
                "refs/replace/ repository must fall back to git_cli"
            );
            drop(session);

            let registry = Arc::new(LandQueueRegistry::new(LandQueueConfig {
                window: Duration::from_millis(5),
                ..LandQueueConfig::default()
            }));
            let mut r1 = app_request(repo, "rp-1", "integration", &b1);
            r1.verify_in_scratch = false;
            let mut r2 = app_request(repo, "rp-2", "integration", &b2);
            r2.verify_in_scratch = false;
            let outcomes = registry.submit_batch(vec![r1, r2]);
            assert!(outcomes.iter().all(|o| o.is_ok()), "{outcomes:?}");
        }

        // 2b. A commit replaced by itself cannot be read by git ("replace depth
        // too high"), so the git path refuses to land it, by name, and still
        // lands the rest of the batch.
        {
            let dir = init_repo();
            let repo = dir.path();
            let base = git(repo, &["rev-parse", "refs/heads/main"]);
            git(repo, &["update-ref", "refs/heads/integration", &base]);
            let b1 = make_branch_commit(repo, "rs-1", "s1.txt", "one\n", &base);
            let b2 = make_branch_commit(repo, "rs-2", "s2.txt", "two\n", &base);
            git(repo, &["replace", &b1, &b1]);

            let registry = Arc::new(LandQueueRegistry::new(LandQueueConfig {
                window: Duration::from_millis(5),
                ..LandQueueConfig::default()
            }));
            let mut r1 = app_request(repo, "rs-1", "integration", &b1);
            r1.verify_in_scratch = false;
            let mut r2 = app_request(repo, "rs-2", "integration", &b2);
            r2.verify_in_scratch = false;
            let outcomes = registry.submit_batch(vec![r1, r2]);
            match &outcomes[0] {
                Err(LandError::InvalidArgument { message }) => assert!(
                    message.contains(&b1) && message.contains("does not exist"),
                    "{message}"
                ),
                other => panic!("a self-replaced commit must be refused: {other:?}"),
            }
            assert!(outcomes[1].is_ok(), "{outcomes:?}");
        }

        // 3. Repository with `commit.gpgsign = true` falls back to git commit-tree cleanly.
        {
            let dir = init_repo();
            let repo = dir.path();
            let base = git(repo, &["rev-parse", "refs/heads/main"]);
            git(repo, &["update-ref", "refs/heads/integration", &base]);
            let b1 = make_branch_commit(repo, "gp-1", "g1.txt", "one\n", &base);
            let b2 = make_branch_commit(repo, "gp-2", "g2.txt", "two\n", &base);
            git(repo, &["config", "commit.gpgsign", "true"]);

            let session =
                QuarantineSession::open(repo, Instant::now() + Duration::from_secs(30)).unwrap();
            assert!(
                !session.uses_gix_commit_write(),
                "commit.gpgsign=true must disable in-process commit writing and fall back to git_cli"
            );
            drop(session);

            let registry = Arc::new(LandQueueRegistry::new(LandQueueConfig {
                window: Duration::from_millis(5),
                ..LandQueueConfig::default()
            }));
            let mut r1 = app_request(repo, "gp-1", "integration", &b1);
            r1.verify_in_scratch = false;
            let mut r2 = app_request(repo, "gp-2", "integration", &b2);
            r2.verify_in_scratch = false;
            let outcomes = registry.submit_batch(vec![r1, r2]);
            assert!(outcomes.iter().all(|o| o.is_ok()), "{outcomes:?}");
        }
    }

    #[test]
    fn resolve_request_session_falls_back_to_commit_trailer_before_hydration() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        crate::test_support::git_in(repo, &["init", "-b", "main"]);

        std::fs::write(repo.join("f.txt"), "hello\n").unwrap();
        git(repo, &["add", "f.txt"]);
        git(
            repo,
            &[
                "commit",
                "-m",
                "feat: trailer only\n\nWaylode-Session: ses_trailer_lq\nWaylode-Actor: claude-code",
            ],
        );
        let oid = git(repo, &["rev-parse", "HEAD"]);

        let req = LandRequest::new(repo, "feat/trailer", "main", &oid);

        let resolved = resolve_request_session(repo, &req)
            .expect("resolve_request_session must fall back to Waylode-Session trailer");
        assert_eq!(resolved.context.session_id, "ses_trailer_lq");
        assert_eq!(resolved.context.actor_kind, "claude-code");
        assert_eq!(resolved.context.summary, None);
        assert!(resolved.trailer_claim);

        // A conflict proposal takes the same route, and the resolver's line in
        // the summary makes the claim no better.
        let proposal = resolve_proposal_session(repo, &oid, None, None, "resolver-bot")
            .expect("the trailer names a session");
        assert!(proposal.trailer_claim);
        // A session the caller names is its own record.
        let named = CommitSessionContext::new("caller-session", "codex");
        let explicit =
            resolve_proposal_session(repo, &oid, Some(&named), None, "").expect("named session");
        assert!(!explicit.trailer_claim);
    }

    /// Anyone can write `Waylode-Session:` into a commit message. Landing such
    /// a commit used to write a note calling the session `recorded`, whether
    /// the trailer was read directly or from the note it had been copied to.
    #[test]
    fn a_session_only_a_trailer_names_is_not_called_recorded_once_landed() {
        for hydrated in [false, true] {
            let dir = init_repo();
            let repo = dir.path();
            let repo_str = repo.to_string_lossy().into_owned();
            // Not `main`: a default protected branch refuses an unverified landing.
            git(repo, &["branch", "integration"]);
            git(repo, &["checkout", "-q", "-b", "feat/claimed"]);
            std::fs::write(repo.join("claimed.txt"), "x\n").unwrap();
            git(repo, &["add", "claimed.txt"]);
            git(
                repo,
                &[
                    "commit",
                    "-q",
                    "-m",
                    "feat: claimed\n\nWaylode-Session: anyone\nWaylode-Actor: claude-code",
                ],
            );
            let source = git(repo, &["rev-parse", "HEAD"]);
            git(repo, &["checkout", "-q", "main"]);
            if hydrated {
                let report = GitWriter::hydrate_trailer_session_notes(&repo_str, None).unwrap();
                assert_eq!(report.hydrated, 1);
            }

            let mut req = app_request(repo, "feat/claimed", "integration", &source);
            req.verify_in_scratch = false;
            req.squash = true;
            let landed = Arc::new(LandQueueRegistry::new(LandQueueConfig::default()))
                .submit(req)
                .expect("the squash lands")
                .landed_oid;
            assert_ne!(landed, source);

            let note = read_session_note(&repo_str, &landed)
                .unwrap()
                .expect("the landed commit carries the session");
            assert_eq!(note.session_id, "anyone");
            assert_eq!(
                note.attribution.as_deref(),
                Some("recorded_trailer"),
                "hydrated first: {hydrated}"
            );
        }
    }

    #[cfg(unix)]
    fn write_mock_devmap_cli(dir: &Path, report_json: &str, exit_code: i32) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let bin = dir.join("mock-devmap-mq");
        std::fs::write(
            &bin,
            format!(
                r#"#!/bin/sh
if [ "$1" = "serve" ] && [ "$2" = "--print-socket-path" ]; then
  printf '%s\n' "{nonexistent}"
  exit 0
fi
if [ "$1" = "merge-queue-plan" ] && [ "$2" = "--help" ]; then
  printf 'Usage: devmap merge-queue-plan [OPTIONS] <TARGETS>...\n'
  exit 0
fi
printf '%s\n' '{json}'
exit {code}
"#,
                nonexistent = dir.join("no-daemon.sock").display(),
                json = report_json,
                code = exit_code,
            ),
        )
        .unwrap();
        let mut perms = std::fs::metadata(&bin).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&bin, perms).unwrap();
        bin
    }

    #[cfg(unix)]
    fn make_verified_plan_report(
        base_sha: &str,
        batches: &[&[&str]],
        conflict_matrix: Vec<devmap_query::MergeQueueConflictEdge>,
        advisory_links: Vec<devmap_query::MergeQueueConflictEdge>,
    ) -> devmap_query::MergeQueuePlanReport {
        let all_targets: Vec<String> = batches
            .iter()
            .flat_map(|b| b.iter().map(|s| (*s).to_string()))
            .collect();
        let mut report = devmap_query::MergeQueuePlanReport::degraded(
            &all_targets,
            Some(base_sha.to_string()),
            "",
        );
        let has_conflicts = !conflict_matrix.is_empty();
        report.status = if has_conflicts { "conflicts" } else { "clean" }.to_string();
        report.verified = true;
        report.degraded_reason = None;
        report.has_conflicts = Some(has_conflicts);
        report.conflict_matrix = conflict_matrix;
        report.advisory_links = advisory_links;
        report.compatible_batches = batches
            .iter()
            .enumerate()
            .map(|(idx, members)| devmap_query::CompatibleBatch {
                batch_index: idx,
                targets: members.iter().map(|s| (*s).to_string()).collect(),
                max_risk_score: 1,
                total_risk_score: members.len() as u64,
            })
            .collect();
        report
    }

    #[cfg(unix)]
    #[test]
    fn plan_merge_queue_report_and_remaining_lanes_delegate_to_devmap_serve_socket() {
        use std::io::{BufRead, BufReader, Write};
        let dir = seed_indexed_repo_with_caller_callee_csr();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "main"]);

        // Two lanes touching only comments / function bodies of caller and callee.
        let caller_oid = make_branch_commit(
            repo,
            "feat/caller-comment",
            "src/caller.rs",
            "// comment-only change\npub fn probe_caller() -> i32 { crate::callee::probe_callee() }\n",
            &base,
        );
        let callee_oid = make_branch_commit(
            repo,
            "feat/callee-body",
            "src/callee.rs",
            "pub fn probe_callee() -> i32 { 42 }\n",
            &base,
        );
        git(repo, &["checkout", "-q", "main"]);

        let single_batch_report = make_verified_plan_report(
            &base,
            &[&[caller_oid.as_str(), callee_oid.as_str()]],
            Vec::new(),
            vec![devmap_query::MergeQueueConflictEdge {
                target_a: caller_oid.clone(),
                target_b: callee_oid.clone(),
                relation: "caller_callee_1hop".to_string(),
                direct_symbol_overlap: 0,
                path_add_add_collisions: 0,
                caller_callee_links: 1,
                git_merge_tree_conflict: false,
                direct_symbols: Vec::new(),
                added_path_collisions: Vec::new(),
                caller_callee_edges: vec![devmap_query::SemanticSymbolLink {
                    caller_file: "src/caller.rs".to_string(),
                    caller_symbol: "probe_caller".to_string(),
                    callee_file: "src/callee.rs".to_string(),
                    callee_symbol: "probe_callee".to_string(),
                }],
                merge_tree_paths: Vec::new(),
                dependency_direction: Some("a_calls_b".to_string()),
                cycle_break_edge: false,
            }],
        );
        let reply_json = serde_json::json!({
            "ok": true,
            "protocol_version": 1,
            "result": single_batch_report,
        })
        .to_string();

        let sock_dir = tempfile::tempdir().unwrap();
        let socket_path = sock_dir.path().join("ipc.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket_path).unwrap();
        let reply_clone = reply_json.clone();
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut peer, _) = listener.accept().expect("accept");
                let mut reader = BufReader::new(peer.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let req: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
                assert_eq!(req["cmd"], "merge_queue_plan");
                peer.write_all(reply_clone.as_bytes()).unwrap();
                peer.write_all(b"\n").unwrap();
            }
        });

        let _ep = crate::devmap::serve::bind_test_endpoint_for_worker(
            socket_path.to_string_lossy().into_owned(),
        );

        let report = plan_merge_queue_report(
            &repo.to_string_lossy(),
            Some("main"),
            &[caller_oid.clone(), callee_oid.clone()],
            Vec::new(),
            Some(2_000),
        )
        .expect("delegated report");
        assert!(report.verified);
        assert_eq!(report.status, "clean");
        assert_eq!(report.compatible_batches.len(), 1);
        assert_eq!(report.advisory_links.len(), 1);

        let batch: Vec<Arc<QueueEntry>> = [
            ("feat/caller-comment", &caller_oid),
            ("feat/callee-body", &callee_oid),
        ]
        .into_iter()
        .enumerate()
        .map(|(i, (branch, oid))| {
            Arc::new(QueueEntry {
                id: (i + 1) as u64,
                req: LandRequest::new(repo, branch, "main", oid),
                enqueued: Instant::now(),
                state: Mutex::new(EntryState::Queued),
                outcome: Mutex::new(None),
                plan_meta: Mutex::new(LandPlanMeta::default()),
                done_cv: Condvar::new(),
            })
        })
        .collect();
        let planned = plan_remaining_lanes(repo, &base, &batch, &[0, 1], &[], 2_000);
        server.join().unwrap();
        assert!(planned.plan_applied);
        assert_eq!(
            planned.groups.len(),
            1,
            "comment/body-only caller-callee edits must stay in a single compatible batch"
        );
        assert!(planned.degraded_reason.is_none());
    }

    /// The planner does not have git merge a worktree folder, so finding no
    /// conflict there is no clean plan. Two branches keep the planner's answer,
    /// and so does a conflict it found.
    #[cfg(unix)]
    #[test]
    fn a_plan_over_worktree_folders_is_not_called_clean() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        let folder = repo.join("lane");
        std::fs::create_dir(&folder).unwrap();
        let folder = folder.to_string_lossy().into_owned();
        let report_for = |targets: &[String]| {
            let names: Vec<&str> = targets.iter().map(String::as_str).collect();
            let mut report =
                make_verified_plan_report("base", &[names.as_slice()], Vec::new(), Vec::new());
            not_clean_when_folders_went_unmerged(repo, targets, &mut report);
            report
        };

        let report = report_for(&["feat/a".to_string(), folder.clone()]);
        assert_eq!(report.status, "degraded");
        assert_eq!(report.has_conflicts, None);
        assert!(!report.verified);
        let reason = report.degraded_reason.unwrap();
        assert!(reason.contains(&folder), "{reason}");
        assert!(!reason.contains("feat/a"), "{reason}");

        let report = report_for(&["feat/a".to_string(), "feat/b".to_string()]);
        assert_eq!(report.status, "clean");
        assert_eq!(report.has_conflicts, Some(false));
        assert!(report.verified);

        let targets = ["feat/a".to_string(), folder];
        let mut found = make_verified_plan_report("base", &[&["feat/a"]], Vec::new(), Vec::new());
        found.status = "conflicts".to_string();
        found.has_conflicts = Some(true);
        not_clean_when_folders_went_unmerged(repo, &targets, &mut found);
        assert_eq!(found.status, "conflicts");
        assert_eq!(found.has_conflicts, Some(true));
    }

    #[cfg(unix)]
    #[test]
    fn plan_merge_queue_report_falls_back_to_cli_and_detects_new_file_ast_delta_conflict() {
        let dir = seed_indexed_repo_with_caller_callee_csr();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "main"]);

        // Two lanes introducing a conflicting new file / symbol AST delta.
        let lane_a_oid = make_branch_commit(
            repo,
            "feat/new-a",
            "src/new_mod.rs",
            "pub fn shared_new() -> i32 { 1 }\n",
            &base,
        );
        let lane_b_oid = make_branch_commit(
            repo,
            "feat/new-b",
            "src/new_mod.rs",
            "pub fn shared_new() -> i32 { 2 }\n",
            &base,
        );
        git(repo, &["checkout", "-q", "main"]);

        let conflict_report = make_verified_plan_report(
            &base,
            &[&[lane_a_oid.as_str()], &[lane_b_oid.as_str()]],
            vec![devmap_query::MergeQueueConflictEdge {
                target_a: lane_a_oid.clone(),
                target_b: lane_b_oid.clone(),
                relation: "same_csr_node".to_string(),
                direct_symbol_overlap: 1,
                path_add_add_collisions: 1,
                caller_callee_links: 0,
                git_merge_tree_conflict: true,
                direct_symbols: vec![devmap_query::SemanticSymbolRef {
                    file_path: "src/new_mod.rs".to_string(),
                    qualified_name: "src/new_mod.rs::shared_new".to_string(),
                }],
                added_path_collisions: vec!["src/new_mod.rs".to_string()],
                caller_callee_edges: Vec::new(),
                merge_tree_paths: vec!["src/new_mod.rs".to_string()],
                dependency_direction: None,
                cycle_break_edge: false,
            }],
            Vec::new(),
        );
        let report_json = serde_json::to_string(&conflict_report).unwrap();
        let bin_dir = tempfile::tempdir().unwrap();
        let mock_bin = write_mock_devmap_cli(bin_dir.path(), &report_json, 1);
        let _ep = crate::devmap::serve::bind_test_endpoint_for_worker(
            bin_dir
                .path()
                .join("missing.sock")
                .to_string_lossy()
                .into_owned(),
        );
        let _bin = crate::devmap::cli::bind_test_binary_for_worker(
            mock_bin.to_string_lossy().into_owned(),
        );

        let report = plan_merge_queue_report(
            &repo.to_string_lossy(),
            Some("main"),
            &[lane_a_oid.clone(), lane_b_oid.clone()],
            Vec::new(),
            Some(2_000),
        )
        .expect("CLI fallback report");
        assert!(report.verified);
        assert_eq!(report.status, "conflicts");
        assert_eq!(report.has_conflicts, Some(true));
        assert_eq!(report.conflict_matrix.len(), 1);
        assert_eq!(
            report.conflict_matrix[0].direct_symbols,
            vec![devmap_query::SemanticSymbolRef {
                file_path: "src/new_mod.rs".to_string(),
                qualified_name: "src/new_mod.rs::shared_new".to_string(),
            }]
        );
        assert_eq!(report.compatible_batches.len(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn unavailable_daemon_and_cli_degrade_to_fifo_without_fabricating_hard_conflicts() {
        let dir = seed_indexed_repo_with_caller_callee_csr();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "main"]);
        let a_oid = make_branch_commit(
            repo,
            "feat/a",
            "src/caller.rs",
            "// a\npub fn probe_caller() -> i32 { crate::callee::probe_callee() }\n",
            &base,
        );
        let b_oid = make_branch_commit(
            repo,
            "feat/b",
            "src/callee.rs",
            "pub fn probe_callee() -> i32 { 42 }\n",
            &base,
        );
        git(repo, &["checkout", "-q", "main"]);

        let missing_dir = tempfile::tempdir().unwrap();
        let _ep = crate::devmap::serve::bind_test_endpoint_for_worker(
            missing_dir
                .path()
                .join("missing.sock")
                .to_string_lossy()
                .into_owned(),
        );
        let _bin = crate::devmap::cli::bind_test_binary_for_worker(
            missing_dir
                .path()
                .join("no-such-devmap")
                .to_string_lossy()
                .into_owned(),
        );

        let report = plan_merge_queue_report(
            &repo.to_string_lossy(),
            Some("main"),
            &[a_oid.clone(), b_oid.clone()],
            Vec::new(),
            Some(1_000),
        )
        .expect("degraded report");
        assert!(!report.verified);
        assert_eq!(report.status, "degraded");
        assert!(report.has_conflicts.is_none());
        assert!(report.conflict_matrix.is_empty());
        let reason = report.degraded_reason.as_deref().unwrap_or_default();
        assert!(
            reason.contains("AST parsing is disabled"),
            "unexpected degraded_reason: {reason}"
        );

        let batch: Vec<Arc<QueueEntry>> = [("feat/a", &a_oid), ("feat/b", &b_oid)]
            .into_iter()
            .enumerate()
            .map(|(i, (branch, oid))| {
                Arc::new(QueueEntry {
                    id: (i + 1) as u64,
                    req: LandRequest::new(repo, branch, "main", oid),
                    enqueued: Instant::now(),
                    state: Mutex::new(EntryState::Queued),
                    outcome: Mutex::new(None),
                    plan_meta: Mutex::new(LandPlanMeta::default()),
                    done_cv: Condvar::new(),
                })
            })
            .collect();
        let planned = plan_remaining_lanes(repo, &base, &batch, &[0, 1], &[], 1_000);
        assert!(!planned.plan_applied);
        assert_eq!(planned.groups, vec![vec![0, 1]]);
        assert!(planned.degraded_reason.is_some());
    }

    #[cfg(all(unix, feature = "research-speculative-train"))]
    #[test]
    fn speculative_slot_stays_active_for_single_batch_ast_verified_caller_callee_edits() {
        let dir = seed_indexed_repo_with_caller_callee_csr();
        let repo = dir.path();
        let base = git(repo, &["rev-parse", "main"]);

        let caller_oid = make_branch_commit(
            repo,
            "feat/caller-comment",
            "src/caller.rs",
            "// comment edit\npub fn probe_caller() -> i32 { crate::callee::probe_callee() }\n",
            &base,
        );
        let callee_oid = make_branch_commit(
            repo,
            "feat/callee-body",
            "src/callee.rs",
            "pub fn probe_callee() -> i32 { 42 }\n",
            &base,
        );
        git(repo, &["checkout", "-q", "main"]);

        let single_batch_report = make_verified_plan_report(
            &base,
            &[&[caller_oid.as_str(), callee_oid.as_str()]],
            Vec::new(),
            Vec::new(),
        );
        let bin_dir = tempfile::tempdir().unwrap();
        let mock_bin = write_mock_devmap_cli(
            bin_dir.path(),
            &serde_json::to_string(&single_batch_report).unwrap(),
            0,
        );
        let _ep = crate::devmap::serve::bind_test_endpoint_for_worker(
            bin_dir
                .path()
                .join("missing.sock")
                .to_string_lossy()
                .into_owned(),
        );
        let _bin = crate::devmap::cli::bind_test_binary_for_worker(
            mock_bin.to_string_lossy().into_owned(),
        );

        let verify_calls = Arc::new(AtomicUsize::new(0));
        let verify_calls_clone = Arc::clone(&verify_calls);
        let reg = LandQueueRegistry::with_verifier(
            LandQueueConfig {
                window: Duration::from_millis(1),
                speculative_train_enabled: true,
                ..Default::default()
            },
            Arc::new(move |_repo: &Path, _candidate: &str| {
                verify_calls_clone.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }),
        );

        let lane = Arc::new(Lane {
            key: LaneKey {
                repo_common_dir: repo.join(".git"),
                target_branch: "main".to_string(),
            },
            queue: Mutex::new(VecDeque::new()),
            cv: Condvar::new(),
            max_size: Mutex::new(8),
            conflict_cache: Mutex::new(ConflictVerdictCache::new()),
            active_speculation: Mutex::new(ActiveSpeculationState::default()),
        });
        {
            let mut q = lane.queue.lock().unwrap();
            let past = Instant::now() - Duration::from_secs(1);
            for (id, (branch, oid)) in [
                ("feat/caller-comment", &caller_oid),
                ("feat/callee-body", &callee_oid),
            ]
            .into_iter()
            .enumerate()
            {
                let mut req = app_request(repo, branch, "main", oid);
                req.verify_in_scratch = true;
                q.push_back(Arc::new(QueueEntry {
                    id: (id + 1) as u64,
                    req,
                    enqueued: past,
                    state: Mutex::new(EntryState::Queued),
                    outcome: Mutex::new(None),
                    plan_meta: Mutex::new(LandPlanMeta::default()),
                    done_cv: Condvar::new(),
                }));
            }
        }

        let stop_flag = AtomicBool::new(false);
        let prepared = reg
            .run_speculative_slot(&lane, &base, 1, &stop_flag)
            .expect("speculative slot outcome");
        assert!(
            !matches!(
                prepared.prepared,
                SpeculativePrepOutcome::NeedsFullExecution(_)
            ),
            "parallel-safe AST-verified batch must keep speculative merge-train active"
        );
        assert!(
            verify_calls.load(Ordering::SeqCst) >= 1,
            "speculative slot should pre-verify the compatible batch"
        );
    }
}
