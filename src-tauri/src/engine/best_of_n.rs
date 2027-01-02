// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Deterministic Best-of-N Worktree Race Coordinator.
//!
//! Spawns `N` isolated candidate worktree lanes for a single prompt/task across
//! heterogeneous providers and models (`claude`, `codex`, `grok`, `agy`, or BYO
//! custom ACP/terminal launchers), tracks per-candidate verification signals
//! (`ci_local` verdict, diff size, duration, USD spend), computes a deterministic
//! comparison matrix, and promotes the selected winner while cleanly retiring
//! every losing candidate worktree and branch.

use crate::ci_local::{redefined_checks, run_ci_local_since, CiLocalReport};
use crate::engine::conflict_service::auto_resolved_note;
use crate::engine::diff_dedup::{
    cluster_diff_candidates, DedupCluster, DedupMatchKind, DiffCandidate, DEFAULT_TYPE3_THRESHOLD,
};
use crate::engine::git_cli::{
    git_captured_quarantined, git_text, resolve_git_common_dir, validate_repo,
};
use crate::engine::git_reader::{CommitFileChange, CompareFiles, DiffPayload};
use crate::engine::git_writer::{
    is_full_oid, record_commit_session_note, validate_ref_name, CommitSessionContext, GitWriter,
};
use crate::engine::index_notes::{index_notes, named};
use crate::engine::land_queue::{global_land_queue, harness_policy_gate, LandError, LandRequest};
use crate::engine::lane_hooks::{
    edit_refusal, index_write_refusal, program_refusal, unattended_hooks,
};
use crate::engine::object_quarantine::ObjectQuarantine;
use crate::engine::post_land_restack::joined;
use crate::engine::process::{BoundedRun, DEFAULT_TIMEOUT};
use crate::engine::retired_lane::{
    retire_lane, save_and_remove_worktree, save_branch_tip, save_deleted_tip, saved_lane,
    LaneToSave, RetiredLane,
};
use crate::engine::worktree::{
    add_worktree_extended, user_changed_paths, user_changed_paths_before_removal,
    MergeTeardownResult, WorktreeRemoval,
};
use crate::harness::GateArgv;
use crate::harness::HostRoute;
use crate::ipc_error::CommandError;
#[cfg(feature = "gui")]
use crate::ipc_error::IpcError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(feature = "research-patch-fusion")]
use crate::engine::research_patch_fusion::quarantine::{
    merge_trees_in_shared_quarantine, resolve_tree_oid,
};
#[cfg(feature = "research-patch-fusion")]
use crate::engine::research_patch_fusion::{
    fuse_candidates, materialize_fused_atoms_quarantined, require_runtime_flag,
    run_cross_verification, CandidateEvidence, CandidatePatch, CrossCandidateVerifier,
    DualExecutionMatrix, FusionConfig, FusionOutcome, FusionPlan, ScratchWorktreeGuard,
    TrustPolicy,
};

/// Minimum candidate lanes required for a Best-of-N race.
pub const MIN_RACE_CANDIDATES: usize = 2;
/// Maximum candidate lanes permitted in a single Best-of-N race.
pub const MAX_RACE_CANDIDATES: usize = 8;
/// Maximum uncommitted files auto-snapshotted on winner promotion before failing closed.
const MAX_AUTO_SNAPSHOT_FILES: usize = 500;
/// Tauri event name emitted whenever a Best-of-N race or candidate changes state.
pub const BEST_OF_N_UPDATED_EVENT: &str = "best-of-n-updated";
/// Default wall-clock timeout per candidate agent run (15 minutes).
pub const DEFAULT_CANDIDATE_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// How long promoting or cancelling waits for a race's agents to end. More than a
/// Mavi session takes at most: 3 seconds until it is killed, and 1.5 until its
/// output is read.
const AGENT_END_LIMIT: Duration = Duration::from_secs(10);

static RACE_SEQ: AtomicU64 = AtomicU64::new(1);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn sanitize_slug(raw: &str, fallback: &str) -> String {
    let mut out = String::new();
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if (ch == '-' || ch == '_' || ch == ' ') && !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
        if out.len() >= 32 {
            break;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

/// Candidate specification supplied to start a Best-of-N race (matches Wave-3
/// IPC wire shape).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BestOfNCandidateSpec {
    pub label: String,
    pub provider: String,
    #[serde(default)]
    pub model: Option<String>,
}

/// Lifecycle status of one candidate lane.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CandidateStatus {
    #[default]
    Provisioned,
    Running,
    Verifying,
    Completed,
    Failed,
    Promoted,
    Retired,
}

impl CandidateStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Provisioned => "provisioned",
            Self::Running => "running",
            Self::Verifying => "verifying",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Promoted => "promoted",
            Self::Retired => "retired",
        }
    }
}

/// Lifecycle status of an entire Best-of-N race.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RaceStatus {
    #[default]
    Running,
    ReadyForSelection,
    Promoted,
    Cancelled,
}

impl RaceStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::ReadyForSelection => "ready_for_selection",
            Self::Promoted => "promoted",
            Self::Cancelled => "cancelled",
        }
    }
}

/// Condensed `ci_local` verification summary for one candidate lane.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CiVerdictSummary {
    pub passed: usize,
    pub failed: usize,
    pub skipped: usize,
    /// Every step that ran passed. Read with [`Self::narrowed`]: the tests may
    /// have been only a part of the suite.
    pub all_passed: bool,
    /// Only the tests the changes reach were run, not the whole suite.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub narrowed: bool,
    pub duration_ms: u64,
    pub summary: String,
    /// Why this run is no verdict: the candidate changes what its check runs.
    /// `all_passed` is then false whatever the steps said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_checks: Option<String>,
}

impl CiVerdictSummary {
    pub fn from_report(report: &CiLocalReport) -> Self {
        let all_passed = report.failed == 0 && report.passed > 0;
        let narrowed = report.test_scope.is_narrowed();
        let summary = if all_passed && narrowed {
            format!("{} passed (0 failed, affected tests only)", report.passed)
        } else if all_passed {
            format!("{} passed (0 failed)", report.passed)
        } else if report.failed > 0 {
            format!("{} failed, {} passed", report.failed, report.passed)
        } else {
            "no CI steps ran".to_string()
        };
        Self {
            passed: report.passed,
            failed: report.failed,
            skipped: report.skipped,
            all_passed,
            narrowed,
            duration_ms: report.total_duration_ms,
            summary,
            own_checks: None,
        }
    }

    /// Withholds the verdict of a run over checks the candidate chose.
    fn judge_checks(&mut self, lane: &str, base: &str, branch: &str) {
        let why = match redefined_checks(Path::new(lane), base, None) {
            Ok(files) if files.is_empty() => return,
            Ok(files) => format!("it changes what its check runs ({})", files.join(", ")),
            Err(e) => format!("what it changes in its checks couldn't be read ({e})"),
        };
        let why = format!(
            "Not verified: {why}. Promote is refused; to take it, read the change and merge {branch} yourself."
        );
        self.all_passed = false;
        self.summary = format!("{}. {why}", self.summary);
        self.own_checks = Some(why);
    }
}

/// Diff size metrics relative to the race's base commit.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiffMetrics {
    pub files_changed: usize,
    pub insertions: usize,
    pub deletions: usize,
}

impl DiffMetrics {
    pub fn total_churn(&self) -> usize {
        self.insertions.saturating_add(self.deletions)
    }
}

/// Collected verification and cost signals for a candidate lane.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CandidateMetrics {
    pub ci: Option<CiVerdictSummary>,
    pub diff: DiffMetrics,
    #[serde(default)]
    pub dirty_files: usize,
    /// The lane's files could not be looked at, or not all of them, so
    /// `dirty_files` may be too low. Records from before this read as `false`.
    #[serde(default)]
    pub dirty_unknown: bool,
    pub duration_ms: u64,
    pub cost_usd: f64,
}

/// Deterministic verification score computed from [`CandidateMetrics`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CandidateScore {
    pub composite_score: f64,
    pub ci_passed: Option<bool>,
    pub rationale: String,
}

/// Deterministically scores a candidate from its CI verdict, diff size,
/// duration, and USD cost.
///
/// Tiering:
/// - `ci.all_passed == true`: base +1000.0 (always outranks failed/unverified)
/// - the same with `ci.narrowed`: base +800.0, below any full pass. It still
///   counts as passed, so it can still be promoted
/// - `ci == None` (unverified): base +200.0
/// - `ci.all_passed == false`: base +0.0 minus 100.0 per failed step
/// - Tie-breakers (bounded penalties so they never overturn CI status):
///   - diff churn penalty: `min(diff.total_churn() as f64 * 0.05, 100.0)`
///   - cost penalty: `min(cost_usd * 20.0, 50.0)`
///   - duration penalty: `min((duration_ms as f64 / 60_000.0) * 2.0, 25.0)`
pub fn score_candidate(metrics: &CandidateMetrics) -> CandidateScore {
    let (base, ci_passed, verdict_label) = match &metrics.ci {
        Some(ci) if ci.own_checks.is_some() => (200.0, None, "own_checks"),
        Some(ci) if ci.all_passed && ci.narrowed => (800.0, Some(true), "ci_passed_affected"),
        Some(ci) if ci.all_passed => (1000.0, Some(true), "ci_passed"),
        Some(ci) => (-(ci.failed as f64 * 100.0), Some(false), "ci_failed"),
        None => (200.0, None, "ci_pending"),
    };
    let churn_penalty = (metrics.diff.total_churn() as f64 * 0.05).min(100.0);
    let cost_penalty = (metrics.cost_usd.max(0.0) * 20.0).min(50.0);
    let duration_penalty = ((metrics.duration_ms as f64 / 60_000.0) * 2.0).min(25.0);
    let raw = base - churn_penalty - cost_penalty - duration_penalty;
    // Round to 3 decimals for deterministic display and comparison.
    let composite_score = (raw * 1000.0).round() / 1000.0;

    let rationale = format!(
        "{verdict_label}; files={}, churn={}, duration_ms={}, cost_usd={:.4}",
        metrics.diff.files_changed,
        metrics.diff.total_churn(),
        metrics.duration_ms,
        metrics.cost_usd
    );

    CandidateScore {
        composite_score,
        ci_passed,
        rationale,
    }
}

/// One isolated candidate worktree lane within a Best-of-N race.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CandidateLane {
    pub id: String,
    pub label: String,
    pub provider: String,
    pub model: Option<String>,
    pub branch: String,
    pub worktree_path: String,
    pub base_oid: String,
    pub status: CandidateStatus,
    pub metrics: CandidateMetrics,
    pub score: CandidateScore,
    pub error: Option<String>,
    /// Why its Claude Code agent was not given the permission to edit its
    /// worktree without asking.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edits_withheld: Option<String>,
    /// Refs that keep the lane's work after it was retired, oldest first.
    #[serde(default)]
    pub saved_refs: Vec<String>,
    /// Uncommitted and untracked files those refs hold.
    #[serde(default)]
    pub saved_files: usize,
    /// Commits that lost their branch and could not be saved yet. The lane is
    /// not retired before they are.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unsaved_commits: Vec<String>,
}

/// One ranked row in a [`ComparisonMatrix`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ComparisonRow {
    pub rank: usize,
    pub candidate_id: String,
    pub label: String,
    pub provider: String,
    pub model: Option<String>,
    pub branch: String,
    pub status: CandidateStatus,
    pub ci_passed: Option<bool>,
    pub ci_summary: String,
    /// See [`CiVerdictSummary::narrowed`].
    #[serde(default)]
    pub ci_narrowed: bool,
    /// See [`CiVerdictSummary::own_checks`].
    #[serde(default)]
    pub own_checks: Option<String>,
    /// See [`CandidateLane::edits_withheld`].
    #[serde(default)]
    pub edits_withheld: Option<String>,
    pub files_changed: usize,
    pub insertions: usize,
    pub deletions: usize,
    #[serde(default)]
    pub dirty_files: usize,
    /// The lane's files could not be looked at, or not all of them, so
    /// `dirty_files` may be too low.
    #[serde(default)]
    pub dirty_unknown: bool,
    pub duration_ms: u64,
    pub cost_usd: f64,
    pub score: f64,
    pub rationale: String,
    /// Canonical candidate id when this lane matches another candidate via
    /// Stage-1 `patch_id` or Stage-2 AST deduplication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duplicate_of: Option<String>,
    /// Match kind classifying the relationship to `duplicate_of`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duplicate_match_kind: Option<DedupMatchKind>,
}

/// Structured comparison matrix across all candidate lanes of a race.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ComparisonMatrix {
    pub race_id: String,
    pub title: String,
    pub prompt: String,
    pub recommended_winner_id: Option<String>,
    pub tie_break_rule: String,
    pub rows: Vec<ComparisonRow>,
    /// Local deterministic (`PatchId`, `Type1Exact`) and advisory
    /// (`Type2Structural`, `Type3NearClone`) duplicate clusters across candidates.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub duplicate_clusters: Vec<DedupCluster>,
}

/// Full state of a Best-of-N race.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BestOfNRace {
    pub id: String,
    pub repo_path: String,
    pub title: String,
    pub prompt: String,
    pub base_branch: String,
    pub base_oid: String,
    pub created_at: String,
    pub created_at_ms: u64,
    pub status: RaceStatus,
    pub winner_id: Option<String>,
    pub candidates: Vec<CandidateLane>,
}

/// Outcome of retiring one losing candidate worktree and branch.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RetiredCandidateOutcome {
    pub candidate_id: String,
    pub branch: String,
    pub worktree_path: String,
    pub worktree_removed: bool,
    pub branch_deleted: bool,
    pub error: Option<String>,
    /// Refs that keep the lane's work, oldest first. Empty when the lane had
    /// nothing beyond the race's base commit, or when saving failed.
    #[serde(default)]
    pub saved_refs: Vec<String>,
    /// Uncommitted and untracked files those refs hold.
    #[serde(default)]
    pub saved_files: usize,
    /// For the race's record; `error` says it to the person.
    #[serde(skip)]
    pub unsaved_commit: Option<String>,
}

/// Full result of promoting a race winner and retiring losing lanes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PromotionReport {
    pub race_id: String,
    pub winner_id: String,
    pub winner_branch: String,
    pub target_branch: String,
    pub merge: MergeTeardownResult,
    pub retired: Vec<RetiredCandidateOutcome>,
}

/// IPC response returned by [`cmd_best_of_n_promote`], pairing the updated
/// race view with the full [`PromotionReport`] (`commits_merged`, teardown
/// status, and any `removal_error`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BestOfNPromoteResponse {
    pub race: BestOfNRaceView,
    pub report: PromotionReport,
}

/// IPC view matching Wave-3 frontend contract (`BestOfNCandidateResult`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BestOfNCandidateResult {
    pub id: String,
    pub label: String,
    pub provider: String,
    pub model: Option<String>,
    pub branch: String,
    pub worktree_path: String,
    pub status: String,
    pub ci_passed: Option<bool>,
    /// See [`CiVerdictSummary::narrowed`].
    #[serde(default)]
    pub ci_narrowed: bool,
    /// See [`CiVerdictSummary::own_checks`].
    #[serde(default)]
    pub own_checks: Option<String>,
    /// See [`CandidateLane::edits_withheld`].
    #[serde(default)]
    pub edits_withheld: Option<String>,
    pub files_changed: usize,
    pub insertions: usize,
    pub deletions: usize,
    #[serde(default)]
    pub dirty_files: usize,
    /// See [`CandidateMetrics::dirty_unknown`].
    #[serde(default)]
    pub dirty_unknown: bool,
    pub duration_ms: u64,
    pub cost_usd: f64,
    pub score: f64,
    #[serde(default)]
    pub saved_refs: Vec<String>,
    #[serde(default)]
    pub saved_files: usize,
}

/// IPC view matching Wave-3 frontend contract (`BestOfNRaceView`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BestOfNRaceView {
    pub id: String,
    pub repo_path: String,
    pub base_oid: String,
    pub title: String,
    pub prompt: String,
    pub status: String,
    pub winner_id: Option<String>,
    pub created_at: String,
    pub candidates: Vec<BestOfNCandidateResult>,
}

impl BestOfNRace {
    pub fn to_view(&self) -> BestOfNRaceView {
        BestOfNRaceView {
            id: self.id.clone(),
            repo_path: self.repo_path.clone(),
            base_oid: self.base_oid.clone(),
            title: self.title.clone(),
            prompt: self.prompt.clone(),
            status: self.status.as_str().to_string(),
            winner_id: self.winner_id.clone(),
            created_at: self.created_at.clone(),
            candidates: self
                .candidates
                .iter()
                .map(|c| BestOfNCandidateResult {
                    id: c.id.clone(),
                    label: c.label.clone(),
                    provider: c.provider.clone(),
                    model: c.model.clone(),
                    branch: c.branch.clone(),
                    worktree_path: c.worktree_path.clone(),
                    status: c.status.as_str().to_string(),
                    ci_passed: c.score.ci_passed,
                    ci_narrowed: c.metrics.ci.as_ref().is_some_and(|ci| ci.narrowed),
                    own_checks: c.metrics.ci.as_ref().and_then(|ci| ci.own_checks.clone()),
                    edits_withheld: c.edits_withheld.clone(),
                    files_changed: c.metrics.diff.files_changed,
                    insertions: c.metrics.diff.insertions,
                    deletions: c.metrics.diff.deletions,
                    dirty_files: c.metrics.dirty_files,
                    dirty_unknown: c.metrics.dirty_unknown,
                    duration_ms: c.metrics.duration_ms,
                    cost_usd: c.metrics.cost_usd,
                    score: c.score.composite_score,
                    saved_refs: c.saved_refs.clone(),
                    saved_files: c.saved_files,
                })
                .collect(),
        }
    }
}

/// Request handed to a [`CandidateLauncher`] to start one candidate agent
/// session inside its isolated worktree.
#[derive(Debug, Clone)]
pub struct CandidateLaunchRequest {
    pub race_id: String,
    pub candidate_id: String,
    pub repo_path: String,
    pub worktree_path: String,
    pub provider: String,
    pub model: Option<String>,
    pub prompt: String,
    /// Proof that the race this candidate belongs to was consented to.
    pub consent: CandidateConsent,
}

/// What only a person does with a Best-of-N race, in the app. The agent-facing
/// surfaces (MCP, the daemon's RPC, `wl best-of-n`) list and compare races and
/// refuse every one of these.
pub const PERSON_ONLY_RACE_ACTIONS: [&str; 5] =
    ["start", "verify", "promote", "cancel", "record_run"];

/// The refusal for `action`, or `None` when it is not a
/// [`PERSON_ONLY_RACE_ACTIONS`] entry. It takes no arguments of the call on
/// purpose: nothing a caller sends, a consent field included, changes it.
pub fn person_only_race_refusal(action: &str) -> Option<String> {
    PERSON_ONLY_RACE_ACTIONS.contains(&action).then(|| {
        format!(
            "Best-of-N `{action}` is refused here: a person starts and decides races in Waylode, \
             under Tasks > Campaigns & Races. Only listing and comparing races is available."
        )
    })
}

/// The user's explicit consent to one Best-of-N race.
///
/// Every candidate agent in a race runs in Mavi's `"preapproved"` mode, so a
/// race may start only after the person acknowledges that for this race. One
/// consent starts one race: it is neither `Clone` nor `Copy`, and the race
/// entry points take it by value. The local command gate still applies to
/// Claude Code candidates; it does not cover Codex.
#[derive(Debug)]
pub struct RaceConsent {
    _private: (),
}

impl RaceConsent {
    /// Accepts only an explicit `Some(true)` acknowledgement from the surface
    /// that starts the race; a missing or `false` acknowledgement is refused
    /// before any worktree is provisioned or any candidate is launched.
    pub fn from_acknowledgement(acknowledged: Option<bool>) -> Result<Self, CommandError> {
        if acknowledged == Some(true) {
            Ok(Self { _private: () })
        } else {
            Err(CommandError::plain(
                "A Best-of-N race runs every candidate agent in preapproved mode; confirm this race explicitly to start it.",
            ))
        }
    }
}

/// Per-candidate proof, derived from a [`RaceConsent`], that its race was
/// consented to. Only this module can make one, so a preapproved Best-of-N
/// Mavi start cannot be built without a consented race.
#[derive(Debug, Clone)]
pub struct CandidateConsent(());

/// How a race's candidates are launched, with the consent that allows it.
pub struct RaceLaunch<'a> {
    pub launcher: &'a dyn CandidateLauncher,
    pub consent: RaceConsent,
    /// Who asked, for the lanes a failed start takes back.
    pub(crate) route: HostRoute,
}

/// Outcome reported when a launched candidate agent finishes execution.
#[derive(Debug, Clone)]
pub struct CandidateRunOutcome {
    pub duration_ms: u64,
    pub cost_usd: f64,
    pub error: Option<String>,
}

/// Called once with a launched candidate's outcome when its agent finishes.
pub type OnCandidateComplete = Box<dyn FnOnce(CandidateRunOutcome) + Send + 'static>;

/// Waits up to the given time until everything a candidate's agent started has
/// ended. `Err` says what still runs, or that it could not be told.
pub type AgentEnded = Arc<dyn Fn(Duration) -> Result<(), String> + Send + Sync>;

/// Handle to a live candidate agent session so cancellation or promotion can
/// terminate it cleanly.
pub struct ActiveCandidateHandle {
    pub session_id: Option<String>,
    ended: Option<AgentEnded>,
    stop: Option<Box<dyn FnOnce() + Send>>,
    cancel_watchdog: Option<mpsc::Sender<()>>,
}

impl ActiveCandidateHandle {
    pub fn new(session_id: Option<String>, stop: impl FnOnce() + Send + 'static) -> Self {
        Self {
            session_id,
            ended: None,
            stop: Some(Box::new(stop)),
            cancel_watchdog: None,
        }
    }

    /// For an agent that can still run when `stop` returns. A lane is taken away
    /// only after `ended` said that nothing of it is left. Without this, `stop`
    /// must not return before that.
    #[must_use]
    pub fn with_ended(
        mut self,
        ended: impl Fn(Duration) -> Result<(), String> + Send + Sync + 'static,
    ) -> Self {
        self.ended = Some(Arc::new(ended));
        self
    }

    fn attach_watchdog_cancel(&mut self, cancel_tx: mpsc::Sender<()>) {
        self.cancel_watchdog = Some(cancel_tx);
    }

    pub fn terminate(mut self) {
        if let Some(cancel) = self.cancel_watchdog.take() {
            let _ = cancel.send(());
        }
        if let Some(stop) = self.stop.take() {
            stop();
        }
    }
}

impl Drop for ActiveCandidateHandle {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel_watchdog.take() {
            let _ = cancel.send(());
        }
    }
}

/// Abstraction over Waylode's terminal/agent launcher path so production GUI
/// builds spawn real PTY agent sessions while tests inject deterministic local
/// mock launchers without live LLM API keys.
pub trait CandidateLauncher: Send + Sync {
    fn launch(
        &self,
        req: CandidateLaunchRequest,
        on_complete: OnCandidateComplete,
    ) -> Result<ActiveCandidateHandle, CommandError>;
}

#[derive(Clone)]
enum CoordinatorRef {
    Arc(Arc<BestOfNCoordinator>),
    Static(&'static BestOfNCoordinator),
}

impl CoordinatorRef {
    fn as_ref(&self) -> &BestOfNCoordinator {
        match self {
            Self::Arc(arc) => arc.as_ref(),
            Self::Static(coord) => coord,
        }
    }
}

/// Payload emitted on [`BEST_OF_N_UPDATED_EVENT`] whenever persisted race state
/// transitions so the frontend updates without manual polling.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BestOfNUpdatedEvent {
    pub repo_path: String,
    pub race: BestOfNRaceView,
}

/// Callback invoked whenever persisted Best-of-N race state changes.
pub type RaceUpdateEmitter = Arc<dyn Fn(BestOfNUpdatedEvent) + Send + Sync>;

/// Coordinates Best-of-N candidate worktree races with durable per-repository
/// JSON persistence under `<git-common-dir>/gitpulse/races/<race_id>.json`.
pub struct BestOfNCoordinator {
    races: Mutex<BTreeMap<String, BestOfNRace>>,
    hydrated_repos: Mutex<HashSet<PathBuf>>,
    active_sessions: Mutex<BTreeMap<(String, String), ActiveCandidateHandle>>,
    /// How to tell that a candidate's agent has ended. Kept after its handle is
    /// gone, since a finished or timed out agent can still be ending.
    agents_ended: Mutex<BTreeMap<(String, String), AgentEnded>>,
    on_race_updated: Mutex<Option<RaceUpdateEmitter>>,
    candidate_timeout_ms: AtomicU64,
    agent_end_limit: Duration,
}

impl Default for BestOfNCoordinator {
    fn default() -> Self {
        Self {
            races: Mutex::new(BTreeMap::new()),
            hydrated_repos: Mutex::new(HashSet::new()),
            active_sessions: Mutex::new(BTreeMap::new()),
            agents_ended: Mutex::new(BTreeMap::new()),
            on_race_updated: Mutex::new(None),
            candidate_timeout_ms: AtomicU64::new(DEFAULT_CANDIDATE_TIMEOUT.as_millis() as u64),
            agent_end_limit: AGENT_END_LIMIT,
        }
    }
}

/// Summary of repository hydration and `.gitpulse/races/` worktree reconciliation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReconcileRacesReport {
    pub loaded_races: usize,
    pub stale_candidates_marked: usize,
    pub recovered_orphan_races: usize,
    pub cleaned_empty_dirs: usize,
}

#[cfg(feature = "research-patch-fusion")]
/// Which materialization path Study 007b fusion executed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FusionMaterializationPath {
    /// Non-conflicting multi-commit fusion via `ObjectQuarantine::open_stream`
    /// (`git merge-tree --stdin --write-tree`) that passed detached scratch
    /// verification (or matched the top single candidate).
    MergeTreeStreamFastPath,
    /// Non-conflicting multi-commit fusion via `ObjectQuarantine::open_stream`
    /// whose fused tree differs from the top single candidate, but was not
    /// scratch-verified because no explicitly trusted [`TrustPolicy`] and
    /// verifier callback were supplied.
    MergeTreeStreamFastPathUnverified,
    /// Fallback atom-level index synthesis via `materialize_fused_atoms_quarantined`
    /// after `merge-tree` reported hunk conflicts resolved by ECF.
    AtomIndexFallback,
    /// Single candidate fallback (fewer than two viable trusted candidates,
    /// failed post-fusion scratch verification, or unresolvable conflict).
    SingleCandidateFallback,
}

#[cfg(feature = "research-patch-fusion")]
/// Structured reason why a candidate lane was excluded before patch fusion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FusionCandidateSkipReason {
    /// Candidate lane was retired and must not re-enter fusion.
    Retired,
    /// Candidate lane is in `CandidateStatus::Failed`.
    Failed,
    /// Candidate modified its own verification checks (`own_checks.is_some()`).
    OwnChecks,
    /// Candidate ran CI verification and `all_passed` was `false`.
    VerificationFailed,
}

#[cfg(feature = "research-patch-fusion")]
/// Record of one candidate lane excluded by the shared trust filter prior to fusion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedFusionCandidate {
    pub candidate_id: String,
    pub reason: FusionCandidateSkipReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[cfg(feature = "research-patch-fusion")]
/// Evaluation telemetry produced by opt-in Study 007b race fusion.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RaceFusionEvaluation {
    pub race_id: String,
    pub base_oid: String,
    pub candidate_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_candidates: Vec<SkippedFusionCandidate>,
    pub materialization_path: FusionMaterializationPath,
    pub fused_tree_oid: Option<String>,
    pub top_single_candidate_id: Option<String>,
    pub top_single_tree_oid: Option<String>,
    pub fused_differs_from_top_single: bool,
    pub merge_tree_steps: usize,
    pub merge_tree_conflict_paths: Vec<String>,
    pub ecf_plan: Option<FusionPlan>,
    #[serde(default)]
    pub fast_path_verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast_path_verification_error: Option<String>,
    pub cross_verification_triggered: bool,
    pub cross_verification: Option<DualExecutionMatrix>,
    pub fast_path_elapsed_ms: u64,
    pub fallback_elapsed_ms: u64,
    pub total_elapsed_ms: u64,
}

impl BestOfNCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Configures the per-candidate wall-clock timeout enforced on launched runs.
    pub fn with_candidate_timeout(self, timeout: Duration) -> Self {
        self.set_candidate_timeout(timeout);
        self
    }

    /// Updates the per-candidate wall-clock timeout enforced on newly launched runs.
    pub fn set_candidate_timeout(&self, timeout: Duration) {
        self.candidate_timeout_ms
            .store(timeout.as_millis() as u64, Ordering::Relaxed);
    }

    /// Returns the configured per-candidate wall-clock timeout.
    pub fn candidate_timeout(&self) -> Duration {
        Duration::from_millis(self.candidate_timeout_ms.load(Ordering::Relaxed))
    }

    /// Creates a coordinator with an injected race-update event emitter (used by
    /// headless unit tests and custom hosts).
    pub fn with_update_emitter(emitter: RaceUpdateEmitter) -> Self {
        let coordinator = Self::new();
        coordinator.set_update_emitter(emitter);
        coordinator
    }

    /// Installs or replaces the callback invoked after persisted race transitions.
    pub fn set_update_emitter(&self, emitter: RaceUpdateEmitter) {
        *self
            .on_race_updated
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(emitter);
    }

    /// Wires a Tauri [`tauri::AppHandle`] emitter into the coordinator once so
    /// asynchronous completion callbacks push [`BEST_OF_N_UPDATED_EVENT`] to the UI.
    #[cfg(feature = "gui")]
    pub(crate) fn ensure_tauri_emitter(&self, app: &tauri::AppHandle) {
        use tauri::Emitter;
        let mut guard = self
            .on_race_updated
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.is_none() {
            let app_handle = app.clone();
            *guard = Some(Arc::new(move |event: BestOfNUpdatedEvent| {
                let _ = app_handle.emit(BEST_OF_N_UPDATED_EVENT, &event);
            }));
        }
    }

    fn emit_race_updated(&self, race: &BestOfNRace) {
        let emitter = self
            .on_race_updated
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(emit) = emitter {
            emit(BestOfNUpdatedEvent {
                repo_path: race.repo_path.clone(),
                race: race.to_view(),
            });
        }
    }

    /// Creates a coordinator pre-hydrated from `<git-common-dir>/gitpulse/races/`
    /// for `repo_path` and reconciled against `.gitpulse/races/`.
    pub fn load_for_repo(repo_path: &str) -> Result<Self, CommandError> {
        let coordinator = Self::new();
        coordinator.hydrate_repo(repo_path)?;
        Ok(coordinator)
    }

    /// The races recorded for `repo_path`, read from disk now, for a process that
    /// owns none of them (the daemon). Unlike [`Self::load_for_repo`] it
    /// reconciles nothing, so it never writes over what the app is recording.
    pub fn read_recorded(repo_path: &str) -> Result<Self, CommandError> {
        let repo = validate_repo(repo_path)?;
        let races = load_persisted_races(&repo)?;
        let coordinator = Self::new();
        coordinator
            .races
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend(races.into_iter().map(|race| (race.id.clone(), race)));
        coordinator
            .hydrated_repos
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(repo);
        Ok(coordinator)
    }

    /// Hydrates persisted races for `repo_path` from
    /// `<git-common-dir>/gitpulse/races/*.json` and reconciles missing or
    /// orphaned `.gitpulse/races/` worktrees.
    pub fn hydrate_repo(&self, repo_path: &str) -> Result<ReconcileRacesReport, CommandError> {
        let repo = validate_repo(repo_path)?;
        let repo_canon = repo.to_string_lossy().into_owned();
        let mut persisted = load_persisted_races(&repo)?;
        let mut report = ReconcileRacesReport {
            loaded_races: persisted.len(),
            ..ReconcileRacesReport::default()
        };

        // Reconcile persisted races against on-disk candidate worktrees.
        let mut dirty_races: Vec<BestOfNRace> = Vec::new();
        for race in &mut persisted {
            advance_race_seq_from_id(&race.id);
            let mut modified = false;
            let active = matches!(
                race.status,
                RaceStatus::Running | RaceStatus::ReadyForSelection
            );
            if active {
                for cand in &mut race.candidates {
                    if matches!(
                        cand.status,
                        CandidateStatus::Promoted | CandidateStatus::Retired
                    ) {
                        continue;
                    }
                    let wt_exists = Path::new(&cand.worktree_path).is_dir();
                    if !wt_exists {
                        if cand.status != CandidateStatus::Failed || cand.error.is_none() {
                            cand.status = CandidateStatus::Failed;
                            cand.error = Some(
                                "Worktree directory is missing on disk; lane is stale.".to_string(),
                            );
                            report.stale_candidates_marked += 1;
                            modified = true;
                        }
                    } else if cand.status == CandidateStatus::Verifying {
                        // A previous verification was interrupted by restart.
                        cand.status = CandidateStatus::Provisioned;
                        modified = true;
                    }
                }
            } else {
                // Clean up empty leftover `.gitpulse/races/<race_id>` directory for
                // completed/cancelled races if present.
                let leftover = repo.join(".gitpulse").join("races").join(&race.id);
                if remove_dir_if_empty(&leftover) {
                    report.cleaned_empty_dirs += 1;
                }
            }
            if modified {
                dirty_races.push(race.clone());
            }
        }

        // Insert persisted races into memory without clobbering newer in-memory state.
        let tracked_ids: HashSet<String> = {
            let mut guard = self
                .races
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for race in persisted {
                guard.entry(race.id.clone()).or_insert(race);
            }
            guard
                .values()
                .filter(|r| Path::new(&r.repo_path) == repo.as_path())
                .map(|r| r.id.clone())
                .collect()
        };

        for race in &dirty_races {
            let _ = save_race(race);
        }

        // Reconcile `.gitpulse/races/` on disk so zero orphaned worktrees stay untracked.
        let races_worktree_root = repo.join(".gitpulse").join("races");
        if let Ok(entries) = std::fs::read_dir(&races_worktree_root) {
            for entry in entries.flatten() {
                let race_dir = entry.path();
                if !race_dir.is_dir() {
                    continue;
                }
                let Some(dir_name) = race_dir.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if tracked_ids.contains(dir_name) {
                    continue;
                }
                if remove_dir_if_empty(&race_dir) {
                    report.cleaned_empty_dirs += 1;
                    continue;
                }
                if let Some(recovered) =
                    recover_orphaned_race_dir(&repo, &repo_canon, dir_name, &race_dir)
                {
                    advance_race_seq_from_id(&recovered.id);
                    let _ = save_race(&recovered);
                    self.races
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .entry(recovered.id.clone())
                        .or_insert(recovered);
                    report.recovered_orphan_races += 1;
                }
            }
        }

        self.hydrated_repos
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(repo);
        Ok(report)
    }

    /// Gives the lanes of a moved worktree its new place, in memory and on
    /// disk. The races were read before the move ([`Self::hydrate_repo_if_needed`]),
    /// so none of them has seen its lane's folder missing.
    pub(crate) fn follow_moved_worktree(
        &self,
        moved: &crate::engine::worktree_move::Relocated,
    ) -> Result<(), CommandError> {
        let changed: Vec<BestOfNRace> = {
            let mut races = self
                .races
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            races
                .values_mut()
                .filter_map(|race| {
                    let mut hit = false;
                    for lane in &mut race.candidates {
                        hit |= moved.carry(&mut lane.worktree_path);
                    }
                    hit.then(|| race.clone())
                })
                .collect()
        };
        let mut saved = Ok(());
        for race in &changed {
            saved = saved.and(save_race(race).map(|_| ()));
            self.emit_race_updated(race);
        }
        saved
    }

    pub(crate) fn hydrate_repo_if_needed(&self, repo_path: &str) {
        let Ok(repo) = validate_repo(repo_path) else {
            return;
        };
        let already = self
            .hydrated_repos
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&repo);
        if !already {
            let _ = self.hydrate_repo(repo_path);
        }
    }

    /// Study 010 double-gated adaptive fan-out wrapper around [`Self::create_race`].
    ///
    /// Evaluates local repository complexity metrics (zero paid LLM/API calls),
    /// deterministically selects `recommended_n` candidates (`2..=8`) from `specs`,
    /// and delegates to [`Self::create_race`]. Refuses execution unless
    /// `WAYLODE_RESEARCH_TASK_ROUTING=1` is set.
    #[cfg(feature = "research-task-routing")]
    pub fn create_race_with_adaptive_fanout(
        &self,
        repo_path: &str,
        title: &str,
        prompt: &str,
        candidate_files: &[String],
        specs: &[BestOfNCandidateSpec],
        worktree_parent_dir: Option<&Path>,
    ) -> Result<
        (
            BestOfNRace,
            crate::engine::research_task_routing::RaceFanoutRecommendation,
        ),
        CommandError,
    > {
        let repo = validate_repo(repo_path)?;
        let store = crate::codeintel::open_local_indexed_store(&repo).ok();
        let csr = store
            .as_ref()
            .and_then(|s| s.open_latest_csr_sidecar().ok().flatten());
        let metrics = crate::engine::research_task_routing::collect_local_repo_metrics(
            &repo,
            candidate_files,
            prompt,
            csr.as_ref(),
            store.as_ref(),
        );
        let labels: Vec<String> = specs.iter().map(|s| s.label.clone()).collect();
        let rec =
            crate::engine::research_task_routing::recommend_best_of_n_fanout(&metrics, &labels)
                .map_err(|e| CommandError::plain(e.to_string()))?;
        let selected_specs: Vec<BestOfNCandidateSpec> = specs
            .iter()
            .filter(|s| rec.selected_labels.contains(&s.label))
            .take(rec.recommended_n)
            .cloned()
            .collect();
        let race = self.create_race(
            repo_path,
            title,
            prompt,
            &selected_specs,
            worktree_parent_dir,
        )?;
        Ok((race, rec))
    }

    /// Creates `N` isolated candidate worktrees stacked on the repository's
    /// current HEAD branch/commit.
    pub fn create_race(
        &self,
        repo_path: &str,
        title: &str,
        prompt: &str,
        specs: &[BestOfNCandidateSpec],
        worktree_parent_dir: Option<&Path>,
    ) -> Result<BestOfNRace, CommandError> {
        self.create_race_on(
            HostRoute::Unmarked,
            repo_path,
            title,
            prompt,
            specs,
            worktree_parent_dir,
        )
    }

    /// [`Self::create_race`] for a caller whose own commands may be marked: when a
    /// lane cannot be made, the ones made before it are taken back on `route`.
    fn create_race_on(
        &self,
        route: HostRoute,
        repo_path: &str,
        title: &str,
        prompt: &str,
        specs: &[BestOfNCandidateSpec],
        worktree_parent_dir: Option<&Path>,
    ) -> Result<BestOfNRace, CommandError> {
        let title = title.trim();
        let prompt = prompt.trim();
        if title.is_empty() || title.len() > 200 {
            return Err(CommandError::plain(
                "Race title must be 1..=200 characters.",
            ));
        }
        if prompt.is_empty() || prompt.len() > 64 * 1024 {
            return Err(CommandError::plain(
                "Race prompt must be non-empty and <= 64 KiB.",
            ));
        }
        if specs.len() < MIN_RACE_CANDIDATES || specs.len() > MAX_RACE_CANDIDATES {
            return Err(CommandError::plain(format!(
                "Best-of-N requires between {MIN_RACE_CANDIDATES} and {MAX_RACE_CANDIDATES} candidates."
            )));
        }

        let repo = validate_repo(repo_path)?;
        crate::repository_trust::require(&repo)?;
        let repo_canon = repo.to_string_lossy().into_owned();

        let base_oid = git_text(&repo, &["rev-parse", "HEAD"])?.trim().to_string();
        let base_branch = git_text(&repo, &["rev-parse", "--abbrev-ref", "HEAD"])
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| "HEAD".to_string());
        if base_branch == "HEAD" {
            return Err(CommandError::plain(
                "Best-of-N requires a named branch checked out at HEAD (not detached HEAD).",
            ));
        }

        let mut seen_labels = HashSet::new();
        for spec in specs {
            let label = spec.label.trim();
            if label.is_empty() || label.len() > 80 {
                return Err(CommandError::plain(
                    "Candidate label must be 1..=80 characters.",
                ));
            }
            if !seen_labels.insert(label.to_ascii_lowercase()) {
                return Err(CommandError::plain(format!(
                    "Duplicate candidate label '{label}'."
                )));
            }
            let provider = spec.provider.trim();
            if provider.is_empty()
                || provider.len() > 64
                || !provider
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            {
                return Err(CommandError::plain(format!(
                    "Invalid candidate provider '{provider}'."
                )));
            }
        }

        let seq = RACE_SEQ.fetch_add(1, Ordering::Relaxed);
        let created_at_ms = now_ms();
        let race_id = format!("race-{created_at_ms}-{seq}");
        let created_at = created_at_ms.to_string();

        let base_dir = match worktree_parent_dir {
            Some(dir) => dir.to_path_buf(),
            None => repo.join(".gitpulse").join("races"),
        };
        let race_dir = base_dir.join(&race_id);
        std::fs::create_dir_all(&race_dir).map_err(|e| {
            CommandError::plain(format!(
                "Failed to create race worktree directory {}: {e}",
                race_dir.display()
            ))
        })?;

        let adaptive_specs = crate::engine::research_runtime::select_best_of_n_candidates(
            &repo, title, prompt, specs,
        );
        let effective_specs: &[BestOfNCandidateSpec] = adaptive_specs.as_deref().unwrap_or(specs);

        let mut candidates = Vec::with_capacity(effective_specs.len());
        for (idx, spec) in effective_specs.iter().enumerate() {
            let cand_id = format!("cand-{}", idx + 1);
            let slug = sanitize_slug(&spec.label, &cand_id);
            let branch = format!("race/{race_id}/{cand_id}-{slug}");
            validate_ref_name(&branch)?;
            let wt_path = race_dir.join(format!("{cand_id}-{slug}"));
            let wt_str = wt_path.to_string_lossy().into_owned();

            match add_worktree_extended(
                &repo_canon,
                &wt_str,
                Some(&branch),
                Some(&base_oid),
                false,
                false,
                None,
            ) {
                Ok(created) => {
                    let initial_metrics = CandidateMetrics::default();
                    let initial_score = score_candidate(&initial_metrics);
                    let edits_withheld = (spec.provider.trim() == "claude")
                        .then(|| edit_refusal(Path::new(&created.path)))
                        .flatten();
                    candidates.push(CandidateLane {
                        edits_withheld,
                        id: cand_id,
                        label: spec.label.trim().to_string(),
                        provider: spec.provider.trim().to_string(),
                        model: spec
                            .model
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned),
                        branch,
                        worktree_path: created.path,
                        base_oid: base_oid.clone(),
                        status: CandidateStatus::Provisioned,
                        metrics: initial_metrics,
                        score: initial_score,
                        error: None,
                        saved_refs: Vec::new(),
                        saved_files: 0,
                        unsaved_commits: Vec::new(),
                    });
                }
                Err(err) => {
                    // Roll back any candidate worktrees created so far. A lane
                    // the rollback could not retire is named in the error, and
                    // the race directory holding it is kept.
                    let mut gate = |argv: &GateArgv<'_>| harness_policy_gate(route, &repo, argv);
                    let mut wait = self.agent_end_limit;
                    let retired: Vec<RetiredCandidateOutcome> = candidates
                        .iter()
                        .map(|partial| {
                            retire_candidate_lane(
                                &repo_canon,
                                &race_id,
                                partial,
                                None,
                                &mut wait,
                                &mut gate,
                            )
                        })
                        .collect();
                    let refs: Vec<String> =
                        retired.iter().flat_map(|r| r.saved_refs.clone()).collect();
                    let err = naming_saved_refs(err, &refs);
                    let left: Vec<String> = retired
                        .iter()
                        .filter(|r| !(r.worktree_removed && r.branch_deleted))
                        .map(|r| {
                            format!(
                                "{} ({})",
                                r.worktree_path,
                                r.error.as_deref().unwrap_or("teardown incomplete")
                            )
                        })
                        .collect();
                    let err = if left.is_empty() {
                        err
                    } else {
                        err.wrap(|e| {
                            format!(
                                "{e}. Rolling back the race left candidate lanes behind: {}",
                                left.join("; ")
                            )
                        })
                    };
                    // Git can fail and still have made this lane, for example when a
                    // checkout hook fails. Nothing here knows whose it is, so it is
                    // named and never removed; only an empty race folder goes.
                    let mut over: Vec<String> = Vec::new();
                    if wt_path.symlink_metadata().is_ok() {
                        over.push(format!("the folder {wt_str}"));
                    }
                    if crate::engine::git_cli::git_text(
                        &repo,
                        &[
                            "rev-parse",
                            "--verify",
                            "--quiet",
                            &format!("refs/heads/{branch}"),
                        ],
                    )
                    .is_ok()
                    {
                        over.push(format!("the branch {branch}"));
                    }
                    let _ = std::fs::remove_dir(&race_dir);
                    if race_dir.symlink_metadata().is_ok() {
                        over.push(format!("the race folder {}", race_dir.display()));
                    }
                    if over.is_empty() {
                        return Err(err);
                    }
                    return Err(
                        err.wrap(|e| format!("{e}. This may be left over: {}", over.join(", ")))
                    );
                }
            }
        }

        let race = BestOfNRace {
            id: race_id.clone(),
            repo_path: repo_canon,
            title: title.to_string(),
            prompt: prompt.to_string(),
            base_branch,
            base_oid,
            created_at,
            created_at_ms,
            status: RaceStatus::Running,
            winner_id: None,
            candidates,
        };
        save_race(&race)?;
        self.races
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(race_id, race.clone());
        Ok(race)
    }

    /// Provisions `N` candidate worktrees and launches one agent session per
    /// candidate via `launcher`. Launched candidates transition to
    /// [`CandidateStatus::Running`]; failed launches are marked
    /// [`CandidateStatus::Failed`] with their error recorded; completion
    /// callbacks invoke [`Self::record_candidate_run`] automatically.
    pub fn start_race_with_launcher(
        self: &Arc<Self>,
        repo_path: &str,
        title: &str,
        prompt: &str,
        specs: &[BestOfNCandidateSpec],
        worktree_parent_dir: Option<&Path>,
        launch: RaceLaunch<'_>,
    ) -> Result<BestOfNRace, CommandError> {
        start_race_with_launcher_inner(
            CoordinatorRef::Arc(Arc::clone(self)),
            repo_path,
            title,
            prompt,
            specs,
            worktree_parent_dir,
            launch,
        )
    }

    /// `'static` companion to [`Self::start_race_with_launcher`] for the
    /// process-wide shared coordinator used by Tauri IPC commands.
    pub fn start_race_with_launcher_static(
        &'static self,
        repo_path: &str,
        title: &str,
        prompt: &str,
        specs: &[BestOfNCandidateSpec],
        worktree_parent_dir: Option<&Path>,
        launch: RaceLaunch<'_>,
    ) -> Result<BestOfNRace, CommandError> {
        start_race_with_launcher_inner(
            CoordinatorRef::Static(self),
            repo_path,
            title,
            prompt,
            specs,
            worktree_parent_dir,
            launch,
        )
    }

    fn clear_active_session(&self, race_id: &str, candidate_id: &str) {
        self.active_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&(race_id.to_string(), candidate_id.to_string()));
    }

    fn terminate_race_sessions(&self, race_id: &str) {
        let handles: Vec<ActiveCandidateHandle> = {
            let mut guard = self
                .active_sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let keys: Vec<(String, String)> = guard
                .keys()
                .filter(|(r, _)| r == race_id)
                .cloned()
                .collect();
            keys.into_iter()
                .filter_map(|key| guard.remove(&key))
                .collect()
        };
        for handle in handles {
            handle.terminate();
        }
    }

    fn note_agent_end(&self, race_id: &str, candidate_id: &str, ended: AgentEnded) {
        self.agents_ended
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert((race_id.to_string(), candidate_id.to_string()), ended);
    }

    fn forget_agent_end(&self, race_id: &str, candidate_id: &str) {
        self.agents_ended
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&(race_id.to_string(), candidate_id.to_string()));
    }

    /// Waits until the race's agents have ended, all of them within one limit
    /// and with no lock held. Returns why each of the others may still be at
    /// work, by candidate, and what is left of the limit.
    fn wait_for_agents(&self, race_id: &str) -> (BTreeMap<String, String>, Duration) {
        let agents: Vec<(String, AgentEnded)> = self
            .agents_ended
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|((race, _), _)| race == race_id)
            .map(|((_, candidate), ended)| (candidate.clone(), Arc::clone(ended)))
            .collect();
        let deadline = Instant::now() + self.agent_end_limit;
        let running = agents
            .into_iter()
            .filter_map(|(candidate, ended)| {
                let left = deadline.saturating_duration_since(Instant::now());
                ended(left).err().map(|why| (candidate, why))
            })
            .collect();
        (running, deadline.saturating_duration_since(Instant::now()))
    }

    /// Hydrates `repo_path` if needed and verifies that `race_id` belongs to
    /// `repo_path`, preventing cross-repository reads or mutations.
    pub(crate) fn hydrate_and_verify_ownership(
        &self,
        repo_path: &str,
        race_id: &str,
    ) -> Result<(PathBuf, BestOfNRace), CommandError> {
        let expected_repo = validate_repo(repo_path)?;
        self.hydrate_repo_if_needed(repo_path);
        let race = self.get_race(race_id)?;
        if Path::new(&race.repo_path) != expected_repo.as_path() {
            return Err(CommandError::plain(
                "Race does not belong to the requested repository.",
            ));
        }
        Ok((expected_repo, race))
    }

    /// Cold-start-safe wrapper around [`Self::verify_candidate_with_ci`].
    pub fn verify_candidate_in_repo(
        &self,
        repo_path: &str,
        race_id: &str,
        candidate_id: &str,
    ) -> Result<ComparisonMatrix, CommandError> {
        let (expected_repo, _) = self.hydrate_and_verify_ownership(repo_path, race_id)?;
        crate::repository_trust::require(&expected_repo)?;
        self.verify_candidate_with_ci(race_id, candidate_id)
    }

    /// Cold-start-safe wrapper around [`Self::comparison_matrix`] that counts
    /// each lane's uncommitted files now instead of repeating the count of its
    /// last run or verification.
    pub fn comparison_matrix_in_repo(
        &self,
        repo_path: &str,
        race_id: &str,
    ) -> Result<ComparisonMatrix, CommandError> {
        let (_, race) = self.hydrate_and_verify_ownership(repo_path, race_id)?;
        let mut matrix = self.comparison_matrix(race_id)?;
        for row in &mut matrix.rows {
            let lane = race.candidates.iter().find(|c| c.id == row.candidate_id);
            let Some(lane) = lane.filter(|c| Path::new(&c.worktree_path).exists()) else {
                (row.dirty_files, row.dirty_unknown) = (0, false);
                continue;
            };
            (row.dirty_files, row.dirty_unknown) =
                count_uncommitted_files(Path::new(&lane.worktree_path));
        }
        Ok(matrix)
    }

    /// Cold-start-safe wrapper around [`Self::cancel_race`].
    pub(crate) fn cancel_race_in_repo(
        &self,
        repo_path: &str,
        race_id: &str,
        route: HostRoute,
    ) -> Result<BestOfNRace, CommandError> {
        let (expected_repo, _) = self.hydrate_and_verify_ownership(repo_path, race_id)?;
        crate::repository_trust::require(&expected_repo)?;
        let mut gate = |argv: &GateArgv<'_>| harness_policy_gate(route, &expected_repo, argv);
        let retired = self.cancel_race(race_id, &mut gate)?;
        let left: Vec<String> = retired
            .iter()
            .filter(|r| !(r.worktree_removed && r.branch_deleted))
            .map(|r| {
                format!(
                    "{} ({})",
                    r.candidate_id,
                    r.error.as_deref().unwrap_or("teardown incomplete")
                )
            })
            .collect();
        if !left.is_empty() {
            return Err(CommandError::plain(format!(
                "Best-of-N race '{race_id}' still has candidate lanes to retire: {}. Cancel it again to retry.",
                left.join("; ")
            )));
        }
        self.get_race(race_id)
    }

    /// Lists races (optionally filtered to `repo_path`), newest first.
    pub fn list_races(&self, repo_path: Option<&str>) -> Vec<BestOfNRace> {
        if let Some(p) = repo_path {
            self.hydrate_repo_if_needed(p);
        }
        let filter_canon = repo_path.and_then(|p| validate_repo(p).ok());
        let guard = self
            .races
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut out: Vec<BestOfNRace> = guard
            .values()
            .filter(|r| match (&filter_canon, repo_path) {
                (Some(canon), _) => Path::new(&r.repo_path) == canon.as_path(),
                (None, Some(raw)) => r.repo_path == raw,
                (None, None) => true,
            })
            .cloned()
            .collect();
        out.sort_by_key(|a| std::cmp::Reverse(a.created_at_ms));
        out
    }

    /// Fetches a single race by `race_id`.
    pub fn get_race(&self, race_id: &str) -> Result<BestOfNRace, CommandError> {
        self.races
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(race_id)
            .cloned()
            .ok_or_else(|| CommandError::plain(format!("Unknown Best-of-N race '{race_id}'.")))
    }

    /// Records a candidate's execution outcome (duration, USD spend, optional error)
    /// and refreshes its diff metrics against `base_oid`.
    pub fn record_candidate_run(
        &self,
        race_id: &str,
        candidate_id: &str,
        duration_ms: u64,
        cost_usd: f64,
        error: Option<String>,
    ) -> Result<BestOfNRace, CommandError> {
        let (wt_path, base_oid) = {
            let guard = self
                .races
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let race = guard.get(race_id).ok_or_else(|| {
                CommandError::plain(format!("Unknown Best-of-N race '{race_id}'."))
            })?;
            let cand = race
                .candidates
                .iter()
                .find(|c| c.id == candidate_id)
                .ok_or_else(|| {
                    CommandError::plain(format!("Unknown candidate '{candidate_id}'."))
                })?;
            (cand.worktree_path.clone(), cand.base_oid.clone())
        };

        let diff =
            compute_worktree_diff_metrics(Path::new(&wt_path), &base_oid).unwrap_or_default();
        let (dirty_files, dirty_unknown) = count_uncommitted_files(Path::new(&wt_path));

        let mut guard = self
            .races
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let race = guard
            .get_mut(race_id)
            .ok_or_else(|| CommandError::plain(format!("Unknown Best-of-N race '{race_id}'.")))?;
        if matches!(race.status, RaceStatus::Cancelled | RaceStatus::Promoted) {
            return Ok(race.clone());
        }
        let cand = race
            .candidates
            .iter_mut()
            .find(|c| c.id == candidate_id)
            .ok_or_else(|| CommandError::plain(format!("Unknown candidate '{candidate_id}'.")))?;
        cand.metrics.duration_ms = duration_ms;
        cand.metrics.cost_usd = cost_usd.max(0.0);
        cand.metrics.diff = diff;
        cand.metrics.dirty_files = dirty_files;
        cand.metrics.dirty_unknown = dirty_unknown;
        cand.error = error.clone();
        cand.status = if error.is_some() {
            CandidateStatus::Failed
        } else {
            CandidateStatus::Completed
        };
        cand.score = score_candidate(&cand.metrics);

        if race.candidates.iter().all(|c| {
            matches!(
                c.status,
                CandidateStatus::Completed | CandidateStatus::Failed
            )
        }) && race.status == RaceStatus::Running
        {
            race.status = RaceStatus::ReadyForSelection;
        }
        let updated = race.clone();
        drop(guard);
        save_race(&updated)?;
        self.emit_race_updated(&updated);
        Ok(updated)
    }

    /// Runs `ci_local::run_ci_local_since` inside a candidate worktree and records
    /// its verification score and updated diff metrics.
    pub fn verify_candidate_with_ci(
        &self,
        race_id: &str,
        candidate_id: &str,
    ) -> Result<ComparisonMatrix, CommandError> {
        let (repo_path, wt_path, prompt, base_oid, prev_status) = {
            let guard = self
                .races
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let race = guard.get(race_id).ok_or_else(|| {
                CommandError::plain(format!("Unknown Best-of-N race '{race_id}'."))
            })?;
            let cand = race
                .candidates
                .iter()
                .find(|c| c.id == candidate_id)
                .ok_or_else(|| {
                    CommandError::plain(format!("Unknown candidate '{candidate_id}'."))
                })?;
            (
                race.repo_path.clone(),
                cand.worktree_path.clone(),
                race.prompt.clone(),
                cand.base_oid.clone(),
                cand.status,
            )
        };
        let repo = validate_repo(&repo_path)?;
        crate::repository_trust::require(&repo)?;

        let snapshot = {
            let mut guard = self
                .races
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let race = guard.get_mut(race_id).ok_or_else(|| {
                CommandError::plain(format!("Unknown Best-of-N race '{race_id}'."))
            })?;
            let cand = race
                .candidates
                .iter_mut()
                .find(|c| c.id == candidate_id)
                .ok_or_else(|| {
                    CommandError::plain(format!("Unknown candidate '{candidate_id}'."))
                })?;
            cand.status = CandidateStatus::Verifying;
            race.clone()
        };
        let _ = save_race(&snapshot);
        self.emit_race_updated(&snapshot);

        let report = match run_ci_local_since(&wt_path, Some(&prompt), &base_oid) {
            Ok(report) => report,
            Err(err) => {
                let restored = {
                    let mut guard = self
                        .races
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(race) = guard.get_mut(race_id) {
                        if let Some(cand) =
                            race.candidates.iter_mut().find(|c| c.id == candidate_id)
                        {
                            cand.status = prev_status;
                        }
                        Some(race.clone())
                    } else {
                        None
                    }
                };
                if let Some(race) = restored {
                    let _ = save_race(&race);
                    self.emit_race_updated(&race);
                }
                return Err(err);
            }
        };
        let diff =
            compute_worktree_diff_metrics(Path::new(&wt_path), &base_oid).unwrap_or_default();
        self.record_candidate_verification(race_id, candidate_id, &report, Some(diff))
    }

    /// Records a `CiLocalReport` (and optional diff override) for a candidate
    /// and returns the refreshed [`ComparisonMatrix`].
    pub fn record_candidate_verification(
        &self,
        race_id: &str,
        candidate_id: &str,
        report: &CiLocalReport,
        diff_override: Option<DiffMetrics>,
    ) -> Result<ComparisonMatrix, CommandError> {
        let (updated, matrix) = {
            let mut guard = self
                .races
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let race = guard.get_mut(race_id).ok_or_else(|| {
                CommandError::plain(format!("Unknown Best-of-N race '{race_id}'."))
            })?;
            let cand = race
                .candidates
                .iter_mut()
                .find(|c| c.id == candidate_id)
                .ok_or_else(|| {
                    CommandError::plain(format!("Unknown candidate '{candidate_id}'."))
                })?;

            let mut ci = CiVerdictSummary::from_report(report);
            let ran_green = ci.all_passed;
            if Path::new(&cand.worktree_path).is_dir() {
                ci.judge_checks(&cand.worktree_path, &cand.base_oid, &cand.branch);
            }
            if let Some(diff) = diff_override {
                cand.metrics.diff = diff;
            }
            if Path::new(&cand.worktree_path).is_dir() {
                (cand.metrics.dirty_files, cand.metrics.dirty_unknown) =
                    count_uncommitted_files(Path::new(&cand.worktree_path));
            }
            cand.metrics.ci = Some(ci.clone());
            if cand.metrics.duration_ms == 0 {
                cand.metrics.duration_ms = report.total_duration_ms;
            }
            cand.status = if ran_green {
                CandidateStatus::Completed
            } else {
                CandidateStatus::Failed
            };
            cand.score = score_candidate(&cand.metrics);

            if race.candidates.iter().all(|c| {
                matches!(
                    c.status,
                    CandidateStatus::Completed | CandidateStatus::Failed
                )
            }) && race.status == RaceStatus::Running
            {
                race.status = RaceStatus::ReadyForSelection;
            }

            (race.clone(), build_comparison_matrix(race))
        };
        save_race(&updated)?;
        self.emit_race_updated(&updated);
        Ok(matrix)
    }

    /// Produces a deterministic comparison matrix ranking every candidate lane.
    pub fn comparison_matrix(&self, race_id: &str) -> Result<ComparisonMatrix, CommandError> {
        let race = self.get_race(race_id)?;
        crate::engine::research_runtime::on_best_of_n_compare(self, &race);
        Ok(build_comparison_matrix(&race))
    }

    /// Promotes `winner_id` into `target_branch` (defaulting to the race's
    /// `base_branch`), tears down the winner's worktree, and cleanly retires
    /// every losing candidate worktree and branch.
    ///
    pub fn promote_winner(
        &self,
        race_id: &str,
        winner_id: &str,
        target_branch: Option<&str>,
        squash: bool,
        require_ci_pass: bool,
        gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
    ) -> Result<PromotionReport, CommandError> {
        self.promote_winner_on(
            HostRoute::Unmarked,
            race_id,
            winner_id,
            target_branch,
            squash,
            require_ci_pass,
            gate,
        )
    }

    /// [`Self::promote_winner`] for a caller whose own commands may be marked.
    /// `route` is who asked, for the landing; `gate` judges everything else.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn promote_winner_on(
        &self,
        route: HostRoute,
        race_id: &str,
        winner_id: &str,
        target_branch: Option<&str>,
        squash: bool,
        require_ci_pass: bool,
        gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
    ) -> Result<PromotionReport, CommandError> {
        let race = self.get_race(race_id)?;
        if race.status == RaceStatus::Promoted {
            return Err(CommandError::plain(format!(
                "Best-of-N race '{race_id}' already promoted winner '{}'.",
                race.winner_id.as_deref().unwrap_or_default()
            )));
        }
        if race.status == RaceStatus::Cancelled {
            return Err(CommandError::plain(format!(
                "Best-of-N race '{race_id}' was cancelled."
            )));
        }

        let winner = race
            .candidates
            .iter()
            .find(|c| c.id == winner_id)
            .ok_or_else(|| {
                CommandError::plain(format!("Unknown candidate '{winner_id}' in '{race_id}'."))
            })?
            .clone();

        if winner.status == CandidateStatus::Failed && require_ci_pass {
            return Err(CommandError::plain(format!(
                "Cannot promote failed candidate '{winner_id}': CI or run failed."
            )));
        }
        let own_checks = winner
            .metrics
            .ci
            .as_ref()
            .and_then(|ci| ci.own_checks.clone());
        if require_ci_pass && winner.score.ci_passed != Some(true) {
            if let Some(why) = own_checks {
                return Err(CommandError::plain(format!(
                    "Cannot promote candidate '{winner_id}'. {why}"
                )));
            }
            return Err(CommandError::plain(format!(
                "Cannot promote candidate '{winner_id}': ci_local verification has not passed."
            )));
        }

        let target = target_branch
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&race.base_branch)
            .to_string();

        let repo = validate_repo(&race.repo_path)?;
        crate::repository_trust::require(&repo)?;

        let merge_flag = if squash { "--squash" } else { "--no-edit" };
        gate(&GateArgv::plain_args(&[
            "merge",
            merge_flag,
            &winner.branch,
        ]))?;

        let actor_kind = {
            let provider = winner.provider.trim();
            if provider.is_empty() {
                "agent".to_string()
            } else {
                provider.to_string()
            }
        };
        let summary = match winner
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
        {
            Some(model) => format!(
                "Best-of-N winner {} ({}/{}) from {}",
                winner.id, actor_kind, model, winner.branch
            ),
            None => format!(
                "Best-of-N winner {} ({}) from {}",
                winner.id, actor_kind, winner.branch
            ),
        };
        let winner_session = CommitSessionContext {
            session_id: format!("best-of-n:{}:{}", race.id, winner.id),
            actor_kind,
            transcript_path: None,
            summary: Some(summary),
        };

        // Bounded auto-snapshot: if the winning candidate left uncommitted
        // tracked or non-ignored edits in its worktree, validate them through
        // `harness_policy_gate` and create a deterministic snapshot commit on
        // the candidate branch before resolving refs and submitting to LandQueue.
        commit_lane_leftovers(
            &winner.worktree_path,
            &format!("Cannot promote '{}'", winner.id),
            &format!("Best-of-N snapshot for {} ({})", winner.id, winner.branch),
            &winner_session,
            gate,
        )?;

        let target_ref = format!("refs/heads/{target}^{{commit}}");
        let before_oid = git_text(&repo, &["rev-parse", "--verify", &target_ref])?
            .trim()
            .to_string();
        let winner_ref = format!("refs/heads/{}^{{commit}}", winner.branch);
        let source_oid = git_text(&repo, &["rev-parse", "--verify", &winner_ref])?
            .trim()
            .to_string();
        // Judged on the commit that would land.
        let redefined = redefined_checks(&repo, &winner.base_oid, Some(&source_oid))
            .map_err(|e| CommandError::plain(format!("Cannot promote '{winner_id}': {e}")))?;
        if !redefined.is_empty() {
            return Err(CommandError::plain(format!(
                "Cannot promote '{winner_id}': it changes what its check runs ({}). Read the change and merge {} yourself.",
                redefined.join(", "),
                winner.branch
            )));
        }

        let commits_merged = git_text(
            &repo,
            &[
                "rev-list",
                "--count",
                &format!("refs/heads/{target}..refs/heads/{}", winner.branch),
            ],
        )
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(0);

        if commits_merged == 0 {
            return Err(CommandError::plain(format!(
                "Cannot promote candidate '{}': branch '{}' has 0 commits ahead of '{}' and no uncommitted edits to snapshot.",
                winner.id, winner.branch, target
            )));
        }

        let mut req = LandRequest::new(&repo, &winner.branch, &target, &source_oid);
        req.squash = squash;
        req.verify_in_scratch = true;
        req.session = Some(winner_session.clone());
        req.route = route;

        let landed = global_land_queue()
            .submit_static(req)
            .map_err(|err| map_land_error_to_command_error(&winner.id, err))?;

        if let Some(reverted_by) = landed.reverted_by.as_deref() {
            return Err(CommandError::plain(format!(
                "Cannot promote '{}': branch '{}' was previously landed and reverted by {reverted_by}.",
                winner.id, winner.branch
            )));
        }

        // Stop any remaining live candidate agent sessions before tearing down worktrees.
        self.terminate_race_sessions(race_id);
        let (running, mut wait) = self.wait_for_agents(race_id);

        // What the winner's lane has beyond the commit that landed is no part
        // of the target.
        let winner_lane = LaneToSave {
            base_oid: &source_oid,
            ..lane_to_save(&race.id, &winner)
        };
        let teardown = teardown_winner_lane(
            &race.repo_path,
            &repo,
            &winner_lane,
            squash,
            running.get(&winner.id).map(String::as_str),
            &mut wait,
            gate,
        );
        let winner_saved = saved_lane(&repo, &winner_lane);
        if let Err(why) = &winner_saved {
            log::warn!(target: "best-of-n", "saved work of the winner of {race_id} could not be listed: {why}");
        }
        let winner_saved = winner_saved.unwrap_or_default();

        let merge = MergeTeardownResult {
            merged: true,
            merged_branch: winner.branch.clone(),
            target_branch: target.clone(),
            commits_merged,
            before_oid,
            after_oid: Some(landed.landed_oid),
            base_oid: Some(winner.base_oid.clone()),
            worktree_removed: teardown.worktree_removed,
            removal_error: teardown.removal_error,
            branch_deleted: teardown.branch_deleted,
            branch_error: teardown.branch_error,
            hook_error: None,
            hook_notice: teardown.left.hook_error.or(teardown.left.hook_notice),
            cleanup_error: teardown.left.cleanup_error,
            sweep_problems: teardown.left.sweep_problems,
            candidate_oid: Some(landed.batch_tip),
            checkout_advanced: landed.checkout_advanced,
            checkout_fallback: false,
            checkout_note: joined(
                auto_resolved_note(&landed.auto_resolved),
                landed.checkout_note,
            ),
            scan_note: landed.scan_note,
            auto_resolved: landed.auto_resolved,
            already_landed: false,
        };

        let promoted_sha = merge
            .after_oid
            .clone()
            .or_else(|| merge.candidate_oid.clone())
            .or_else(|| {
                git_text(
                    Path::new(&race.repo_path),
                    &["rev-parse", &format!("refs/heads/{target}")],
                )
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
            });
        if let Some(sha) = promoted_sha.as_deref() {
            record_commit_session_note(Path::new(&race.repo_path), sha, Some(&winner_session))?;
        }

        let mut retired = Vec::new();
        for loser in &race.candidates {
            if loser.id == winner.id {
                continue;
            }
            retired.push(retire_candidate_lane(
                &race.repo_path,
                &race.id,
                loser,
                running.get(&loser.id).map(String::as_str),
                &mut wait,
                gate,
            ));
        }
        let gone = fully_retired(&retired);
        for candidate_id in &gone {
            self.forget_agent_end(race_id, candidate_id);
        }

        let updated = {
            let mut guard = self
                .races
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(stored) = guard.get_mut(race_id) {
                stored.status = RaceStatus::Promoted;
                stored.winner_id = Some(winner.id.clone());
                record_saved_work(stored, &retired);
                for cand in &mut stored.candidates {
                    if cand.id == winner.id {
                        cand.status = CandidateStatus::Promoted;
                        if !winner_saved.refs.is_empty() {
                            cand.saved_refs.clone_from(&winner_saved.refs);
                            cand.saved_files = winner_saved.files;
                        }
                    } else if gone.contains(&cand.id) {
                        cand.status = CandidateStatus::Retired;
                    }
                }
                Some(stored.clone())
            } else {
                None
            }
        };
        if let Some(stored) = updated {
            let refs: Vec<String> = stored
                .candidates
                .iter()
                .flat_map(|c| c.saved_refs.clone())
                .collect();
            save_race(&stored).map_err(|e| naming_saved_refs(e, &refs))?;
            let race_dir = Path::new(&stored.repo_path)
                .join(".gitpulse")
                .join("races")
                .join(&stored.id);
            let _ = remove_dir_if_empty(&race_dir);
            self.emit_race_updated(&stored);
        }

        Ok(PromotionReport {
            race_id: race.id,
            winner_id: winner.id,
            winner_branch: winner.branch,
            target_branch: target,
            merge,
            retired,
        })
    }

    /// Cancels a race, terminates any active candidate sessions, and retires
    /// all candidate worktrees and branches through `gate`.
    ///
    /// A candidate reads as retired only once its worktree and branch are both
    /// gone, and the race reads as cancelled only once no candidate is left to
    /// retire, so cancelling again retries what an earlier teardown left. On a
    /// promoted race this retires the losing lanes its promotion could not, and
    /// the race stays promoted; with none left it is refused as before.
    pub fn cancel_race(
        &self,
        race_id: &str,
        gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
    ) -> Result<Vec<RetiredCandidateOutcome>, CommandError> {
        let race = self.get_race(race_id)?;
        let promoted = race.status == RaceStatus::Promoted;
        let leftover: Vec<&CandidateLane> = race
            .candidates
            .iter()
            .filter(|c| {
                c.status != CandidateStatus::Retired && c.status != CandidateStatus::Promoted
            })
            .collect();
        if promoted && leftover.is_empty() {
            return Err(CommandError::plain(format!(
                "Best-of-N race '{race_id}' is already promoted."
            )));
        }
        if !promoted {
            self.terminate_race_sessions(race_id);
        }
        let (running, mut wait) = self.wait_for_agents(race_id);
        let retired: Vec<RetiredCandidateOutcome> = leftover
            .into_iter()
            .map(|cand| {
                let running = running.get(&cand.id).map(String::as_str);
                retire_candidate_lane(&race.repo_path, &race.id, cand, running, &mut wait, gate)
            })
            .collect();
        let gone = fully_retired(&retired);
        for candidate_id in &gone {
            self.forget_agent_end(race_id, candidate_id);
        }
        let updated = {
            let mut guard = self
                .races
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(stored) = guard.get_mut(race_id) {
                record_saved_work(stored, &retired);
                for cand in &mut stored.candidates {
                    if gone.contains(&cand.id) {
                        cand.status = CandidateStatus::Retired;
                    }
                }
                let none_left = stored.candidates.iter().all(|c| {
                    matches!(
                        c.status,
                        CandidateStatus::Retired | CandidateStatus::Promoted
                    )
                });
                if none_left && stored.status != RaceStatus::Promoted {
                    stored.status = RaceStatus::Cancelled;
                }
                Some(stored.clone())
            } else {
                None
            }
        };
        if let Some(stored) = updated {
            let refs: Vec<String> = stored
                .candidates
                .iter()
                .flat_map(|c| c.saved_refs.clone())
                .collect();
            save_race(&stored).map_err(|e| naming_saved_refs(e, &refs))?;
            let race_dir = Path::new(&stored.repo_path)
                .join(".gitpulse")
                .join("races")
                .join(&stored.id);
            let _ = remove_dir_if_empty(&race_dir);
            self.emit_race_updated(&stored);
        }
        Ok(retired)
    }

    /// Opt-in Study 007b PatchFusion evaluation hook for a live Best-of-N race.
    ///
    /// Double-gated: compiled only when `--features research-patch-fusion` is
    /// enabled and refused at runtime unless `WAYLODE_RESEARCH_PATCH_FUSION=1`
    /// is set. Fast-paths non-conflicting multi-commit fusion through
    /// `ObjectQuarantine::open_stream` (`merge_candidates_quarantined_retained`)
    /// and invokes `materialize_fused_atoms_quarantined` only when `merge-tree`
    /// reports hunk conflicts resolved by ECF. Never mutates the main repository
    /// ODB, branch refs, or active checkout, and never auto-promotes.
    #[cfg(feature = "research-patch-fusion")]
    pub fn evaluate_race_fusion(
        &self,
        race_id: &str,
        config: &FusionConfig,
        trust: Option<TrustPolicy>,
        mut verifier: Option<&mut CrossCandidateVerifier<'_>>,
    ) -> Result<RaceFusionEvaluation, CommandError> {
        require_runtime_flag().map_err(|e| CommandError::plain(e.to_string()))?;

        let total_start = Instant::now();
        let race = self.get_race(race_id)?;
        let repo = validate_repo(&race.repo_path)?;
        crate::repository_trust::require(&repo)?;

        let matrix = build_comparison_matrix(&race);
        let top_single_candidate_id = matrix.recommended_winner_id.clone();

        // Shared object quarantine for synthesizing ephemeral tree OIDs of
        // dirty candidate worktrees and folding merges with zero main-ODB writes.
        let shared_quarantine =
            ObjectQuarantine::new(&repo).map_err(|e| CommandError::plain(e.to_string()))?;
        let repo_objects = resolve_git_common_dir(&repo)?.join("objects");
        let alternates = std::env::join_paths([&repo_objects])
            .map_err(|e| CommandError::plain(format!("alternates: {e}")))?;

        // Enforce the shared candidate trust filter before tree resolution so
        // Retired, Failed, own_checks, and verified all_passed == false lanes
        // never enter merge-tree or ECF fusion.
        let mut eligible: Vec<(&CandidateLane, String)> = Vec::new();
        let mut skipped_candidates: Vec<SkippedFusionCandidate> = Vec::new();
        for (idx, cand) in race.candidates.iter().enumerate() {
            let own_checks = cand
                .metrics
                .ci
                .as_ref()
                .and_then(|ci| ci.own_checks.as_deref());
            let ci_all_passed = cand.metrics.ci.as_ref().map(|ci| ci.all_passed);
            if let Some(exclusion) =
                candidate_trust_exclusion(cand.status, own_checks, ci_all_passed)
            {
                let (reason, detail) = match exclusion {
                    CandidateTrustExclusion::Retired => (
                        FusionCandidateSkipReason::Retired,
                        Some("candidate lane is retired".to_string()),
                    ),
                    CandidateTrustExclusion::OwnChecks => (
                        FusionCandidateSkipReason::OwnChecks,
                        own_checks.map(str::to_string),
                    ),
                    CandidateTrustExclusion::Failed => (
                        FusionCandidateSkipReason::Failed,
                        cand.error
                            .clone()
                            .or_else(|| cand.metrics.ci.as_ref().map(|ci| ci.summary.clone())),
                    ),
                    CandidateTrustExclusion::VerificationFailed => (
                        FusionCandidateSkipReason::VerificationFailed,
                        cand.metrics.ci.as_ref().map(|ci| ci.summary.clone()),
                    ),
                };
                skipped_candidates.push(SkippedFusionCandidate {
                    candidate_id: cand.id.clone(),
                    reason,
                    detail,
                });
                continue;
            }
            let tree_oid = resolve_candidate_tree_oid_in_quarantine(
                &repo,
                cand,
                &shared_quarantine,
                &alternates,
                idx,
            )?;
            eligible.push((cand, tree_oid));
        }

        let top_single_tree_oid = top_single_candidate_id
            .as_deref()
            .and_then(|top_id| eligible.iter().find(|(c, _)| c.id == top_id))
            .map(|(_, tree_oid)| tree_oid.clone());

        let candidate_ids: Vec<String> = eligible.iter().map(|(c, _)| c.id.clone()).collect();
        if eligible.len() < 2 {
            return Ok(RaceFusionEvaluation {
                race_id: race.id,
                base_oid: race.base_oid,
                candidate_ids,
                skipped_candidates,
                materialization_path: FusionMaterializationPath::SingleCandidateFallback,
                fused_tree_oid: top_single_tree_oid.clone(),
                top_single_candidate_id,
                top_single_tree_oid,
                fused_differs_from_top_single: false,
                merge_tree_steps: 0,
                merge_tree_conflict_paths: Vec::new(),
                ecf_plan: None,
                fast_path_verified: false,
                fast_path_verification_error: None,
                cross_verification_triggered: false,
                cross_verification: None,
                fast_path_elapsed_ms: 0,
                fallback_elapsed_ms: 0,
                total_elapsed_ms: total_start.elapsed().as_millis() as u64,
            });
        }

        // Fast path: fold candidate trees inside `shared_quarantine` via
        // `git merge-tree --write-tree --merge-base <base_oid>` without mutating
        // refs or the main ODB.
        let candidate_trees: Vec<String> = eligible.iter().map(|(_, oid)| oid.clone()).collect();
        let fast_start = Instant::now();
        let fast_merge = merge_trees_in_shared_quarantine(
            &repo,
            &shared_quarantine,
            &alternates,
            &race.base_oid,
            &candidate_trees,
            DEFAULT_TIMEOUT,
        )
        .map_err(|e| CommandError::plain(e.to_string()))?;
        let fast_path_elapsed_ms = fast_start.elapsed().as_millis() as u64;

        let merge_tree_steps = fast_merge.steps;
        let merge_tree_conflict_paths = fast_merge.conflict_paths.clone();

        let mut fallback_elapsed_ms = 0u64;
        let mut ecf_plan: Option<FusionPlan> = None;
        let mut parsed_patches: Option<Vec<CandidatePatch>> = None;
        let mut atom_materialization = None;
        let mut fast_path_verified = false;
        let mut fast_path_verification_error: Option<String> = None;

        let (materialization_path, fused_tree_oid, fused_quarantine_dir) = if fast_merge.clean {
            let fast_oid = fast_merge.tree_oid.clone();
            let differs_from_top_single = fast_oid.is_some() && fast_oid != top_single_tree_oid;
            if differs_from_top_single {
                let fused_oid = fast_oid.as_deref().unwrap_or_default();
                match (trust, verifier.as_deref_mut()) {
                    (Some(trust_policy), Some(verifier_fn)) => {
                        match trust_policy.require_trusted(&repo) {
                            Ok(()) => {
                                let verify_result = ScratchWorktreeGuard::checkout(
                                    &repo,
                                    fused_oid,
                                    Some(shared_quarantine.path()),
                                )
                                .map_err(|e| e.to_string())
                                .and_then(|scratch| verifier_fn(scratch.path(), "fused"));

                                match verify_result {
                                    Ok(()) => {
                                        fast_path_verified = true;
                                        (
                                            FusionMaterializationPath::MergeTreeStreamFastPath,
                                            fast_oid,
                                            Some(shared_quarantine.path().to_path_buf()),
                                        )
                                    }
                                    Err(reason) => {
                                        fast_path_verification_error = Some(reason);
                                        (
                                            FusionMaterializationPath::SingleCandidateFallback,
                                            top_single_tree_oid.clone(),
                                            None,
                                        )
                                    }
                                }
                            }
                            Err(untrusted) => {
                                fast_path_verification_error = Some(untrusted.to_string());
                                (
                                    FusionMaterializationPath::MergeTreeStreamFastPathUnverified,
                                    fast_oid,
                                    Some(shared_quarantine.path().to_path_buf()),
                                )
                            }
                        }
                    }
                    _ => {
                        fast_path_verification_error = Some(
                            "post-fusion scratch verification skipped: explicit TrustPolicy and verifier required"
                                .to_string(),
                        );
                        (
                            FusionMaterializationPath::MergeTreeStreamFastPathUnverified,
                            fast_oid,
                            Some(shared_quarantine.path().to_path_buf()),
                        )
                    }
                }
            } else {
                (
                    FusionMaterializationPath::MergeTreeStreamFastPath,
                    fast_oid,
                    Some(shared_quarantine.path().to_path_buf()),
                )
            }
        } else {
            // `merge-tree` reported conflicts: run deterministic edit-atom ECF and
            // invoke `materialize_fused_atoms_quarantined` only if ECF resolves them.
            let fallback_start = Instant::now();
            let (patches, evidence) = build_candidate_patches(
                &repo,
                &race.base_oid,
                &eligible,
                shared_quarantine.path(),
                &alternates,
            )?;
            let decision = fuse_candidates(&patches, &evidence, config)
                .map_err(|e| CommandError::plain(e.to_string()))?;
            ecf_plan = Some(decision.plan.clone());
            parsed_patches = Some(patches);

            let outcome = match &decision.plan.outcome {
                FusionOutcome::Fused if !decision.selected_by_path.is_empty() => {
                    let mat = materialize_fused_atoms_quarantined(
                        &repo,
                        &race.base_oid,
                        &decision.selected_by_path,
                    )
                    .map_err(|e| CommandError::plain(e.to_string()))?;
                    let tree = mat.tree_oid.clone();
                    let qdir = mat.quarantine_dir().to_path_buf();
                    atom_materialization = Some(mat);
                    (
                        FusionMaterializationPath::AtomIndexFallback,
                        Some(tree),
                        Some(qdir),
                    )
                }
                _ => (
                    FusionMaterializationPath::SingleCandidateFallback,
                    top_single_tree_oid.clone(),
                    None,
                ),
            };
            fallback_elapsed_ms = fallback_start.elapsed().as_millis() as u64;
            outcome
        };

        let fused_differs_from_top_single =
            fused_tree_oid.is_some() && fused_tree_oid != top_single_tree_oid;
        let passing_base_ci_count = eligible
            .iter()
            .filter(|(c, _)| c.score.ci_passed == Some(true))
            .count();

        // Requirement 8: trigger opt-in cross-candidate test execution only when
        // >= 2 candidates pass base CI or when the fused candidate differs from
        // the top single candidate, and only under an explicitly trusted policy.
        let should_cross_verify = passing_base_ci_count >= 2 || fused_differs_from_top_single;
        let mut cross_verification_triggered = false;
        let mut cross_verification = None;

        if should_cross_verify {
            if let (Some(trust_policy), Some(verifier_fn)) = (trust, verifier.as_deref_mut()) {
                if trust_policy.require_trusted(&repo).is_ok() {
                    let patches = match parsed_patches {
                        Some(p) => p,
                        None => {
                            build_candidate_patches(
                                &repo,
                                &race.base_oid,
                                &eligible,
                                shared_quarantine.path(),
                                &alternates,
                            )?
                            .0
                        }
                    };
                    let mut solution_trees: Vec<(String, String, Option<PathBuf>)> = Vec::new();
                    for (cand, tree_oid) in &eligible {
                        solution_trees.push((
                            cand.id.clone(),
                            tree_oid.clone(),
                            Some(shared_quarantine.path().to_path_buf()),
                        ));
                    }
                    if fused_differs_from_top_single {
                        if let Some(ref fused_oid) = fused_tree_oid {
                            solution_trees.push((
                                "fused".to_string(),
                                fused_oid.clone(),
                                fused_quarantine_dir.clone(),
                            ));
                        }
                    }
                    let dual_matrix = run_cross_verification(
                        &repo,
                        trust_policy,
                        &patches,
                        &solution_trees,
                        verifier_fn,
                    )
                    .map_err(|e| CommandError::plain(e.to_string()))?;
                    cross_verification_triggered = true;
                    cross_verification = Some(dual_matrix);
                }
            }
        }

        // Keep quarantines alive until after optional cross-verification finishes.
        drop(atom_materialization);
        drop(shared_quarantine);

        Ok(RaceFusionEvaluation {
            race_id: race.id,
            base_oid: race.base_oid,
            candidate_ids,
            skipped_candidates,
            materialization_path,
            fused_tree_oid,
            top_single_candidate_id,
            top_single_tree_oid,
            fused_differs_from_top_single,
            merge_tree_steps,
            merge_tree_conflict_paths,
            ecf_plan,
            fast_path_verified,
            fast_path_verification_error,
            cross_verification_triggered,
            cross_verification,
            fast_path_elapsed_ms,
            fallback_elapsed_ms,
            total_elapsed_ms: total_start.elapsed().as_millis() as u64,
        })
    }
}

fn validate_race_id(race_id: &str) -> Result<(), CommandError> {
    if race_id.is_empty()
        || race_id.len() > 128
        || !race_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(CommandError::plain(format!(
            "Invalid Best-of-N race id '{race_id}'."
        )));
    }
    Ok(())
}

fn resolve_race_store_dir(repo: &Path) -> Result<PathBuf, CommandError> {
    let common = resolve_git_common_dir(repo)?;
    Ok(common.join("gitpulse").join("races"))
}

/// Resolves `<git-common-dir>/gitpulse/races/<race_id>.json` safely.
pub fn resolve_race_path(repo_path: &str, race_id: &str) -> Result<PathBuf, CommandError> {
    validate_race_id(race_id)?;
    let repo = validate_repo(repo_path)?;
    Ok(resolve_race_store_dir(&repo)?.join(format!("{race_id}.json")))
}

/// Atomically persists a [`BestOfNRace`] under
/// `<git-common-dir>/gitpulse/races/<race_id>.json`.
pub fn save_race(race: &BestOfNRace) -> Result<PathBuf, CommandError> {
    let path = resolve_race_path(&race.repo_path, &race.id)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            CommandError::plain(format!(
                "Failed to create Best-of-N race store {}: {e}",
                parent.display()
            ))
        })?;
    }
    let json = serde_json::to_string_pretty(race)
        .map_err(|e| CommandError::plain(format!("Failed to serialize Best-of-N race: {e}")))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json.as_bytes()).map_err(|e| {
        CommandError::plain(format!(
            "Failed to write temporary race file {}: {e}",
            tmp.display()
        ))
    })?;
    std::fs::rename(&tmp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        CommandError::plain(format!(
            "Failed to persist Best-of-N race {}: {e}",
            path.display()
        ))
    })?;
    Ok(path)
}

fn load_persisted_races(repo: &Path) -> Result<Vec<BestOfNRace>, CommandError> {
    let dir = resolve_race_store_dir(repo)?;
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if p.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        if let Ok(raw) = std::fs::read_to_string(&p) {
            if let Ok(mut race) = serde_json::from_str::<BestOfNRace>(&raw) {
                drop_unusable_bases(&mut race);
                out.push(race);
            }
        }
    }
    out.sort_by_key(|a| std::cmp::Reverse(a.created_at_ms));
    Ok(out)
}

/// A base goes to Git from the record, so one that is no full commit id is
/// emptied: every comparison with it then fails, and the race and its lanes stay.
fn drop_unusable_bases(race: &mut BestOfNRace) {
    let bases = std::iter::once(&mut race.base_oid)
        .chain(race.candidates.iter_mut().map(|cand| &mut cand.base_oid));
    for base in bases {
        if !base.is_empty() && !is_full_oid(base) {
            log::warn!(target: "best_of_n", "race {}: the recorded base is not a full commit id", race.id);
            base.clear();
        }
    }
}

fn advance_race_seq_from_id(race_id: &str) {
    if let Some(seq_str) = race_id.rsplit('-').next() {
        if let Ok(seq) = seq_str.parse::<u64>() {
            let next = seq.saturating_add(1);
            RACE_SEQ.fetch_max(next, Ordering::Relaxed);
        }
    }
}

fn remove_dir_if_empty(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let Ok(mut entries) = std::fs::read_dir(dir) else {
        return false;
    };
    if entries.next().is_none() {
        std::fs::remove_dir(dir).is_ok()
    } else {
        false
    }
}

fn recover_orphaned_race_dir(
    repo: &Path,
    repo_canon: &str,
    dir_name: &str,
    race_dir: &Path,
) -> Option<BestOfNRace> {
    if validate_race_id(dir_name).is_err() {
        return None;
    }
    let entries = std::fs::read_dir(race_dir).ok()?;
    let base_oid = git_text(repo, &["rev-parse", "HEAD"])
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let base_branch = git_text(repo, &["rev-parse", "--abbrev-ref", "HEAD"])
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "main".to_string());

    let mut candidates = Vec::new();
    let mut child_dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    child_dirs.sort();

    for (idx, wt_dir) in child_dirs.into_iter().enumerate() {
        // Only recover directories that look like git worktrees (`.git` file/dir).
        if !wt_dir.join(".git").exists() {
            continue;
        }
        let dir_label = wt_dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("orphan")
            .to_string();
        let branch = git_text(&wt_dir, &["rev-parse", "--abbrev-ref", "HEAD"])
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| format!("race/{dir_name}/{dir_label}"));
        let cand_id = format!("cand-{}", idx + 1);
        let diff = if !base_oid.is_empty() {
            compute_worktree_diff_metrics(&wt_dir, &base_oid).unwrap_or_default()
        } else {
            DiffMetrics::default()
        };
        let (dirty_files, dirty_unknown) = count_uncommitted_files(&wt_dir);
        let metrics = CandidateMetrics {
            diff,
            dirty_files,
            dirty_unknown,
            ..CandidateMetrics::default()
        };
        let score = score_candidate(&metrics);
        candidates.push(CandidateLane {
            edits_withheld: None,
            id: cand_id,
            label: dir_label,
            provider: "recovered".to_string(),
            model: None,
            branch,
            worktree_path: wt_dir.to_string_lossy().into_owned(),
            base_oid: base_oid.clone(),
            status: CandidateStatus::Provisioned,
            metrics,
            score,
            error: Some("Recovered orphaned race worktree after restart.".to_string()),
            saved_refs: Vec::new(),
            saved_files: 0,
            unsaved_commits: Vec::new(),
        });
    }

    if candidates.is_empty() {
        return None;
    }

    let created_at_ms = now_ms();
    Some(BestOfNRace {
        id: dir_name.to_string(),
        repo_path: repo_canon.to_string(),
        title: format!("Recovered race {dir_name}"),
        prompt: "Recovered from orphaned .gitpulse/races worktrees.".to_string(),
        base_branch,
        base_oid,
        created_at: created_at_ms.to_string(),
        created_at_ms,
        status: RaceStatus::ReadyForSelection,
        winner_id: None,
        candidates,
    })
}

#[cfg(feature = "research-patch-fusion")]
fn resolve_candidate_tree_oid_in_quarantine(
    repo: &Path,
    cand: &CandidateLane,
    quarantine: &ObjectQuarantine,
    alternates: &OsStr,
    idx: usize,
) -> Result<String, CommandError> {
    let wt = Path::new(&cand.worktree_path);
    if wt.is_dir() {
        let index_file = quarantine.path().join(format!("fusion-cand-{idx}.index"));
        let (tree_oid, _) =
            synthesize_worktree_tree_in_quarantine(wt, quarantine.path(), alternates, &index_file)?;
        return Ok(tree_oid);
    }
    let commit_oid = git_text(repo, &["rev-parse", "--verify", &cand.branch])?;
    resolve_tree_oid(repo, commit_oid.trim()).map_err(|e| CommandError::plain(e.to_string()))
}

#[cfg(feature = "research-patch-fusion")]
fn build_candidate_patches(
    repo: &Path,
    base_oid: &str,
    eligible: &[(&CandidateLane, String)],
    quarantine_dir: &Path,
    alternates: &OsStr,
) -> Result<(Vec<CandidatePatch>, BTreeMap<String, CandidateEvidence>), CommandError> {
    let mut patches = Vec::with_capacity(eligible.len());
    let mut evidence = BTreeMap::new();
    for (cand, tree_oid) in eligible {
        let out = git_captured_quarantined(
            repo,
            &["diff", "--no-ext-diff", "--unified=3", base_oid, tree_oid],
            quarantine_dir,
            alternates,
            None,
            None,
            DEFAULT_TIMEOUT,
        )?;
        if !out.success {
            return Err(CommandError::plain(format!(
                "git diff {base_oid}..{tree_oid} failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        let diff_text = String::from_utf8_lossy(&out.stdout).into_owned();
        let patch = CandidatePatch::from_diff(
            cand.id.clone(),
            base_oid.to_string(),
            Some(tree_oid.clone()),
            diff_text,
            cand.metrics.clone(),
        )
        .map_err(|e| CommandError::plain(e.to_string()))?;
        patches.push(patch);
        evidence.insert(
            cand.id.clone(),
            CandidateEvidence {
                base_tests_passed: cand.metrics.ci.as_ref().map(|ci| ci.all_passed),
                ..CandidateEvidence::default()
            },
        );
    }
    Ok((patches, evidence))
}

fn lane_to_save<'a>(race_id: &'a str, cand: &'a CandidateLane) -> LaneToSave<'a> {
    LaneToSave {
        race_id,
        candidate_id: &cand.id,
        branch: &cand.branch,
        worktree_path: &cand.worktree_path,
        base_oid: &cand.base_oid,
        unsaved: &cand.unsaved_commits,
    }
}

/// Retires one candidate lane through `gate` (the harness command gate promotion
/// uses): see [`retire_lane`]. `running` says why its agent may still be at work,
/// which keeps the lane as it is; `wait` is how long to wait for anything else in it.
fn retire_candidate_lane(
    repo_path: &str,
    race_id: &str,
    cand: &CandidateLane,
    running: Option<&str>,
    wait: &mut Duration,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> RetiredCandidateOutcome {
    let retired = match running {
        Some(why) => RetiredLane {
            errors: vec![format!("This lane stays, because {why}")],
            ..RetiredLane::default()
        },
        None => retire_lane(repo_path, &lane_to_save(race_id, cand), wait, gate),
    };
    RetiredCandidateOutcome {
        candidate_id: cand.id.clone(),
        branch: cand.branch.clone(),
        worktree_path: cand.worktree_path.clone(),
        worktree_removed: retired.worktree_removed,
        branch_deleted: retired.branch_deleted,
        error: (!retired.errors.is_empty()).then(|| retired.errors.join("; ")),
        saved_refs: retired.saved.refs,
        saved_files: retired.saved.files,
        unsaved_commit: retired.unsaved,
    }
}

/// Adds to an error where work was saved, so that it is not the only thing lost.
fn naming_saved_refs(err: CommandError, refs: &[String]) -> CommandError {
    if refs.is_empty() {
        return err;
    }
    err.wrap(|e| {
        format!(
            "{e}. The work of the removed lanes is saved under: {}",
            refs.join(", ")
        )
    })
}

/// Notes on each candidate where its work was saved. A lane this attempt saved
/// nothing for keeps what an earlier attempt noted.
fn record_saved_work(race: &mut BestOfNRace, retired: &[RetiredCandidateOutcome]) {
    for outcome in retired {
        let Some(cand) = race
            .candidates
            .iter_mut()
            .find(|c| c.id == outcome.candidate_id)
        else {
            continue;
        };
        if !outcome.saved_refs.is_empty() {
            cand.saved_refs.clone_from(&outcome.saved_refs);
            cand.saved_files = outcome.saved_files;
        }
        if outcome.worktree_removed && outcome.branch_deleted {
            cand.unsaved_commits.clear();
        } else if let Some(oid) = &outcome.unsaved_commit {
            if !cand.unsaved_commits.contains(oid) {
                cand.unsaved_commits.push(oid.clone());
            }
        }
    }
}

/// The candidates `retired` reports fully gone: worktree and branch both.
fn fully_retired(retired: &[RetiredCandidateOutcome]) -> HashSet<String> {
    retired
        .iter()
        .filter(|r| r.worktree_removed && r.branch_deleted)
        .map(|r| r.candidate_id.clone())
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CandidateTrustExclusion {
    Retired,
    OwnChecks,
    Failed,
    VerificationFailed,
}

/// Shared candidate trust predicate used by both `build_comparison_matrix` and
/// Study 007 `evaluate_race_fusion` so untrusted lanes (`Retired`, `Failed`,
/// `own_checks.is_some()`, or verified `all_passed == false`) are excluded
/// consistently before winner selection or tree resolution.
fn candidate_trust_exclusion(
    status: CandidateStatus,
    own_checks: Option<&str>,
    ci_all_passed: Option<bool>,
) -> Option<CandidateTrustExclusion> {
    if status == CandidateStatus::Retired {
        return Some(CandidateTrustExclusion::Retired);
    }
    if own_checks.is_some() {
        return Some(CandidateTrustExclusion::OwnChecks);
    }
    if status == CandidateStatus::Failed {
        return Some(CandidateTrustExclusion::Failed);
    }
    if ci_all_passed == Some(false) {
        return Some(CandidateTrustExclusion::VerificationFailed);
    }
    None
}

fn build_comparison_matrix(race: &BestOfNRace) -> ComparisonMatrix {
    let mut rows: Vec<ComparisonRow> = race
        .candidates
        .iter()
        .map(|c| ComparisonRow {
            rank: 0,
            candidate_id: c.id.clone(),
            label: c.label.clone(),
            provider: c.provider.clone(),
            model: c.model.clone(),
            branch: c.branch.clone(),
            status: c.status,
            ci_passed: c.score.ci_passed,
            ci_narrowed: c.metrics.ci.as_ref().is_some_and(|ci| ci.narrowed),
            own_checks: c.metrics.ci.as_ref().and_then(|ci| ci.own_checks.clone()),
            edits_withheld: c.edits_withheld.clone(),
            ci_summary: c
                .metrics
                .ci
                .as_ref()
                .map(|ci| ci.summary.clone())
                .unwrap_or_else(|| "not verified".to_string()),
            files_changed: c.metrics.diff.files_changed,
            insertions: c.metrics.diff.insertions,
            deletions: c.metrics.diff.deletions,
            dirty_files: c.metrics.dirty_files,
            dirty_unknown: c.metrics.dirty_unknown,
            duration_ms: c.metrics.duration_ms,
            cost_usd: c.metrics.cost_usd,
            score: c.score.composite_score,
            rationale: c.score.rationale.clone(),
            duplicate_of: None,
            duplicate_match_kind: None,
        })
        .collect();

    rows.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.candidate_id.cmp(&b.candidate_id))
    });
    for (idx, row) in rows.iter_mut().enumerate() {
        row.rank = idx + 1;
    }

    let duplicate_clusters = annotate_duplicate_candidates(race, &mut rows);

    let recommended_winner_id = rows
        .iter()
        .find(|r| {
            candidate_trust_exclusion(r.status, r.own_checks.as_deref(), r.ci_passed).is_none()
        })
        .map(|r| r.candidate_id.clone());

    ComparisonMatrix {
        race_id: race.id.clone(),
        title: race.title.clone(),
        prompt: race.prompt.clone(),
        recommended_winner_id,
        tie_break_rule: "ci_passed > affected tests passed > unverified > ci_failed; then lower diff churn, lower USD cost, faster duration".to_string(),
        rows,
        duplicate_clusters,
    }
}

/// Clusters non-retired Best-of-N candidates strictly against local Git objects
/// and annotates duplicate rows with their highest-ranked canonical peer.
fn annotate_duplicate_candidates(
    race: &BestOfNRace,
    rows: &mut [ComparisonRow],
) -> Vec<DedupCluster> {
    let repo = Path::new(&race.repo_path);
    if race.base_oid.is_empty() || !repo.exists() {
        return Vec::new();
    }

    let rank_by_id: HashMap<String, usize> = rows
        .iter()
        .map(|r| (r.candidate_id.clone(), r.rank))
        .collect();

    let candidates: Vec<DiffCandidate> = rows
        .iter()
        .filter(|r| r.status != CandidateStatus::Retired && !r.branch.is_empty())
        .filter(|r| git_text(repo, &["rev-parse", "--verify", &r.branch]).is_ok())
        .map(|r| DiffCandidate {
            id: r.candidate_id.clone(),
            base_rev: race.base_oid.clone(),
            head_rev: r.branch.clone(),
        })
        .collect();

    if candidates.len() < 2 {
        return Vec::new();
    }

    let Ok(report) = cluster_diff_candidates(repo, &candidates, DEFAULT_TYPE3_THRESHOLD) else {
        return Vec::new();
    };

    let mut all_clusters =
        Vec::with_capacity(report.deterministic_clusters.len() + report.advisory_clusters.len());
    for mut cluster in report
        .deterministic_clusters
        .into_iter()
        .chain(report.advisory_clusters.into_iter())
    {
        cluster
            .member_ids
            .sort_by_key(|id| rank_by_id.get(id).copied().unwrap_or(usize::MAX));
        if let Some(first) = cluster.member_ids.first() {
            cluster.canonical_id = first.clone();
        }
        for member_id in cluster.member_ids.iter().skip(1) {
            if let Some(row) = rows.iter_mut().find(|r| &r.candidate_id == member_id) {
                let should_set = match row.duplicate_match_kind {
                    None => true,
                    Some(prev) => !prev.is_deterministic() && cluster.deterministic,
                };
                if should_set {
                    row.duplicate_of = Some(cluster.canonical_id.clone());
                    row.duplicate_match_kind = Some(cluster.match_kind);
                }
            }
        }
        all_clusters.push(cluster);
    }
    all_clusters
}

/// Read-only ephemeral tree snapshot of a candidate worktree synthesized inside
/// an isolated temporary index and [`ObjectQuarantine`].
///
/// Captures both committed `HEAD` state and any uncommitted tracked, staged, or
/// non-ignored untracked edits without creating commits, updating refs,
/// modifying the worktree index, or writing a single byte to the main
/// repository object database. Dropping this value deletes the quarantine and
/// temporary index.
#[derive(Debug)]
pub struct EphemeralWorktreeSnapshot {
    pub tree_oid: String,
    pub is_dirty: bool,
    pub dirty_paths: Vec<String>,
    quarantine: ObjectQuarantine,
    alternates: OsString,
}

impl EphemeralWorktreeSnapshot {
    /// Synthesizes a quarantined ephemeral tree snapshot for `worktree_path`.
    pub fn capture(worktree_path: &Path) -> Result<Self, CommandError> {
        let repo = validate_repo(&worktree_path.to_string_lossy())?;
        let quarantine =
            ObjectQuarantine::new(&repo).map_err(|e| CommandError::plain(e.to_string()))?;
        let repo_objects = resolve_git_common_dir(&repo)?.join("objects");
        let alternates = std::env::join_paths([&repo_objects])
            .map_err(|e| CommandError::plain(format!("alternates: {e}")))?;
        let temp_index = quarantine.path().join("ephemeral.index");
        let (tree_oid, dirty_paths) = synthesize_worktree_tree_in_quarantine(
            &repo,
            quarantine.path(),
            &alternates,
            &temp_index,
        )?;
        let is_dirty = !dirty_paths.is_empty();
        Ok(Self {
            tree_oid,
            is_dirty,
            dirty_paths,
            quarantine,
            alternates,
        })
    }

    /// Path to the scratch `GIT_OBJECT_DIRECTORY` owning `tree_oid`.
    pub fn quarantine_dir(&self) -> &Path {
        self.quarantine.path()
    }

    /// Runs a read-only `git` command in `repo` with `GIT_OBJECT_DIRECTORY`
    /// pointed at this snapshot's quarantine and `GIT_ALTERNATE_OBJECT_DIRECTORIES`
    /// pointing at the main repository ODB.
    pub(crate) fn run_git(&self, repo: &Path, args: &[&str]) -> Result<BoundedRun, CommandError> {
        git_captured_quarantined(
            repo,
            args,
            self.quarantine.path(),
            &self.alternates,
            None,
            None,
            DEFAULT_TIMEOUT,
        )
    }
}

/// Synthesizes a tree OID for `worktree` (reflecting `HEAD` plus any
/// uncommitted non-ignored edits excluding `.gitpulse` metadata) into
/// `quarantine_dir` using `index_file`. Never writes to the main ODB or real
/// worktree index.
pub(crate) fn synthesize_worktree_tree_in_quarantine(
    worktree: &Path,
    quarantine_dir: &Path,
    alternates: &OsStr,
    index_file: &Path,
) -> Result<(String, Vec<String>), CommandError> {
    let wt_str = worktree.to_string_lossy();
    let dirty_paths: Vec<String> = user_changed_paths(&wt_str)
        .map(|(paths, _)| {
            paths
                .into_iter()
                .filter(|p| !is_gitpulse_metadata_path(p))
                .collect()
        })
        .unwrap_or_default();

    if dirty_paths.is_empty() {
        let tree_oid = git_text(worktree, &["rev-parse", "--verify", "HEAD^{tree}"])?
            .trim()
            .to_string();
        return Ok((tree_oid, Vec::new()));
    }

    // Refused by the repository's hooks or settings; see lane_hooks.
    if let Some(why) = index_write_refusal(worktree) {
        return Err(CommandError::plain(format!(
            "The uncommitted changes were not read: {why}."
        )));
    }

    let read_tree = git_captured_quarantined(
        worktree,
        &["read-tree", "HEAD"],
        quarantine_dir,
        alternates,
        Some(index_file),
        None,
        DEFAULT_TIMEOUT,
    )?;
    if !read_tree.success {
        return Err(CommandError::plain(format!(
            "git read-tree HEAD failed: {}",
            String::from_utf8_lossy(&read_tree.stderr).trim()
        )));
    }

    let mut stdin_paths = Vec::new();
    for rel in &dirty_paths {
        stdin_paths.extend_from_slice(rel.as_bytes());
        stdin_paths.push(0);
    }
    let update = git_captured_quarantined(
        worktree,
        &["update-index", "--add", "--remove", "-z", "--stdin"],
        quarantine_dir,
        alternates,
        Some(index_file),
        Some(&stdin_paths),
        DEFAULT_TIMEOUT,
    )?;
    if !update.success {
        return Err(CommandError::plain(format!(
            "git update-index failed while capturing ephemeral worktree snapshot: {}",
            String::from_utf8_lossy(&update.stderr).trim()
        )));
    }

    let write_tree = git_captured_quarantined(
        worktree,
        &["write-tree"],
        quarantine_dir,
        alternates,
        Some(index_file),
        None,
        DEFAULT_TIMEOUT,
    )?;
    if !write_tree.success {
        return Err(CommandError::plain(format!(
            "git write-tree failed while capturing ephemeral worktree snapshot: {}",
            String::from_utf8_lossy(&write_tree.stderr).trim()
        )));
    }
    let tree_oid = String::from_utf8_lossy(&write_tree.stdout)
        .trim()
        .to_string();
    Ok((tree_oid, dirty_paths))
}

/// Computes `DiffMetrics` for a candidate worktree against `base_oid`,
/// including uncommitted working-tree edits via a read-only ephemeral tree
/// snapshot in an isolated [`ObjectQuarantine`] (zero main-ODB writes).
pub fn compute_worktree_diff_metrics(
    worktree_path: &Path,
    base_oid: &str,
) -> Result<DiffMetrics, CommandError> {
    // Refused by the repository's hooks or settings; see lane_hooks.
    if let Some(why) = program_refusal(worktree_path) {
        return Err(CommandError::plain(why));
    }
    let repo = validate_repo(&worktree_path.to_string_lossy())?;
    let mut totals = DiffMetrics::default();
    let mut files = HashSet::new();

    let snapshot = EphemeralWorktreeSnapshot::capture(&repo)?;
    if let Ok(out) = snapshot.run_git(&repo, &["diff", "--numstat", base_oid, &snapshot.tree_oid]) {
        if out.success {
            let text = String::from_utf8_lossy(&out.stdout);
            parse_numstat_into(&text, &mut files, &mut totals);
        }
    }
    totals.files_changed = files.len();
    Ok(totals)
}

/// Lists changed files between `from` and a candidate worktree's ephemeral
/// snapshot (committed + uncommitted edits) with zero writes to the main ODB.
pub fn compare_worktree_files_ephemeral(
    repo_path: &str,
    from: &str,
    worktree_path: &str,
) -> Result<CompareFiles, CommandError> {
    let repo = validate_repo(repo_path)?;
    let wt = validate_repo(worktree_path)?;
    let snapshot = EphemeralWorktreeSnapshot::capture(&wt)?;
    let out = snapshot.run_git(
        &repo,
        &[
            "diff",
            "--numstat",
            "--find-renames",
            from,
            &snapshot.tree_oid,
        ],
    )?;
    if !out.success {
        return Err(CommandError::plain(format!(
            "git diff --numstat {from} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut files = Vec::new();
    for line in text.lines() {
        let mut parts = line.splitn(3, '\t');
        let (Some(ins), Some(del), Some(path)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        if path.is_empty() {
            continue;
        }
        let additions = ins.parse::<usize>().unwrap_or(0);
        let deletions = del.parse::<usize>().unwrap_or(0);
        let status_code = if deletions == 0 && additions > 0 {
            "A".to_string()
        } else if additions == 0 && deletions > 0 {
            "D".to_string()
        } else {
            "M".to_string()
        };
        files.push(CommitFileChange {
            path: path.to_string(),
            status_code,
            additions,
            deletions,
        });
    }
    Ok(CompareFiles {
        files,
        truncated: out.incomplete.is_some(),
        truncation_reason: out
            .incomplete
            .is_some()
            .then(|| "diff file list exceeded output cap".to_string()),
    })
}

/// Computes a unified diff between `from` and a candidate worktree's ephemeral
/// snapshot (committed + uncommitted edits) with zero writes to the main ODB.
pub fn compare_worktree_diff_ephemeral(
    repo_path: &str,
    from: &str,
    worktree_path: &str,
    file_path: Option<&str>,
    ignore_whitespace: bool,
) -> Result<DiffPayload, CommandError> {
    let repo = validate_repo(repo_path)?;
    let wt = validate_repo(worktree_path)?;
    let snapshot = EphemeralWorktreeSnapshot::capture(&wt)?;
    let mut args = vec!["diff", "--no-ext-diff", "--no-color", "--unified=3"];
    if ignore_whitespace {
        args.push("-w");
    }
    args.push(from);
    args.push(&snapshot.tree_oid);
    if let Some(fp) = file_path {
        args.push("--");
        args.push(fp);
    }
    let out = snapshot.run_git(&repo, &args)?;
    if !out.success {
        return Err(CommandError::plain(format!(
            "git diff {from} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(DiffPayload {
        text: String::from_utf8_lossy(&out.stdout).into_owned(),
        truncated: out.incomplete.is_some(),
        truncation_reason: out
            .incomplete
            .is_some()
            .then(|| "diff output exceeded byte cap".to_string()),
    })
}

/// Counts uncommitted (staged, unstaged, or untracked) paths inside a candidate
/// worktree so the comparison matrix can flag dirty lanes before promotion, and
/// says whether there may be more: a status that failed or was cut short is not
/// a clean lane. For showing only. What is saved, removed or promoted asks Git
/// itself.
fn count_uncommitted_files(worktree_path: &Path) -> (usize, bool) {
    if program_refusal(worktree_path).is_some() {
        return (0, true);
    }
    match user_changed_paths_before_removal(&worktree_path.to_string_lossy()) {
        Ok((paths, truncated)) => (paths.len(), truncated),
        Err(_) => (0, true),
    }
}

fn parse_numstat_into(stdout: &str, files: &mut HashSet<String>, totals: &mut DiffMetrics) {
    for line in stdout.lines() {
        let mut parts = line.splitn(3, '\t');
        let (Some(ins), Some(del), Some(path)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        if !path.is_empty() {
            files.insert(path.to_string());
        }
        if let Ok(n) = ins.parse::<usize>() {
            totals.insertions = totals.insertions.saturating_add(n);
        }
        if let Ok(n) = del.parse::<usize>() {
            totals.deletions = totals.deletions.saturating_add(n);
        }
    }
}

fn start_race_with_launcher_inner(
    coord: CoordinatorRef,
    repo_path: &str,
    title: &str,
    prompt: &str,
    specs: &[BestOfNCandidateSpec],
    worktree_parent_dir: Option<&Path>,
    launch: RaceLaunch<'_>,
) -> Result<BestOfNRace, CommandError> {
    // The race's consent is spent here; each candidate carries proof of it.
    let RaceLaunch {
        launcher,
        consent: RaceConsent { _private: () },
        route,
    } = launch;
    let candidate_consent = CandidateConsent(());
    if let Some(why) = program_refusal(Path::new(repo_path)) {
        return Err(CommandError::plain(format!(
            "Nothing was started. {why}. A race or a campaign cannot run agents in this repository."
        )));
    }
    let race = coord.as_ref().create_race_on(
        route,
        repo_path,
        title,
        prompt,
        specs,
        worktree_parent_dir,
    )?;

    let mut launched_ids = Vec::with_capacity(race.candidates.len());
    let mut launch_errors: Vec<(String, String)> = Vec::new();

    let timeout = coord.as_ref().candidate_timeout();

    for cand in &race.candidates {
        let req = CandidateLaunchRequest {
            race_id: race.id.clone(),
            candidate_id: cand.id.clone(),
            repo_path: race.repo_path.clone(),
            worktree_path: cand.worktree_path.clone(),
            provider: cand.provider.clone(),
            model: cand.model.clone(),
            prompt: race.prompt.clone(),
            consent: candidate_consent.clone(),
        };
        // Until the launch says how to tell, a cancel must not take the lane.
        coord.as_ref().note_agent_end(
            &race.id,
            &cand.id,
            Arc::new(|_| Err("its agent is still being started".into())),
        );
        let started_at = Instant::now();
        let completed = Arc::new(AtomicBool::new(false));
        let (done_tx, done_rx) = mpsc::channel::<()>();

        let coord_cb = coord.clone();
        let cb_race_id = race.id.clone();
        let cb_cand_id = cand.id.clone();
        let cb_completed = Arc::clone(&completed);
        let cb_done_tx = done_tx.clone();
        let on_complete: OnCandidateComplete = Box::new(move |outcome| {
            if cb_completed.swap(true, Ordering::AcqRel) {
                return;
            }
            let _ = cb_done_tx.send(());
            coord_cb
                .as_ref()
                .clear_active_session(&cb_race_id, &cb_cand_id);
            let _ = coord_cb.as_ref().record_candidate_run(
                &cb_race_id,
                &cb_cand_id,
                outcome.duration_ms,
                outcome.cost_usd,
                outcome.error,
            );
        });

        match launcher.launch(req, on_complete) {
            Ok(mut handle) => {
                match handle.ended.take() {
                    Some(ended) => coord.as_ref().note_agent_end(&race.id, &cand.id, ended),
                    None => coord.as_ref().forget_agent_end(&race.id, &cand.id),
                }
                if !timeout.is_zero() && !completed.load(Ordering::Acquire) {
                    handle.attach_watchdog_cancel(done_tx);
                    let wd_coord = coord.clone();
                    let wd_race_id = race.id.clone();
                    let wd_cand_id = cand.id.clone();
                    let wd_completed = Arc::clone(&completed);
                    let _ = crate::supervisor::spawn_one_of_many(
                        format!("best-of-n-timeout-{}", cand.id),
                        "best-of-N time limit",
                        move || {
                            if matches!(
                                done_rx.recv_timeout(timeout),
                                Err(mpsc::RecvTimeoutError::Timeout)
                            ) {
                                if wd_completed.swap(true, Ordering::AcqRel) {
                                    return;
                                }
                                let active = wd_coord
                                    .as_ref()
                                    .active_sessions
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                                    .remove(&(wd_race_id.clone(), wd_cand_id.clone()));
                                if let Some(handle) = active {
                                    handle.terminate();
                                }
                                let elapsed_ms = started_at.elapsed().as_millis() as u64;
                                let _ = wd_coord.as_ref().record_candidate_run(
                                    &wd_race_id,
                                    &wd_cand_id,
                                    elapsed_ms,
                                    0.0,
                                    Some(format!(
                                        "Candidate timed out after {}ms and was terminated.",
                                        timeout.as_millis()
                                    )),
                                );
                            }
                        },
                    );
                }
                if !completed.load(Ordering::Acquire) {
                    coord
                        .as_ref()
                        .active_sessions
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .insert((race.id.clone(), cand.id.clone()), handle);
                }
                launched_ids.push(cand.id.clone());
            }
            Err(err) => {
                let _ = done_tx.send(());
                coord.as_ref().forget_agent_end(&race.id, &cand.id);
                launch_errors.push((cand.id.clone(), err.into_message()));
            }
        }
    }

    let updated = {
        let mut guard = coord
            .as_ref()
            .races
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stored = guard
            .get_mut(&race.id)
            .ok_or_else(|| CommandError::plain(format!("Unknown Best-of-N race '{}'.", race.id)))?;
        for cand_id in &launched_ids {
            if let Some(cand) = stored.candidates.iter_mut().find(|c| c.id == *cand_id) {
                // Keep Completed/Failed if a synchronous launcher already fired on_complete.
                if cand.status == CandidateStatus::Provisioned {
                    cand.status = CandidateStatus::Running;
                }
            }
        }
        for (cand_id, err_msg) in &launch_errors {
            if let Some(cand) = stored.candidates.iter_mut().find(|c| c.id == *cand_id) {
                cand.status = CandidateStatus::Failed;
                cand.error = Some(err_msg.clone());
            }
        }
        if stored.candidates.iter().all(|c| {
            matches!(
                c.status,
                CandidateStatus::Completed | CandidateStatus::Failed
            )
        }) && stored.status == RaceStatus::Running
        {
            stored.status = RaceStatus::ReadyForSelection;
        }
        stored.clone()
    };
    save_race(&updated)?;
    coord.as_ref().emit_race_updated(&updated);
    Ok(updated)
}

fn map_land_error_to_command_error(winner_id: &str, err: LandError) -> CommandError {
    match err {
        LandError::Conflict {
            message,
            paths,
            total,
        } => {
            let preview = if paths.is_empty() {
                String::new()
            } else {
                format!(" (conflicting files: {} of {total})", paths.join(", "))
            };
            CommandError::plain(format!(
                "Cannot promote '{winner_id}': merge conflict in LandQueue — {message}{preview}"
            ))
        }
        other => CommandError::plain(format!(
            "Failed to promote '{winner_id}' through LandQueue: {other}"
        )),
    }
}

fn is_gitpulse_metadata_path(rel_path: &str) -> bool {
    let normalized = rel_path.trim_matches('/');
    normalized == ".gitpulse" || normalized.starts_with(".gitpulse/")
}

/// Commits what an agent left uncommitted (tracked and non-ignored edits) in
/// its own lane, attributed to `session`, after validating through `gate`
/// (`harness_policy_gate`). Every refusal starts with `refusal`. Best-of-N and
/// campaigns both use it.
///
/// Never auto-commits ignored files (excluded by `user_changed_paths_before_removal`),
/// `.gitpulse` metadata, runtime state artifacts, or files rejected by `gate`.
pub(crate) fn commit_lane_leftovers(
    worktree_path: &str,
    refusal: &str,
    message: &str,
    session: &CommitSessionContext,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> Result<bool, CommandError> {
    let (dirty_paths, truncated) = user_changed_paths_before_removal(worktree_path)
        .map_err(|e| {
            e.wrap(|e| {
                format!(
                    "{refusal}: its worktree couldn't be checked for uncommitted files, so nothing was merged: {e}"
                )
            })
        })?;
    if truncated {
        return Err(CommandError::plain(format!(
            "{refusal}: it has more changed files than can be listed; commit them by hand first."
        )));
    }
    // Git neither adds nor merges these, so the lane would land without them.
    let notes = index_notes(Path::new(worktree_path)).map_err(CommandError::plain)?;
    if !notes.hidden.is_empty() {
        let files: Vec<&str> = notes.hidden.iter().map(String::as_str).collect();
        return Err(CommandError::plain(format!(
            "{refusal}: these files are changed, but marked assume-unchanged or skip-worktree, so they would be left out: {}. \
             Clear the marks with `git update-index`, or restore the files. Nothing was merged.",
            named(&files)
        )));
    }
    let snapshot_paths: Vec<String> = dirty_paths
        .into_iter()
        .filter(|path| !is_gitpulse_metadata_path(path))
        .collect();
    if snapshot_paths.is_empty() {
        return Ok(false);
    }
    let hooks = unattended_hooks(Path::new(worktree_path));
    if !hooks.is_empty() {
        return Err(CommandError::plain(format!(
            "{refusal}: this repository runs its own Git hooks ({}). Look at the changes in {worktree_path}, commit them yourself there, then go on.",
            hooks.join(", ")
        )));
    }
    if snapshot_paths.len() > MAX_AUTO_SNAPSHOT_FILES {
        return Err(CommandError::plain(format!(
            "{refusal}: {} uncommitted files exceed the limit of {MAX_AUTO_SNAPSHOT_FILES}; commit them by hand first.",
            snapshot_paths.len()
        )));
    }

    let mut add_argv: Vec<&str> = Vec::with_capacity(2 + snapshot_paths.len());
    add_argv.push("add");
    add_argv.push("--");
    for path in &snapshot_paths {
        add_argv.push(path.as_str());
    }
    gate(&GateArgv::plain_args(&add_argv))?;

    let mut commit_argv: Vec<&str> = Vec::with_capacity(5 + snapshot_paths.len());
    commit_argv.push("commit");
    commit_argv.push("--only");
    commit_argv.push("-m");
    commit_argv.push(message);
    commit_argv.push("--");
    for path in &snapshot_paths {
        commit_argv.push(path.as_str());
    }
    gate(&GateArgv::plain_args(&commit_argv))?;

    GitWriter::commit_files_with_session(worktree_path, message, &snapshot_paths, Some(session))?;
    Ok(true)
}

/// What became of the winner's lane.
#[derive(Default)]
struct WinnerTeardown {
    worktree_removed: bool,
    removal_error: Option<String>,
    branch_deleted: bool,
    branch_error: Option<String>,
    left: WorktreeRemoval,
}

/// Removes the lane of a winner that has landed. `lane.base_oid` is the commit
/// that landed: whatever was committed after it is saved first, as for a losing
/// lane, since after a squash nothing else holds it. `running` says why its agent
/// may still be at work; `wait` is how long to wait for anything else in it.
fn teardown_winner_lane(
    repo_path: &str,
    repo: &Path,
    lane: &LaneToSave<'_>,
    squash: bool,
    running: Option<&str>,
    wait: &mut Duration,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> WinnerTeardown {
    let kept = |why: String| WinnerTeardown {
        removal_error: Some(why),
        ..WinnerTeardown::default()
    };
    if let Some(why) = running {
        return kept(format!("The winner's lane was kept, because {why}"));
    }
    if let Some(why) =
        crate::harness::branch_protection::lane_hold(Path::new(repo_path), lane.branch)
    {
        return kept(why);
    }
    let clean = user_changed_paths_before_removal(lane.worktree_path)
        .map(|(dirty, truncated)| dirty.is_empty() && !truncated)
        .unwrap_or(false);
    if !clean {
        return kept(
            "Winner worktree has uncommitted changes or could not be checked, so it was kept."
                .to_string(),
        );
    }
    let left = match save_and_remove_worktree(repo_path, repo, lane, false, wait, gate) {
        Ok(left) => left,
        Err(why) => return kept(why),
    };
    let deleted = delete_winner_branch(repo_path, repo, lane, squash, gate);
    WinnerTeardown {
        worktree_removed: true,
        removal_error: None,
        branch_deleted: deleted.is_ok(),
        branch_error: deleted.err(),
        left,
    }
}

/// Deletes the winner's branch. Without a squash that is `git branch -d`, which
/// itself refuses a branch with commits that are not merged.
fn delete_winner_branch(
    repo_path: &str,
    repo: &Path,
    lane: &LaneToSave<'_>,
    squash: bool,
    gate: &mut dyn FnMut(&GateArgv<'_>) -> Result<(), CommandError>,
) -> Result<(), String> {
    let argv =
        GitWriter::delete_branch_argv(lane.branch, squash).map_err(CommandError::into_message)?;
    let words: Vec<&str> = argv.iter().map(String::as_str).collect();
    gate(&GateArgv::plain_line(&words)).map_err(CommandError::into_message)?;
    let checked = if squash {
        save_branch_tip(repo, lane, gate)?
    } else {
        None
    };
    let (deleted, confirmed) = GitWriter::delete_branch_confirmed(repo_path, lane.branch, squash)
        .map_err(CommandError::into_message)?;
    match checked {
        // A promoted lane has no second attempt; the error carries the commit.
        Some(checked) => save_deleted_tip(
            repo,
            lane,
            &checked,
            confirmed.then_some(deleted),
            &mut None,
            gate,
        ),
        None => Ok(()),
    }
}

/// Structured Mavi-backed [`CandidateLauncher`] for Best-of-N races.
///
/// Spawns headless Mavi structured sessions (`claude`, `codex`) in
/// `"preapproved"` permission mode under Waylode's effective workspace
/// isolation policy, subscribes to Mavi's turn-completion summaries to capture
/// exact `cost_usd`, duration, and failure reason, and refuses unsupported
/// providers (`grok`, `agy`, `manvi`, etc.) up front.
#[cfg(feature = "gui")]
pub struct MaviCandidateLauncher {
    app: Option<tauri::AppHandle>,
    mavi: crate::mavi::MaviState,
    program_override: Option<String>,
    policy_override: Option<crate::isolation::policy::IsolationPolicy>,
}

#[cfg(feature = "gui")]
impl MaviCandidateLauncher {
    pub fn new(app: tauri::AppHandle, mavi: crate::mavi::MaviState) -> Self {
        Self {
            app: Some(app),
            mavi,
            program_override: None,
            policy_override: None,
        }
    }

    // The one test that uses this needs both.
    #[cfg(all(test, unix, feature = "gui"))]
    pub(crate) fn with_test_overrides(
        mavi: crate::mavi::MaviState,
        program_override: Option<String>,
        policy_override: Option<crate::isolation::policy::IsolationPolicy>,
    ) -> Self {
        Self {
            app: None,
            mavi,
            program_override,
            policy_override,
        }
    }

    /// Maps a Best-of-N candidate provider name onto its structured Mavi
    /// backend, refusing unsupported providers (`grok`, `agy`, `manvi`, etc.)
    /// up front with a clear error message.
    pub fn resolve_backend(provider: &str) -> Result<crate::mavi::MaviBackend, CommandError> {
        let normalized = provider.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "claude" => Ok(crate::mavi::MaviBackend::Claude),
            "codex" => Ok(crate::mavi::MaviBackend::Codex),
            other => Err(CommandError::plain(format!(
                "Provider '{other}' is not supported by Manvi structured Best-of-N execution (supported providers: claude, codex)."
            ))),
        }
    }
}

#[cfg(feature = "gui")]
impl CandidateLauncher for MaviCandidateLauncher {
    fn launch(
        &self,
        req: CandidateLaunchRequest,
        on_complete: OnCandidateComplete,
    ) -> Result<ActiveCandidateHandle, CommandError> {
        let backend = Self::resolve_backend(&req.provider)?;
        if self.mavi.available_slots() == 0 {
            return Err(CommandError::plain(format!(
                "Manvi live session limit ({}) reached; wait for an active session to finish before launching more Best-of-N candidates.",
                crate::mavi::MAX_LIVE
            )));
        }

        let started_at = Instant::now();
        let on_complete_slot = Arc::new(Mutex::new(Some(on_complete)));
        let app_for_emit = self.app.clone();
        let mavi_for_stop = self.mavi.clone();

        let emit: crate::mavi::session::Emit = Arc::new(move |name, payload| {
            if let Some(app) = &app_for_emit {
                use tauri::Emitter;
                let _ = app.emit(name, payload.clone());
            }
            if name != crate::mavi::session::STATUS_EVENT {
                return;
            }
            let phase = payload.get("phase").and_then(serde_json::Value::as_str);
            let turns = payload
                .get("turns")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            let turn_done = phase == Some("idle") && turns >= 1;
            let ended = phase == Some("ended");
            if !turn_done && !ended {
                return;
            }
            let cb = on_complete_slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some(complete) = cb {
                let cost_usd = payload
                    .get("cost_usd")
                    .and_then(serde_json::Value::as_f64)
                    .filter(|c| c.is_finite() && *c >= 0.0)
                    .unwrap_or(0.0);
                let last_turn = payload.get("last_turn").and_then(serde_json::Value::as_str);
                let exit_ok = payload
                    .get("exit_ok")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                let exit_reason = payload
                    .get("exit")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());

                let error = if turn_done {
                    match last_turn {
                        Some("ok") => None,
                        Some("interrupted") => {
                            Some("Candidate Manvi turn was interrupted.".to_string())
                        }
                        _ => Some("Candidate Manvi turn failed.".to_string()),
                    }
                } else if turns >= 1 && last_turn == Some("ok") && exit_ok {
                    None
                } else {
                    Some(exit_reason.map(str::to_owned).unwrap_or_else(|| {
                        "Candidate Manvi session ended unexpectedly.".to_string()
                    }))
                };

                complete(CandidateRunOutcome {
                    duration_ms: started_at.elapsed().as_millis() as u64,
                    cost_usd,
                    error,
                });

                if turn_done {
                    if let Some(session_id) = payload.get("id").and_then(serde_json::Value::as_str)
                    {
                        mavi_for_stop.stop_session(session_id);
                    }
                }
            }
        });

        let start_req = crate::mavi::StartRequest::for_best_of_n(
            req.worktree_path.clone(),
            backend,
            req.model.clone(),
            &req.consent,
        )
        .one_of_run(
            crate::engine::agent_bus::run_siblings::RunSiblings::Race(req.race_id.clone()),
            &req.candidate_id,
            &req.prompt,
        );
        let summary = self.mavi.start_with_options(
            start_req,
            emit,
            self.program_override.clone(),
            self.policy_override.as_ref(),
        )?;
        let session_id = summary.id;
        // Before anything can stop it: only then is it known what it started.
        let watch = self.mavi.end_watch(&session_id)?;
        if let Err(err) = self.mavi.send_prompt(&session_id, &req.prompt) {
            self.mavi.stop_session(&session_id);
            if let Err(why) = watch.wait(AGENT_END_LIMIT) {
                return Err(err.wrap(|e| format!("{e} (also, {why})")));
            }
            return Err(err);
        }

        let mavi_for_handle = self.mavi.clone();
        let stop_id = session_id.clone();
        let (mavi_for_end, end_id) = (self.mavi.clone(), session_id.clone());
        Ok(ActiveCandidateHandle::new(Some(session_id), move || {
            mavi_for_handle.stop_session(&stop_id);
        })
        .with_ended(move |limit| {
            // A finished candidate reports that before it is asked to stop.
            mavi_for_end.stop_session(&end_id);
            watch.wait(limit)
        }))
    }
}

pub fn shared_coordinator() -> &'static BestOfNCoordinator {
    static COORDINATOR: OnceLock<BestOfNCoordinator> = OnceLock::new();
    COORDINATOR.get_or_init(BestOfNCoordinator::new)
}

/// Wave-3 IPC helper: lists Best-of-N races for `repo_path`.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_best_of_n_list(
    app: tauri::AppHandle,
    repo_path: String,
) -> Result<Vec<BestOfNRaceView>, IpcError> {
    shared_coordinator().ensure_tauri_emitter(&app);
    crate::commands::off_thread(move || {
        let races = shared_coordinator().list_races(Some(&repo_path));
        Ok(races.into_iter().map(|r| r.to_view()).collect())
    })
    .await
}

/// Wave-3 Rust/IPC helper: runs `ci_local` verification inside a candidate lane
/// (hydrating persisted race state on cold start) and returns the updated matrix.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_best_of_n_verify(
    app: tauri::AppHandle,
    repo_path: String,
    race_id: String,
    candidate_id: String,
) -> Result<ComparisonMatrix, IpcError> {
    shared_coordinator().ensure_tauri_emitter(&app);
    crate::commands::off_thread(move || {
        shared_coordinator().verify_candidate_in_repo(&repo_path, &race_id, &candidate_id)
    })
    .await
}

/// Wave-3 Rust/IPC helper: returns the current comparison matrix for `race_id`,
/// hydrating persisted race state from disk on cold start.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_best_of_n_compare(
    repo_path: String,
    race_id: String,
) -> Result<ComparisonMatrix, IpcError> {
    crate::commands::off_thread(move || {
        shared_coordinator().comparison_matrix_in_repo(&repo_path, &race_id)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ci_local::{CiStepResult, CiTestScope};
    use crate::harness::host_route::app_route_for_tests as app_route;
    use crate::procguard::LockedSpawn;
    use std::path::PathBuf;
    use std::process::Command;

    fn git(cwd: &Path, args: &[&str]) -> String {
        let mut cmd = Command::new("git");
        let out = crate::test_support::pin_git(&mut cmd)
            .args([
                "-c",
                "user.email=test@waylode.dev",
                "-c",
                "user.name=Test",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(cwd)
            .output_locked()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[test]
    fn a_consented_candidate_may_edit_its_worktree_and_no_more() {
        use crate::mavi::{claude_args, MaviBackend, StartRequest};
        let (_dir, root) = init_repo();
        let request = StartRequest::for_best_of_n(
            root.to_string_lossy().into_owned(),
            MaviBackend::Claude,
            None,
            &CandidateConsent(()),
        );
        // Its rivals hold the same files dirty: guarded, only the first could work.
        assert!(!request.takes_collision_guard());
        let args = claude_args(&request).expect("arguments");
        assert!(args
            .windows(2)
            .any(|w| w == ["--permission-mode", "dontAsk"]));
        assert_eq!(
            args[args.len() - 11..],
            [
                "--allowedTools",
                "Edit(/**)",
                "--disallowedTools",
                "Edit(.git)",
                "Edit(.devcouncil)",
                "Edit(/.waylode/hooks.*)",
                "Edit(/.waylode/capability-grants.json)",
                "Edit(/.waylode/*-policy.json)",
                "Edit(/.gitpulse/hooks.*)",
                "Edit(/.gitpulse/capability-grants.json)",
                "Edit(/.gitpulse/*-policy.json)",
            ]
        );
        assert!(!args.iter().any(|a| a == "acceptEdits"));
        // What the page sends for the same mode carries no consent.
        let typed: StartRequest =
            serde_json::from_str(r#"{"repoPath":"/lane","mode":"preapproved"}"#).unwrap();
        let typed = claude_args(&typed).expect("arguments");
        assert_eq!(typed[..], args[..args.len() - 11]);
        let forged = r#"{"repoPath":"/lane","mode":"preapproved","worktreeEdits":true}"#;
        assert!(serde_json::from_str::<StartRequest>(forged).is_err());
    }

    fn init_repo() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        git(&root, &["init", "-b", "main", "-q"]);
        crate::test_support::trust_repo(&root);
        std::fs::create_dir_all(root.join(".waylode")).unwrap();
        std::fs::write(
            root.join(".waylode/ci.toml"),
            "[[step]]\nname = \"ok\"\nprogram = \"cargo\"\nargs = [\"--version\"]\n",
        )
        .unwrap();
        std::fs::write(root.join("lib.rs"), "pub fn v() -> i32 { 1 }\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-qm", "initial"]);
        (dir, root)
    }

    fn ci_report(passed: usize, failed: usize, duration_ms: u64) -> CiLocalReport {
        CiLocalReport {
            steps: vec![CiStepResult {
                name: "cargo test".into(),
                command: "cargo test".into(),
                status: if failed == 0 { "passed" } else { "failed" }.into(),
                detail: String::new(),
                duration_ms,
            }],
            passed,
            failed,
            skipped: 0,
            total_duration_ms: duration_ms,
            recorded_commit: String::new(),
            not_recorded_reason: String::new(),
            signal_error: String::new(),
            test_scope: CiTestScope::default(),
        }
    }

    #[test]
    fn scoring_prefers_ci_pass_then_smaller_diff_lower_cost_and_faster_time() {
        let pass_clean = score_candidate(&CandidateMetrics {
            ci: Some(CiVerdictSummary::from_report(&ci_report(4, 0, 5_000))),
            diff: DiffMetrics {
                files_changed: 1,
                insertions: 5,
                deletions: 2,
            },
            dirty_files: 0,
            dirty_unknown: false,
            duration_ms: 5_000,
            cost_usd: 0.05,
        });
        let pass_bloated = score_candidate(&CandidateMetrics {
            ci: Some(CiVerdictSummary::from_report(&ci_report(4, 0, 60_000))),
            diff: DiffMetrics {
                files_changed: 8,
                insertions: 200,
                deletions: 80,
            },
            dirty_files: 0,
            dirty_unknown: false,
            duration_ms: 60_000,
            cost_usd: 0.80,
        });
        let fail_cheap = score_candidate(&CandidateMetrics {
            ci: Some(CiVerdictSummary::from_report(&ci_report(3, 1, 1_000))),
            diff: DiffMetrics {
                files_changed: 1,
                insertions: 1,
                deletions: 0,
            },
            dirty_files: 0,
            dirty_unknown: false,
            duration_ms: 1_000,
            cost_usd: 0.01,
        });
        assert!(pass_clean.composite_score > pass_bloated.composite_score);
        assert!(pass_bloated.composite_score > fail_cheap.composite_score);
    }

    #[test]
    fn a_pass_of_the_affected_tests_ranks_between_a_full_pass_and_no_run() {
        let mut report = ci_report(2, 0, 2_000);
        report.test_scope = CiTestScope {
            mode: "affected".into(),
            reason: "running 1 test file(s) reached by the changed-file set".into(),
            seeds: vec!["src/lib.rs".into()],
            test_files: vec!["src/lib_test.rs".into()],
            fail_closed: false,
        };
        let narrowed = CiVerdictSummary::from_report(&report);
        assert!(narrowed.all_passed && narrowed.narrowed);
        assert!(
            narrowed.summary.contains("affected tests only"),
            "{}",
            narrowed.summary
        );
        let full = CiVerdictSummary::from_report(&ci_report(2, 0, 2_000));
        assert!(full.all_passed && !full.narrowed);
        assert!(!full.summary.contains("affected"), "{}", full.summary);

        // The worst the tie-breakers can take from one, the least from the next.
        let worst = |ci| {
            score_candidate(&CandidateMetrics {
                ci,
                diff: DiffMetrics {
                    files_changed: 90,
                    insertions: 9_000,
                    deletions: 9_000,
                },
                duration_ms: 86_400_000,
                cost_usd: 90.0,
                ..CandidateMetrics::default()
            })
        };
        let best = |ci| {
            score_candidate(&CandidateMetrics {
                ci,
                ..CandidateMetrics::default()
            })
        };
        assert!(
            worst(Some(full)).composite_score > best(Some(narrowed.clone())).composite_score,
            "a full pass outranks any affected-only one"
        );
        let affected = worst(Some(narrowed));
        assert!(affected.composite_score > best(None).composite_score);
        assert_eq!(affected.ci_passed, Some(true), "it can still be promoted");
        assert!(affected.rationale.starts_with("ci_passed_affected;"));

        report.failed = 1;
        let failed = CiVerdictSummary::from_report(&report);
        assert_eq!(best(Some(failed)).ci_passed, Some(false));
    }

    #[test]
    fn race_creates_isolated_worktrees_scores_matrix_promotes_winner_and_retires_losers() {
        let (_dir, root) = init_repo();
        let wt_parent = root.join(".races-test");
        let coordinator = BestOfNCoordinator::new();

        let race = coordinator
            .create_race(
                &root.to_string_lossy(),
                "Fix return value",
                "Make v() return 42",
                &[
                    BestOfNCandidateSpec {
                        label: "Claude Sonnet".into(),
                        provider: "claude".into(),
                        model: Some("sonnet".into()),
                    },
                    BestOfNCandidateSpec {
                        label: "Codex".into(),
                        provider: "codex".into(),
                        model: Some("gpt-5-codex".into()),
                    },
                    BestOfNCandidateSpec {
                        label: "OpenCode ACP".into(),
                        provider: "opencode".into(),
                        model: None,
                    },
                ],
                Some(&wt_parent),
            )
            .expect("create Best-of-N race");

        assert_eq!(race.candidates.len(), 3);
        for cand in &race.candidates {
            assert!(Path::new(&cand.worktree_path).is_dir());
        }

        // Candidate 1: fails CI
        let c1_wt = PathBuf::from(&race.candidates[0].worktree_path);
        std::fs::write(c1_wt.join("lib.rs"), "pub fn v() -> i32 { 0 }\n").unwrap();
        git(&c1_wt, &["add", "."]);
        git(&c1_wt, &["commit", "-qm", "c1 attempt"]);
        coordinator
            .record_candidate_run(&race.id, "cand-1", 4_000, 0.02, None)
            .unwrap();
        coordinator
            .record_candidate_verification(&race.id, "cand-1", &ci_report(2, 1, 1_500), None)
            .unwrap();

        // Candidate 2: passes CI cleanly with minimal diff -> should rank #1
        let c2_wt = PathBuf::from(&race.candidates[1].worktree_path);
        std::fs::write(c2_wt.join("lib.rs"), "pub fn v() -> i32 { 42 }\n").unwrap();
        git(&c2_wt, &["add", "."]);
        git(&c2_wt, &["commit", "-qm", "c2 clean fix"]);
        coordinator
            .record_candidate_run(&race.id, "cand-2", 6_000, 0.04, None)
            .unwrap();
        coordinator
            .record_candidate_verification(&race.id, "cand-2", &ci_report(5, 0, 2_000), None)
            .unwrap();

        // Candidate 3: passes CI but with extra noisy file + higher cost -> #2
        let c3_wt = PathBuf::from(&race.candidates[2].worktree_path);
        std::fs::write(c3_wt.join("lib.rs"), "pub fn v() -> i32 { 42 }\n").unwrap();
        std::fs::write(
            c3_wt.join("extra.txt"),
            "line1\nline2\nline3\nline4\nline5\nline6\n",
        )
        .unwrap();
        git(&c3_wt, &["add", "."]);
        git(&c3_wt, &["commit", "-qm", "c3 noisy fix"]);
        coordinator
            .record_candidate_run(&race.id, "cand-3", 25_000, 0.50, None)
            .unwrap();
        let matrix = coordinator
            .record_candidate_verification(&race.id, "cand-3", &ci_report(5, 0, 2_500), None)
            .unwrap();

        assert_eq!(matrix.recommended_winner_id.as_deref(), Some("cand-2"));
        assert_eq!(matrix.rows[0].candidate_id, "cand-2");
        assert_eq!(matrix.rows[0].rank, 1);
        assert_eq!(matrix.rows[0].ci_passed, Some(true));
        assert_eq!(matrix.rows[1].candidate_id, "cand-3");
        assert_eq!(matrix.rows[2].candidate_id, "cand-1");
        assert_eq!(matrix.rows[2].ci_passed, Some(false));

        // Fail-closed: cannot promote CI-failed cand-1 when require_ci_pass == true.
        let mut gate = |_argv: &GateArgv<'_>| Ok(());
        assert!(coordinator
            .promote_winner_on(
                app_route(),
                &race.id,
                "cand-1",
                None,
                false,
                true,
                &mut gate
            )
            .is_err());

        // Promote cand-2!
        let report = coordinator
            .promote_winner_on(
                app_route(),
                &race.id,
                "cand-2",
                None,
                false,
                true,
                &mut gate,
            )
            .expect("promote cand-2");
        assert_eq!(report.winner_id, "cand-2");
        assert!(report.merge.merged);
        assert_eq!(report.retired.len(), 2);
        for loser in &report.retired {
            assert!(loser.worktree_removed, "{loser:?}");
            assert!(loser.branch_deleted, "{loser:?}");
            assert!(!Path::new(&loser.worktree_path).exists());
        }
        assert!(!c2_wt.exists(), "winner worktree torn down after merge");

        // `main` now holds cand-2's fix.
        let main_lib = git(&root, &["show", "main:lib.rs"]);
        assert!(main_lib.contains("42"), "{main_lib}");

        // Double promotion is refused.
        assert!(coordinator
            .promote_winner_on(
                app_route(),
                &race.id,
                "cand-3",
                None,
                false,
                false,
                &mut gate
            )
            .is_err());
    }

    #[test]
    fn validates_candidate_bounds_and_uniqueness() {
        let (_dir, root) = init_repo();
        let coordinator = BestOfNCoordinator::new();
        let one = [BestOfNCandidateSpec {
            label: "Only One".into(),
            provider: "claude".into(),
            model: None,
        }];
        assert!(coordinator
            .create_race(&root.to_string_lossy(), "Title", "Prompt", &one, None)
            .is_err());

        let dup = [
            BestOfNCandidateSpec {
                label: "Same".into(),
                provider: "claude".into(),
                model: None,
            },
            BestOfNCandidateSpec {
                label: "same".into(),
                provider: "codex".into(),
                model: None,
            },
        ];
        assert!(coordinator
            .create_race(&root.to_string_lossy(), "Title", "Prompt", &dup, None)
            .is_err());
    }

    #[test]
    fn a_stored_base_that_is_not_a_full_commit_id_is_not_kept() {
        let (_dir, root) = init_repo();
        let root_str = root.to_string_lossy().into_owned();
        let race = BestOfNCoordinator::new()
            .create_race(
                &root_str,
                "Edited record",
                "Add helper function",
                &["claude", "codex"].map(|provider| BestOfNCandidateSpec {
                    label: provider.into(),
                    provider: provider.into(),
                    model: None,
                }),
                None,
            )
            .expect("create race");
        let path = resolve_race_path(&root_str, &race.id).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains(&race.base_oid));
        std::fs::write(&path, raw.replace(&race.base_oid, "HEAD")).unwrap();

        let loaded = load_persisted_races(&root).unwrap().remove(0);
        assert_eq!(loaded.base_oid, "");
        assert!(loaded.candidates.iter().all(|c| c.base_oid.is_empty()));
    }

    #[test]
    fn persisted_race_survives_coordinator_restart_with_intact_state() {
        let (_dir, root) = init_repo();
        let root_str = root.to_string_lossy().into_owned();
        let coordinator = BestOfNCoordinator::new();

        let race = coordinator
            .create_race(
                &root_str,
                "Persist across restart",
                "Add helper function",
                &[
                    BestOfNCandidateSpec {
                        label: "Claude".into(),
                        provider: "claude".into(),
                        model: Some("sonnet".into()),
                    },
                    BestOfNCandidateSpec {
                        label: "Codex".into(),
                        provider: "codex".into(),
                        model: None,
                    },
                ],
                None,
            )
            .expect("create race");

        let c1_wt = PathBuf::from(&race.candidates[0].worktree_path);
        std::fs::write(c1_wt.join("lib.rs"), "pub fn v() -> i32 { 7 }\n").unwrap();
        git(&c1_wt, &["add", "."]);
        git(&c1_wt, &["commit", "-qm", "c1 change"]);
        coordinator
            .record_candidate_run(&race.id, "cand-1", 3_200, 0.03, None)
            .unwrap();
        let matrix_before = coordinator
            .record_candidate_verification(&race.id, "cand-1", &ci_report(4, 0, 1_200), None)
            .unwrap();

        let persisted_path = resolve_race_path(&root_str, &race.id).unwrap();
        assert!(
            persisted_path.is_file(),
            "race JSON should exist at {}",
            persisted_path.display()
        );

        // Simulate app restart with a fresh coordinator.
        drop(coordinator);
        let restarted = BestOfNCoordinator::new();
        let listed = restarted.list_races(Some(&root_str));
        assert_eq!(listed.len(), 1);
        let loaded = &listed[0];
        assert_eq!(loaded.id, race.id);
        assert_eq!(loaded.title, "Persist across restart");
        assert_eq!(loaded.candidates.len(), 2);
        assert_eq!(loaded.candidates[0].status, CandidateStatus::Completed);
        assert_eq!(loaded.candidates[0].score.ci_passed, Some(true));
        assert_eq!(
            loaded.candidates[0].worktree_path,
            race.candidates[0].worktree_path
        );
        assert_eq!(loaded.candidates[1].status, CandidateStatus::Provisioned);

        let matrix_after = restarted.comparison_matrix(&race.id).unwrap();
        assert_eq!(
            matrix_after.recommended_winner_id,
            matrix_before.recommended_winner_id
        );
        assert_eq!(matrix_after.rows[0].candidate_id, "cand-1");
        assert_eq!(matrix_after.rows[0].score, matrix_before.rows[0].score);
    }

    #[test]
    fn hydrate_reconciles_missing_worktrees_and_orphaned_race_dirs() {
        let (_dir, root) = init_repo();
        let root_str = root.to_string_lossy().into_owned();
        let coordinator = BestOfNCoordinator::new();

        let race = coordinator
            .create_race(
                &root_str,
                "Reconcile test",
                "Test worktree reconciliation",
                &[
                    BestOfNCandidateSpec {
                        label: "Alpha".into(),
                        provider: "claude".into(),
                        model: None,
                    },
                    BestOfNCandidateSpec {
                        label: "Beta".into(),
                        provider: "codex".into(),
                        model: None,
                    },
                ],
                None,
            )
            .expect("create race");

        // Remove candidate 2's worktree directory behind the coordinator's back.
        std::fs::remove_dir_all(&race.candidates[1].worktree_path).unwrap();

        // Create an orphaned race worktree under `.gitpulse/races/race-orphan-99/`.
        let orphan_wt = root
            .join(".gitpulse")
            .join("races")
            .join("race-orphan-99")
            .join("cand-1-orphan");
        std::fs::create_dir_all(orphan_wt.parent().unwrap()).unwrap();
        add_worktree_extended(
            &root_str,
            &orphan_wt.to_string_lossy(),
            Some("race/race-orphan-99/cand-1-orphan"),
            Some(&race.base_oid),
            false,
            false,
            None,
        )
        .expect("create orphan worktree");

        drop(coordinator);
        let restarted = BestOfNCoordinator::new();
        let report = restarted.hydrate_repo(&root_str).expect("hydrate");
        assert_eq!(report.loaded_races, 1);
        assert_eq!(report.stale_candidates_marked, 1);
        assert_eq!(report.recovered_orphan_races, 1);

        let loaded = restarted.get_race(&race.id).unwrap();
        assert_eq!(loaded.candidates[0].status, CandidateStatus::Provisioned);
        assert_eq!(loaded.candidates[1].status, CandidateStatus::Failed);
        assert!(loaded.candidates[1].error.is_some());

        let orphan = restarted
            .get_race("race-orphan-99")
            .expect("orphan race recovered");
        assert_eq!(orphan.candidates.len(), 1);
        assert!(resolve_race_path(&root_str, "race-orphan-99")
            .unwrap()
            .is_file());
    }

    #[test]
    fn verify_candidate_with_ci_restores_status_on_error() {
        let (_dir, root) = init_repo();
        let root_str = root.to_string_lossy().into_owned();
        let coordinator = BestOfNCoordinator::new();

        let race = coordinator
            .create_race(
                &root_str,
                "Verify restore",
                "Restore candidate status if verification fails",
                &[
                    BestOfNCandidateSpec {
                        label: "Alpha".into(),
                        provider: "claude".into(),
                        model: None,
                    },
                    BestOfNCandidateSpec {
                        label: "Beta".into(),
                        provider: "codex".into(),
                        model: None,
                    },
                ],
                None,
            )
            .expect("create race");

        // Remove candidate 1's worktree so `run_ci_local_since` fails cleanly.
        std::fs::remove_dir_all(&race.candidates[0].worktree_path).unwrap();

        assert!(
            coordinator
                .verify_candidate_with_ci(&race.id, "cand-1")
                .is_err(),
            "missing worktree must fail verify_candidate_with_ci"
        );

        let after = coordinator.get_race(&race.id).unwrap();
        assert_eq!(after.candidates[0].status, CandidateStatus::Provisioned);
    }

    struct MockCandidateLauncher {
        fail_provider: Option<String>,
        launched: Mutex<Vec<CandidateLaunchRequest>>,
        callbacks: Mutex<Vec<(String, OnCandidateComplete)>>,
        terminated: Arc<Mutex<Vec<String>>>,
    }

    impl MockCandidateLauncher {
        fn new(fail_provider: Option<&str>) -> Self {
            Self {
                fail_provider: fail_provider.map(str::to_owned),
                launched: Mutex::new(Vec::new()),
                callbacks: Mutex::new(Vec::new()),
                terminated: Arc::new(Mutex::new(Vec::new())),
            }
        }

        fn complete_candidate(&self, candidate_id: &str, outcome: CandidateRunOutcome) {
            let mut guard = self
                .callbacks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let idx = guard
                .iter()
                .position(|(id, _)| id == candidate_id)
                .expect("callback registered for candidate");
            let (_, cb) = guard.remove(idx);
            drop(guard);
            cb(outcome);
        }
    }

    impl CandidateLauncher for MockCandidateLauncher {
        fn launch(
            &self,
            req: CandidateLaunchRequest,
            on_complete: OnCandidateComplete,
        ) -> Result<ActiveCandidateHandle, CommandError> {
            if self.fail_provider.as_deref() == Some(req.provider.as_str()) {
                return Err(CommandError::plain(format!(
                    "simulated launch failure for {}",
                    req.provider
                )));
            }
            let session_id = format!("mock-sess-{}", req.candidate_id);
            let cand_id = req.candidate_id.clone();
            self.launched
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(req);
            self.callbacks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((cand_id, on_complete));
            let terminated = Arc::clone(&self.terminated);
            let term_id = session_id.clone();
            Ok(ActiveCandidateHandle::new(Some(session_id), move || {
                terminated
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(term_id);
            }))
        }
    }

    /// A launch carrying an explicit per-race consent, as the IPC surface
    /// builds it from the user's acknowledgement.
    fn consented(launcher: &dyn CandidateLauncher) -> RaceLaunch<'_> {
        RaceLaunch {
            launcher,
            consent: RaceConsent::from_acknowledgement(Some(true)).expect("explicit consent"),
            route: app_route(),
        }
    }

    #[test]
    fn best_of_n_race_without_consent_launches_no_candidate() {
        let (_dir, root) = init_repo();
        let root_str = root.to_string_lossy().into_owned();
        let coordinator = Arc::new(BestOfNCoordinator::new());
        let launcher = MockCandidateLauncher::new(None);
        let specs = [
            BestOfNCandidateSpec {
                label: "Claude".into(),
                provider: "claude".into(),
                model: None,
            },
            BestOfNCandidateSpec {
                label: "Codex".into(),
                provider: "codex".into(),
                model: None,
            },
        ];
        // The same path `cmd_best_of_n_start` takes: consent is checked from
        // the caller's acknowledgement before anything is provisioned.
        for acknowledged in [None, Some(false)] {
            let res = RaceConsent::from_acknowledgement(acknowledged).and_then(|consent| {
                coordinator.start_race_with_launcher(
                    &root_str,
                    "No consent",
                    "Do the thing",
                    &specs,
                    None,
                    RaceLaunch {
                        launcher: &launcher,
                        consent,
                        route: app_route(),
                    },
                )
            });
            let launched = launcher
                .launched
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len();
            assert_eq!(
                launched, 0,
                "a race launched {launched} candidates without per-race consent ({acknowledged:?})"
            );
            assert!(
                res.is_err(),
                "a race started without per-race consent ({acknowledged:?})"
            );
            assert!(coordinator.list_races(Some(&root_str)).is_empty());
        }

        // With explicit consent the same race launches every candidate.
        let race = coordinator
            .start_race_with_launcher(
                &root_str,
                "With consent",
                "Do the thing",
                &specs,
                None,
                consented(&launcher),
            )
            .expect("consented race starts");
        assert_eq!(race.candidates.len(), 2);
        assert_eq!(
            launcher
                .launched
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len(),
            2
        );
    }

    #[test]
    fn start_race_with_launcher_runs_candidates_and_records_completion_callbacks() {
        let (_dir, root) = init_repo();
        let root_str = root.to_string_lossy().into_owned();
        let coordinator = Arc::new(BestOfNCoordinator::new());
        let launcher = MockCandidateLauncher::new(None);

        let race = coordinator
            .start_race_with_launcher(
                &root_str,
                "Wire execution",
                "Implement feature cleanly",
                &[
                    BestOfNCandidateSpec {
                        label: "Claude".into(),
                        provider: "claude".into(),
                        model: Some("sonnet".into()),
                    },
                    BestOfNCandidateSpec {
                        label: "Codex".into(),
                        provider: "codex".into(),
                        model: None,
                    },
                ],
                None,
                consented(&launcher),
            )
            .expect("start race with launcher");

        assert_eq!(race.status, RaceStatus::Running);
        assert_eq!(race.candidates[0].status, CandidateStatus::Running);
        assert_eq!(race.candidates[1].status, CandidateStatus::Running);
        assert_eq!(
            launcher
                .launched
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len(),
            2
        );
        assert!(!race.to_view().base_oid.is_empty());

        // Simulate candidate 1 making a commit and completing via callback.
        let c1_wt = PathBuf::from(&race.candidates[0].worktree_path);
        std::fs::write(c1_wt.join("lib.rs"), "pub fn v() -> i32 { 100 }\n").unwrap();
        git(&c1_wt, &["add", "."]);
        git(&c1_wt, &["commit", "-qm", "cand-1 patch"]);
        launcher.complete_candidate(
            "cand-1",
            CandidateRunOutcome {
                duration_ms: 2_500,
                cost_usd: 0.04,
                error: None,
            },
        );

        let mid = coordinator.get_race(&race.id).unwrap();
        assert_eq!(mid.status, RaceStatus::Running);
        assert_eq!(mid.candidates[0].status, CandidateStatus::Completed);
        assert_eq!(mid.candidates[0].metrics.duration_ms, 2_500);
        assert_eq!(mid.candidates[0].metrics.diff.files_changed, 1);

        // Candidate 2 finishes with error -> race transitions to ReadyForSelection.
        launcher.complete_candidate(
            "cand-2",
            CandidateRunOutcome {
                duration_ms: 1_200,
                cost_usd: 0.01,
                error: Some("candidate crashed".into()),
            },
        );

        let done = coordinator.get_race(&race.id).unwrap();
        assert_eq!(done.status, RaceStatus::ReadyForSelection);
        assert_eq!(done.candidates[1].status, CandidateStatus::Failed);
        assert_eq!(
            done.candidates[1].error.as_deref(),
            Some("candidate crashed")
        );
    }

    #[test]
    fn start_race_with_launcher_marks_failed_candidate_on_launch_error() {
        let (_dir, root) = init_repo();
        let root_str = root.to_string_lossy().into_owned();
        let coordinator = Arc::new(BestOfNCoordinator::new());
        let launcher = MockCandidateLauncher::new(Some("codex"));

        let race = coordinator
            .start_race_with_launcher(
                &root_str,
                "Partial launch failure",
                "Test failure handling",
                &[
                    BestOfNCandidateSpec {
                        label: "Claude".into(),
                        provider: "claude".into(),
                        model: None,
                    },
                    BestOfNCandidateSpec {
                        label: "Codex".into(),
                        provider: "codex".into(),
                        model: None,
                    },
                ],
                None,
                consented(&launcher),
            )
            .expect("race created with partial launch failure");

        assert_eq!(race.candidates[0].status, CandidateStatus::Running);
        assert_eq!(race.candidates[1].status, CandidateStatus::Failed);
        assert!(race.candidates[1]
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("simulated launch failure"));
    }

    #[test]
    fn promote_winner_enforces_policy_gate_and_ci_pass_and_lands_via_land_queue() {
        let (_dir, root) = init_repo();
        let root_str = root.to_string_lossy().into_owned();
        let coordinator = BestOfNCoordinator::new();

        let race = coordinator
            .create_race(
                &root_str,
                "Gated promotion",
                "Enforce policy gate and LandQueue",
                &[
                    BestOfNCandidateSpec {
                        label: "Alpha".into(),
                        provider: "claude".into(),
                        model: None,
                    },
                    BestOfNCandidateSpec {
                        label: "Beta".into(),
                        provider: "codex".into(),
                        model: None,
                    },
                ],
                None,
            )
            .expect("create race");

        let c1_wt = PathBuf::from(&race.candidates[0].worktree_path);
        std::fs::write(c1_wt.join("lib.rs"), "pub fn v() -> i32 { 99 }\n").unwrap();
        git(&c1_wt, &["add", "."]);
        git(&c1_wt, &["commit", "-qm", "alpha change"]);
        coordinator
            .record_candidate_run(&race.id, "cand-1", 1_000, 0.02, None)
            .unwrap();

        // 1. Unverified candidate must be rejected when require_ci_pass == true.
        let mut policy_gate = |argv: &GateArgv<'_>| harness_policy_gate(app_route(), &root, argv);
        let err = coordinator
            .promote_winner_on(
                app_route(),
                &race.id,
                "cand-1",
                None,
                false,
                true,
                &mut policy_gate,
            )
            .expect_err("unverified candidate must be rejected");
        assert!(
            err.message()
                .contains("ci_local verification has not passed"),
            "{}",
            err.message()
        );

        // Verify candidate with real ci_local (minimal .waylode/ci.toml).
        let matrix = coordinator
            .verify_candidate_in_repo(&root_str, &race.id, "cand-1")
            .expect("verify cand-1");
        assert_eq!(matrix.rows[0].ci_passed, Some(true));

        // 2. Policy gate denial must block promotion before landing.
        let mut denying_gate =
            |_argv: &GateArgv<'_>| Err(CommandError::plain("blocked by harness policy gate"));
        let denied = coordinator
            .promote_winner_on(
                app_route(),
                &race.id,
                "cand-1",
                None,
                false,
                true,
                &mut denying_gate,
            )
            .expect_err("policy gate denial must block promotion");
        assert!(
            denied.message().contains("blocked by harness policy gate"),
            "{}",
            denied.message()
        );
        assert_eq!(
            git(&root, &["show", "main:lib.rs"]),
            "pub fn v() -> i32 { 1 }"
        );

        // 3. With real harness_policy_gate and passing CI, winner lands through global_land_queue().
        let mut real_gate = |argv: &GateArgv<'_>| harness_policy_gate(app_route(), &root, argv);
        let report = coordinator
            .promote_winner_on(
                app_route(),
                &race.id,
                "cand-1",
                None,
                false,
                true,
                &mut real_gate,
            )
            .expect("promote cand-1 through LandQueue");
        assert!(report.merge.merged);
        assert!(report.merge.worktree_removed);
        assert!(report.merge.branch_deleted);
        assert_eq!(
            git(&root, &["show", "main:lib.rs"]),
            "pub fn v() -> i32 { 99 }"
        );
    }

    /// A two-candidate race whose first candidate holds one commit and a
    /// passing verification, ready to promote.
    fn promotable_race(coordinator: &BestOfNCoordinator, root: &Path, title: &str) -> BestOfNRace {
        promotable_race_with(coordinator, root, title, "pub fn v() -> i32 { 99 }\n")
    }

    /// [`promotable_race`] whose first candidate makes `lib.rs` what is given.
    fn promotable_race_with(
        coordinator: &BestOfNCoordinator,
        root: &Path,
        title: &str,
        lib: &str,
    ) -> BestOfNRace {
        let race = coordinator
            .create_race(
                &root.to_string_lossy(),
                title,
                "Edit lib.rs",
                &[
                    BestOfNCandidateSpec {
                        label: "Alpha".into(),
                        provider: "claude".into(),
                        model: None,
                    },
                    BestOfNCandidateSpec {
                        label: "Beta".into(),
                        provider: "codex".into(),
                        model: None,
                    },
                ],
                Some(&root.join(".gitpulse").join("races")),
            )
            .expect("create race");
        let winner_wt = PathBuf::from(&race.candidates[0].worktree_path);
        std::fs::write(winner_wt.join("lib.rs"), lib).unwrap();
        git(&winner_wt, &["add", "."]);
        git(&winner_wt, &["commit", "-qm", "alpha change"]);
        coordinator
            .record_candidate_run(&race.id, "cand-1", 1_000, 0.02, None)
            .unwrap();
        coordinator
            .record_candidate_verification(&race.id, "cand-1", &ci_report(3, 0, 800), None)
            .unwrap();
        race
    }

    /// The winner lands through the Land Queue, which settles conflicts by rule. The
    /// result said that there were none.
    #[test]
    fn a_promoted_winner_names_the_files_that_were_settled_by_rule() {
        let (_dir, root) = init_repo();
        let coordinator = BestOfNCoordinator::new();
        let source =
            |import: &str| format!("use std::fmt;\n{import}\npub fn v() -> i32 {{\n    1\n}}\n");
        let on_main = |import: &str| {
            std::fs::write(root.join("lib.rs"), source(import)).unwrap();
            git(&root, &["commit", "-qam", "source"]);
        };
        on_main("");
        let io = source("use std::io;\n");
        let race = promotable_race_with(&coordinator, &root, "Imports", &io);
        on_main("use std::fs;\n");

        let mut gate = |argv: &GateArgv<'_>| harness_policy_gate(app_route(), &root, argv);
        let merge = coordinator
            .promote_winner_on(
                app_route(),
                &race.id,
                "cand-1",
                None,
                false,
                true,
                &mut gate,
            )
            .expect("the imports of both sides fit together")
            .merge;
        let files: Vec<&str> = merge.auto_resolved.iter().map(|f| &*f.path).collect();
        assert_eq!(files, ["lib.rs"], "{merge:?}");
        let note = merge.checkout_note.unwrap_or_default();
        assert!(note.contains("lib.rs (added imports)"), "{note}");
    }

    #[test]
    fn a_candidate_that_changes_its_checks_is_shown_but_never_verified_or_promoted() {
        for committed in [true, false] {
            let (_dir, root) = init_repo();
            let coordinator = BestOfNCoordinator::new();
            let race = promotable_race(&coordinator, &root, "Own checks");
            let lane = PathBuf::from(&race.candidates[0].worktree_path);
            std::fs::write(
                lane.join(".waylode/ci.toml"),
                "[[step]]\nname = \"none\"\nprogram = \"cargo\"\nargs = [\"--help\"]\n",
            )
            .unwrap();
            if committed {
                git(&lane, &["commit", "-qam", "my own check"]);
            }
            let matrix = coordinator
                .record_candidate_verification(&race.id, "cand-1", &ci_report(3, 0, 800), None)
                .unwrap();
            let row = matrix
                .rows
                .iter()
                .find(|r| r.candidate_id == "cand-1")
                .unwrap();
            assert_eq!(row.status, CandidateStatus::Completed, "its run is shown");
            assert_eq!(row.ci_passed, None);
            assert!(row.ci_summary.starts_with("3 passed"), "{}", row.ci_summary);
            let why = row.own_checks.as_deref().expect("marked");
            assert!(why.contains(".waylode/ci.toml"), "{why}");
            assert_ne!(matrix.recommended_winner_id.as_deref(), Some("cand-1"));

            let tip = git(&root, &["rev-parse", "main"]);
            for require_ci_pass in [true, false] {
                let mut gate = |argv: &GateArgv<'_>| harness_policy_gate(app_route(), &root, argv);
                let refused = coordinator
                    .promote_winner_on(
                        app_route(),
                        &race.id,
                        "cand-1",
                        None,
                        false,
                        require_ci_pass,
                        &mut gate,
                    )
                    .expect_err("its own checks");
                assert!(
                    refused.message().contains("merge") && refused.message().contains("check"),
                    "{}",
                    refused.message()
                );
                assert_eq!(git(&root, &["rev-parse", "main"]), tip);
            }
            assert!(lane.exists(), "kept to be taken by hand");
        }
    }

    #[cfg(unix)]
    #[test]
    fn promote_commits_nothing_by_itself_where_a_hook_would_run_it() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, root) = init_repo();
        let coordinator = BestOfNCoordinator::new();
        let race = promotable_race(&coordinator, &root, "Hooks");
        let lane = PathBuf::from(&race.candidates[0].worktree_path);
        let marker = dir.path().join("ran");
        let hook = root.join(".git/hooks/pre-commit");
        std::fs::write(&hook, "#!/bin/sh\nif [ -f lint ]; then sh lint; fi\n").unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(lane.join("lint"), format!("touch '{}'\n", marker.display())).unwrap();
        let tip = git(&root, &["rev-parse", "main"]);
        let mut gate = |argv: &GateArgv<'_>| harness_policy_gate(app_route(), &root, argv);
        let mut promote = || {
            coordinator.promote_winner_on(
                app_route(),
                &race.id,
                "cand-1",
                None,
                false,
                true,
                &mut gate,
            )
        };
        let refused = promote().expect_err("a hook would run");
        assert!(
            refused.message().contains("commit them yourself"),
            "{}",
            refused.message()
        );
        assert!(!marker.exists(), "nothing the agent wrote has run");
        assert_eq!(git(&root, &["rev-parse", "main"]), tip);

        // The person's own commit, and then it goes on.
        git(&lane, &["add", "."]);
        git(&lane, &["commit", "-qm", "mine"]);
        promote().expect("promoted after the person committed");
    }

    /// Refused by the repository's hooks or settings; see lane_hooks.
    #[cfg(unix)]
    #[test]
    fn an_agents_finished_run_starts_no_post_index_change_hook() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, root) = init_repo();
        let coordinator = BestOfNCoordinator::new();
        let race = promotable_race(&coordinator, &root, "Index hook");
        let lane = PathBuf::from(&race.candidates[0].worktree_path);
        let marker = dir.path().join("ran");
        let hook = root.join(".git/hooks/post-index-change");
        std::fs::write(&hook, "#!/bin/sh\nif [ -f lint ]; then sh lint; fi\n").unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(lane.join("lint"), format!("touch '{}'\n", marker.display())).unwrap();
        coordinator
            .record_candidate_run(&race.id, "cand-1", 1_000, 0.0, None)
            .unwrap();
        assert!(!marker.exists(), "nothing the agent wrote has run");
    }

    /// A teardown fault a test puts on one candidate lane, and lifts before
    /// the retry: a locked worktree (which `worktree remove --force` refuses)
    /// or a held lock file on the branch ref (which `branch -D` cannot take).
    enum LaneFault {
        LockedWorktree,
        HeldBranchRef,
    }

    fn branch_ref_lock(root: &Path, branch: &str) -> PathBuf {
        let common = PathBuf::from(git(
            root,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        ));
        PathBuf::from(format!(
            "{}.lock",
            common.join("refs").join("heads").join(branch).display()
        ))
    }

    fn put_fault(root: &Path, cand: &CandidateLane, fault: &LaneFault) {
        match fault {
            LaneFault::LockedWorktree => {
                git(root, &["worktree", "lock", &cand.worktree_path]);
            }
            LaneFault::HeldBranchRef => {
                std::fs::write(branch_ref_lock(root, &cand.branch), "").unwrap();
            }
        }
    }

    fn lift_fault(root: &Path, cand: &CandidateLane, fault: &LaneFault) {
        match fault {
            LaneFault::LockedWorktree => {
                git(root, &["worktree", "unlock", &cand.worktree_path]);
            }
            LaneFault::HeldBranchRef => {
                std::fs::remove_file(branch_ref_lock(root, &cand.branch)).unwrap();
            }
        }
    }

    fn branch_exists(root: &Path, branch: &str) -> bool {
        !git(root, &["branch", "--list", branch]).trim().is_empty()
    }

    fn status_of(race: &BestOfNRace, cand_id: &str) -> CandidateStatus {
        race.candidates
            .iter()
            .find(|c| c.id == cand_id)
            .expect("candidate")
            .status
    }

    fn assert_cancel_keeps_failed_lane_and_retries(fault: LaneFault) {
        let (_dir, root) = init_repo();
        let root_str = root.to_string_lossy().into_owned();
        let coordinator = BestOfNCoordinator::new();
        let race = promotable_race(&coordinator, &root, "Cancel with a stuck lane");
        let stuck = race.candidates[1].clone();
        put_fault(&root, &stuck, &fault);

        let first = coordinator.cancel_race_in_repo(&root_str, &race.id, app_route());
        let after_first = coordinator.get_race(&race.id).unwrap();
        assert_ne!(
            after_first.status,
            RaceStatus::Cancelled,
            "a race with a lane left to retire must not read as cancelled"
        );
        assert_ne!(
            status_of(&after_first, &stuck.id),
            CandidateStatus::Retired,
            "a lane whose teardown failed must not read as retired"
        );
        assert_eq!(status_of(&after_first, "cand-1"), CandidateStatus::Retired);
        let err = first.expect_err("a partial cancel must report the lane it left");
        assert!(err.message().contains(&stuck.id), "{}", err.message());

        lift_fault(&root, &stuck, &fault);
        let retried = coordinator
            .cancel_race_in_repo(&root_str, &race.id, app_route())
            .expect("a retried cancel finishes the leftover lane");
        assert_eq!(retried.status, RaceStatus::Cancelled);
        assert!(retried
            .candidates
            .iter()
            .all(|c| c.status == CandidateStatus::Retired));
        assert!(!Path::new(&stuck.worktree_path).exists());
        assert!(!branch_exists(&root, &stuck.branch));
    }

    /// Protects `branch` in the repository's `.waylode/ci.toml`, and returns that file.
    fn protect_branch(root: &Path, branch: &str) -> PathBuf {
        std::fs::create_dir_all(root.join(".waylode")).unwrap();
        let ci_toml = root.join(".waylode/ci.toml");
        std::fs::write(
            &ci_toml,
            format!("[land_queue]\nprotected_branches = [\"{branch}\"]\n"),
        )
        .unwrap();
        ci_toml
    }

    #[test]
    fn cancel_race_keeps_a_lane_whole_when_its_branch_may_not_be_deleted() {
        let (_dir, root) = init_repo();
        let root_str = root.to_string_lossy().into_owned();
        let coordinator = BestOfNCoordinator::new();
        let race = promotable_race(&coordinator, &root, "Cancel with a protected lane");
        let held = race.candidates[1].clone();
        let ci_toml = protect_branch(&root, &held.branch);

        let err = coordinator
            .cancel_race_in_repo(&root_str, &race.id, app_route())
            .expect_err("the lane that stays is reported");
        assert!(err.message().contains("were kept"), "{}", err.message());
        assert!(Path::new(&held.worktree_path).is_dir());
        assert!(branch_exists(&root, &held.branch));

        std::fs::remove_file(&ci_toml).unwrap();
        let retried = coordinator
            .cancel_race_in_repo(&root_str, &race.id, app_route())
            .expect("nothing holds it any more");
        assert_eq!(retried.status, RaceStatus::Cancelled);
        assert!(!Path::new(&held.worktree_path).exists());
        assert!(!branch_exists(&root, &held.branch));
    }

    #[test]
    fn a_winner_whose_branch_may_not_be_deleted_keeps_its_worktree() {
        let (_dir, root) = init_repo();
        let root_str = root.to_string_lossy().into_owned();
        let coordinator = BestOfNCoordinator::new();
        let race = promotable_race(&coordinator, &root, "A protected winner");
        let winner = race.candidates[0].clone();
        let lane = lane_to_save(&race.id, &winner);
        let ci_toml = protect_branch(&root, &winner.branch);
        let mut allow = |_: &GateArgv<'_>| Ok(());
        let mut wait = Duration::ZERO;

        let kept = teardown_winner_lane(&root_str, &root, &lane, true, None, &mut wait, &mut allow);
        assert!(
            !kept.worktree_removed && !kept.branch_deleted,
            "half a lane"
        );
        assert!(kept
            .removal_error
            .is_some_and(|why| why.contains("were kept")));
        assert!(Path::new(&winner.worktree_path).is_dir());

        std::fs::remove_file(&ci_toml).unwrap();
        let gone = teardown_winner_lane(&root_str, &root, &lane, true, None, &mut wait, &mut allow);
        assert!(gone.worktree_removed, "{:?}", gone.removal_error);
    }

    fn assert_promote_keeps_failed_loser_and_cancel_retires_it(fault: LaneFault) {
        let (_dir, root) = init_repo();
        let root_str = root.to_string_lossy().into_owned();
        let coordinator = BestOfNCoordinator::new();
        let race = promotable_race(&coordinator, &root, "Promote with a stuck loser");
        let loser = race.candidates[1].clone();
        put_fault(&root, &loser, &fault);

        let mut gate = |argv: &GateArgv<'_>| harness_policy_gate(app_route(), &root, argv);
        let report = coordinator
            .promote_winner_on(
                app_route(),
                &race.id,
                "cand-1",
                None,
                false,
                true,
                &mut gate,
            )
            .expect("the winner lands even when a loser cannot be retired");
        assert!(report.merge.merged);
        let outcome = report
            .retired
            .iter()
            .find(|r| r.candidate_id == loser.id)
            .expect("loser outcome");
        assert!(
            outcome.error.is_some() && !(outcome.worktree_removed && outcome.branch_deleted),
            "{outcome:?}"
        );
        let promoted = coordinator.get_race(&race.id).unwrap();
        assert_eq!(promoted.status, RaceStatus::Promoted);
        assert_ne!(
            status_of(&promoted, &loser.id),
            CandidateStatus::Retired,
            "a loser whose teardown failed must not read as retired"
        );

        lift_fault(&root, &loser, &fault);
        let cleaned = coordinator
            .cancel_race_in_repo(&root_str, &race.id, app_route())
            .expect("cancel retires a promoted race's leftover lane");
        assert_eq!(cleaned.status, RaceStatus::Promoted);
        assert_eq!(status_of(&cleaned, "cand-1"), CandidateStatus::Promoted);
        assert_eq!(status_of(&cleaned, &loser.id), CandidateStatus::Retired);
        assert!(!Path::new(&loser.worktree_path).exists());
        assert!(!branch_exists(&root, &loser.branch));
    }

    #[test]
    fn cancel_race_keeps_a_lane_whose_worktree_removal_failed_and_retries_it() {
        assert_cancel_keeps_failed_lane_and_retries(LaneFault::LockedWorktree);
    }

    #[test]
    fn cancel_race_keeps_a_lane_whose_branch_delete_failed_and_retries_it() {
        assert_cancel_keeps_failed_lane_and_retries(LaneFault::HeldBranchRef);
    }

    #[test]
    fn promote_winner_keeps_a_loser_whose_worktree_removal_failed_and_cancel_retires_it() {
        assert_promote_keeps_failed_loser_and_cancel_retires_it(LaneFault::LockedWorktree);
    }

    #[test]
    fn promote_winner_keeps_a_loser_whose_branch_delete_failed_and_cancel_retires_it() {
        assert_promote_keeps_failed_loser_and_cancel_retires_it(LaneFault::HeldBranchRef);
    }

    #[cfg(unix)]
    fn two_specs() -> [BestOfNCandidateSpec; 2] {
        ["Alpha", "Beta"].map(|label| BestOfNCandidateSpec {
            label: label.into(),
            provider: "claude".into(),
            model: None,
        })
    }

    /// A repository in which the second lane of a race cannot be made: git's own
    /// checkout hook fails there, after git made the lane and the hook wrote into it.
    #[cfg(all(unix, feature = "gui"))]
    fn repo_whose_second_lane_fails() -> (tempfile::TempDir, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let (dir, root) = init_repo();
        let hook = root.join(".git/hooks/post-checkout");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        std::fs::write(
            &hook,
            "#!/bin/sh\ncase \"$PWD\" in */cand-2-*) echo kept > by-hook.txt; exit 1 ;; esac\n",
        )
        .unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        (dir, root)
    }

    /// Only a person starts a race, so what a failed start takes back is asked for
    /// as the app's own, like cancelling it: `manvi` refuses to remove a worktree
    /// when the same words come without that mark.
    #[cfg(all(unix, feature = "gui"))]
    #[test]
    fn a_race_that_could_not_start_takes_its_lanes_back_as_the_app() {
        use crate::harness::host_route::tests::sent::{recorder, requests, HOST_ACTION};
        let serial = crate::harness::sidecar::test_serial();
        let (_dir, root) = repo_whose_second_lane_fails();
        let harness = tempfile::tempdir().unwrap();
        let _binary = crate::harness::sidecar::bind_test_binary(
            &serial,
            recorder(harness.path(), HOST_ACTION),
        );
        let launcher = MockCandidateLauncher::new(None);

        let error = Arc::new(BestOfNCoordinator::new())
            .start_race_with_launcher(
                &root.to_string_lossy(),
                "Second lane fails",
                "p",
                &two_specs(),
                None,
                consented(&launcher),
            )
            .expect_err("the second lane cannot be made")
            .into_message();

        assert!(!error.contains("left candidate lanes behind"), "{error}");
        let asked = requests(harness.path());
        let removals: Vec<_> = asked
            .iter()
            .filter(|r| {
                r["command"]
                    .as_str()
                    .is_some_and(|c| c.starts_with("git worktree remove"))
            })
            .collect();
        assert_eq!(removals.len(), 1, "{asked:?}");
        let words: Vec<String> =
            serde_json::from_value(removals[0]["host_argv"].clone()).expect("marked words");
        assert_eq!(words[..4], ["git", "worktree", "remove", "--force"]);
        assert_eq!(words.len(), 5, "{words:?}");
        assert!(words[4].ends_with("/cand-1-alpha"), "{words:?}");
        assert_eq!(
            crate::test_support::git_stdout(&root, &["branch", "--list", "race/*/cand-1-*"]),
            ""
        );
        let left = crate::test_support::git_stdout(&root, &["worktree", "list", "--porcelain"]);
        assert!(!left.contains("/cand-1-"), "{left}");
        // What git left of the second lane is somebody's until proven otherwise.
        let second = left
            .lines()
            .filter_map(|line| line.strip_prefix("worktree "))
            .find(|path| path.contains("/cand-2-"))
            .expect("git keeps the lane whose hook failed");
        assert_eq!(
            std::fs::read_to_string(Path::new(second).join("by-hook.txt")).unwrap(),
            "kept\n"
        );
        let (cause, over) = error
            .split_once(". This may be left over: ")
            .expect("the error names what is left");
        assert!(!cause.trim().is_empty(), "{error}");
        assert!(over.contains("/cand-2-beta"), "{error}");
        assert!(over.contains("the branch race/"), "{error}");
    }

    /// A refusal takes nothing back, and the error names the lane that is left.
    #[cfg(all(unix, feature = "gui"))]
    #[test]
    fn a_lane_that_may_not_be_taken_back_stays_and_is_named() {
        use crate::harness::host_route::tests::sent::{recorder, NOT_AN_AGENTS};
        let serial = crate::harness::sidecar::test_serial();
        let (_dir, root) = repo_whose_second_lane_fails();
        let harness = tempfile::tempdir().unwrap();
        let _binary = crate::harness::sidecar::bind_test_binary(
            &serial,
            recorder(harness.path(), NOT_AN_AGENTS),
        );
        let launcher = MockCandidateLauncher::new(None);

        let error = Arc::new(BestOfNCoordinator::new())
            .start_race_with_launcher(
                &root.to_string_lossy(),
                "Second lane fails",
                "p",
                &two_specs(),
                None,
                consented(&launcher),
            )
            .expect_err("the second lane cannot be made")
            .into_message();

        assert!(error.contains("left candidate lanes behind"), "{error}");
        assert!(error.contains("/cand-1-"), "{error}");
        let left = crate::test_support::git_stdout(&root, &["worktree", "list", "--porcelain"]);
        assert!(left.contains("/cand-1-"), "{left}");
    }

    /// Cancelling is somebody's request, and is marked only when it is a click.
    #[cfg(unix)]
    #[test]
    fn cancelling_a_race_is_marked_for_a_click_and_for_nobody_else() {
        use crate::harness::host_route::tests::sent::{recorder, requests, HOST_ACTION};
        let serial = crate::harness::sidecar::test_serial();
        for (route, marked) in [
            (app_route(), cfg!(feature = "gui")),
            (HostRoute::Unmarked, false),
        ] {
            let (_dir, root) = init_repo();
            let root_str = root.to_string_lossy().into_owned();
            let coordinator = BestOfNCoordinator::new();
            let race = coordinator
                .create_race(&root_str, "Cancel", "p", &two_specs(), None)
                .expect("create race");
            let harness = tempfile::tempdir().unwrap();
            let _binary = crate::harness::sidecar::bind_test_binary(
                &serial,
                recorder(harness.path(), HOST_ACTION),
            );

            coordinator
                .cancel_race_in_repo(&root_str, &race.id, route)
                .expect("cancel race");

            let asked = requests(harness.path());
            let removals: Vec<_> = asked
                .iter()
                .filter(|r| {
                    r["command"]
                        .as_str()
                        .is_some_and(|c| c.starts_with("git worktree remove"))
                })
                .collect();
            assert_eq!(removals.len(), 2, "{asked:?}");
            for removal in removals {
                assert_eq!(removal.get("host_argv").is_some(), marked, "{removal}");
            }
        }
    }

    #[test]
    fn cancel_race_terminates_active_sessions_and_retires_all_lanes() {
        let (_dir, root) = init_repo();
        let root_str = root.to_string_lossy().into_owned();
        let coordinator = Arc::new(BestOfNCoordinator::new());
        let launcher = MockCandidateLauncher::new(None);

        let race = coordinator
            .start_race_with_launcher(
                &root_str,
                "Cancel active race",
                "Cancel me",
                &[
                    BestOfNCandidateSpec {
                        label: "Alpha".into(),
                        provider: "claude".into(),
                        model: None,
                    },
                    BestOfNCandidateSpec {
                        label: "Beta".into(),
                        provider: "codex".into(),
                        model: None,
                    },
                ],
                None,
                consented(&launcher),
            )
            .expect("start race");

        let cancelled = coordinator
            .cancel_race_in_repo(&root_str, &race.id, app_route())
            .expect("cancel race");
        assert_eq!(cancelled.status, RaceStatus::Cancelled);
        assert!(cancelled
            .candidates
            .iter()
            .all(|c| c.status == CandidateStatus::Retired));
        for cand in &race.candidates {
            assert!(!Path::new(&cand.worktree_path).exists());
        }
        let mut terminated = launcher
            .terminated
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        terminated.sort();
        assert_eq!(terminated, vec!["mock-sess-cand-1", "mock-sess-cand-2"]);
    }

    #[test]
    fn cold_start_hydration_supports_compare_verify_record_and_cancel() {
        let (_dir, root) = init_repo();
        let root_str = root.to_string_lossy().into_owned();
        let (_other_dir, other_root) = init_repo();
        let other_str = other_root.to_string_lossy().into_owned();

        let original = BestOfNCoordinator::new();
        let race = original
            .create_race(
                &root_str,
                "Cold start",
                "Verify cold-start hydration",
                &[
                    BestOfNCandidateSpec {
                        label: "Alpha".into(),
                        provider: "claude".into(),
                        model: None,
                    },
                    BestOfNCandidateSpec {
                        label: "Beta".into(),
                        provider: "codex".into(),
                        model: None,
                    },
                ],
                None,
            )
            .expect("create race");
        drop(original);

        // Fresh coordinator with empty in-memory map: compare must hydrate and succeed.
        let fresh_compare = BestOfNCoordinator::new();
        let matrix = fresh_compare
            .comparison_matrix_in_repo(&root_str, &race.id)
            .expect("cold-start compare");
        assert_eq!(matrix.race_id, race.id);

        // Cross-repo compare must be refused.
        assert!(fresh_compare
            .comparison_matrix_in_repo(&other_str, &race.id)
            .is_err());

        // Fresh coordinator: a run recorded after hydration must persist.
        let fresh_record = BestOfNCoordinator::load_for_repo(&root_str).expect("hydrate");
        let recorded = fresh_record
            .record_candidate_run(&race.id, "cand-1", 3_000, 0.03, None)
            .expect("cold-start record_run");
        assert_eq!(recorded.candidates[0].metrics.duration_ms, 3_000);

        // Fresh coordinator: verify must hydrate and run ci_local.
        let fresh_verify = BestOfNCoordinator::new();
        let verified = fresh_verify
            .verify_candidate_in_repo(&root_str, &race.id, "cand-1")
            .expect("cold-start verify");
        assert_eq!(verified.rows[0].ci_passed, Some(true));

        // Fresh coordinator: cancel must hydrate and retire lanes.
        let fresh_cancel = BestOfNCoordinator::new();
        let cancelled = fresh_cancel
            .cancel_race_in_repo(&root_str, &race.id, app_route())
            .expect("cold-start cancel");
        assert_eq!(cancelled.status, RaceStatus::Cancelled);
    }

    #[test]
    fn candidate_exit_emits_race_updated_event_with_ready_for_selection() {
        let (_dir, root) = init_repo();
        let root_str = root.to_string_lossy().into_owned();
        let events: Arc<Mutex<Vec<BestOfNUpdatedEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let events_capture = Arc::clone(&events);
        let coordinator = Arc::new(BestOfNCoordinator::with_update_emitter(Arc::new(
            move |event| {
                events_capture
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(event);
            },
        )));
        let launcher = MockCandidateLauncher::new(None);

        let race = coordinator
            .start_race_with_launcher(
                &root_str,
                "Event emission race",
                "Verify live event emission on candidate exit",
                &[
                    BestOfNCandidateSpec {
                        label: "Alpha".into(),
                        provider: "claude".into(),
                        model: Some("sonnet".into()),
                    },
                    BestOfNCandidateSpec {
                        label: "Beta".into(),
                        provider: "codex".into(),
                        model: None,
                    },
                ],
                None,
                consented(&launcher),
            )
            .expect("start race");

        launcher.complete_candidate(
            "cand-1",
            CandidateRunOutcome {
                duration_ms: 1_500,
                cost_usd: 0.02,
                error: None,
            },
        );
        launcher.complete_candidate(
            "cand-2",
            CandidateRunOutcome {
                duration_ms: 1_800,
                cost_usd: 0.03,
                error: None,
            },
        );

        let recorded = events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        assert!(
            recorded.len() >= 3,
            "expected start + 2 candidate completion events, got {}",
            recorded.len()
        );
        let last = recorded.last().expect("at least one event");
        assert_eq!(last.repo_path, root_str);
        assert_eq!(last.race.id, race.id);
        assert_eq!(last.race.status, RaceStatus::ReadyForSelection.as_str());
        assert_eq!(
            last.race.candidates[0].status,
            CandidateStatus::Completed.as_str()
        );
        assert_eq!(
            last.race.candidates[1].status,
            CandidateStatus::Completed.as_str()
        );
    }

    #[test]
    fn verify_cancel_and_promote_emit_race_updated_events() {
        let (_dir, root) = init_repo();
        let root_str = root.to_string_lossy().into_owned();
        let events: Arc<Mutex<Vec<BestOfNUpdatedEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let events_capture = Arc::clone(&events);
        let coordinator = BestOfNCoordinator::with_update_emitter(Arc::new(move |event| {
            events_capture
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(event);
        }));

        // Race 1: verify + promote
        let race = coordinator
            .create_race(
                &root_str,
                "Verify and promote events",
                "Check verify and promote emitters",
                &[
                    BestOfNCandidateSpec {
                        label: "Alpha".into(),
                        provider: "claude".into(),
                        model: None,
                    },
                    BestOfNCandidateSpec {
                        label: "Beta".into(),
                        provider: "codex".into(),
                        model: None,
                    },
                ],
                None,
            )
            .expect("create race 1");
        let c1_wt = PathBuf::from(&race.candidates[0].worktree_path);
        std::fs::write(c1_wt.join("lib.rs"), "pub fn v() -> i32 { 42 }\n").unwrap();
        git(&c1_wt, &["add", "."]);
        git(&c1_wt, &["commit", "-qm", "alpha edit"]);

        coordinator
            .verify_candidate_in_repo(&root_str, &race.id, "cand-1")
            .expect("verify cand-1");
        {
            let recorded = events
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert!(
                recorded.iter().any(|e| {
                    e.repo_path == root_str
                        && e.race.id == race.id
                        && e.race.candidates[0].ci_passed == Some(true)
                }),
                "verify_candidate_in_repo should emit event with ci_passed == Some(true)"
            );
        }

        let mut gate = |argv: &GateArgv<'_>| harness_policy_gate(app_route(), &root, argv);
        coordinator
            .promote_winner_on(
                app_route(),
                &race.id,
                "cand-1",
                None,
                false,
                true,
                &mut gate,
            )
            .expect("promote winner");
        {
            let recorded = events
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let last = recorded.last().expect("promote event");
            assert_eq!(last.repo_path, root_str);
            assert_eq!(last.race.id, race.id);
            assert_eq!(last.race.status, RaceStatus::Promoted.as_str());
            assert_eq!(last.race.winner_id.as_deref(), Some("cand-1"));
        }

        // Race 2: cancel
        let race2 = coordinator
            .create_race(
                &root_str,
                "Cancel events",
                "Check cancel emitter",
                &[
                    BestOfNCandidateSpec {
                        label: "Gamma".into(),
                        provider: "claude".into(),
                        model: None,
                    },
                    BestOfNCandidateSpec {
                        label: "Delta".into(),
                        provider: "codex".into(),
                        model: None,
                    },
                ],
                None,
            )
            .expect("create race 2");
        coordinator
            .cancel_race_in_repo(&root_str, &race2.id, app_route())
            .expect("cancel race 2");
        {
            let recorded = events
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let last = recorded.last().expect("cancel event");
            assert_eq!(last.repo_path, root_str);
            assert_eq!(last.race.id, race2.id);
            assert_eq!(last.race.status, RaceStatus::Cancelled.as_str());
        }
    }

    /// The agent of every candidate finished its run, but its processes have not
    /// ended until `ended` says so.
    struct LingeringLauncher {
        ended: Arc<AtomicBool>,
    }

    impl CandidateLauncher for LingeringLauncher {
        fn launch(
            &self,
            _req: CandidateLaunchRequest,
            on_complete: OnCandidateComplete,
        ) -> Result<ActiveCandidateHandle, CommandError> {
            on_complete(CandidateRunOutcome {
                duration_ms: 1,
                cost_usd: 0.0,
                error: None,
            });
            let ended = Arc::clone(&self.ended);
            Ok(
                ActiveCandidateHandle::new(None, || {}).with_ended(move |_| {
                    if ended.load(Ordering::SeqCst) {
                        Ok(())
                    } else {
                        Err("its agent is still running".into())
                    }
                }),
            )
        }
    }

    #[test]
    fn a_lane_stays_until_its_agent_has_ended_also_after_the_run_was_reported() {
        let (_dir, root) = init_repo();
        let coordinator = Arc::new(BestOfNCoordinator::new());
        let launcher = LingeringLauncher {
            ended: Arc::new(AtomicBool::new(false)),
        };
        let lane = |label: &str| BestOfNCandidateSpec {
            label: label.into(),
            provider: "claude".into(),
            model: None,
        };
        let race = coordinator
            .start_race_with_launcher(
                &root.to_string_lossy(),
                "Lingering",
                "Do work",
                &[lane("One"), lane("Two")],
                None,
                consented(&launcher),
            )
            .expect("start race");
        let mut asked = 0;

        let kept = coordinator
            .cancel_race(&race.id, &mut |_: &GateArgv<'_>| {
                asked += 1;
                Ok(())
            })
            .unwrap();

        assert_eq!(asked, 0, "nothing is even asked for");
        for (outcome, cand) in kept.iter().zip(&race.candidates) {
            assert!(!outcome.worktree_removed && !outcome.branch_deleted);
            assert_eq!(
                outcome.error.as_deref(),
                Some("This lane stays, because its agent is still running")
            );
            assert!(Path::new(&cand.worktree_path).is_dir());
        }

        launcher.ended.store(true, Ordering::SeqCst);
        let gone = coordinator
            .cancel_race(&race.id, &mut |_: &GateArgv<'_>| Ok(()))
            .unwrap();
        assert!(gone.iter().all(|o| o.worktree_removed && o.branch_deleted));
        assert!(
            coordinator.agents_ended.lock().unwrap().is_empty(),
            "nothing is kept for lanes that are gone"
        );
    }

    #[test]
    fn the_race_record_remembers_a_commit_until_it_is_saved() {
        let (_dir, root) = init_repo();
        let coordinator = BestOfNCoordinator::new();
        let mut race = promotable_race(&coordinator, &root, "Unsaved commit");
        let cand = race.candidates[1].clone();
        let mut outcome = retire_candidate_lane(
            &race.repo_path,
            &race.id,
            &cand,
            Some("its agent is still running"),
            &mut Duration::default(),
            &mut |_: &GateArgv<'_>| Ok(()),
        );
        outcome.unsaved_commit = Some("1".repeat(40));
        for _ in 0..2 {
            record_saved_work(&mut race, std::slice::from_ref(&outcome));
        }
        assert_eq!(race.candidates[1].unsaved_commits, ["1".repeat(40)]);
        let stored = serde_json::to_string(&race).unwrap();
        let read: BestOfNRace = serde_json::from_str(&stored).unwrap();
        assert_eq!(read, race, "also after a restart");

        outcome.unsaved_commit = None;
        outcome.worktree_removed = true;
        outcome.branch_deleted = true;
        record_saved_work(&mut race, &[outcome]);
        assert!(race.candidates[1].unsaved_commits.is_empty());
    }

    #[test]
    fn a_failed_race_names_where_work_was_saved() {
        let failed = || CommandError::plain("could not add the lane");
        assert_eq!(
            naming_saved_refs(failed(), &[]).message(),
            "could not add the lane"
        );
        let refs = ["refs/waylode/retired/r/c/1-files".to_string()];
        assert!(naming_saved_refs(failed(), &refs)
            .message()
            .contains(&refs[0]));
    }

    #[cfg(unix)]
    #[test]
    fn hanging_candidate_subprocess_times_out_terminates_and_marks_failed() {
        struct HangingScriptLauncher {
            killed_children: Arc<Mutex<Vec<Arc<Mutex<std::process::Child>>>>>,
        }

        impl CandidateLauncher for HangingScriptLauncher {
            fn launch(
                &self,
                req: CandidateLaunchRequest,
                on_complete: OnCandidateComplete,
            ) -> Result<ActiveCandidateHandle, CommandError> {
                if req.candidate_id == "cand-2" {
                    // Fast synthetic script that exits immediately.
                    on_complete(CandidateRunOutcome {
                        duration_ms: 10,
                        cost_usd: 0.01,
                        error: None,
                    });
                    return Ok(ActiveCandidateHandle::new(None, || {}));
                }
                let child = Command::new("sh")
                    .args(["-c", "sleep 60"])
                    .current_dir(&req.worktree_path)
                    .spawn_locked()
                    .map_err(|e| CommandError::plain(e.to_string()))?;
                let child_arc = Arc::new(Mutex::new(child));
                self.killed_children
                    .lock()
                    .unwrap()
                    .push(Arc::clone(&child_arc));
                let killer = Arc::clone(&child_arc);
                // Keep on_complete alive inside a watcher that never fires unless killed.
                let _ = std::thread::spawn(move || {
                    let _ = on_complete;
                });
                Ok(ActiveCandidateHandle::new(
                    Some("hang-sess".into()),
                    move || {
                        if let Ok(mut guard) = killer.lock() {
                            let _ = guard.kill();
                            let _ = guard.wait();
                        }
                    },
                ))
            }
        }

        let (_dir, root) = init_repo();
        let root_str = root.to_string_lossy().into_owned();
        let coordinator =
            Arc::new(BestOfNCoordinator::new().with_candidate_timeout(Duration::from_millis(150)));
        let children = Arc::new(Mutex::new(Vec::new()));
        let launcher = HangingScriptLauncher {
            killed_children: Arc::clone(&children),
        };

        let race = coordinator
            .start_race_with_launcher(
                &root_str,
                "Timeout test",
                "Do work",
                &[
                    BestOfNCandidateSpec {
                        label: "Hanging".into(),
                        provider: "claude".into(),
                        model: None,
                    },
                    BestOfNCandidateSpec {
                        label: "Fast".into(),
                        provider: "codex".into(),
                        model: None,
                    },
                ],
                None,
                consented(&launcher),
            )
            .expect("start race");

        let deadline = Instant::now() + Duration::from_secs(5);
        let final_race = loop {
            let current = coordinator.get_race(&race.id).unwrap();
            if current.candidates[0].status == CandidateStatus::Failed {
                break current;
            }
            assert!(
                Instant::now() < deadline,
                "Timed out waiting for watchdog to mark hanging candidate Failed; status={:?}",
                current.candidates[0].status
            );
            std::thread::sleep(Duration::from_millis(25));
        };

        assert_eq!(final_race.candidates[0].status, CandidateStatus::Failed);
        assert!(
            final_race.candidates[0]
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("timed out"),
            "{:?}",
            final_race.candidates[0].error
        );
        assert_eq!(final_race.status, RaceStatus::ReadyForSelection);

        // Verify the hanging subprocess was actually killed.
        let child_list = children.lock().unwrap();
        assert_eq!(child_list.len(), 1);
        let exited = child_list[0].lock().unwrap().try_wait().unwrap();
        assert!(exited.is_some(), "hanging subprocess must have exited");
    }

    #[test]
    fn worktree_metrics_count_uncommitted_edits_and_flag_them_as_dirty() {
        let (_dir, root) = init_repo();
        let root_str = root.to_string_lossy().into_owned();
        let coordinator = BestOfNCoordinator::new();

        let race = coordinator
            .create_race(
                &root_str,
                "Dirty metrics check",
                "Edit lib.rs",
                &[
                    BestOfNCandidateSpec {
                        label: "Dirty".into(),
                        provider: "claude".into(),
                        model: None,
                    },
                    BestOfNCandidateSpec {
                        label: "Committed".into(),
                        provider: "codex".into(),
                        model: None,
                    },
                ],
                None,
            )
            .expect("create race");

        let c1_wt = PathBuf::from(&race.candidates[0].worktree_path);
        let c2_wt = PathBuf::from(&race.candidates[1].worktree_path);

        // Candidate 1 leaves uncommitted edits and 0 commits.
        std::fs::write(c1_wt.join("lib.rs"), "pub fn v() -> i32 { 777 }\n").unwrap();
        // Candidate 2 makes a real commit.
        std::fs::write(c2_wt.join("lib.rs"), "pub fn v() -> i32 { 888 }\n").unwrap();
        git(&c2_wt, &["add", "."]);
        git(&c2_wt, &["commit", "-qm", "c2 committed"]);

        coordinator
            .record_candidate_run(&race.id, "cand-1", 1_000, 0.02, None)
            .unwrap();
        coordinator
            .record_candidate_run(&race.id, "cand-2", 1_200, 0.03, None)
            .unwrap();
        coordinator
            .record_candidate_verification(&race.id, "cand-1", &ci_report(2, 0, 500), None)
            .unwrap();
        let matrix = coordinator
            .record_candidate_verification(&race.id, "cand-2", &ci_report(2, 0, 500), None)
            .unwrap();

        let c1_row = matrix
            .rows
            .iter()
            .find(|r| r.candidate_id == "cand-1")
            .unwrap();
        assert_eq!(
            c1_row.files_changed, 1,
            "the diff includes uncommitted edits"
        );
        assert_eq!(
            c1_row.dirty_files, 1,
            "dirty_files must flag uncommitted edits"
        );

        let c2_row = matrix
            .rows
            .iter()
            .find(|r| r.candidate_id == "cand-2")
            .unwrap();
        assert_eq!(c2_row.files_changed, 1);
        assert_eq!(c2_row.dirty_files, 0);
    }

    #[test]
    fn persisted_candidate_metrics_without_dirty_files_deserialize_with_default_zero() {
        let legacy_json = r#"{
            "ci": null,
            "diff": { "files_changed": 1, "insertions": 3, "deletions": 1 },
            "duration_ms": 1200,
            "cost_usd": 0.04
        }"#;
        let metrics: CandidateMetrics = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(metrics.dirty_files, 0);
        assert!(!metrics.dirty_unknown);
        assert_eq!(metrics.diff.files_changed, 1);
    }

    #[cfg(all(feature = "gui", unix))]
    #[test]
    fn mavi_candidate_launcher_applies_contained_isolation_and_extracts_cost_usd() {
        use std::os::unix::fs::PermissionsExt;

        let (_dir, root) = init_repo();
        let root_str = root.to_string_lossy().into_owned();
        let script_dir = tempfile::tempdir().unwrap();
        let args_capture = script_dir.path().join("captured_args.txt");
        let fake_agent = script_dir.path().join("fake-claude.sh");
        let script = format!(
            r#"#!/bin/sh
printf '%s\n' "$@" > "{}"
read first
echo '{{"type":"system","subtype":"init","session_id":"11111111-2222-3333-4444-555555555555","tools":["Edit"]}}'
echo '{{"type":"result","subtype":"success","total_cost_usd":0.42}}'
read wait_eof
"#,
            args_capture.display()
        );
        std::fs::write(&fake_agent, script).unwrap();
        let mut perms = std::fs::metadata(&fake_agent).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_agent, perms).unwrap();
        // A candidate runs unwatched, so it starts only with a hook program.
        let hook = script_dir.path().join("waylode-hook");
        crate::test_support::write_hook_stand_in(&hook);
        let serial = crate::test_support::env::env_serial();
        let _env = crate::test_support::env::bind_env(&serial).set("WAYLODE_HOOK_PATH", &hook);

        let mavi = crate::mavi::MaviState::default();
        let mut policy = crate::isolation::policy::IsolationPolicy::default();
        policy.posture = crate::isolation::policy::IsolationPosture::Contained;

        let launcher = MaviCandidateLauncher::with_test_overrides(
            mavi.clone(),
            Some(fake_agent.to_string_lossy().into_owned()),
            Some(policy),
        );

        // Unsupported providers must be refused up front.
        for unsupported in ["grok", "agy", "manvi"] {
            let err = launcher
                .launch(
                    CandidateLaunchRequest {
                        race_id: "race-unsupported".into(),
                        candidate_id: "cand-x".into(),
                        repo_path: root_str.clone(),
                        worktree_path: root_str.clone(),
                        provider: unsupported.into(),
                        model: None,
                        prompt: "noop".into(),
                        consent: CandidateConsent(()),
                    },
                    Box::new(|_| {}),
                )
                .err()
                .expect("unsupported provider must be rejected");
            assert!(
                err.message().contains("not supported"),
                "unexpected error for {unsupported}: {}",
                err.message()
            );
        }

        let (tx, rx) = std::sync::mpsc::channel::<CandidateRunOutcome>();
        let handle = launcher
            .launch(
                CandidateLaunchRequest {
                    race_id: "race-mavi-iso".into(),
                    candidate_id: "cand-1".into(),
                    repo_path: root_str.clone(),
                    worktree_path: root_str.clone(),
                    provider: "claude".into(),
                    model: Some("sonnet".into()),
                    prompt: "Implement fix".into(),
                    consent: CandidateConsent(()),
                },
                Box::new(move |outcome| {
                    let _ = tx.send(outcome);
                }),
            )
            .expect("launch structured fake claude via MaviCandidateLauncher");

        let outcome = rx
            .recv_timeout(std::time::Duration::from_secs(15))
            .expect("candidate completion outcome");
        assert!(
            outcome.error.is_none(),
            "unexpected error: {:?}",
            outcome.error
        );
        assert!(
            (outcome.cost_usd - 0.42).abs() < 1e-6,
            "expected cost_usd == 0.42, got {}",
            outcome.cost_usd
        );

        let captured = std::fs::read_to_string(&args_capture).expect("captured CLI args");
        assert!(
            captured.contains("--settings"),
            "expected Contained isolation --settings flag in args: {captured}"
        );
        assert!(
            captured.contains("\"sandbox\""),
            "expected sandbox JSON in --settings: {captured}"
        );
        assert!(
            captured.contains("\"enabled\":true"),
            "expected sandbox.enabled=true in --settings: {captured}"
        );
        assert!(
            captured.contains("stream-json"),
            "expected structured stream-json mode: {captured}"
        );

        handle.terminate();
    }

    #[test]
    fn promote_winner_auto_snapshots_dirty_worktree_and_lands_cleanly() {
        let (_dir, root) = init_repo();
        let root_str = root.to_string_lossy().into_owned();
        // Add .gitignore so ignored files are never auto-committed.
        std::fs::write(root.join(".gitignore"), "*.ignored\n.gitpulse/\n").unwrap();
        git(&root, &["add", ".gitignore"]);
        git(&root, &["commit", "-qm", "add gitignore"]);

        let coordinator = BestOfNCoordinator::new();
        let wt_parent = root.join(".gitpulse").join("races");
        let race = coordinator
            .create_race(
                &root_str,
                "Dirty winner snapshot",
                "Edit lib.rs without committing",
                &[
                    BestOfNCandidateSpec {
                        label: "Claude".into(),
                        provider: "claude".into(),
                        model: Some("sonnet".into()),
                    },
                    BestOfNCandidateSpec {
                        label: "Codex".into(),
                        provider: "codex".into(),
                        model: None,
                    },
                ],
                Some(&wt_parent),
            )
            .expect("create race");

        let winner_wt = PathBuf::from(&race.candidates[0].worktree_path);
        // Edit tracked file + create new untracked file + create ignored & .gitpulse files,
        // with 0 prior commits on the candidate branch.
        std::fs::write(winner_wt.join("lib.rs"), "pub fn v() -> i32 { 99 }\n").unwrap();
        std::fs::write(winner_wt.join("helper.rs"), "pub fn h() -> i32 { 1 }\n").unwrap();
        std::fs::write(winner_wt.join("secret.ignored"), "do not commit\n").unwrap();
        std::fs::create_dir_all(winner_wt.join(".gitpulse")).unwrap();
        std::fs::write(winner_wt.join(".gitpulse").join("meta.json"), "{}\n").unwrap();

        coordinator
            .record_candidate_run(&race.id, "cand-1", 2_500, 0.12, None)
            .unwrap();
        coordinator
            .record_candidate_verification(&race.id, "cand-1", &ci_report(3, 0, 800), None)
            .unwrap();

        let mut gate = |argv: &GateArgv<'_>| harness_policy_gate(app_route(), &root, argv);
        let report = coordinator
            .promote_winner_on(
                app_route(),
                &race.id,
                "cand-1",
                None,
                false,
                true,
                &mut gate,
            )
            .expect("promote dirty winner with auto-snapshot");

        assert!(report.merge.merged);
        assert_eq!(report.merge.commits_merged, 1);
        assert!(
            report.merge.worktree_removed,
            "winner worktree should be clean and removed: {:?}",
            report.merge.removal_error
        );
        assert!(report.merge.removal_error.is_none());
        assert!(!winner_wt.exists());

        // `main` now holds both the tracked edit and new untracked file,
        // and neither the ignored file nor `.gitpulse/meta.json`.
        assert!(git(&root, &["show", "main:lib.rs"]).contains("99"));
        assert!(git(&root, &["show", "main:helper.rs"]).contains("pub fn h()"));
        let main_tree = git(&root, &["ls-tree", "-r", "--name-only", "main"]);
        assert!(!main_tree.contains("secret.ignored"), "{main_tree}");
        assert!(!main_tree.contains(".gitpulse/meta.json"), "{main_tree}");
    }

    #[test]
    fn promote_winner_refuses_empty_candidate_without_retiring_losers() {
        let (_dir, root) = init_repo();
        let root_str = root.to_string_lossy().into_owned();
        let coordinator = BestOfNCoordinator::new();
        let wt_parent = root.join(".gitpulse").join("races");
        let race = coordinator
            .create_race(
                &root_str,
                "Empty winner guard",
                "No edits made",
                &[
                    BestOfNCandidateSpec {
                        label: "Claude".into(),
                        provider: "claude".into(),
                        model: None,
                    },
                    BestOfNCandidateSpec {
                        label: "Codex".into(),
                        provider: "codex".into(),
                        model: None,
                    },
                ],
                Some(&wt_parent),
            )
            .expect("create race");

        coordinator
            .record_candidate_run(&race.id, "cand-1", 1_000, 0.01, None)
            .unwrap();
        coordinator
            .record_candidate_verification(&race.id, "cand-1", &ci_report(1, 0, 200), None)
            .unwrap();

        let mut gate = |argv: &GateArgv<'_>| harness_policy_gate(app_route(), &root, argv);
        let err = coordinator
            .promote_winner_on(
                app_route(),
                &race.id,
                "cand-1",
                None,
                false,
                true,
                &mut gate,
            )
            .expect_err("promoting 0-commit clean candidate must fail");
        assert!(
            err.message().contains("0 commits"),
            "unexpected error: {}",
            err.message()
        );

        // Race must remain unpromoted and all candidate worktrees must remain intact.
        let after = coordinator.get_race(&race.id).unwrap();
        assert_ne!(after.status, RaceStatus::Promoted);
        assert!(after.winner_id.is_none());
        for cand in &after.candidates {
            assert_ne!(cand.status, CandidateStatus::Retired);
            assert!(
                Path::new(&cand.worktree_path).is_dir(),
                "worktree {} must not be retired on failed promotion",
                cand.worktree_path
            );
        }
    }

    #[test]
    fn build_comparison_matrix_groups_duplicate_and_near_clone_candidates() {
        let (_dir, root) = init_repo();
        std::fs::write(
            root.join("calc.rs"),
            "pub fn compute(values: &[i64]) -> i64 {\n    0\n}\n",
        )
        .unwrap();
        git(&root, &["add", "calc.rs"]);
        git(&root, &["commit", "-m", "add calc.rs"]);

        let root_str = root.to_string_lossy().into_owned();
        let coordinator = BestOfNCoordinator::new();
        let wt_parent = root.join(".gitpulse").join("races");
        let race = coordinator
            .create_race(
                &root_str,
                "Dedup matrix",
                "Implement compute",
                &[
                    BestOfNCandidateSpec {
                        label: "Cand 1".into(),
                        provider: "claude".into(),
                        model: None,
                    },
                    BestOfNCandidateSpec {
                        label: "Cand 2".into(),
                        provider: "codex".into(),
                        model: None,
                    },
                    BestOfNCandidateSpec {
                        label: "Cand 3".into(),
                        provider: "gemini".into(),
                        model: None,
                    },
                    BestOfNCandidateSpec {
                        label: "Cand 4".into(),
                        provider: "custom".into(),
                        model: None,
                    },
                ],
                Some(&wt_parent),
            )
            .expect("create race");

        let body_a = r#"pub fn compute(values: &[i64]) -> i64 {
    let mut total = 0;
    for &item in values {
        if item > 10 {
            total += item * 2;
        } else if item > 0 {
            total += item + 1;
        } else {
            total -= item;
        }
    }
    total
}
"#;
        let body_a_commented = r#"// Formatting and comment variant
pub fn compute(
    values: &[i64]
) -> i64 {
    let mut total = 0;
    for &item in values {
        if item > 10 {
            total += item * 2; // double
        } else if item > 0 {
            total += item + 1;
        } else {
            total -= item;
        }
    }
    total
}
"#;
        let body_renamed = r#"pub fn compute(items: &[i64]) -> i64 {
    let mut acc = 0;
    for &elem in items {
        if elem > 99 {
            acc += elem * 3;
        } else if elem > 0 {
            acc += elem + 5;
        } else {
            acc -= elem;
        }
    }
    acc
}
"#;

        for (cand, src, msg) in [
            (&race.candidates[0], body_a, "cand 1 impl"),
            (&race.candidates[1], body_a, "cand 2 identical patch"),
            (
                &race.candidates[2],
                body_a_commented,
                "cand 3 type1 variant",
            ),
            (&race.candidates[3], body_renamed, "cand 4 type2 rename"),
        ] {
            let wt = Path::new(&cand.worktree_path);
            std::fs::write(wt.join("calc.rs"), src).unwrap();
            git(wt, &["add", "calc.rs"]);
            git(wt, &["commit", "-m", msg]);
        }

        let matrix = coordinator
            .comparison_matrix(&race.id)
            .expect("comparison matrix");

        let det = matrix
            .duplicate_clusters
            .iter()
            .find(|c| c.deterministic)
            .expect("deterministic duplicate cluster");
        assert_eq!(det.match_kind, DedupMatchKind::Type1Exact);
        assert_eq!(det.member_ids.len(), 3);

        let adv = matrix
            .duplicate_clusters
            .iter()
            .find(|c| !c.deterministic)
            .expect("advisory Type-2 structural cluster");
        assert_eq!(adv.match_kind, DedupMatchKind::Type2Structural);
        assert!(adv.member_ids.contains(&race.candidates[3].id));

        let cand4_row = matrix
            .rows
            .iter()
            .find(|r| r.candidate_id == race.candidates[3].id)
            .expect("cand 4 row");
        assert_eq!(
            cand4_row.duplicate_match_kind,
            Some(DedupMatchKind::Type2Structural)
        );
    }
}
