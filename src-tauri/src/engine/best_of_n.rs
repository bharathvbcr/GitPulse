//! Deterministic Best-of-N Worktree Race Coordinator.
//!
//! Spawns `N` isolated candidate worktree lanes for a single prompt/task across
//! heterogeneous providers and models (`claude`, `codex`, `grok`, `agy`, or BYO
//! custom ACP/terminal launchers), tracks per-candidate verification signals
//! (`ci_local` verdict, diff size, duration, USD spend), computes a deterministic
//! comparison matrix, and promotes the selected winner while cleanly retiring
//! every losing candidate worktree and branch.

use crate::ci_local::{run_ci_local_for, CiLocalReport};
use crate::engine::git_cli::{git_captured, git_text, validate_repo};
use crate::engine::git_writer::validate_ref_name;
use crate::engine::worktree::{
    add_worktree_extended, merge_and_teardown_worktree, remove_worktree, MergeTeardownResult,
};
use crate::ipc_error::{CommandError, IpcError};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

/// Minimum candidate lanes required for a Best-of-N race.
pub const MIN_RACE_CANDIDATES: usize = 2;
/// Maximum candidate lanes permitted in a single Best-of-N race.
pub const MAX_RACE_CANDIDATES: usize = 8;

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
    pub all_passed: bool,
    pub duration_ms: u64,
    pub summary: String,
}

impl CiVerdictSummary {
    pub fn from_report(report: &CiLocalReport) -> Self {
        let all_passed = report.failed == 0 && report.passed > 0;
        let summary = if all_passed {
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
            duration_ms: report.total_duration_ms,
            summary,
        }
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
/// - `ci == None` (unverified): base +200.0
/// - `ci.all_passed == false`: base +0.0 minus 100.0 per failed step
/// - Tie-breakers (bounded penalties so they never overturn CI status):
///   - diff churn penalty: `min(diff.total_churn() as f64 * 0.05, 100.0)`
///   - cost penalty: `min(cost_usd * 20.0, 50.0)`
///   - duration penalty: `min((duration_ms as f64 / 60_000.0) * 2.0, 25.0)`
pub fn score_candidate(metrics: &CandidateMetrics) -> CandidateScore {
    let (base, ci_passed, verdict_label) = match &metrics.ci {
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
    pub files_changed: usize,
    pub insertions: usize,
    pub deletions: usize,
    pub duration_ms: u64,
    pub cost_usd: f64,
    pub score: f64,
    pub rationale: String,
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
    pub files_changed: usize,
    pub insertions: usize,
    pub deletions: usize,
    pub duration_ms: u64,
    pub cost_usd: f64,
    pub score: f64,
}

/// IPC view matching Wave-3 frontend contract (`BestOfNRaceView`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BestOfNRaceView {
    pub id: String,
    pub repo_path: String,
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
                    files_changed: c.metrics.diff.files_changed,
                    insertions: c.metrics.diff.insertions,
                    deletions: c.metrics.diff.deletions,
                    duration_ms: c.metrics.duration_ms,
                    cost_usd: c.metrics.cost_usd,
                    score: c.score.composite_score,
                })
                .collect(),
        }
    }
}

/// Coordinates Best-of-N candidate worktree races in memory.
#[derive(Default)]
pub struct BestOfNCoordinator {
    races: Mutex<BTreeMap<String, BestOfNRace>>,
}

impl BestOfNCoordinator {
    pub fn new() -> Self {
        Self::default()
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

        let mut candidates = Vec::with_capacity(specs.len());
        for (idx, spec) in specs.iter().enumerate() {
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
                false,
            ) {
                Ok(created) => {
                    let initial_metrics = CandidateMetrics::default();
                    let initial_score = score_candidate(&initial_metrics);
                    candidates.push(CandidateLane {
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
                    });
                }
                Err(err) => {
                    // Roll back any candidate worktrees created so far.
                    for partial in &candidates {
                        let _ = remove_worktree(&repo_canon, &partial.worktree_path, true);
                        let _ = git_captured(&repo, &["branch", "-D", &partial.branch]);
                    }
                    let _ = std::fs::remove_dir_all(&race_dir);
                    return Err(err);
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
        self.races
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(race_id, race.clone());
        Ok(race)
    }

    /// Lists races (optionally filtered to `repo_path`), newest first.
    pub fn list_races(&self, repo_path: Option<&str>) -> Vec<BestOfNRace> {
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

        let mut guard = self
            .races
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let race = guard
            .get_mut(race_id)
            .ok_or_else(|| CommandError::plain(format!("Unknown Best-of-N race '{race_id}'.")))?;
        let cand = race
            .candidates
            .iter_mut()
            .find(|c| c.id == candidate_id)
            .ok_or_else(|| CommandError::plain(format!("Unknown candidate '{candidate_id}'.")))?;
        cand.metrics.duration_ms = duration_ms;
        cand.metrics.cost_usd = cost_usd.max(0.0);
        cand.metrics.diff = diff;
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
        Ok(race.clone())
    }

    /// Runs `ci_local::run_ci_local_for` inside a candidate worktree and records
    /// its verification score and updated diff metrics.
    pub fn verify_candidate_with_ci(
        &self,
        race_id: &str,
        candidate_id: &str,
    ) -> Result<ComparisonMatrix, CommandError> {
        let (wt_path, prompt, base_oid) = {
            let mut guard = self
                .races
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let race = guard.get_mut(race_id).ok_or_else(|| {
                CommandError::plain(format!("Unknown Best-of-N race '{race_id}'."))
            })?;
            let prompt = race.prompt.clone();
            let cand = race
                .candidates
                .iter_mut()
                .find(|c| c.id == candidate_id)
                .ok_or_else(|| {
                    CommandError::plain(format!("Unknown candidate '{candidate_id}'."))
                })?;
            cand.status = CandidateStatus::Verifying;
            (cand.worktree_path.clone(), prompt, cand.base_oid.clone())
        };

        let report = run_ci_local_for(&wt_path, Some(&prompt))?;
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
        let mut guard = self
            .races
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let race = guard
            .get_mut(race_id)
            .ok_or_else(|| CommandError::plain(format!("Unknown Best-of-N race '{race_id}'.")))?;
        let cand = race
            .candidates
            .iter_mut()
            .find(|c| c.id == candidate_id)
            .ok_or_else(|| CommandError::plain(format!("Unknown candidate '{candidate_id}'.")))?;

        let ci = CiVerdictSummary::from_report(report);
        if let Some(diff) = diff_override {
            cand.metrics.diff = diff;
        }
        cand.metrics.ci = Some(ci.clone());
        if cand.metrics.duration_ms == 0 {
            cand.metrics.duration_ms = report.total_duration_ms;
        }
        cand.status = if ci.all_passed {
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

        Ok(build_comparison_matrix(race))
    }

    /// Produces a deterministic comparison matrix ranking every candidate lane.
    pub fn comparison_matrix(&self, race_id: &str) -> Result<ComparisonMatrix, CommandError> {
        let race = self.get_race(race_id)?;
        Ok(build_comparison_matrix(&race))
    }

    /// Promotes `winner_id` into `target_branch` (defaulting to the race's
    /// `base_branch`), tears down the winner's worktree, and cleanly retires
    /// every losing candidate worktree and branch.
    pub fn promote_winner(
        &self,
        race_id: &str,
        winner_id: &str,
        target_branch: Option<&str>,
        squash: bool,
        require_ci_pass: bool,
        gate: &mut dyn FnMut(&[&str]) -> Result<(), CommandError>,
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
        if require_ci_pass && winner.score.ci_passed != Some(true) {
            return Err(CommandError::plain(format!(
                "Cannot promote candidate '{winner_id}': ci_local verification has not passed."
            )));
        }

        let target = target_branch
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&race.base_branch)
            .to_string();

        let merge = merge_and_teardown_worktree(
            &race.repo_path,
            &winner.worktree_path,
            Some(&target),
            squash,
            None,
            gate,
        )
        .map_err(|err| CommandError::plain(format!("Failed to promote '{winner_id}': {err:?}")))?;

        let mut retired = Vec::new();
        for loser in &race.candidates {
            if loser.id == winner.id {
                continue;
            }
            retired.push(retire_candidate_lane(&race.repo_path, loser, gate));
        }

        let retired_ok: HashSet<&str> = retired
            .iter()
            .filter(|r| r.worktree_removed && r.branch_deleted)
            .map(|r| r.candidate_id.as_str())
            .collect();
        let mut guard = self
            .races
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(stored) = guard.get_mut(race_id) {
            stored.status = RaceStatus::Promoted;
            stored.winner_id = Some(winner.id.clone());
            for cand in &mut stored.candidates {
                if cand.id == winner.id {
                    cand.status = CandidateStatus::Promoted;
                } else if retired_ok.contains(cand.id.as_str()) {
                    cand.status = CandidateStatus::Retired;
                }
            }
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

    /// Cancels a race and retires all candidate worktrees and branches.
    pub fn cancel_race(&self, race_id: &str) -> Result<Vec<RetiredCandidateOutcome>, CommandError> {
        let race = self.get_race(race_id)?;
        if race.status == RaceStatus::Promoted {
            return Err(CommandError::plain(format!(
                "Best-of-N race '{race_id}' is already promoted."
            )));
        }
        let mut gate = |args: &[&str]| harness_git_gate(&race.repo_path, args);
        let mut retired = Vec::with_capacity(race.candidates.len());
        for cand in &race.candidates {
            if cand.status != CandidateStatus::Retired && cand.status != CandidateStatus::Promoted {
                retired.push(retire_candidate_lane(&race.repo_path, cand, &mut gate));
            }
        }
        let retired_ok: HashSet<&str> = retired
            .iter()
            .filter(|r| r.worktree_removed && r.branch_deleted)
            .map(|r| r.candidate_id.as_str())
            .collect();
        let mut guard = self
            .races
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(stored) = guard.get_mut(race_id) {
            for cand in &mut stored.candidates {
                if retired_ok.contains(cand.id.as_str()) {
                    cand.status = CandidateStatus::Retired;
                }
            }
            if stored
                .candidates
                .iter()
                .all(|c| c.status == CandidateStatus::Retired)
            {
                stored.status = RaceStatus::Cancelled;
            }
        }
        Ok(retired)
    }
}

fn normalize_git_argv<'a>(args: &[&'a str]) -> Vec<&'a str> {
    if args.first().copied() == Some("git") {
        args.to_vec()
    } else {
        std::iter::once("git").chain(args.iter().copied()).collect()
    }
}

fn harness_git_gate(repo_path: &str, args: &[&str]) -> Result<(), CommandError> {
    let argv = normalize_git_argv(args);
    crate::engine::process::mark_user_action(repo_path);
    crate::harness::guard_command(repo_path, &argv).map_err(CommandError::plain)?;
    Ok(())
}

fn retire_candidate_lane(
    repo_path: &str,
    cand: &CandidateLane,
    gate: &mut dyn FnMut(&[&str]) -> Result<(), CommandError>,
) -> RetiredCandidateOutcome {
    let mut errors = Vec::new();
    let remove_args = ["worktree", "remove", "--force", cand.worktree_path.as_str()];
    let worktree_removed = match gate(&remove_args)
        .and_then(|()| remove_worktree(repo_path, &cand.worktree_path, true))
    {
        Ok(removal) => {
            if let Some(err) = removal.cleanup_error {
                errors.push(err);
            }
            true
        }
        Err(e) => {
            errors.push(e.into_message());
            false
        }
    };
    let delete_args = ["branch", "-D", cand.branch.as_str()];
    let branch_deleted = match gate(&delete_args) {
        Ok(()) => match validate_repo(repo_path) {
            Ok(repo) => match git_captured(&repo, &delete_args) {
                Ok(out) if out.success => true,
                Ok(out) => {
                    let err_text = String::from_utf8_lossy(&out.stderr);
                    if !err_text.trim().is_empty() {
                        errors.push(err_text.trim().to_string());
                    }
                    false
                }
                Err(e) => {
                    errors.push(e.into_message());
                    false
                }
            },
            Err(e) => {
                errors.push(e.into_message());
                false
            }
        },
        Err(e) => {
            errors.push(e.into_message());
            false
        }
    };
    RetiredCandidateOutcome {
        candidate_id: cand.id.clone(),
        branch: cand.branch.clone(),
        worktree_path: cand.worktree_path.clone(),
        worktree_removed,
        branch_deleted,
        error: (!errors.is_empty()).then(|| errors.join("; ")),
    }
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
            ci_summary: c
                .metrics
                .ci
                .as_ref()
                .map(|ci| ci.summary.clone())
                .unwrap_or_else(|| "not verified".to_string()),
            files_changed: c.metrics.diff.files_changed,
            insertions: c.metrics.diff.insertions,
            deletions: c.metrics.diff.deletions,
            duration_ms: c.metrics.duration_ms,
            cost_usd: c.metrics.cost_usd,
            score: c.score.composite_score,
            rationale: c.score.rationale.clone(),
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

    let recommended_winner_id = rows
        .iter()
        .find(|r| r.status != CandidateStatus::Failed && r.status != CandidateStatus::Retired)
        .map(|r| r.candidate_id.clone());

    ComparisonMatrix {
        race_id: race.id.clone(),
        title: race.title.clone(),
        prompt: race.prompt.clone(),
        recommended_winner_id,
        tie_break_rule: "ci_passed > unverified > ci_failed; then lower diff churn, lower USD cost, faster duration".to_string(),
        rows,
    }
}

/// Computes `DiffMetrics` for a candidate worktree against `base_oid`
/// (including committed changes `base_oid..HEAD` plus any uncommitted worktree
/// changes).
pub fn compute_worktree_diff_metrics(
    worktree_path: &Path,
    base_oid: &str,
) -> Result<DiffMetrics, CommandError> {
    let repo = validate_repo(&worktree_path.to_string_lossy())?;
    let mut totals = DiffMetrics::default();
    let mut files = HashSet::new();

    if let Ok(out) = git_captured(&repo, &["diff", "--numstat", base_oid]) {
        if out.success {
            let text = String::from_utf8_lossy(&out.stdout);
            parse_numstat_into(&text, &mut files, &mut totals);
        }
    }
    totals.files_changed = files.len();
    Ok(totals)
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

fn shared_coordinator() -> &'static BestOfNCoordinator {
    static COORDINATOR: OnceLock<BestOfNCoordinator> = OnceLock::new();
    COORDINATOR.get_or_init(BestOfNCoordinator::new)
}

/// Wave-3 IPC helper: lists Best-of-N races for `repo_path`.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_best_of_n_list(repo_path: String) -> Result<Vec<BestOfNRaceView>, IpcError> {
    crate::commands::off_thread(move || {
        let races = shared_coordinator().list_races(Some(&repo_path));
        Ok(races.into_iter().map(|r| r.to_view()).collect())
    })
    .await
}

/// Wave-3 IPC helper: starts a new Best-of-N worktree race across heterogeneous
/// candidate providers/models.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_best_of_n_start(
    repo_path: String,
    title: String,
    prompt: String,
    candidates: Vec<BestOfNCandidateSpec>,
) -> Result<BestOfNRaceView, IpcError> {
    crate::commands::off_thread(move || {
        let race =
            shared_coordinator().create_race(&repo_path, &title, &prompt, &candidates, None)?;
        Ok(race.to_view())
    })
    .await
}

/// Wave-3 IPC helper: promotes the selected winning candidate into the race's
/// base branch and retires all losing worktrees.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_best_of_n_promote(
    repo_path: String,
    race_id: String,
    candidate_id: String,
) -> Result<BestOfNRaceView, IpcError> {
    crate::commands::off_thread(move || {
        let race = shared_coordinator().get_race(&race_id)?;
        let expected_repo = validate_repo(&repo_path)?;
        if Path::new(&race.repo_path) != expected_repo.as_path() {
            return Err(CommandError::plain(
                "Race does not belong to the requested repository.",
            ));
        }
        let mut gate = |args: &[&str]| harness_git_gate(&repo_path, args);
        shared_coordinator().promote_winner(
            &race_id,
            &candidate_id,
            None,
            false,
            false,
            &mut gate,
        )?;
        let updated = shared_coordinator().get_race(&race_id)?;
        Ok(updated.to_view())
    })
    .await
}

/// Wave-3 Rust/IPC helper: runs `ci_local` verification inside a candidate lane
/// and returns the updated comparison matrix.
#[cfg(feature = "gui")]
#[allow(dead_code)]
pub async fn cmd_best_of_n_verify(
    race_id: String,
    candidate_id: String,
) -> Result<ComparisonMatrix, IpcError> {
    crate::commands::off_thread(move || {
        shared_coordinator().verify_candidate_with_ci(&race_id, &candidate_id)
    })
    .await
}

/// Wave-3 Rust/IPC helper: returns the current comparison matrix for `race_id`.
#[cfg(feature = "gui")]
#[allow(dead_code)]
pub async fn cmd_best_of_n_compare(race_id: String) -> Result<ComparisonMatrix, IpcError> {
    crate::commands::off_thread(move || shared_coordinator().comparison_matrix(&race_id)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ci_local::{CiStepResult, CiTestScope};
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

    fn init_repo() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        git(&root, &["init", "-b", "main", "-q"]);
        crate::test_support::trust_repo(&root);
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
            duration_ms: 1_000,
            cost_usd: 0.01,
        });
        assert!(pass_clean.composite_score > pass_bloated.composite_score);
        assert!(pass_bloated.composite_score > fail_cheap.composite_score);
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
        let mut gate = |_argv: &[&str]| Ok(());
        assert!(coordinator
            .promote_winner(&race.id, "cand-1", None, false, true, &mut gate)
            .is_err());

        // Promote cand-2!
        let report = coordinator
            .promote_winner(&race.id, "cand-2", None, false, true, &mut gate)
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
            .promote_winner(&race.id, "cand-3", None, false, false, &mut gate)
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
    fn normalize_git_argv_prepends_git_once() {
        assert_eq!(
            normalize_git_argv(&["branch", "-D", "race/cand-1"]),
            vec!["git", "branch", "-D", "race/cand-1"]
        );
        assert_eq!(
            normalize_git_argv(&["git", "worktree", "remove", "--force", "/tmp/wt"]),
            vec!["git", "worktree", "remove", "--force", "/tmp/wt"]
        );
    }

    #[test]
    fn refusing_gate_blocks_promote_before_merge_and_blocks_retire_deletions() {
        let (_dir, root) = init_repo();
        let wt_parent = root.join(".races-gate-test");
        let coordinator = BestOfNCoordinator::new();

        let race = coordinator
            .create_race(
                &root.to_string_lossy(),
                "Gate enforcement",
                "Verify gate blocks merge and loser teardown",
                &[
                    BestOfNCandidateSpec {
                        label: "Winner".into(),
                        provider: "claude".into(),
                        model: Some("sonnet".into()),
                    },
                    BestOfNCandidateSpec {
                        label: "Loser".into(),
                        provider: "codex".into(),
                        model: Some("gpt-5-codex".into()),
                    },
                ],
                Some(&wt_parent),
            )
            .expect("create race");

        let winner_wt = PathBuf::from(&race.candidates[0].worktree_path);
        std::fs::write(winner_wt.join("lib.rs"), "pub fn v() -> i32 { 99 }\n").unwrap();
        git(&winner_wt, &["add", "."]);
        git(&winner_wt, &["commit", "-qm", "winner commit"]);

        let loser = &race.candidates[1];
        let loser_wt = PathBuf::from(&loser.worktree_path);
        std::fs::write(loser_wt.join("lib.rs"), "pub fn v() -> i32 { 7 }\n").unwrap();
        git(&loser_wt, &["add", "."]);
        git(&loser_wt, &["commit", "-qm", "loser commit"]);

        // 1. A gate that refuses everything must stop promote_winner before main moves.
        let mut seen_blocked: Vec<Vec<String>> = Vec::new();
        let mut deny_all = |args: &[&str]| -> Result<(), CommandError> {
            seen_blocked.push(args.iter().map(|s| (*s).to_string()).collect());
            Err(CommandError::plain("policy refused git mutation"))
        };
        let err = coordinator
            .promote_winner(&race.id, "cand-1", None, false, false, &mut deny_all)
            .expect_err("refusing gate must block promotion");
        assert!(
            err.message().contains("policy refused git mutation"),
            "unexpected error: {}",
            err.message()
        );
        assert!(
            !seen_blocked.is_empty(),
            "gate must be consulted before merging"
        );
        assert!(
            git(&root, &["show", "main:lib.rs"]).contains("1"),
            "main must remain untouched when gate refuses"
        );
        assert_eq!(
            coordinator.get_race(&race.id).unwrap().status,
            RaceStatus::Running
        );
        assert!(winner_wt.is_dir(), "winner worktree must remain intact");
        assert!(loser_wt.is_dir(), "loser worktree must remain intact");

        // 2. A gate that allows the winner merge/teardown but refuses retiring the
        //    losing candidate must still complete promotion and surface the refusals
        //    in RetiredCandidateOutcome without deleting the losing worktree or branch.
        let loser_wt_str = loser.worktree_path.clone();
        let loser_branch = loser.branch.clone();
        let mut retire_gate_calls: Vec<Vec<String>> = Vec::new();
        let mut refuse_loser_teardown = |args: &[&str]| -> Result<(), CommandError> {
            let is_loser_remove = args == ["worktree", "remove", "--force", loser_wt_str.as_str()];
            let is_loser_branch_delete = args == ["branch", "-D", loser_branch.as_str()];
            if is_loser_remove || is_loser_branch_delete {
                retire_gate_calls.push(args.iter().map(|s| (*s).to_string()).collect());
                return Err(CommandError::plain(format!(
                    "policy refused loser teardown: {}",
                    args.join(" ")
                )));
            }
            Ok(())
        };

        let report = coordinator
            .promote_winner(
                &race.id,
                "cand-1",
                None,
                false,
                false,
                &mut refuse_loser_teardown,
            )
            .expect("promotion succeeds even when loser teardown is refused");
        assert!(report.merge.merged);
        assert!(
            git(&root, &["show", "main:lib.rs"]).contains("99"),
            "main must contain winner commit"
        );
        let updated_race = coordinator.get_race(&race.id).unwrap();
        assert_eq!(updated_race.status, RaceStatus::Promoted);
        assert_ne!(
            updated_race
                .candidates
                .iter()
                .find(|c| c.id == loser.id)
                .unwrap()
                .status,
            CandidateStatus::Retired,
            "loser with refused teardown must not be marked Retired"
        );
        assert_eq!(report.retired.len(), 1);
        let outcome = &report.retired[0];
        assert_eq!(outcome.candidate_id, loser.id);
        assert!(!outcome.worktree_removed);
        assert!(!outcome.branch_deleted);
        let err_msg = outcome.error.as_deref().unwrap_or_default();
        assert!(
            err_msg.contains("policy refused loser teardown: worktree remove --force"),
            "missing worktree removal refusal in error: {err_msg}"
        );
        assert!(
            err_msg.contains("policy refused loser teardown: branch -D"),
            "missing branch delete refusal in error: {err_msg}"
        );
        assert_eq!(retire_gate_calls.len(), 2);
        assert!(
            loser_wt.is_dir(),
            "loser worktree must not be removed when gate refuses"
        );
        let branches = git(&root, &["branch", "--list", &loser.branch]);
        assert!(
            branches.contains(&loser.branch),
            "loser branch must not be deleted when gate refuses"
        );
    }
}
