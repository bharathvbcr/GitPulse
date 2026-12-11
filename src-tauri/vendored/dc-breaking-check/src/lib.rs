//! `dc-breaking-check`: Shared, generation-cached breaking-change engine for
//! DevCouncil (`devmap breaking-check`, `devcouncil pr-gate`) and Waylode.
//!
//! Unifies symbol declaration diffing (`preview`), transitive caller impact
//! with updated-in-diff separation, and API route contract checks (`api_impact`
//! and `shape_check`) over arbitrary git commit ranges and in-memory buffers.

pub mod callers;
pub mod engine;
pub mod extract;
pub mod git;
pub mod model;
pub mod routes;

pub use engine::{check_buffers, check_range, diff_declarations};
pub use extract::active_extractor_mode;
pub use model::{
    BreakingCheckOptions, BreakingCheckReport, BreakingFinding, BreakingFindingKind,
    BreakingSeverity, BreakingVerdict, CacheStats, CachedSymbolDecl, CallerImpact, DegradedReason,
    FileBreakingDelta, RouteContractFinding, SymbolDelta, SymbolDeltaKind, DEFAULT_MIN_CONFIDENCE,
    DEFAULT_TRANSITIVE_DEPTH, MAX_TRANSITIVE_DEPTH, SCHEMA_VERSION,
};
