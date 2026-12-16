//! Study 003: Feature-gated verifier cascade and DevMap fan-out gate.
//!
//! This module is compiled **only** when `--features research-task-router` is
//! explicitly requested and executes **only** when the runtime environment
//! variable `WAYLODE_RESEARCH_TASK_ROUTER=1` is set. Default desktop and
//! headless builds exclude every symbol in this module completely.

pub mod cascade;
pub mod features;
pub mod harness;
pub mod policy;

#[cfg(test)]
mod tests;

pub use cascade::{
    execute_cascade, AttemptMetrics, CandidateRunOutcome, CascadeOutcome, CascadePlanResult,
    MAX_ESCALATION_STEPS,
};
pub use features::{aggregate_blast_payloads, extract_blast_features, BlastFeatures};
pub use policy::{decide_route, ModelTier, RoutingDecision, RoutingThresholds};

/// Runtime environment variable that must equal `"1"` to activate routing.
pub const RESEARCH_TASK_ROUTER_ENV: &str = "WAYLODE_RESEARCH_TASK_ROUTER";

/// Parses a raw environment variable value into the runtime gate decision.
///
/// Only the exact trimmed value `"1"` enables routing; unset, `"0"`, or any
/// other value keeps routing disabled.
pub fn is_enabled_from_value(raw: Option<&str>) -> bool {
    raw.map(|v| v.trim() == "1").unwrap_or(false)
}

/// Returns `true` only when `WAYLODE_RESEARCH_TASK_ROUTER=1` is set in the
/// current process environment.
pub fn is_runtime_enabled() -> bool {
    let val = std::env::var(RESEARCH_TASK_ROUTER_ENV).ok();
    is_enabled_from_value(val.as_deref())
}

/// Convenience entry point that extracts DevMap blast features for
/// `target_paths` and computes a deterministic routing decision guarded by
/// `WAYLODE_RESEARCH_TASK_ROUTER=1`.
pub fn plan_task_dispatch(
    repo_path: &str,
    target_paths: &[String],
    depth: Option<u32>,
    thresholds: &RoutingThresholds,
) -> (BlastFeatures, RoutingDecision) {
    let enabled = is_runtime_enabled();
    if !enabled {
        let disabled_features = BlastFeatures::disabled(target_paths.to_vec());
        let decision = decide_route(&disabled_features, thresholds, false);
        return (disabled_features, decision);
    }
    let features = extract_blast_features(repo_path, target_paths, depth);
    let decision = decide_route(&features, thresholds, true);
    (features, decision)
}
