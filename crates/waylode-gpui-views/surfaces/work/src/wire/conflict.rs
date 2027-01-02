// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Conflicted files, drafts of their resolution and resolver proposals (`diff/conflict_session.rs`).

use super::policy::PolicyVerdict;
use super::restack::ResolutionTier;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConflictChunk {
    pub chunk_index: usize,
    pub start_line: usize,
    pub end_line: usize,
    pub ours_label: String,
    pub ours_content: String,
    pub base_content: Option<String>,
    pub theirs_label: String,
    pub theirs_content: String,
    pub resolution: ConflictResolutionChoice,
    pub ours_crlf: Vec<bool>,
    pub theirs_crlf: Vec<bool>,
    pub base_crlf: Option<Vec<bool>>,
    pub local_crlf: bool,
    pub stage_base: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConflictDocument {
    pub file_path: String,
    pub segments: Vec<FileSegment>,
    pub total_conflicts: usize,
    pub crlf: bool,
    pub trailing_newline: bool,
    pub final_crlf: bool,
    pub normal_crlf_flags: Vec<Vec<bool>>,
    pub diagnostics: Vec<String>,
    pub marker_size: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConflictStage {
    pub stage: u8,
    pub mode: String,
    pub oid: String,
    pub size: u64,
    pub text: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConflictSnapshot {
    pub file_path: String,
    pub revision: String,
    pub operation: String,
    pub document: Option<ConflictDocument>,
    pub stages: Vec<ConflictStage>,
    pub reason: Option<String>,
    pub worktree_mode: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConflictSaveOutcome {
    pub written: bool,
    pub staged: bool,
    pub message: String,
    pub recovery_path: Option<String>,
    pub snapshot: Option<ConflictSnapshot>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProposalSummary {
    pub ref_name: String,
    pub branch_hash: String,
    pub source_commit_oid: String,
    pub proposal_commit_oid: String,
    pub tree_oid: String,
    pub tip_oid: String,
    pub committer_unix: i64,
    pub resolver: String,
    pub requested_by: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProposalListReport {
    pub proposals: Vec<ProposalSummary>,
    pub skipped: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConflictFileKey {
    pub path: String,
    pub base_oid: String,
    pub ours_oid: String,
    pub theirs_oid: String,
    pub base_mode: String,
    pub ours_mode: String,
    pub theirs_mode: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProposalSessionFile {
    pub file_path: String,
    pub key: ConflictFileKey,
    pub snapshot: ConflictSnapshot,
    pub proposed_mode: Option<String>,
    pub proposed_oid: Option<String>,
    pub proposed_text: Option<String>,
    pub proposed_marker_free: bool,
    pub proposed_state: ProposedFileState,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProposalSessionSnapshot {
    pub repo_path: String,
    pub proposal_ref: String,
    pub target_branch: Option<String>,
    pub proposal_commit_oid: String,
    pub tip_oid: String,
    pub source_commit_oid: String,
    pub resolver: String,
    pub requested_by: String,
    pub files: Vec<ProposalSessionFile>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BuildProposalTreeInput {
    pub proposal_ref: String,
    pub expected_proposal_commit_oid: Option<String>,
    pub target_tip_oid: Option<String>,
    pub resolutions: Vec<ProposalFileResolutionInput>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LandResolvedProposalInput {
    pub proposal_ref: String,
    pub target_branch: String,
    pub expected_proposal_commit_oid: Option<String>,
    pub expected_target_tip_oid: Option<String>,
    pub tree_oid: Option<String>,
    pub resolutions: Vec<ProposalFileResolutionInput>,
    pub resolver: Option<String>,
    pub requested_by: Option<String>,
    pub commit_message: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ResolvedProposalTree {
    pub proposal_ref: String,
    pub proposal_commit_oid: String,
    pub target_tip_oid: String,
    pub source_commit_oid: String,
    pub tree_oid: String,
    pub resolved_files: Vec<String>,
    pub keys: Vec<ConflictFileKey>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ResolvedProposalLandOutcome {
    pub proposal_ref: String,
    pub target_branch: String,
    pub source_commit_oid: String,
    pub tree_oid: String,
    pub verified_tree_oid: String,
    pub landed_oid: String,
    pub green_ref_advanced: bool,
    pub green_ref_note: Option<String>,
    pub checkout_advanced: bool,
    pub checkout_note: Option<String>,
    pub proposal_dropped: bool,
    pub proposes: bool,
    pub scan_note: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoResolveFilePreview {
    pub file_path: String,
    pub revision: String,
    pub resolved: bool,
    pub tier: Option<ResolutionTier>,
    pub reason: Option<String>,
    pub resolved_text: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoResolveBatchFileInput {
    pub file_path: String,
    pub revision: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoResolveAllRequest {
    pub apply: bool,
    pub expected_revisions: Vec<AutoResolveBatchFileInput>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoResolveFileOutcome {
    pub file_path: String,
    pub revision: String,
    pub resolved: bool,
    pub applied: bool,
    pub staged: bool,
    pub tier: Option<ResolutionTier>,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoResolveAllOutcome {
    pub apply: bool,
    pub total_conflicted: usize,
    pub resolved_count: usize,
    pub applied_count: usize,
    pub unresolved_count: usize,
    pub stopped_on_error: Option<String>,
    pub policy: Option<PolicyVerdict>,
    pub files: Vec<AutoResolveFileOutcome>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MergetoolConfig {
    pub configured: bool,
    pub tool: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BulkResolveFileError {
    pub path: String,
    pub error: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BulkResolveConflictsOutcome {
    pub op_snapshot_ref: String,
    pub resolved: Vec<String>,
    pub failed: Vec<BulkResolveFileError>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiffPayload {
    pub text: String,
    pub truncated: bool,
    pub truncation_reason: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConflictResolutionChoice {
    #[default]
    Unresolved,
    AcceptOurs,
    AcceptTheirs,
    AcceptBothOursFirst,
    AcceptBothTheirsFirst,
    Custom(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum FileSegment {
    Normal(String),
    Conflict(Box<ConflictChunk>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConflictFileChoice {
    Chunks(Vec<ConflictResolutionChoice>),
    Content(String),
    Ours,
    Theirs,
    WorkingTree,
    StageOnly,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictSaveRequest {
    pub file_path: String,
    pub revision: String,
    pub choice: ConflictFileChoice,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProposedFileState {
    Resolved,
    HasMarkers,
    LeftByGit,
    #[default]
    NotShown,
    Absent,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BulkResolveSide {
    #[default]
    Ours,
    Theirs,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProposalResolutionChoice {
    AcceptProposal,
    SessionChoice(ConflictFileChoice),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalFileResolutionInput {
    pub file_path: String,
    pub revision: Option<String>,
    pub choice: ProposalResolutionChoice,
}
