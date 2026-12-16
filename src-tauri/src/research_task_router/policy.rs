//! Deterministic routing policy for Study 003.
//!
//! Routes low-blast, test-covered tasks to `N=1` on a cheap tier with single-step
//! `ci_local` verifier escalation; routes medium/untested tasks to `N=1` on the
//! frontier tier; and triggers selective `N=2..3` Best-of-N on high-blast
//! cross-module tasks. Fails safe to baseline frontier `N=1` whenever DevMap is
//! unavailable, incomplete, or reports refusals, or when
//! `WAYLODE_RESEARCH_TASK_ROUTER` is disabled.

use crate::engine::best_of_n::{BestOfNCandidateSpec, MAX_RACE_CANDIDATES, MIN_RACE_CANDIDATES};
use crate::research_task_router::features::BlastFeatures;
use serde::{Deserialize, Serialize};

/// Model capability/cost tier selected by the router.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ModelTier {
    Cheap,
    Frontier,
}

impl ModelTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cheap => "cheap",
            Self::Frontier => "frontier",
        }
    }
}

/// Configurable thresholds governing cheap-first routing and selective Best-of-N
/// fan-out width (`N=2..3`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RoutingThresholds {
    /// Maximum impacted files eligible for cheap `N=1` probe.
    pub max_cheap_files: usize,
    /// Maximum impacted modules eligible for cheap `N=1` probe.
    pub max_cheap_modules: usize,
    /// Minimum reachable affected tests required for cheap `N=1` probe.
    pub min_cheap_affected_tests: usize,
    /// Impacted file count at or above which selective `N=2` fan-out triggers.
    pub selective_fanout_files: usize,
    /// Impacted module count at or above which selective `N=2` fan-out triggers.
    pub selective_fanout_modules: usize,
    /// Impacted file count at or above which selective `N=3` fan-out triggers.
    pub wide_fanout_files: usize,
    /// Impacted module count at or above which selective `N=3` fan-out triggers.
    pub wide_fanout_modules: usize,
    /// Provider name used for cheap-tier lanes.
    pub cheap_provider: String,
    /// Model identifier used for cheap-tier lanes.
    pub cheap_model: String,
    /// Primary provider name used for frontier lanes.
    pub frontier_provider: String,
    /// Primary model identifier used for frontier lanes.
    pub frontier_model: String,
    /// Secondary provider name used for diverse Best-of-N lanes (`N >= 2`).
    pub secondary_frontier_provider: String,
    /// Secondary model identifier used for diverse Best-of-N lanes (`N >= 2`).
    pub secondary_frontier_model: String,
}

impl Default for RoutingThresholds {
    fn default() -> Self {
        Self {
            max_cheap_files: 3,
            max_cheap_modules: 1,
            min_cheap_affected_tests: 1,
            selective_fanout_files: 8,
            selective_fanout_modules: 3,
            wide_fanout_files: 12,
            wide_fanout_modules: 4,
            cheap_provider: "claude".to_string(),
            cheap_model: "claude-haiku-4-5".to_string(),
            frontier_provider: "claude".to_string(),
            frontier_model: "claude-opus-4-5".to_string(),
            secondary_frontier_provider: "codex".to_string(),
            secondary_frontier_model: "gpt-5.3-codex".to_string(),
        }
    }
}

/// Deterministic pre-dispatch routing decision.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RoutingDecision {
    /// True iff the research router was active via `WAYLODE_RESEARCH_TASK_ROUTER=1`.
    pub enabled: bool,
    /// Initial model tier to dispatch.
    pub initial_tier: ModelTier,
    /// Selected fan-out width (`1`, `2`, or `3`).
    pub fanout_width: u8,
    /// True only for cheap `N=1` probes that may escalate once on `ci_local` failure.
    pub allow_verifier_escalation: bool,
    /// True when DevMap was unavailable/incomplete/refused and the router failed
    /// safe to baseline frontier `N=1`.
    pub fail_safe_fallback: bool,
    /// Human-readable rationale for auditability and research telemetry.
    pub reason: String,
    /// Candidate specs for [`crate::engine::best_of_n::BestOfNCoordinator`]
    /// populated when `fanout_width >= 2`.
    pub candidate_specs: Vec<BestOfNCandidateSpec>,
}

/// Evaluates [`BlastFeatures`] against [`RoutingThresholds`] under the runtime
/// gate `runtime_enabled` (`WAYLODE_RESEARCH_TASK_ROUTER=1`).
pub fn decide_route(
    features: &BlastFeatures,
    thresholds: &RoutingThresholds,
    runtime_enabled: bool,
) -> RoutingDecision {
    if !runtime_enabled {
        return RoutingDecision {
            enabled: false,
            initial_tier: ModelTier::Frontier,
            fanout_width: 1,
            allow_verifier_escalation: false,
            fail_safe_fallback: false,
            reason: "WAYLODE_RESEARCH_TASK_ROUTER is disabled; using baseline frontier N=1"
                .to_string(),
            candidate_specs: Vec::new(),
        };
    }

    if !features.is_trustworthy() {
        let detail = if !features.refusals.is_empty() {
            features.refusals.join("; ")
        } else if !features.available {
            "DevMap unavailable".to_string()
        } else {
            "DevMap blast walk incomplete".to_string()
        };
        return RoutingDecision {
            enabled: true,
            initial_tier: ModelTier::Frontier,
            fanout_width: 1,
            allow_verifier_escalation: false,
            fail_safe_fallback: true,
            reason: format!("fail-safe to baseline frontier N=1 ({detail})"),
            candidate_specs: Vec::new(),
        };
    }

    // High-blast cross-module task -> selective Best-of-N (N=2 or N=3).
    if features.impacted_files >= thresholds.selective_fanout_files
        || features.impacted_modules >= thresholds.selective_fanout_modules
    {
        let raw_width: usize = if features.impacted_files >= thresholds.wide_fanout_files
            || features.impacted_modules >= thresholds.wide_fanout_modules
        {
            3
        } else {
            2
        };
        let clamped_width = raw_width.clamp(MIN_RACE_CANDIDATES, MAX_RACE_CANDIDATES.min(3)) as u8;
        let candidate_specs = build_candidate_specs(clamped_width, thresholds);
        return RoutingDecision {
            enabled: true,
            initial_tier: ModelTier::Frontier,
            fanout_width: clamped_width,
            allow_verifier_escalation: false,
            fail_safe_fallback: false,
            reason: format!(
                "high blast (files={}, modules={}) -> selective Best-of-N (N={clamped_width})",
                features.impacted_files, features.impacted_modules
            ),
            candidate_specs,
        };
    }

    // Low-blast, test-covered task -> cheap N=1 probe with verifier-gated escalation.
    if features.impacted_files <= thresholds.max_cheap_files
        && features.impacted_modules <= thresholds.max_cheap_modules
        && features.affected_tests >= thresholds.min_cheap_affected_tests
    {
        return RoutingDecision {
            enabled: true,
            initial_tier: ModelTier::Cheap,
            fanout_width: 1,
            allow_verifier_escalation: true,
            fail_safe_fallback: false,
            reason: format!(
                "low blast with test coverage (files={}, modules={}, tests={}) -> cheap N=1 with verifier cascade",
                features.impacted_files, features.impacted_modules, features.affected_tests
            ),
            candidate_specs: Vec::new(),
        };
    }

    // Medium-blast or untested change -> direct frontier N=1.
    let reason = if features.affected_tests < thresholds.min_cheap_affected_tests {
        format!(
            "no reachable affected tests (files={}, modules={}, tests=0) -> direct frontier N=1",
            features.impacted_files, features.impacted_modules
        )
    } else {
        format!(
            "moderate blast (files={}, modules={}, tests={}) -> direct frontier N=1",
            features.impacted_files, features.impacted_modules, features.affected_tests
        )
    };
    RoutingDecision {
        enabled: true,
        initial_tier: ModelTier::Frontier,
        fanout_width: 1,
        allow_verifier_escalation: false,
        fail_safe_fallback: false,
        reason,
        candidate_specs: Vec::new(),
    }
}

fn build_candidate_specs(width: u8, thresholds: &RoutingThresholds) -> Vec<BestOfNCandidateSpec> {
    let mut specs = Vec::with_capacity(width as usize);
    specs.push(BestOfNCandidateSpec {
        label: "frontier-primary".to_string(),
        provider: thresholds.frontier_provider.clone(),
        model: Some(thresholds.frontier_model.clone()),
    });
    if width >= 2 {
        specs.push(BestOfNCandidateSpec {
            label: "frontier-secondary".to_string(),
            provider: thresholds.secondary_frontier_provider.clone(),
            model: Some(thresholds.secondary_frontier_model.clone()),
        });
    }
    if width >= 3 {
        specs.push(BestOfNCandidateSpec {
            label: "frontier-alt".to_string(),
            provider: thresholds.frontier_provider.clone(),
            model: Some(thresholds.frontier_model.clone()),
        });
    }
    specs
}
