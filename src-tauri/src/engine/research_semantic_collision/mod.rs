// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Study 009 research prototype: bounded multi-hop CSR semantic collision
//! prediction and optional DevMap MCP AST breaking-change verification.
//!
//! Double-gated:
//! 1. Compiled only when Cargo feature `research-semantic-collision` is enabled
//!    (disabled in both `default = ["gui"]` and `--no-default-features` builds,
//!    adding zero external crate dependencies).
//! 2. Refuses execution at runtime unless `WAYLODE_RESEARCH_SEMANTIC_COLLISION=1`
//!    is set in the process environment.

pub mod devmap_ast;
pub mod multihop;

use serde::{Deserialize, Serialize};
use std::fmt;

/// Runtime environment variable that must equal `"1"` before any Study 009
/// multi-hop semantic collision prediction routine executes.
pub const ENV_FLAG: &str = "WAYLODE_RESEARCH_SEMANTIC_COLLISION";

/// Errors produced by Study 009 semantic collision prediction primitives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SemanticCollisionError {
    /// Execution was refused because `WAYLODE_RESEARCH_SEMANTIC_COLLISION=1` is unset.
    RuntimeFlagDisabled { env_var: String },
    /// Underlying repository, CSR, or DevMap MCP operation failed.
    OperationFailed(String),
}

impl fmt::Display for SemanticCollisionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RuntimeFlagDisabled { env_var } => write!(
                f,
                "research semantic-collision refused: set {env_var}=1 to enable Study 009 prototype"
            ),
            Self::OperationFailed(msg) => {
                write!(f, "semantic-collision operation failed: {msg}")
            }
        }
    }
}

impl std::error::Error for SemanticCollisionError {}

/// Enforces the Study 009 runtime gate (`WAYLODE_RESEARCH_SEMANTIC_COLLISION=1`).
pub fn require_runtime_flag() -> Result<(), SemanticCollisionError> {
    let val = std::env::var(ENV_FLAG).ok();
    require_runtime_flag_value(val.as_deref())
}

/// Pure helper backing [`require_runtime_flag`] for deterministic unit tests.
pub fn require_runtime_flag_value(value: Option<&str>) -> Result<(), SemanticCollisionError> {
    match value {
        Some("1") => Ok(()),
        _ => Err(SemanticCollisionError::RuntimeFlagDisabled {
            env_var: ENV_FLAG.to_string(),
        }),
    }
}

pub use devmap_ast::{
    call_devmap_breaking_check, call_devmap_diff_check, call_devmap_semantic_conflicts,
    DevmapAstCheckKind, DevmapAstVerification,
};
pub use multihop::{
    compute_multihop_semantic_conflicts, preflight_multihop_lane_change, BreakingRisk,
    CollisionEdgeHop, CollisionPath, CsrSymbolTable, MultiHopConfig, MultiHopSemanticConflict,
    SymbolMeta, DEFAULT_MAX_HOPS, DEFAULT_MAX_PATHS_PER_PAIR, DEFAULT_MAX_VISITED_PER_WORKTREE,
};
