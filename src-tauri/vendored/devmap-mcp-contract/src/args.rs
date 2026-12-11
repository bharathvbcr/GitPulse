//! Canonical argument structs and cross-field validation rules for the 12
//! shared `devmap_*` MCP tools.
//!
//! Consumers such as Waylode construct these structs explicitly so that adding,
//! removing, or changing a parameter in `DevCouncil` causes a compile-time
//! failure upon re-vendoring until the consumer's handler is updated to match.

use serde::{Deserialize, Serialize};

use crate::{
    ASK_DEFAULT_MIN_CONFIDENCE, DEFAULT_BUDGET, DEFAULT_DEPTH, DEFAULT_EXPLORE_LIMIT,
    EXPLORE_DEFAULT_BUDGET, PREVIEW_CALLER_MIN_CONFIDENCE,
};

fn default_budget() -> u32 {
    DEFAULT_BUDGET
}

fn default_explore_budget() -> u32 {
    EXPLORE_DEFAULT_BUDGET
}

fn default_depth() -> usize {
    DEFAULT_DEPTH
}

fn default_explore_limit() -> usize {
    DEFAULT_EXPLORE_LIMIT
}

fn default_ask_min_confidence() -> f32 {
    ASK_DEFAULT_MIN_CONFIDENCE
}

fn default_preview_min_confidence() -> f32 {
    PREVIEW_CALLER_MIN_CONFIDENCE
}

/// Canonical arguments for `devmap_status`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StatusArgs {}

/// Canonical arguments for `devmap_search`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchArgs {
    pub query: String,
    #[serde(default = "default_budget")]
    pub budget: u32,
    #[serde(default)]
    pub semantic: bool,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub languages: Vec<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub kinds: Vec<String>,
}

/// Canonical arguments for `devmap_dependencies`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DependenciesArgs {
    pub target: String,
    #[serde(default = "default_budget")]
    pub budget: u32,
    #[serde(default)]
    pub min_confidence: f32,
    #[serde(default)]
    pub min_rung: Option<String>,
}

/// Canonical arguments for `devmap_impact`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImpactArgs {
    pub target: String,
    #[serde(default = "default_budget")]
    pub budget: u32,
    #[serde(default = "default_depth")]
    pub depth: usize,
    #[serde(default)]
    pub min_rung: Option<String>,
    #[serde(default)]
    pub layers: bool,
}

/// Canonical arguments for `devmap_trace`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TraceArgs {
    pub from: String,
    #[serde(default)]
    pub to: Option<String>,
    #[serde(default = "default_budget")]
    pub budget: u32,
    #[serde(default = "default_depth")]
    pub depth: usize,
    #[serde(default)]
    pub min_rung: Option<String>,
}

/// Canonical arguments for `devmap_neighbors`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NeighborsArgs {
    pub targets: Vec<String>,
    #[serde(default = "default_budget")]
    pub budget: u32,
    #[serde(default = "default_depth")]
    pub depth: usize,
    #[serde(default)]
    pub min_confidence: f32,
    #[serde(default)]
    pub min_rung: Option<String>,
}

/// Canonical arguments for `devmap_dead_symbols`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeadSymbolsArgs {
    #[serde(default = "default_budget")]
    pub budget: u32,
}

/// Canonical arguments for `devmap_clones`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClonesArgs {
    #[serde(default = "default_budget")]
    pub budget: u32,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub min_nodes: Option<usize>,
    #[serde(default)]
    pub path: Option<String>,
}

/// Canonical arguments for `devmap_preview`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PreviewArgs {
    pub file: String,
    pub content: String,
    #[serde(default = "default_budget")]
    pub budget: u32,
    #[serde(default = "default_preview_min_confidence")]
    pub min_confidence: f32,
}

/// Canonical arguments for `devmap_explore`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExploreArgs {
    pub query: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub languages: Vec<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub kinds: Vec<String>,
    #[serde(default = "default_explore_limit")]
    pub limit: usize,
    #[serde(default = "default_explore_budget")]
    pub budget: u32,
    #[serde(default = "default_depth")]
    pub depth: usize,
    #[serde(default)]
    pub min_confidence: f32,
}

/// Canonical arguments for `devmap_affected_tests`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AffectedTestsArgs {
    pub targets: Vec<String>,
    #[serde(default = "default_budget")]
    pub budget: u32,
    #[serde(default = "default_depth")]
    pub depth: usize,
    #[serde(default)]
    pub min_confidence: f32,
}

/// Canonical arguments for `devmap_ask_evidence`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AskEvidenceArgs {
    pub query: String,
    #[serde(default = "default_budget")]
    pub budget: u32,
    #[serde(default = "default_ask_min_confidence")]
    pub min_confidence: f32,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub languages: Vec<String>,
}

/// Refuses combining `layers: true` with `min_rung` on `devmap_impact`.
///
/// The distance-band walk takes no rung floor, so honouring both would return
/// edges cut to a rung beside bands that were not.
pub fn validate_impact_args(layers: bool, min_rung: Option<&str>) -> Result<(), String> {
    if layers && min_rung.is_some() {
        return Err(
            "impact cannot take both layers and min_rung: the distance bands are walked \
             without a rung floor, so the two halves of the answer would describe \
             different graphs"
                .to_string(),
        );
    }
    Ok(())
}
