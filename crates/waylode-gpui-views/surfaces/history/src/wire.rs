// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the host answers. Field names are the host's own, so an answer read
//! from JSON and one handed over in process are the same value.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneConnection {
    pub from_lane: u32,
    pub to_lane: u32,
    pub to_row_offset: u32,
    pub is_merge: bool,
    pub color_index: u32,
    #[serde(default)]
    pub is_dangling: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollapsedLinearRun {
    pub count: usize,
    pub start_id: String,
    pub end_id: String,
    pub end_timestamp: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SupernodeKind {
    LinearRun,
    MergedSideBranch,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupernodeMetadata {
    pub span_id: String,
    pub commit_count: usize,
    pub head_commit_id: String,
    pub tail_commit_id: String,
    pub kind: SupernodeKind,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisualCommitRow {
    pub id: String,
    pub parent_ids: Vec<String>,
    pub summary: String,
    pub author_name: String,
    pub author_email: String,
    pub timestamp: i64,
    pub lane: u32,
    pub color_index: u32,
    pub active_lanes: Vec<u32>,
    pub active_lane_colors: Vec<u32>,
    pub connections: Vec<LaneConnection>,
    pub is_merge: bool,
    pub is_root: bool,
    #[serde(default)]
    pub is_mainline: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collapsed_run: Option<CollapsedLinearRun>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supernode: Option<SupernodeMetadata>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RefKind {
    Local,
    Remote,
    Tag,
    Head,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefDecoration {
    pub name: String,
    pub kind: RefKind,
    pub commit_id: String,
    pub is_head: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
}

/// One page of solved rows, as `cmd_get_commit_graph` answers it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitGraphPayload {
    pub rows: Vec<VisualCommitRow>,
    pub head_id: Option<String>,
    pub refs: Vec<RefDecoration>,
    pub has_more: bool,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub notices: Vec<String>,
    #[serde(default)]
    pub mainline_id: Option<String>,
    #[serde(default)]
    pub mainline_name: Option<String>,
    #[serde(default)]
    pub graph_token: Option<String>,
    /// The caller's page is still right: keep it. `rows` and `refs` are empty.
    #[serde(default)]
    pub unchanged: bool,
    /// The caller's rows are still right and `refs` is new.
    #[serde(default)]
    pub window_unchanged: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RefScope {
    #[default]
    Named,
    All,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GraphOrder {
    #[default]
    Topo,
    MainlineFirst,
    Date,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaneLayout {
    #[default]
    Compact,
    HeadBesideMain,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CoarsenMode {
    #[default]
    Auto,
    On,
    Off,
}

/// The arguments of `cmd_get_commit_graph`, under the names the command gives
/// them. `skip`, `request_id` and `viewport_rows` are left to the host: the
/// view asks for a whole page, so there is no slice session to keep.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphRequest {
    pub max_commits: usize,
    pub query: Option<String>,
    pub revision: Option<String>,
    pub ref_scope: Option<RefScope>,
    pub known_token: Option<String>,
    pub coarsen_mode: Option<CoarsenMode>,
    pub expanded_span_ids: Option<Vec<String>>,
    pub max_refs: Option<usize>,
    pub pinned_refs: Option<Vec<String>>,
    pub collapse_linear_runs: Option<bool>,
    pub expanded_runs: Option<Vec<String>>,
    pub graph_order: Option<GraphOrder>,
    pub lane_layout: Option<LaneLayout>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitFileChange {
    pub path: String,
    pub status_code: String,
    pub additions: usize,
    pub deletions: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitDetails {
    pub id: String,
    pub parent_ids: Vec<String>,
    pub author_name: String,
    pub author_email: String,
    pub author_date: String,
    pub committer_name: String,
    pub committer_email: String,
    pub committer_date: String,
    pub summary: String,
    pub body: String,
    pub co_authors: Vec<String>,
    pub changed_files: Vec<CommitFileChange>,
    pub total_additions: usize,
    pub total_deletions: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_total_count: Option<usize>,
    #[serde(default)]
    pub files_list_truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub numstat_truncation_reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffPayload {
    pub text: String,
    pub truncated: bool,
    pub truncation_reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommitSignature {
    None,
    Pgp,
    Ssh,
    X509,
    Other,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignatureStatus {
    Good,
    Bad,
    GoodUnknownValidity,
    Expired,
    ExpiredKey,
    Revoked,
    CannotCheck,
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitSignatureCheck {
    pub signature: CommitSignature,
    pub status: SignatureStatus,
    pub key: String,
    pub signer: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagInfo {
    pub name: String,
    pub commit_id: String,
    pub message: Option<String>,
    pub commits_ahead_of_base: usize,
    pub commits_behind_base: usize,
    pub compared_to: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagList {
    pub tags: Vec<TagInfo>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchInfo {
    pub name: String,
    pub is_current: bool,
    pub is_remote: bool,
    pub remote_name: Option<String>,
    pub tip_commit_id: String,
    pub ahead_count: usize,
    pub behind_count: usize,
    pub upstream: Option<String>,
    pub is_default: bool,
    pub is_gone: bool,
    pub last_commit_timestamp: i64,
    pub last_author: String,
    pub last_summary: String,
    pub commits_ahead_of_base: usize,
    pub commits_behind_base: usize,
    pub additions: usize,
    pub deletions: usize,
    pub files_changed: usize,
    pub compared_to: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReflogEntry {
    pub index: usize,
    pub commit_id: String,
    pub selector: String,
    pub action: String,
    pub message: String,
    pub timestamp: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewCommit {
    pub commit_id: String,
    pub summary: String,
    pub author_name: String,
    pub timestamp: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResetPreview {
    pub branch: Option<String>,
    pub head: String,
    pub target: String,
    pub leaving: Vec<PreviewCommit>,
    pub leaving_total: usize,
    pub unreachable_total: usize,
    pub gaining_total: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResetMode {
    Soft,
    Mixed,
    Keep,
    Hard,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PolicyStatus {
    Allowed,
    Demoted,
    Granted,
    Widened,
    Degraded,
    Warned,
    Blocked,
    #[default]
    Unchecked,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PolicyVerdict {
    pub status: PolicyStatus,
    pub checked: bool,
    pub target: String,
    pub rule: String,
    pub severity: String,
    pub reason: String,
    pub demoted: String,
    pub grant_id: String,
    pub granted_by: String,
    pub widened: String,
    pub degraded: Vec<String>,
    pub task_id: String,
    pub detail: String,
    pub detail_code: String,
    pub ticket_id: String,
    pub key_id: String,
}

/// What a command that changes something answers: what the policy gate said,
/// and what the command did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Guarded<T> {
    pub policy: PolicyVerdict,
    pub output: T,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckoutOutcome {
    pub detached: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreLoss {
    pub path: String,
    pub saved: bool,
    pub tracked: bool,
    pub ignored: bool,
    pub token: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RebaseRangeCommit {
    pub id: String,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RebaseActionKind {
    Pick,
    Squash,
    Fixup,
    Drop,
    Reword(String),
    Edit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RebaseStep {
    pub commit_id: String,
    pub action: RebaseActionKind,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RebaseOutcomeStatus {
    #[default]
    Completed,
    Paused,
}

/// `operation` is the parked operation exactly as the host describes it; the
/// operation banner, not this crate, reads inside it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RebaseOutcome {
    pub status: RebaseOutcomeStatus,
    pub operation: Option<serde_json::Value>,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpRefEntry {
    pub refname: String,
    pub oid: String,
    pub current_oid: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpSnapshotSummary {
    pub seq: u64,
    pub op_ref: String,
    pub snapshot_oid: String,
    pub created_at: i64,
    pub command: String,
    pub head_ref: Option<String>,
    pub head_oid: Option<String>,
    pub stash_oid: Option<String>,
    pub refs: Vec<OpRefEntry>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpSnapshotList {
    pub entries: Vec<OpSnapshotSummary>,
    pub total: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpUndoExpectation {
    pub refname: String,
    pub expected_oid: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpUndoPlan {
    pub seq: u64,
    pub expected_refs: Vec<OpUndoExpectation>,
    pub confirm_dirty: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpUndoOutcome {
    pub seq: u64,
    pub op_ref: String,
    pub restored_refs: usize,
    pub head_before: Option<String>,
    pub head_after: Option<String>,
    pub kept: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationNote {
    pub verdict: String,
    pub verified_at: i64,
    pub checked_by: String,
    pub task_id: Option<String>,
    pub details: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree_oid: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionEpisodeNote {
    pub session_id: String,
    pub actor_kind: String,
    pub transcript_path: Option<String>,
    pub created_at: i64,
    pub summary: Option<String>,
    #[serde(default)]
    pub attribution: Option<String>,
    #[serde(default)]
    pub window_ms: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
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
    #[serde(default)]
    pub session_basis: String,
    #[serde(default)]
    pub session_ambiguous: bool,
    #[serde(default)]
    pub landed_on_base: Option<bool>,
    #[serde(default)]
    pub on_base: Option<bool>,
    #[serde(default)]
    pub base_oid: Option<String>,
    #[serde(default)]
    pub merge_base: Option<String>,
    #[serde(default)]
    pub ahead: Option<u32>,
    #[serde(default)]
    pub behind: Option<u32>,
    #[serde(default)]
    pub base_relation_reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeintelTouchedSymbol {
    pub qualified_name: String,
    pub file_path: String,
    pub distance: u32,
    pub lines: u32,
    pub body_changed: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeintelSuspect {
    pub commit: String,
    pub author: String,
    pub author_time: i64,
    pub evidence: String,
    pub score: u64,
    pub nearest_distance: u32,
    pub touched: Vec<CodeintelTouchedSymbol>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeintelSuspectScope {
    pub indexed_head: String,
    pub since: String,
    pub cone_size: u32,
    pub blamed_symbols: u32,
    #[serde(default)]
    pub resolved_targets: Vec<String>,
    pub refusals: Vec<String>,
}

/// The fields of the code-graph envelope the suspects list reads.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuspectsResponse {
    pub available: bool,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub items: Vec<CodeintelSuspect>,
    #[serde(default)]
    pub total: u32,
    #[serde(default)]
    pub shown: u32,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub walk_incomplete: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeintelSuspectsPayload {
    pub response: SuspectsResponse,
    pub scope: Option<CodeintelSuspectScope>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BudgetReport {
    pub planned_by_harness: bool,
    pub before_tokens: i64,
    pub threshold_tokens: i64,
    pub insufficient: bool,
    pub calibration_samples: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiGeneration {
    pub text: String,
    pub reasoning: String,
    pub model: String,
    pub base_url: String,
    pub context_window: i64,
    pub context_source: String,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub truncated: bool,
    pub diff_truncated: bool,
    pub diff_used_bytes: i64,
    pub diff_total_bytes: i64,
    pub budget: BudgetReport,
    pub warnings: Vec<String>,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReviewTarget {
    WorkingTree,
    Commit { commit_id: String },
    Range { base: String, head: String },
    PullRequest { number: u64, head_oid: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AiReviewSeverity {
    Critical,
    High,
    Medium,
    Low,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AiReviewAnchor {
    Line,
    File,
    General,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiReviewFinding {
    pub id: String,
    pub file_path: String,
    pub start_line: Option<u32>,
    pub end_line: Option<u32>,
    pub side: String,
    pub severity: AiReviewSeverity,
    pub category: String,
    pub title: String,
    pub body: String,
    pub suggestion: Option<String>,
    pub anchor: AiReviewAnchor,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiReview {
    pub summary: String,
    pub findings: Vec<AiReviewFinding>,
    pub generation: AiGeneration,
    pub skipped_files: Vec<String>,
    pub skipped_total: usize,
    pub unparsed: bool,
}

/// The fields of an open pull request the commit pane names.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PullRequestInfo {
    pub number: u64,
    pub title: String,
    pub state: String,
    pub url: String,
    pub is_draft: bool,
    pub ci_status: String,
    pub review_decision: String,
    pub head_oid: String,
    pub author: String,
}
