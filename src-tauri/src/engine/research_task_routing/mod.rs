// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Study 010 research prototype: blast-radius-aware Campaign DAG cohort
//! partitioning and deterministic complexity-based fan-out recommendations
//! for `BestOfNCoordinator` and `agent_bus`.
//!
//! Double-gated:
//! 1. Compiled only when Cargo feature `research-task-routing` is enabled
//!    (disabled in both `default = ["gui"]` and `--no-default-features` builds,
//!    adding zero external crate dependencies).
//! 2. Refuses execution at runtime unless `WAYLODE_RESEARCH_TASK_ROUTING=1`
//!    is set in the process environment.

pub mod dag_partition;
pub mod fanout;

use serde::{Deserialize, Serialize};
use std::fmt;

/// Runtime environment variable that must equal `"1"` before any Study 010
/// blast-radius task routing or adaptive fan-out routine executes.
pub const ENV_FLAG: &str = "WAYLODE_RESEARCH_TASK_ROUTING";

/// Errors produced by Study 010 task-routing and fan-out primitives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TaskRoutingError {
    /// Execution was refused because `WAYLODE_RESEARCH_TASK_ROUTING=1` is unset.
    RuntimeFlagDisabled { env_var: String },
    /// Underlying routing or repository inspection failed.
    OperationFailed(String),
}

impl fmt::Display for TaskRoutingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RuntimeFlagDisabled { env_var } => write!(
                f,
                "research task-routing refused: set {env_var}=1 to enable Study 010 prototype"
            ),
            Self::OperationFailed(msg) => write!(f, "task-routing operation failed: {msg}"),
        }
    }
}

impl std::error::Error for TaskRoutingError {}

/// Enforces the Study 010 runtime gate (`WAYLODE_RESEARCH_TASK_ROUTING=1`).
pub fn require_runtime_flag() -> Result<(), TaskRoutingError> {
    let val = std::env::var(ENV_FLAG).ok();
    require_runtime_flag_value(val.as_deref())
}

/// Pure helper backing [`require_runtime_flag`] for deterministic unit tests.
pub fn require_runtime_flag_value(value: Option<&str>) -> Result<(), TaskRoutingError> {
    match value {
        Some("1") => Ok(()),
        _ => Err(TaskRoutingError::RuntimeFlagDisabled {
            env_var: ENV_FLAG.to_string(),
        }),
    }
}

pub use dag_partition::{
    footprints_overlap, partition_ready_nodes_by_blast_radius, predict_node_footprint,
    BlastRadiusRoutingConfig, BlastRadiusSchedulePlan, DeferredConflict, PredictedNodeFootprint,
};
pub use fanout::{
    collect_local_repo_metrics, recommend_agent_bus_fanout, recommend_best_of_n_fanout,
    score_complexity, BusFanoutRecommendation, ComplexityTier, RaceFanoutRecommendation,
    RepoComplexityMetrics,
};
