//! Verifier-gated cascade execution with a hard single-escalation cap and
//! selective Best-of-N candidate scoring.
//!
//! Integrates [`crate::engine::best_of_n::CiVerdictSummary`] and
//! [`crate::engine::best_of_n::score_candidate`] so local verification verdicts
//! from `ci_local` govern both cheap->frontier escalation and Best-of-N winner
//! selection.

use crate::engine::best_of_n::{
    score_candidate, CandidateMetrics, CandidateScore, CiVerdictSummary, DiffMetrics,
};
use crate::research_task_router::policy::{ModelTier, RoutingDecision};
use serde::{Deserialize, Serialize};

/// Hard cap on escalation steps per task so failed runs cannot loop or exceed
/// `cheap_probe_cost + always_frontier_cost`.
pub const MAX_ESCALATION_STEPS: u8 = 1;

/// Observed resource and verification telemetry for a single model attempt.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AttemptMetrics {
    pub tier: ModelTier,
    pub lane_label: String,
    pub prompt_tokens: u64,
    pub output_tokens: u64,
    pub wall_s: f64,
    pub cost_usd: f64,
    pub steps: u32,
    pub tool_errors: u32,
    pub ci: Option<CiVerdictSummary>,
    pub diff: DiffMetrics,
}

impl AttemptMetrics {
    pub fn total_tokens(&self) -> u64 {
        self.prompt_tokens.saturating_add(self.output_tokens)
    }

    pub fn passed_ci(&self) -> bool {
        self.ci.as_ref().is_some_and(|c| c.all_passed)
    }

    pub fn to_candidate_metrics(&self) -> CandidateMetrics {
        CandidateMetrics {
            ci: self.ci.clone(),
            diff: self.diff.clone(),
            duration_ms: (self.wall_s.max(0.0) * 1000.0).round() as u64,
            cost_usd: self.cost_usd,
        }
    }
}

/// Scored outcome for one candidate lane inside a selective Best-of-N race.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CandidateRunOutcome {
    pub attempt: AttemptMetrics,
    pub score: CandidateScore,
}

/// Final outcome of executing a [`RoutingDecision`] through the verifier
/// cascade or selective Best-of-N gate.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CascadeOutcome {
    pub decision: RoutingDecision,
    pub final_tier: ModelTier,
    pub passed: bool,
    pub escalated: bool,
    pub escalation_count: u8,
    pub total_prompt_tokens: u64,
    pub total_output_tokens: u64,
    pub total_wall_s: f64,
    pub total_cost_usd: f64,
    pub total_steps: u32,
    pub total_tool_errors: u32,
    pub winning_lane: String,
    pub attempts: Vec<AttemptMetrics>,
    pub candidate_scores: Vec<CandidateRunOutcome>,
}

/// Lightweight alias used by callers inspecting a single cascade execution.
pub type CascadePlanResult = CascadeOutcome;

/// Executes a [`RoutingDecision`] using caller-supplied execution callbacks:
/// - `run_attempt(tier, lane_label, attempt_index)` runs one model attempt and
///   returns its telemetry + `ci_local` verdict.
///
/// Guarantees:
/// - Cheap `N=1` probes that pass `ci_local` return immediately with zero
///   frontier calls.
/// - Cheap `N=1` probes that fail `ci_local` escalate **at most once**
///   (`MAX_ESCALATION_STEPS == 1`) to `ModelTier::Frontier`.
/// - Selective `N=2..3` decisions run `N` frontier lanes and pick the winner
///   using [`score_candidate`].
pub fn execute_cascade<F>(
    decision: &RoutingDecision,
    pre_dispatch_wall_s: f64,
    mut run_attempt: F,
) -> CascadeOutcome
where
    F: FnMut(ModelTier, &str, usize) -> AttemptMetrics,
{
    if decision.fanout_width >= 2 {
        let width = decision.fanout_width as usize;
        let mut attempts = Vec::with_capacity(width);
        let mut scored = Vec::with_capacity(width);
        for idx in 0..width {
            let label = decision
                .candidate_specs
                .get(idx)
                .map(|s| s.label.as_str())
                .unwrap_or("frontier-lane");
            let attempt = run_attempt(ModelTier::Frontier, label, idx);
            let score = score_candidate(&attempt.to_candidate_metrics());
            scored.push(CandidateRunOutcome {
                attempt: attempt.clone(),
                score,
            });
            attempts.push(attempt);
        }

        // Pick highest composite_score (ties break by earlier lane index).
        let winner_idx = scored
            .iter()
            .enumerate()
            .max_by(|(ia, a), (ib, b)| {
                a.score
                    .composite_score
                    .total_cmp(&b.score.composite_score)
                    .then_with(|| ib.cmp(ia))
            })
            .map(|(i, _)| i)
            .unwrap_or(0);

        let total_prompt_tokens: u64 = attempts.iter().map(|a| a.prompt_tokens).sum();
        let total_output_tokens: u64 = attempts.iter().map(|a| a.output_tokens).sum();
        let total_cost_usd: f64 = attempts.iter().map(|a| a.cost_usd).sum();
        // Parallel worktree lanes complete in max(lane_wall_s) + pre_dispatch overhead.
        let max_lane_wall_s = attempts.iter().map(|a| a.wall_s).fold(0.0_f64, f64::max);
        let total_steps = attempts[winner_idx].steps;
        let total_tool_errors: u32 = attempts.iter().map(|a| a.tool_errors).sum();
        let passed = attempts[winner_idx].passed_ci();
        let winning_lane = attempts[winner_idx].lane_label.clone();

        return CascadeOutcome {
            decision: decision.clone(),
            final_tier: ModelTier::Frontier,
            passed,
            escalated: false,
            escalation_count: 0,
            total_prompt_tokens,
            total_output_tokens,
            total_wall_s: pre_dispatch_wall_s + max_lane_wall_s,
            total_cost_usd,
            total_steps,
            total_tool_errors,
            winning_lane,
            attempts,
            candidate_scores: scored,
        };
    }

    // Single-lane (N=1) execution with optional 1-step verifier-gated escalation.
    let first_label = match decision.initial_tier {
        ModelTier::Cheap => "cheap-probe",
        ModelTier::Frontier => "frontier-direct",
    };
    let first = run_attempt(decision.initial_tier, first_label, 0);
    let mut attempts = vec![first.clone()];

    if decision.initial_tier == ModelTier::Cheap
        && decision.allow_verifier_escalation
        && !first.passed_ci()
    {
        // Escalate at most once (hard cap MAX_ESCALATION_STEPS == 1).
        let escalated_attempt = run_attempt(ModelTier::Frontier, "frontier-escalation", 1);
        attempts.push(escalated_attempt.clone());

        let total_prompt_tokens = first
            .prompt_tokens
            .saturating_add(escalated_attempt.prompt_tokens);
        let total_output_tokens = first
            .output_tokens
            .saturating_add(escalated_attempt.output_tokens);
        let total_wall_s = pre_dispatch_wall_s + first.wall_s + escalated_attempt.wall_s;
        let total_cost_usd = first.cost_usd + escalated_attempt.cost_usd;
        let total_steps = first.steps.saturating_add(escalated_attempt.steps);
        let total_tool_errors = first
            .tool_errors
            .saturating_add(escalated_attempt.tool_errors);

        return CascadeOutcome {
            decision: decision.clone(),
            final_tier: ModelTier::Frontier,
            passed: escalated_attempt.passed_ci(),
            escalated: true,
            escalation_count: MAX_ESCALATION_STEPS,
            total_prompt_tokens,
            total_output_tokens,
            total_wall_s,
            total_cost_usd,
            total_steps,
            total_tool_errors,
            winning_lane: escalated_attempt.lane_label,
            attempts,
            candidate_scores: Vec::new(),
        };
    }

    CascadeOutcome {
        decision: decision.clone(),
        final_tier: decision.initial_tier,
        passed: first.passed_ci(),
        escalated: false,
        escalation_count: 0,
        total_prompt_tokens: first.prompt_tokens,
        total_output_tokens: first.output_tokens,
        total_wall_s: pre_dispatch_wall_s + first.wall_s,
        total_cost_usd: first.cost_usd,
        total_steps: first.steps,
        total_tool_errors: first.tool_errors,
        winning_lane: first.lane_label,
        attempts,
        candidate_scores: Vec::new(),
    }
}
