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
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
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
    /// Optional custom ACP launcher profile id in `tools.json`.
    #[serde(default)]
    pub launcher_id: Option<String>,
    /// Optional frontend-generated thread key (UUID) so the UI can pre-link panes.
    #[serde(default)]
    pub thread_key: Option<String>,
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
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub thread_key: Option<String>,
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
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub thread_key: Option<String>,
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
                    session_id: c.session_id.clone(),
                    thread_key: c.thread_key.clone(),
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

/// Coordinates Best-of-N candidate worktree races in memory and persists race
/// metadata under `<repo>/.gitpulse/races/<race_id>.json`.
#[derive(Default)]
pub struct BestOfNCoordinator {
    races: Mutex<BTreeMap<String, BestOfNRace>>,
    loaded_repos: Mutex<HashSet<String>>,
}

fn race_metadata_dir(repo_path: &str) -> PathBuf {
    Path::new(repo_path).join(".gitpulse").join("races")
}

fn race_metadata_path(repo_path: &str, race_id: &str) -> PathBuf {
    race_metadata_dir(repo_path).join(format!("{race_id}.json"))
}

fn persist_race_metadata(race: &BestOfNRace) {
    let dir = race_metadata_dir(&race.repo_path);
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let path = race_metadata_path(&race.repo_path, &race.id);
    if let Ok(json) = serde_json::to_string_pretty(race) {
        let tmp = dir.join(format!(".{}.json.tmp", race.id));
        if std::fs::write(&tmp, &json).is_ok() && std::fs::rename(&tmp, &path).is_ok() {
            return;
        }
        let _ = std::fs::remove_file(&tmp);
        let _ = std::fs::write(&path, json);
    }
}

fn remove_race_metadata(repo_path: &str, race_id: &str) {
    let _ = std::fs::remove_file(race_metadata_path(repo_path, race_id));
}

fn generate_thread_uuid(race_id: &str, candidate_id: &str) -> String {
    let seq = RACE_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut hasher = Sha256::new();
    hasher.update(race_id.as_bytes());
    hasher.update(b":");
    hasher.update(candidate_id.as_bytes());
    hasher.update(now_ms().to_le_bytes());
    hasher.update(seq.to_le_bytes());
    hasher.update(std::process::id().to_le_bytes());
    let digest = hasher.finalize();
    let mut b = [0u8; 16];
    b.copy_from_slice(&digest[..16]);
    b[6] = (b[6] & 0x0f) | 0x40; // UUID v4
    b[8] = (b[8] & 0x3f) | 0x80; // RFC 4122 variant
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

fn worktree_has_uncommitted_changes(worktree_path: &str) -> Result<bool, CommandError> {
    let repo = validate_repo(worktree_path)?;
    let out = git_captured(&repo, &["status", "--porcelain"])?;
    if !out.success {
        return Err(CommandError::plain(format!(
            "Failed to inspect worktree status at '{}'.",
            worktree_path
        )));
    }
    Ok(!String::from_utf8_lossy(&out.stdout).trim().is_empty())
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
                        session_id: None,
                        thread_key: spec
                            .thread_key
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned),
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
        persist_race_metadata(&race);
        Ok(race)
    }

    /// Loads persisted race metadata from `<repo>/.gitpulse/races/*.json` once
    /// per repository so races survive restarts and webview reloads.
    pub fn ensure_loaded_for_repo(&self, repo_path: &str) {
        let canon = match validate_repo(repo_path) {
            Ok(p) => p.to_string_lossy().into_owned(),
            Err(_) => return,
        };
        {
            let mut loaded = self
                .loaded_repos
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !loaded.insert(canon.clone()) {
                return;
            }
        }
        let dir = race_metadata_dir(&canon);
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return;
        };
        let mut restored = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Ok(raw) = std::fs::read_to_string(&path) {
                if let Ok(race) = serde_json::from_str::<BestOfNRace>(&raw) {
                    restored.push(race);
                }
            }
        }
        if restored.is_empty() {
            return;
        }
        let mut guard = self
            .races
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for race in restored {
            guard.entry(race.id.clone()).or_insert(race);
        }
    }

    /// Attaches a Mavi `session_id` and `thread_key` to a candidate lane and
    /// marks the lane as `Running`.
    pub fn attach_candidate_session(
        &self,
        race_id: &str,
        candidate_id: &str,
        session_id: String,
        thread_key: String,
    ) -> Result<BestOfNRace, CommandError> {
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
        cand.session_id = Some(session_id);
        cand.thread_key = Some(thread_key);
        cand.status = CandidateStatus::Running;
        let snapshot = race.clone();
        drop(guard);
        persist_race_metadata(&snapshot);
        Ok(snapshot)
    }

    /// Finds the `(race_id, candidate_id)` owning `session_id` in an active
    /// (non-Promoted, non-Cancelled) race.
    pub fn find_candidate_by_session(&self, session_id: &str) -> Option<(String, String)> {
        let guard = self
            .races
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for race in guard.values() {
            if matches!(race.status, RaceStatus::Promoted | RaceStatus::Cancelled) {
                continue;
            }
            if let Some(cand) = race
                .candidates
                .iter()
                .find(|c| c.session_id.as_deref() == Some(session_id))
            {
                return Some((race.id.clone(), cand.id.clone()));
            }
        }
        None
    }

    /// Rolls back a race whose agent launch failed: retires every created
    /// worktree and branch and removes the race record and metadata file.
    pub fn rollback_race(&self, race_id: &str) {
        let removed = self
            .races
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(race_id);
        let Some(race) = removed else {
            return;
        };
        for cand in &race.candidates {
            let _ = retire_candidate_lane(&race.repo_path, cand);
        }
        let race_dir = race_metadata_dir(&race.repo_path).join(&race.id);
        let _ = std::fs::remove_dir_all(&race_dir);
        remove_race_metadata(&race.repo_path, &race.id);
    }

    /// Lists races (optionally filtered to `repo_path`), newest first.
    pub fn list_races(&self, repo_path: Option<&str>) -> Vec<BestOfNRace> {
        if let Some(rp) = repo_path {
            self.ensure_loaded_for_repo(rp);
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

        let mut guard = self
            .races
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let race = guard
            .get_mut(race_id)
            .ok_or_else(|| CommandError::plain(format!("Unknown Best-of-N race '{race_id}'.")))?;
        if matches!(race.status, RaceStatus::Promoted | RaceStatus::Cancelled) {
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
        let snapshot = race.clone();
        drop(guard);
        persist_race_metadata(&snapshot);
        Ok(snapshot)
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

        let matrix = build_comparison_matrix(race);
        let snapshot = race.clone();
        drop(guard);
        persist_race_metadata(&snapshot);
        Ok(matrix)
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

        if worktree_has_uncommitted_changes(&winner.worktree_path)? {
            return Err(CommandError::plain(format!(
                "Cannot promote candidate '{}' ({winner_id}): its worktree has uncommitted edits. Commit or discard them before merging.",
                winner.label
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
            retired.push(retire_candidate_lane(&race.repo_path, loser));
        }

        let snapshot = {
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
                    } else {
                        cand.status = CandidateStatus::Retired;
                    }
                }
                Some(stored.clone())
            } else {
                None
            }
        };
        if let Some(snap) = snapshot {
            persist_race_metadata(&snap);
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
        let mut retired = Vec::with_capacity(race.candidates.len());
        for cand in &race.candidates {
            if cand.status != CandidateStatus::Retired && cand.status != CandidateStatus::Promoted {
                retired.push(retire_candidate_lane(&race.repo_path, cand));
            }
        }
        let snapshot = {
            let mut guard = self
                .races
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(stored) = guard.get_mut(race_id) {
                stored.status = RaceStatus::Cancelled;
                for cand in &mut stored.candidates {
                    cand.status = CandidateStatus::Retired;
                }
                Some(stored.clone())
            } else {
                None
            }
        };
        if let Some(snap) = snapshot {
            persist_race_metadata(&snap);
        }
        Ok(retired)
    }
}

fn retire_candidate_lane(repo_path: &str, cand: &CandidateLane) -> RetiredCandidateOutcome {
    let mut errors = Vec::new();
    let worktree_removed = match remove_worktree(repo_path, &cand.worktree_path, true) {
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
    let branch_deleted = match validate_repo(repo_path) {
        Ok(repo) => match git_captured(&repo, &["branch", "-D", &cand.branch]) {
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

/// Automatically feeds Mavi session turn-end and exit summaries into
/// [`BestOfNCoordinator::record_candidate_run`] off the Mavi processor thread.
#[cfg(feature = "gui")]
pub(crate) fn on_mavi_session_summary(summary: &crate::mavi::session::MaviSummary) {
    let Some((race_id, candidate_id)) = shared_coordinator().find_candidate_by_session(&summary.id)
    else {
        return;
    };
    let duration_ms = summary
        .last_activity_ms
        .saturating_sub(summary.started_at_ms);
    let cost_usd = summary.cost_usd;
    let error = if summary.last_turn.as_deref() == Some("failed") {
        Some("Agent turn failed.".to_string())
    } else if summary.phase == crate::mavi::session::MaviPhase::Ended && !summary.exit_ok {
        Some(
            summary
                .exit
                .clone()
                .unwrap_or_else(|| "Agent exited unexpectedly.".to_string()),
        )
    } else {
        None
    };
    let _ = crate::supervisor::spawn_one_of_many("best-of-n-record", "best_of_n", move || {
        let _ = shared_coordinator().record_candidate_run(
            &race_id,
            &candidate_id,
            duration_ms,
            cost_usd,
            error,
        );
    });
}

#[cfg(feature = "gui")]
fn resolve_candidate_backend(
    spec: &BestOfNCandidateSpec,
) -> Result<(crate::mavi::MaviBackend, Option<String>), CommandError> {
    let provider = spec.provider.trim().to_ascii_lowercase();
    if let Some(lid) = spec
        .launcher_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok((crate::mavi::MaviBackend::Acp, Some(lid.to_string())));
    }
    match provider.as_str() {
        "claude" | "claude-code" => Ok((crate::mavi::MaviBackend::Claude, None)),
        "codex" => Ok((crate::mavi::MaviBackend::Codex, None)),
        "acp" => Err(CommandError::plain(format!(
            "Candidate '{}' uses provider 'acp' without a launcher_id.",
            spec.label
        ))),
        other => {
            if crate::tool_config::custom_launcher(other).is_some() {
                Ok((crate::mavi::MaviBackend::Acp, Some(other.to_string())))
            } else {
                Err(CommandError::plain(format!(
                    "Unsupported Mavi fan-out provider '{}' for candidate '{}'. Use 'claude', 'codex', or a configured ACP launcher.",
                    spec.provider, spec.label
                )))
            }
        }
    }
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
/// candidate providers/models, launching each candidate Mavi session and sending
/// the initial prompt. Rolls back created worktrees and sessions if any launch fails.
#[cfg(feature = "gui")]
#[tauri::command(async)]
#[allow(clippy::too_many_arguments)]
pub async fn cmd_best_of_n_start(
    app: tauri::AppHandle,
    mavi_state: tauri::State<'_, crate::mavi::MaviState>,
    repo_path: String,
    title: String,
    prompt: String,
    candidates: Vec<BestOfNCandidateSpec>,
    mode: Option<String>,
    acknowledged: Option<bool>,
) -> Result<BestOfNRaceView, IpcError> {
    let mavi_state = mavi_state.inner().clone();
    crate::commands::off_thread(move || {
        let mode = mode
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("ask")
            .to_string();
        let acknowledged = acknowledged.unwrap_or(false);

        let (used, max_live) = crate::mavi::live_session_capacity(&mavi_state);
        if used + candidates.len() > max_live {
            return Err(CommandError::plain(format!(
                "Cannot start {} candidate agents: {} of {} live Mavi sessions are already in use. Stop a session first.",
                candidates.len(),
                used,
                max_live
            )));
        }

        // Validate candidate backends before creating worktrees.
        let mut resolved_backends = Vec::with_capacity(candidates.len());
        for spec in &candidates {
            resolved_backends.push(resolve_candidate_backend(spec)?);
        }

        let race =
            shared_coordinator().create_race(&repo_path, &title, &prompt, &candidates, None)?;

        let mut started_session_ids: Vec<String> = Vec::with_capacity(race.candidates.len());
        for (cand, (backend, launcher_id)) in race.candidates.iter().zip(resolved_backends) {
            let thread_key = cand
                .thread_key
                .clone()
                .unwrap_or_else(|| generate_thread_uuid(&race.id, &cand.id));
            let req = crate::mavi::StartRequest {
                repo_path: Some(cand.worktree_path.clone()),
                host: None,
                dir: None,
                mode: mode.clone(),
                acknowledged,
                model: cand.model.clone(),
                resume: None,
                thread_key: Some(thread_key.clone()),
                backend,
                launcher_id,
            };
            let launched = crate::mavi::start_internal(&app, &mavi_state, req).and_then(|summary| {
                started_session_ids.push(summary.id.clone());
                crate::mavi::send_internal(&mavi_state, &summary.id, &race.prompt)?;
                shared_coordinator().attach_candidate_session(
                    &race.id,
                    &cand.id,
                    summary.id,
                    thread_key,
                )?;
                Ok(())
            });
            if let Err(err) = launched {
                crate::mavi::stop_sessions_and_wait(&mavi_state, &started_session_ids);
                shared_coordinator().rollback_race(&race.id);
                return Err(err);
            }
        }

        let updated = shared_coordinator().get_race(&race.id)?;
        Ok(updated.to_view())
    })
    .await
}

/// Wave-3 IPC helper: stops all race sessions, promotes the selected winning
/// candidate into `target_branch` (defaulting to the race's base branch), and
/// retires all losing worktrees.
#[cfg(feature = "gui")]
#[tauri::command(async)]
#[allow(clippy::too_many_arguments)]
pub async fn cmd_best_of_n_promote(
    mavi_state: tauri::State<'_, crate::mavi::MaviState>,
    repo_path: String,
    race_id: String,
    candidate_id: String,
    target_branch: Option<String>,
    squash: Option<bool>,
    require_ci_pass: Option<bool>,
) -> Result<BestOfNRaceView, IpcError> {
    let mavi_state = mavi_state.inner().clone();
    crate::commands::off_thread(move || {
        shared_coordinator().ensure_loaded_for_repo(&repo_path);
        let race = shared_coordinator().get_race(&race_id)?;
        let expected_repo = validate_repo(&repo_path)?;
        if Path::new(&race.repo_path) != expected_repo.as_path() {
            return Err(CommandError::plain(
                "Race does not belong to the requested repository.",
            ));
        }
        let session_ids: Vec<String> = race
            .candidates
            .iter()
            .filter_map(|c| c.session_id.clone())
            .collect();
        crate::mavi::stop_sessions_and_wait(&mavi_state, &session_ids);

        let mut gate = |_argv: &[&str]| Ok(());
        shared_coordinator().promote_winner(
            &race_id,
            &candidate_id,
            target_branch.as_deref(),
            squash.unwrap_or(false),
            require_ci_pass.unwrap_or(false),
            &mut gate,
        )?;
        let updated = shared_coordinator().get_race(&race_id)?;
        Ok(updated.to_view())
    })
    .await
}

/// Wave-3 IPC helper: stops all race sessions, cancels the race, and removes
/// every candidate worktree and branch cleanly.
#[cfg(feature = "gui")]
#[tauri::command(async)]
pub async fn cmd_best_of_n_cancel(
    mavi_state: tauri::State<'_, crate::mavi::MaviState>,
    repo_path: String,
    race_id: String,
) -> Result<BestOfNRaceView, IpcError> {
    let mavi_state = mavi_state.inner().clone();
    crate::commands::off_thread(move || {
        shared_coordinator().ensure_loaded_for_repo(&repo_path);
        let race = shared_coordinator().get_race(&race_id)?;
        let expected_repo = validate_repo(&repo_path)?;
        if Path::new(&race.repo_path) != expected_repo.as_path() {
            return Err(CommandError::plain(
                "Race does not belong to the requested repository.",
            ));
        }
        let session_ids: Vec<String> = race
            .candidates
            .iter()
            .filter_map(|c| c.session_id.clone())
            .collect();
        crate::mavi::stop_sessions_and_wait(&mavi_state, &session_ids);
        shared_coordinator().cancel_race(&race_id)?;
        let updated = shared_coordinator().get_race(&race_id)?;
        Ok(updated.to_view())
    })
    .await
}

/// Wave-3 Rust/IPC helper: runs `ci_local` verification inside a candidate lane
/// and returns the updated comparison matrix.
#[cfg(feature = "gui")]
#[tauri::command(async)]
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
#[tauri::command(async)]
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
                        launcher_id: None,
                        thread_key: None,
                    },
                    BestOfNCandidateSpec {
                        label: "Codex".into(),
                        provider: "codex".into(),
                        model: Some("gpt-5-codex".into()),
                        launcher_id: None,
                        thread_key: None,
                    },
                    BestOfNCandidateSpec {
                        label: "OpenCode ACP".into(),
                        provider: "opencode".into(),
                        model: None,
                        launcher_id: None,
                        thread_key: None,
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
            launcher_id: None,
            thread_key: None,
        }];
        assert!(coordinator
            .create_race(&root.to_string_lossy(), "Title", "Prompt", &one, None)
            .is_err());

        let dup = [
            BestOfNCandidateSpec {
                label: "Same".into(),
                provider: "claude".into(),
                model: None,
                launcher_id: None,
                thread_key: None,
            },
            BestOfNCandidateSpec {
                label: "same".into(),
                provider: "codex".into(),
                model: None,
                launcher_id: None,
                thread_key: None,
            },
        ];
        assert!(coordinator
            .create_race(&root.to_string_lossy(), "Title", "Prompt", &dup, None)
            .is_err());
    }

    #[test]
    fn persists_and_restores_race_metadata_and_blocks_dirty_promotion() {
        let (_dir, root) = init_repo();
        let coordinator = BestOfNCoordinator::new();
        let specs = [
            BestOfNCandidateSpec {
                label: "Claude".into(),
                provider: "claude".into(),
                model: Some("sonnet".into()),
                launcher_id: None,
                thread_key: Some("00000000-0000-4000-8000-000000000001".into()),
            },
            BestOfNCandidateSpec {
                label: "Codex".into(),
                provider: "codex".into(),
                model: None,
                launcher_id: None,
                thread_key: Some("00000000-0000-4000-8000-000000000002".into()),
            },
        ];
        let race = coordinator
            .create_race(
                &root.to_string_lossy(),
                "Persist test",
                "Fix it",
                &specs,
                None,
            )
            .unwrap();
        coordinator
            .attach_candidate_session(
                &race.id,
                "cand-1",
                "mavi-100-1".into(),
                "00000000-0000-4000-8000-000000000001".into(),
            )
            .unwrap();

        // A fresh coordinator restores the persisted metadata from .gitpulse/races/
        let fresh = BestOfNCoordinator::new();
        let restored = fresh.list_races(Some(&root.to_string_lossy()));
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].id, race.id);
        assert_eq!(
            restored[0].candidates[0].session_id.as_deref(),
            Some("mavi-100-1")
        );
        assert_eq!(
            restored[0].candidates[0].thread_key.as_deref(),
            Some("00000000-0000-4000-8000-000000000001")
        );

        // Uncommitted changes in winner worktree block promotion.
        let c1_wt = PathBuf::from(&race.candidates[0].worktree_path);
        std::fs::write(c1_wt.join("lib.rs"), "pub fn v() -> i32 { 99 }\n").unwrap();
        let mut gate = |_argv: &[&str]| Ok(());
        let err = fresh
            .promote_winner(&race.id, "cand-1", None, false, false, &mut gate)
            .expect_err("dirty worktree must be blocked");
        assert!(err.message().contains("uncommitted"), "{}", err.message());

        // Cancel cleans up both worktrees and branches.
        let retired = fresh.cancel_race(&race.id).unwrap();
        assert_eq!(retired.len(), 2);
        for outcome in &retired {
            assert!(outcome.worktree_removed);
            assert!(outcome.branch_deleted);
        }
    }
}
