//! Canonical data model for `dc-breaking-check` (`dc.breaking_check/v1`).
//!
//! Shared natively by DevCouncil CLI (`devmap breaking-check`, `devcouncil pr-gate`)
//! and Waylode's in-process workspace control plane.

use serde::{Deserialize, Serialize};

/// Canonical JSON schema version for breaking-change reports.
pub const SCHEMA_VERSION: &str = "dc.breaking_check/v1";

/// Maximum transitive caller walk depth permitted by the engine.
pub const MAX_TRANSITIVE_DEPTH: usize = 6;

/// Default transitive caller walk depth.
pub const DEFAULT_TRANSITIVE_DEPTH: usize = 3;

/// Default minimum edge confidence floor for caller impact.
pub const DEFAULT_MIN_CONFIDENCE: f32 = 0.5;

/// Overall deterministic breaking-change verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BreakingVerdict {
    Pass,
    Blocking,
    Degraded,
}

impl BreakingVerdict {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Blocking => "blocking",
            Self::Degraded => "degraded",
        }
    }
}

/// How a symbol changed between base and head.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SymbolDeltaKind {
    Removed,
    SignatureChanged,
    DeclarationChanged,
    BodyChanged,
    Added,
}

impl SymbolDeltaKind {
    /// True if this change can break external callers.
    pub fn can_break_callers(&self) -> bool {
        matches!(
            self,
            Self::Removed | Self::SignatureChanged | Self::DeclarationChanged
        )
    }
}

/// Severity of a breaking-change finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BreakingSeverity {
    Blocking,
    Advisory,
}

/// Structured category of a breaking-change finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BreakingFindingKind {
    SymbolRemoved,
    SignatureChanged,
    DeclarationChanged,
    TransitiveCallerBroken,
    RouteShapeMismatch,
    RouteHighRiskImpact,
}

impl BreakingFindingKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::SymbolRemoved => "breaking_symbol_removed",
            Self::SignatureChanged => "breaking_signature_change",
            Self::DeclarationChanged => "breaking_signature_change",
            Self::TransitiveCallerBroken => "breaking_transitive_caller",
            Self::RouteShapeMismatch => "breaking_route_mismatch",
            Self::RouteHighRiskImpact => "breaking_route_mismatch",
        }
    }
}

/// Compact cached declaration snapshot for a single symbol in a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedSymbolDecl {
    pub name: String,
    pub qualified_name: String,
    pub kind: String,
    pub declaration_hash: Option<u64>,
    pub body_hash: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    pub start_line: u32,
    pub end_line: u32,
}

/// One symbol delta detected in a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymbolDelta {
    pub symbol_name: String,
    pub qualified_name: String,
    pub kind: String,
    pub change: SymbolDeltaKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub was_signature: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub now_signature: Option<String>,
    pub line: u32,
}

/// One direct or transitive caller of an at-risk symbol.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CallerImpact {
    pub target_symbol: String,
    pub caller_file: String,
    pub caller_symbol: String,
    pub confidence: f32,
    /// `1` for direct caller, `2+` for transitive caller.
    pub depth: usize,
    /// Immediate callee along the walk path.
    pub via_symbol: String,
    /// True when the caller was updated in the same PR diff (reduces false positives).
    pub updated_in_diff: bool,
}

/// Per-file breaking-change evaluation result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileBreakingDelta {
    pub file_path: String,
    /// Git diff status: `modified`, `added`, `deleted`, `renamed`, or `buffer`.
    pub status: String,
    pub cache_hit: bool,
    pub symbols: Vec<SymbolDelta>,
    pub callers: Vec<CallerImpact>,
    pub ambiguous_callers: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub degraded_reason: Option<String>,
}

/// Route contract / API impact finding for routes touched by changed files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteContractFinding {
    pub verb: String,
    pub route: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handler_file: Option<String>,
    pub missing_in_handler: Vec<String>,
    pub consumer_count: usize,
    pub risk: String,
    pub blocking: bool,
}

/// Top-level structured breaking-change finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BreakingFinding {
    pub id: String,
    pub kind: BreakingFindingKind,
    pub severity: BreakingSeverity,
    pub blocking: bool,
    pub file_path: String,
    pub line: u32,
    pub symbol_name: String,
    pub direct_broken_callers: usize,
    pub transitive_broken_callers: usize,
    pub updated_callers: usize,
    pub summary: String,
}

/// Structured reason the check degraded (always fails closed).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DegradedReason {
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub message: String,
}

/// Cache hit/miss telemetry for debug output and performance verification.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheStats {
    pub range_cache_hit: bool,
    pub file_cache_hits: usize,
    pub file_cache_misses: usize,
    pub files_evaluated: usize,
    pub files_skipped_unchanged: usize,
    pub extractor_mode: String,
}

/// Options controlling breaking-change evaluation.
#[derive(Debug, Clone)]
pub struct BreakingCheckOptions {
    pub min_confidence: f32,
    pub max_transitive_depth: usize,
    pub use_cache: bool,
    pub include_routes: bool,
    pub expected_schema_version: i32,
}

impl Default for BreakingCheckOptions {
    fn default() -> Self {
        Self {
            min_confidence: DEFAULT_MIN_CONFIDENCE,
            max_transitive_depth: DEFAULT_TRANSITIVE_DEPTH,
            use_cache: true,
            include_routes: true,
            expected_schema_version: devmap_store::CURRENT_SCHEMA_VERSION,
        }
    }
}

/// Canonical breaking-change report emitted by `dc-breaking-check`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BreakingCheckReport {
    pub schema: String,
    pub base_sha: String,
    pub head_sha: String,
    pub generation_id: Option<u32>,
    pub verdict: BreakingVerdict,
    pub blocking_count: usize,
    pub advisory_count: usize,
    pub broken_callers_count: usize,
    pub transitive_broken_callers_count: usize,
    pub updated_callers_count: usize,
    pub route_mismatches_count: usize,
    pub api_impact_high_risk_count: usize,
    pub findings: Vec<BreakingFinding>,
    pub files: Vec<FileBreakingDelta>,
    pub route_contracts: Vec<RouteContractFinding>,
    pub degraded: Vec<DegradedReason>,
    pub cache_stats: CacheStats,
}

impl BreakingCheckReport {
    /// Construct a fail-closed degraded report.
    pub fn degraded(
        base_sha: impl Into<String>,
        head_sha: impl Into<String>,
        generation_id: Option<u32>,
        reason: DegradedReason,
        extractor_mode: impl Into<String>,
    ) -> Self {
        Self {
            schema: SCHEMA_VERSION.to_string(),
            base_sha: base_sha.into(),
            head_sha: head_sha.into(),
            generation_id,
            verdict: BreakingVerdict::Degraded,
            blocking_count: 0,
            advisory_count: 0,
            broken_callers_count: 0,
            transitive_broken_callers_count: 0,
            updated_callers_count: 0,
            route_mismatches_count: 0,
            api_impact_high_risk_count: 0,
            findings: Vec::new(),
            files: Vec::new(),
            route_contracts: Vec::new(),
            degraded: vec![reason],
            cache_stats: CacheStats {
                extractor_mode: extractor_mode.into(),
                ..CacheStats::default()
            },
        }
    }
}
