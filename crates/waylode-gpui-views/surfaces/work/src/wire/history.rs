// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Saved turns of agents, and how fresh a commit's provenance is.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Omissions {
    pub untracked_found: usize,
    pub untracked_admitted: usize,
    pub env_files: usize,
    pub secret_flagged: usize,
    pub unreadable_or_special: usize,
    pub too_large: usize,
    pub database_files: usize,
    pub nested_repos: usize,
    pub tool_state: usize,
    pub wholesale: Option<String>,
    pub wholesale_detail: Option<String>,
    pub cap_files: usize,
    pub cap_bytes: u64,
    pub found_bytes: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TurnCheckpointSummary {
    pub id: String,
    pub ref_name: String,
    pub commit: String,
    pub tree: String,
    pub parent: Option<String>,
    pub created_at: i64,
    pub label: String,
    pub event: Option<String>,
    pub session_id: Option<String>,
    pub branch: Option<String>,
    pub files: usize,
    pub additions: u64,
    pub deletions: u64,
    pub stats_complete: bool,
    pub omissions: Omissions,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TurnCheckpointList {
    pub key: String,
    pub entries: Vec<TurnCheckpointSummary>,
    pub total: usize,
    pub truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TurnCheckpointDiff {
    pub id: String,
    pub against: Option<String>,
    pub base_commit: String,
    pub commit: String,
    pub patch: String,
    pub truncated: bool,
    pub redacted: bool,
}

/// Why a checkpoint was not put back. Only the first may be answered with
/// "overwrite", so it is a kind of its own and never read out of the words.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "message", rename_all = "snake_case")]
pub enum RestoreRefused {
    RestoreWouldOverwrite(String),
    Other(String),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TurnCheckpointRestore {
    pub checkpoint_ref: String,
    pub commit: String,
    pub tree: String,
    pub branch: Option<String>,
    pub head_before: Option<String>,
    pub head_after: Option<String>,
    pub op_snapshot_ref: String,
    pub op_snapshot_seq: u64,
    pub forced: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TurnCheckpointSettingsView {
    pub enabled: bool,
    pub supported: bool,
    pub direct: bool,
    pub mavi: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VerificationNote {
    pub verdict: String,
    pub verified_at: i64,
    pub checked_by: String,
    pub task_id: Option<String>,
    pub details: Option<String>,
    pub tree_oid: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionEpisodeNote {
    pub session_id: String,
    pub actor_kind: String,
    pub transcript_path: Option<String>,
    pub created_at: i64,
    pub summary: Option<String>,
    pub attribution: Option<String>,
    pub window_ms: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProvenanceFreshness {
    pub commit_sha: String,
    pub distance: Option<u32>,
    pub confidence: Option<f32>,
    pub is_fresh: bool,
    pub unmeasured_reason: String,
    pub notes_readable: bool,
    pub verified: bool,
    pub verification: Option<VerificationNote>,
    pub session: Option<SessionEpisodeNote>,
    pub session_basis: String,
    pub session_ambiguous: bool,
    pub landed_on_base: Option<bool>,
    pub on_base: Option<bool>,
    pub base_oid: Option<String>,
    pub merge_base: Option<String>,
    pub ahead: Option<u32>,
    pub behind: Option<u32>,
    pub base_relation_reason: String,
}
