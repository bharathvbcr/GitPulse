// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Study 007 research prototype: deterministic edit-atom patch fusion with
//! quarantined tree materialization and opt-in cross-candidate verification.
//!
//! This module exists to evaluate whether Best-of-N races can recover
//! complementary multi-hunk fixes and stronger tests that single-winner
//! selection (`engine::best_of_n::score_candidate`) discards. It is
//! double-gated:
//!
//! 1. Compiled only when the Cargo feature `research-patch-fusion` is enabled
//!    (off in both `default = ["gui"]` and `--no-default-features` headless
//!    builds, adding zero crate dependencies).
//! 2. Refuses execution at runtime unless `WAYLODE_RESEARCH_PATCH_FUSION=1` is
//!    present in the process environment.
//!
//! All repository interactions are strictly read-only or redirected into
//! [`crate::engine::object_quarantine::ObjectQuarantine`] and detached scratch
//! directories cleaned on `Drop`. Neither active checkouts nor branch refs are
//! ever mutated.

pub mod atoms;
pub mod consensus;
pub mod cross_verify;
pub mod distinguish;
pub mod quarantine;
#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};
use std::fmt;

/// Runtime environment variable that must equal `"1"` before any Study 007
/// fusion, quarantined materialization, or cross-verification routine executes.
pub const ENV_FLAG: &str = "WAYLODE_RESEARCH_PATCH_FUSION";

/// Errors produced by Study 007 edit-atom fusion and verification primitives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FusionError {
    /// Execution was blocked because `WAYLODE_RESEARCH_PATCH_FUSION=1` is not set.
    RuntimeFlagDisabled { env_var: String },
    /// Candidate diff input was malformed or could not be parsed into atoms.
    InvalidDiff(String),
    /// Candidates did not share a common `base_oid` or the candidate list was empty.
    InvalidCandidateSet(String),
    /// Selected edit atoms could not be cleanly applied to a base file.
    AtomApplicationConflict { path: String, detail: String },
    /// Quarantined git materialization failed.
    Quarantine(String),
    /// Opt-in test execution was requested for a repository without explicit trust.
    UntrustedRepository(String),
    /// Detached scratch checkout or verification harness failed.
    Verification(String),
}

impl fmt::Display for FusionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RuntimeFlagDisabled { env_var } => write!(
                f,
                "research patch fusion refused: set {env_var}=1 to enable Study 007 prototype"
            ),
            Self::InvalidDiff(msg) => write!(f, "invalid unified diff: {msg}"),
            Self::InvalidCandidateSet(msg) => write!(f, "invalid candidate set: {msg}"),
            Self::AtomApplicationConflict { path, detail } => {
                write!(f, "edit-atom conflict while applying {path}: {detail}")
            }
            Self::Quarantine(msg) => write!(f, "quarantined materialization failed: {msg}"),
            Self::UntrustedRepository(msg) => {
                write!(f, "cross-candidate verification refused (untrusted): {msg}")
            }
            Self::Verification(msg) => write!(f, "cross-candidate verification failed: {msg}"),
        }
    }
}

impl std::error::Error for FusionError {}

/// Enforces the runtime Study 007 double-gate by checking that
/// `WAYLODE_RESEARCH_PATCH_FUSION=1` is set in the environment.
pub fn require_runtime_flag() -> Result<(), FusionError> {
    let val = std::env::var(ENV_FLAG).ok();
    require_runtime_flag_value(val.as_deref())
}

/// Pure helper backing [`require_runtime_flag`] so unit tests can verify flag
/// gating deterministically without mutating process-global environment state.
pub fn require_runtime_flag_value(value: Option<&str>) -> Result<(), FusionError> {
    match value {
        Some("1") => Ok(()),
        _ => Err(FusionError::RuntimeFlagDisabled {
            env_var: ENV_FLAG.to_string(),
        }),
    }
}

pub use atoms::{
    apply_atoms_to_content, extract_test_atoms, parse_unified_diff, CandidatePatch, EditAtom,
    EditAtomKey, FilePatchSummary,
};
pub use consensus::{
    fuse_candidates, CandidateEvidence, ConflictResolution, ConsensusDecision, FusionConfig,
    FusionOutcome, FusionPlan,
};
pub use cross_verify::{
    run_cross_verification, CrossCandidateVerifier, DualExecutionMatrix, DualExecutionRow,
    ScratchWorktreeGuard, TestTransferCell, TrustPolicy,
};
pub use distinguish::{
    run_distinguishing_comparison, DistinguishingComparison, DistinguishingTest,
    DistinguishingVerdict,
};
pub use quarantine::{
    materialize_fused_atoms_quarantined, merge_candidates_quarantined,
    merge_candidates_quarantined_retained, QuarantinedMaterialization, QuarantinedMergeResult,
    RetainedQuarantinedMerge,
};
