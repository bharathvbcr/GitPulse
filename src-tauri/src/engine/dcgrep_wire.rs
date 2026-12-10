// @generated from contracts/dcgrep.schema.json by scripts/generate-dcgrep-wire.mjs; DO NOT EDIT.
#![allow(dead_code)]

use serde::{Deserialize, Serialize};

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct ErrorResponse {
    #[serde(default)]
    pub error: String,
    #[serde(default)]
    pub ok: bool,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct HealthCapabilities {
    #[serde(default)]
    pub fixed_strings: bool,
    #[serde(default)]
    pub ignore_dot_ignore: bool,
    #[serde(default)]
    pub include_devcouncil: bool,
    #[serde(default)]
    pub include_git_tracked: bool,
    #[serde(default)]
    pub include_hidden: bool,
    #[serde(default)]
    pub include_oversized: bool,
    #[serde(default)]
    pub include_symlinks: bool,
    #[serde(default)]
    pub precompose_unicode: bool,
    #[serde(default)]
    pub preserve_whitespace: bool,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct HealthLimits {
    #[serde(default)]
    pub max_list_results: usize,
    #[serde(default)]
    pub max_results: usize,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct HealthResponse {
    #[serde(default)]
    pub capabilities: Option<HealthCapabilities>,
    #[serde(default)]
    pub component: String,
    #[serde(default)]
    pub engine: String,
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub index_engine: String,
    #[serde(default)]
    pub limits: Option<HealthLimits>,
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub ranked_engines: Vec<String>,
    #[serde(default)]
    pub ranked_vocabularies: Vec<String>,
    #[serde(default)]
    pub schema_version: u32,
    #[serde(default)]
    pub searcher: String,
    #[serde(default)]
    pub version: String,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct SearchHit {
    #[serde(default)]
    pub line: String,
    #[serde(default)]
    pub line_number: u64,
    #[serde(default)]
    pub line_truncated: bool,
    #[serde(default)]
    pub path: String,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct IndexRequest {
    #[serde(default)]
    pub max_files: usize,
    pub root: String,
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sparse: Option<String>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct IndexResponse {
    #[serde(default)]
    pub cache_warning: Option<String>,
    #[serde(default)]
    pub engine: String,
    #[serde(default)]
    pub files_indexed: usize,
    #[serde(default)]
    pub files_seen: usize,
    #[serde(default)]
    pub files_unindexed: usize,
    #[serde(default)]
    pub input_bytes: u64,
    #[serde(default)]
    pub lexical_files: usize,
    #[serde(default)]
    pub lexical_limit_reason: Option<String>,
    #[serde(default)]
    pub lexical_model: Option<String>,
    #[serde(default)]
    pub lexical_postings: usize,
    #[serde(default)]
    pub lexical_unindexed: usize,
    #[serde(default)]
    pub lexical_unindexed_by_class: std::collections::BTreeMap<String, LeftOut>,
    #[serde(default)]
    pub lexical_unmatched: usize,
    #[serde(default)]
    pub lexical_vocabulary: String,
    #[serde(default)]
    pub limit_reason: Option<String>,
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub postings: usize,
    #[serde(default)]
    pub schema_version: u32,
    #[serde(default)]
    pub traversal_complete: bool,
    #[serde(default)]
    pub walk_errors: usize,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct LeftOut {
    #[serde(default)]
    pub count: usize,
    #[serde(default)]
    pub sample: Vec<String>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct ListRequest {
    #[serde(default)]
    pub ignore_dot_ignore: bool,
    #[serde(default)]
    pub include_devcouncil: bool,
    #[serde(default)]
    pub include_hidden: bool,
    #[serde(default)]
    pub include_ignored: bool,
    #[serde(default)]
    pub include_oversized: bool,
    #[serde(default)]
    pub include_symlinks: bool,
    #[serde(default)]
    pub max_file_bytes: u64,
    #[serde(default)]
    pub max_results: usize,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub precompose_unicode: bool,
    pub root: String,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct ListResponse {
    #[serde(default)]
    pub count: usize,
    #[serde(default)]
    pub ignore_rules_applied: bool,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub schema_version: u32,
    #[serde(default)]
    pub skipped: SkippedCounts,
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct RankedHit {
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub score: f32,
    #[serde(default)]
    pub stale: bool,
    #[serde(default)]
    pub terms_present: usize,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct RankedRequest {
    #[serde(default)]
    pub max_results: usize,
    #[serde(default)]
    pub path: String,
    pub query: String,
    pub root: String,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct RankedResponse {
    #[serde(default)]
    pub complete: bool,
    #[serde(default)]
    pub count: usize,
    #[serde(default)]
    pub files: Vec<RankedHit>,
    #[serde(default)]
    pub files_indexed: usize,
    #[serde(default)]
    pub files_seen: usize,
    #[serde(default)]
    pub index_postings: usize,
    #[serde(default)]
    pub lexical_limit_reason: Option<String>,
    #[serde(default)]
    pub lexical_unindexed: usize,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub schema_version: u32,
    #[serde(default)]
    pub stale_files: usize,
    #[serde(default)]
    pub terms_dropped: usize,
    #[serde(default)]
    pub terms_total: usize,
    #[serde(default)]
    pub terms_unknown: usize,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub vocabulary: String,
    #[serde(default)]
    pub walk_errors: usize,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct SearchRequest {
    #[serde(default)]
    pub case_insensitive: bool,
    #[serde(default)]
    pub fixed_strings: bool,
    #[serde(default)]
    pub ignore_dot_ignore: bool,
    #[serde(default)]
    pub include_devcouncil: bool,
    #[serde(default)]
    pub include_git_tracked: bool,
    #[serde(default)]
    pub include_hidden: bool,
    #[serde(default)]
    pub include_ignored: bool,
    #[serde(default)]
    pub max_file_bytes: u64,
    #[serde(default)]
    pub max_line_bytes: usize,
    #[serde(default)]
    pub max_results: usize,
    #[serde(default)]
    pub path: String,
    pub pattern: String,
    #[serde(default)]
    pub precompose_unicode: bool,
    #[serde(default)]
    pub preserve_whitespace: bool,
    pub root: String,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct SearchReply {
    #[serde(default)]
    pub count: usize,
    #[serde(default)]
    pub files_pruned: u64,
    #[serde(default)]
    pub files_searched: u64,
    #[serde(default)]
    pub ignore_rules_applied: bool,
    #[serde(default)]
    pub index: SearchIndex,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub matches: Vec<SearchHit>,
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub pattern: String,
    #[serde(default)]
    pub schema_version: u32,
    #[serde(default)]
    pub skipped: SkippedCounts,
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct SearchIndex {
    #[serde(default)]
    pub files_filtered: u64,
    #[serde(default)]
    pub files_indexed: usize,
    #[serde(default)]
    pub files_stale: u64,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub status: String,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct SkippedCounts {
    #[serde(default)]
    pub binary: u64,
    #[serde(default)]
    pub too_large: u64,
    #[serde(default)]
    pub unreadable: u64,
    #[serde(default)]
    pub unrepresentable_name: u64,
}
