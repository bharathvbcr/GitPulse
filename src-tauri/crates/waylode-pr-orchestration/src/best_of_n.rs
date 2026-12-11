//! Best-of-N parallel isolated worktree race orchestrator with DevMap
//! blast-radius scoring.
//!
//! Spawns and scores N independent attempts for a single prompt/task across
//! strictly isolated Copy-on-Write / linked Git worktrees — never on shared
//! checkouts. Collects diff stats, test pass/fail results, and DevMap blast
//! radius to rank candidates, select a winner, and emit a clean discard plan
//! for losing worktrees without touching the winner or primary checkout.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Minimum candidates in a Best-of-N race.
pub const MIN_RACE_CANDIDATES: usize = 2;
/// Maximum candidates in a single Best-of-N race to bound CPU/disk pressure.
pub const MAX_RACE_CANDIDATES: usize = 8;
/// Maximum byte length of a race record identifier.
const MAX_RECORD_ID_BYTES: usize = 128;

/// Supported ACP agent providers for Best-of-N candidate lanes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcpProvider {
    OpenCode,
    GeminiCli,
    CursorAgent,
    Goose,
    Antigravity,
}

impl AcpProvider {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenCode => "open_code",
            Self::GeminiCli => "gemini_cli",
            Self::CursorAgent => "cursor_agent",
            Self::Goose => "goose",
            Self::Antigravity => "antigravity",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::OpenCode => "OpenCode",
            Self::GeminiCli => "Gemini CLI",
            Self::CursorAgent => "Cursor Agent",
            Self::Goose => "Goose",
            Self::Antigravity => "Antigravity",
        }
    }

    /// Default executable binary and ACP stdio arguments for each provider.
    pub fn launch_spec(self) -> (&'static str, &'static [&'static str]) {
        match self {
            Self::OpenCode => ("opencode", &["acp"]),
            Self::GeminiCli => ("gemini", &["--experimental-acp"]),
            Self::CursorAgent => ("cursor-agent", &["acp"]),
            Self::Goose => ("goose", &["acp"]),
            Self::Antigravity => ("agy", &["acp"]),
        }
    }

    /// Whether the provider routes tool permissions through ACP permission
    /// callbacks rather than operating ungated.
    pub fn supports_permission_gate(self) -> bool {
        !matches!(self, Self::Antigravity)
    }

    /// Whether the provider supports `session/load` resumption.
    pub fn supports_session_load(self) -> bool {
        true
    }
}

/// Lifecycle status of one Best-of-N race candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RaceCandidateStatus {
    Pending,
    Running,
    Succeeded,
    Failed,
    Selected,
    Discarded,
}

/// Explanation for how a Best-of-N winner was chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RaceSelectionReason {
    HighestScore,
    ManualOverride,
    OnlyPassingCandidate,
    NoViableCandidate,
}

/// Diff size summary collected for a race candidate.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateDiffStat {
    pub files_changed: u32,
    pub insertions: u32,
    pub deletions: u32,
    pub touched_paths: Vec<String>,
}

/// Test execution summary collected for a race candidate.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateTestSummary {
    pub passed: u32,
    pub failed: u32,
    pub skipped: u32,
    pub duration_ms: u64,
    pub all_passed: bool,
}

/// DevMap blast-radius telemetry collected for a race candidate.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateBlastRadius {
    pub impacted_symbols: u32,
    pub impacted_files: u32,
    pub affected_tests: u32,
    /// Mirrors DevMap's `walk_incomplete` honesty signal.
    pub walk_incomplete: bool,
}

/// Specification for one candidate lane to spin up in a Best-of-N race.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RaceCandidateSpec {
    pub label: String,
    pub provider: AcpProvider,
    pub model: Option<String>,
}

/// Relative weights used to compute a candidate's 0..=100 composite score.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RaceScoringWeights {
    pub test_pass_weight: f64,
    pub blast_radius_weight: f64,
    pub diff_focus_weight: f64,
    pub completeness_penalty: f64,
}

impl Default for RaceScoringWeights {
    fn default() -> Self {
        Self {
            test_pass_weight: 60.0,
            blast_radius_weight: 25.0,
            diff_focus_weight: 15.0,
            completeness_penalty: 5.0,
        }
    }
}

/// One isolated candidate in a Best-of-N race.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RaceCandidate {
    pub id: String,
    pub label: String,
    pub provider: AcpProvider,
    pub model: Option<String>,
    pub branch: String,
    pub worktree_path: PathBuf,
    pub status: RaceCandidateStatus,
    pub diff_stat: CandidateDiffStat,
    pub tests: CandidateTestSummary,
    pub blast_radius: CandidateBlastRadius,
    pub score: Option<f64>,
    pub error: Option<String>,
}

/// Clean discard action for one losing candidate worktree and branch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscardAction {
    pub candidate_id: String,
    pub worktree_path: PathBuf,
    pub branch: String,
    pub git_worktree_remove_argv: Vec<String>,
    pub git_branch_delete_argv: Vec<String>,
}

/// Result of selecting a winner from a Best-of-N race.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RaceSelectionOutcome {
    pub race_id: String,
    pub winner_id: Option<String>,
    pub reason: RaceSelectionReason,
    pub discard_plan: Vec<DiscardAction>,
}

/// State of one Best-of-N parallel worktree race.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BestOfNRace {
    pub race_id: String,
    pub repo_root: PathBuf,
    pub worktrees_root: PathBuf,
    pub base_ref: String,
    pub prompt: String,
    pub weights: RaceScoringWeights,
    pub candidates: Vec<RaceCandidate>,
    pub winner_id: Option<String>,
}

/// Validation / orchestration error for Best-of-N races.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RaceError {
    pub code: &'static str,
    pub message: String,
}

impl RaceError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for RaceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for RaceError {}

fn is_record_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_RECORD_ID_BYTES
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn slugify(raw: &str, max_len: usize) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            if out.len() >= max_len {
                break;
            }
            out.push(ch.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let trimmed = out.trim_end_matches('-');
    if trimmed.is_empty() {
        "run".into()
    } else {
        trimmed.into()
    }
}

fn normalize_path(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// Enforce the hard CoW isolation invariant:
/// - No candidate may use `repo_root` directly (never shared checkouts).
/// - No two candidates may share a worktree path or overlap via parent/child
///   nesting.
/// - Every candidate path must live inside `worktrees_root`.
pub fn validate_isolated_worktrees(
    repo_root: &Path,
    worktrees_root: &Path,
    candidate_paths: &[PathBuf],
) -> Result<(), RaceError> {
    let norm_repo = normalize_path(repo_root);
    let norm_wt_root = normalize_path(worktrees_root);
    let mut seen: Vec<PathBuf> = Vec::with_capacity(candidate_paths.len());

    for raw in candidate_paths {
        let norm = normalize_path(raw);
        if norm == norm_repo {
            return Err(RaceError::new(
                "shared_checkout_forbidden",
                "Best-of-N candidates must run in isolated worktrees, never the shared primary checkout",
            ));
        }
        if !norm.starts_with(&norm_wt_root) || norm == norm_wt_root {
            return Err(RaceError::new(
                "worktree_outside_root",
                format!(
                    "candidate worktree '{}' must be a subdirectory of '{}'",
                    raw.display(),
                    worktrees_root.display()
                ),
            ));
        }
        for prev in &seen {
            if prev == &norm || prev.starts_with(&norm) || norm.starts_with(prev) {
                return Err(RaceError::new(
                    "overlapping_worktrees",
                    format!(
                        "candidate worktree '{}' overlaps with '{}'",
                        raw.display(),
                        prev.display()
                    ),
                ));
            }
        }
        seen.push(norm);
    }
    Ok(())
}

/// Plan a new Best-of-N race with N isolated worktree paths and unique branches.
pub fn plan_race(
    race_id: &str,
    repo_root: impl Into<PathBuf>,
    worktrees_root: impl Into<PathBuf>,
    base_ref: &str,
    prompt: &str,
    specs: &[RaceCandidateSpec],
    weights: RaceScoringWeights,
) -> Result<BestOfNRace, RaceError> {
    if !is_record_id(race_id) {
        return Err(RaceError::new(
            "invalid_race_id",
            "race_id must be a valid ASCII record identifier",
        ));
    }
    if specs.len() < MIN_RACE_CANDIDATES || specs.len() > MAX_RACE_CANDIDATES {
        return Err(RaceError::new(
            "invalid_candidate_count",
            format!(
                "Best-of-N race requires between {MIN_RACE_CANDIDATES} and {MAX_RACE_CANDIDATES} candidates"
            ),
        ));
    }
    if prompt.trim().is_empty() {
        return Err(RaceError::new(
            "empty_prompt",
            "race prompt must not be empty",
        ));
    }
    if base_ref.trim().is_empty() || base_ref.starts_with('-') {
        return Err(RaceError::new(
            "invalid_base_ref",
            "base_ref must be a non-empty Git ref not starting with '-'",
        ));
    }

    let repo_root = repo_root.into();
    let worktrees_root = worktrees_root.into();
    let race_slug = slugify(race_id, 24);
    let mut candidates = Vec::with_capacity(specs.len());
    let mut paths = Vec::with_capacity(specs.len());
    let mut branches = BTreeSet::new();

    for (idx, spec) in specs.iter().enumerate() {
        let ordinal = idx + 1;
        let provider_slug = slugify(spec.provider.as_str(), 16);
        let id = format!("{race_slug}-{ordinal}-{provider_slug}");
        let branch = format!("gitpulse/race-{id}");
        if !branches.insert(branch.clone()) {
            return Err(RaceError::new(
                "duplicate_branch",
                "duplicate race branch generated",
            ));
        }
        let worktree_path = worktrees_root.join(format!("race-{id}"));
        paths.push(worktree_path.clone());
        candidates.push(RaceCandidate {
            id,
            label: if spec.label.trim().is_empty() {
                format!("{} #{ordinal}", spec.provider.display_name())
            } else {
                spec.label.trim().to_string()
            },
            provider: spec.provider,
            model: spec.model.clone(),
            branch,
            worktree_path,
            status: RaceCandidateStatus::Pending,
            diff_stat: CandidateDiffStat::default(),
            tests: CandidateTestSummary::default(),
            blast_radius: CandidateBlastRadius::default(),
            score: None,
            error: None,
        });
    }

    validate_isolated_worktrees(&repo_root, &worktrees_root, &paths)?;

    Ok(BestOfNRace {
        race_id: race_id.to_string(),
        repo_root,
        worktrees_root,
        base_ref: base_ref.trim().to_string(),
        prompt: prompt.trim().to_string(),
        weights,
        candidates,
        winner_id: None,
    })
}

/// Deterministic 0..=100 score for one finished candidate.
///
/// Failing tests heavily cap the score so a green candidate always outranks a
/// red candidate; among passing candidates, smaller DevMap blast radius and
/// tighter diff footprint win.
pub fn score_candidate(
    diff_stat: &CandidateDiffStat,
    tests: &CandidateTestSummary,
    blast: &CandidateBlastRadius,
    weights: &RaceScoringWeights,
) -> f64 {
    let total_tests = tests.passed + tests.failed;
    let test_component = if tests.all_passed && tests.failed == 0 {
        weights.test_pass_weight
    } else if total_tests > 0 {
        let ratio = f64::from(tests.passed) / f64::from(total_tests);
        (weights.test_pass_weight * 0.4) * ratio
    } else {
        // Zero tests executed gets partial credit only (unverified).
        weights.test_pass_weight * 0.25
    };

    // Lower blast radius -> closer to full blast_radius_weight.
    let blast_load = f64::from(blast.impacted_symbols) + (f64::from(blast.impacted_files) * 2.0);
    let blast_component = weights.blast_radius_weight / (1.0 + blast_load / 20.0);

    // Focused diff -> closer to full diff_focus_weight; empty diff scores 0 focus.
    let churn = f64::from(diff_stat.insertions + diff_stat.deletions);
    let diff_component = if diff_stat.files_changed == 0 && churn == 0.0 {
        0.0
    } else {
        weights.diff_focus_weight / (1.0 + churn / 400.0)
    };

    let penalty = if blast.walk_incomplete {
        weights.completeness_penalty
    } else {
        0.0
    };

    let raw = test_component + blast_component + diff_component - penalty;
    (raw.clamp(0.0, 100.0) * 100.0).round() / 100.0
}

impl BestOfNRace {
    /// Record execution telemetry for one candidate and compute its score.
    pub fn record_candidate_result(
        &mut self,
        candidate_id: &str,
        succeeded: bool,
        diff_stat: CandidateDiffStat,
        tests: CandidateTestSummary,
        blast_radius: CandidateBlastRadius,
        error: Option<String>,
    ) -> Result<f64, RaceError> {
        let weights = self.weights;
        let cand = self
            .candidates
            .iter_mut()
            .find(|c| c.id == candidate_id)
            .ok_or_else(|| {
                RaceError::new(
                    "unknown_candidate",
                    format!("candidate '{candidate_id}' not found"),
                )
            })?;
        cand.diff_stat = diff_stat;
        cand.tests = tests;
        cand.blast_radius = blast_radius;
        cand.error = error;
        let computed = if succeeded {
            cand.status = RaceCandidateStatus::Succeeded;
            score_candidate(&cand.diff_stat, &cand.tests, &cand.blast_radius, &weights)
        } else {
            cand.status = RaceCandidateStatus::Failed;
            0.0
        };
        cand.score = Some(computed);
        Ok(computed)
    }

    /// Select the highest-scoring viable candidate automatically and build the
    /// clean discard plan for all losing worktrees.
    pub fn select_winner(&mut self) -> RaceSelectionOutcome {
        let passing: Vec<usize> = self
            .candidates
            .iter()
            .enumerate()
            .filter(|(_, c)| {
                c.status == RaceCandidateStatus::Succeeded
                    && c.tests.all_passed
                    && c.tests.failed == 0
            })
            .map(|(i, _)| i)
            .collect();

        let (winner_idx, reason) = if passing.len() == 1 {
            (Some(passing[0]), RaceSelectionReason::OnlyPassingCandidate)
        } else if !passing.is_empty() {
            let best = passing.into_iter().max_by(|&a, &b| {
                let sa = self.candidates[a].score.unwrap_or(-1.0);
                let sb = self.candidates[b].score.unwrap_or(-1.0);
                sa.total_cmp(&sb)
                    .then_with(|| self.candidates[b].id.cmp(&self.candidates[a].id))
            });
            (best, RaceSelectionReason::HighestScore)
        } else {
            // Fail-closed: if no candidate passed tests, report NoViableCandidate so a human
            // must explicitly pick via select_winner_manual.
            (None, RaceSelectionReason::NoViableCandidate)
        };

        self.apply_selection(winner_idx, reason)
    }

    /// Explicitly select a candidate by ID (human override) and build the
    /// clean discard plan for all other worktrees.
    pub fn select_winner_manual(
        &mut self,
        candidate_id: &str,
    ) -> Result<RaceSelectionOutcome, RaceError> {
        let idx = self
            .candidates
            .iter()
            .position(|c| c.id == candidate_id)
            .ok_or_else(|| {
                RaceError::new(
                    "unknown_candidate",
                    format!("candidate '{candidate_id}' not found"),
                )
            })?;
        Ok(self.apply_selection(Some(idx), RaceSelectionReason::ManualOverride))
    }

    fn apply_selection(
        &mut self,
        winner_idx: Option<usize>,
        reason: RaceSelectionReason,
    ) -> RaceSelectionOutcome {
        let mut discard_plan = Vec::new();
        let winner_id = winner_idx.map(|i| self.candidates[i].id.clone());
        self.winner_id = winner_id.clone();

        for (idx, cand) in self.candidates.iter_mut().enumerate() {
            if Some(idx) == winner_idx {
                cand.status = RaceCandidateStatus::Selected;
            } else if winner_idx.is_some() {
                cand.status = RaceCandidateStatus::Discarded;
                discard_plan.push(DiscardAction {
                    candidate_id: cand.id.clone(),
                    worktree_path: cand.worktree_path.clone(),
                    branch: cand.branch.clone(),
                    git_worktree_remove_argv: vec![
                        "git".into(),
                        "-c".into(),
                        "core.fsmonitor=false".into(),
                        "worktree".into(),
                        "remove".into(),
                        "--force".into(),
                        "--".into(),
                        cand.worktree_path.to_string_lossy().into_owned(),
                    ],
                    git_branch_delete_argv: vec![
                        "git".into(),
                        "-c".into(),
                        "core.fsmonitor=false".into(),
                        "branch".into(),
                        "-D".into(),
                        "--".into(),
                        cand.branch.clone(),
                    ],
                });
            }
        }

        RaceSelectionOutcome {
            race_id: self.race_id.clone(),
            winner_id,
            reason,
            discard_plan,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_race_enforces_isolated_worktrees_and_bounds() {
        let repo = PathBuf::from("/tmp/repo");
        let wt_root = PathBuf::from("/tmp/repo/.gitpulse/worktrees");
        let specs = vec![
            RaceCandidateSpec {
                label: "OpenCode".into(),
                provider: AcpProvider::OpenCode,
                model: Some("claude-sonnet".into()),
            },
            RaceCandidateSpec {
                label: "Gemini".into(),
                provider: AcpProvider::GeminiCli,
                model: Some("gemini-2.5-pro".into()),
            },
        ];

        // Too few candidates refused
        assert!(plan_race(
            "race1",
            &repo,
            &wt_root,
            "main",
            "Fix bug",
            &specs[..1],
            RaceScoringWeights::default()
        )
        .is_err());

        // Shared checkout explicitly refused
        assert!(validate_isolated_worktrees(&repo, &wt_root, std::slice::from_ref(&repo)).is_err());
        // Duplicate/overlapping worktree paths refused
        let dup = wt_root.join("race-a");
        assert!(validate_isolated_worktrees(&repo, &wt_root, &[dup.clone(), dup]).is_err());

        let race = plan_race(
            "race_42",
            &repo,
            &wt_root,
            "main",
            "Fix parser edge case",
            &specs,
            RaceScoringWeights::default(),
        )
        .unwrap();
        assert_eq!(race.candidates.len(), 2);
        assert_ne!(
            race.candidates[0].worktree_path,
            race.candidates[1].worktree_path
        );
        assert_ne!(race.candidates[0].branch, race.candidates[1].branch);
    }

    #[test]
    fn winner_selection_prefers_passing_smaller_blast_radius_and_discards_losers() {
        let repo = PathBuf::from("/tmp/repo");
        let wt_root = PathBuf::from("/tmp/repo/.gitpulse/worktrees");
        let specs = vec![
            RaceCandidateSpec {
                label: "A".into(),
                provider: AcpProvider::OpenCode,
                model: None,
            },
            RaceCandidateSpec {
                label: "B".into(),
                provider: AcpProvider::GeminiCli,
                model: None,
            },
            RaceCandidateSpec {
                label: "C".into(),
                provider: AcpProvider::Goose,
                model: None,
            },
        ];
        let mut race = plan_race(
            "race_win",
            &repo,
            &wt_root,
            "main",
            "Optimize query",
            &specs,
            RaceScoringWeights::default(),
        )
        .unwrap();

        let id0 = race.candidates[0].id.clone();
        let id1 = race.candidates[1].id.clone();
        let id2 = race.candidates[2].id.clone();

        // Candidate 0: passing, large blast radius
        race.record_candidate_result(
            &id0,
            true,
            CandidateDiffStat {
                files_changed: 8,
                insertions: 200,
                deletions: 90,
                touched_paths: vec![],
            },
            CandidateTestSummary {
                passed: 20,
                failed: 0,
                skipped: 0,
                duration_ms: 1200,
                all_passed: true,
            },
            CandidateBlastRadius {
                impacted_symbols: 40,
                impacted_files: 12,
                affected_tests: 10,
                walk_incomplete: false,
            },
            None,
        )
        .unwrap();

        // Candidate 1: passing, tight blast radius -> should win
        race.record_candidate_result(
            &id1,
            true,
            CandidateDiffStat {
                files_changed: 2,
                insertions: 25,
                deletions: 10,
                touched_paths: vec![],
            },
            CandidateTestSummary {
                passed: 20,
                failed: 0,
                skipped: 0,
                duration_ms: 900,
                all_passed: true,
            },
            CandidateBlastRadius {
                impacted_symbols: 3,
                impacted_files: 2,
                affected_tests: 4,
                walk_incomplete: false,
            },
            None,
        )
        .unwrap();

        // Candidate 2: failing tests
        race.record_candidate_result(
            &id2,
            true,
            CandidateDiffStat {
                files_changed: 1,
                insertions: 5,
                deletions: 2,
                touched_paths: vec![],
            },
            CandidateTestSummary {
                passed: 18,
                failed: 2,
                skipped: 0,
                duration_ms: 800,
                all_passed: false,
            },
            CandidateBlastRadius::default(),
            None,
        )
        .unwrap();

        let outcome = race.select_winner();
        assert_eq!(outcome.winner_id.as_deref(), Some(id1.as_str()));
        assert_eq!(outcome.reason, RaceSelectionReason::HighestScore);
        assert_eq!(outcome.discard_plan.len(), 2);
        assert!(outcome.discard_plan.iter().all(|a| a.candidate_id != id1));
        assert_eq!(race.candidates[1].status, RaceCandidateStatus::Selected);
        assert_eq!(race.candidates[0].status, RaceCandidateStatus::Discarded);
        assert_eq!(race.candidates[2].status, RaceCandidateStatus::Discarded);
    }

    #[test]
    fn no_passing_candidates_fails_closed_until_manual_override() {
        let mut race = plan_race(
            "race_red",
            "/tmp/repo",
            "/tmp/repo/.gitpulse/worktrees",
            "main",
            "Fix flaky test",
            &[
                RaceCandidateSpec {
                    label: "A".into(),
                    provider: AcpProvider::OpenCode,
                    model: None,
                },
                RaceCandidateSpec {
                    label: "B".into(),
                    provider: AcpProvider::CursorAgent,
                    model: None,
                },
            ],
            RaceScoringWeights::default(),
        )
        .unwrap();

        let id0 = race.candidates[0].id.clone();
        race.record_candidate_result(
            &id0,
            false,
            CandidateDiffStat::default(),
            CandidateTestSummary {
                passed: 0,
                failed: 3,
                skipped: 0,
                duration_ms: 100,
                all_passed: false,
            },
            CandidateBlastRadius::default(),
            Some("test failure".into()),
        )
        .unwrap();

        let auto = race.select_winner();
        assert_eq!(auto.winner_id, None);
        assert_eq!(auto.reason, RaceSelectionReason::NoViableCandidate);
        assert!(auto.discard_plan.is_empty());

        let manual = race.select_winner_manual(&id0).unwrap();
        assert_eq!(manual.winner_id.as_deref(), Some(id0.as_str()));
        assert_eq!(manual.reason, RaceSelectionReason::ManualOverride);
        assert_eq!(manual.discard_plan.len(), 1);
    }
}
